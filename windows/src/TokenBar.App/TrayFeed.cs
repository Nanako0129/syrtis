using Microsoft.UI.Dispatching;
using TokenBar.Core;
using TokenBar.Interop;

namespace TokenBar.App;

/// <summary>
/// Tray-lifetime data feed (macOS AppDelegate title loop + TrayAnimator
/// pollers): the tray icon keeps its numbers fresh whether or not the
/// flyout is open — rate every 30s, graph and quota every 300s, all served
/// mostly from the engine's caches. The dashboard's own lanes stay separate,
/// same as macOS. The tokenbar.refresh.intervalMin forced re-read joins
/// with the settings panel.
/// </summary>
public sealed class TrayFeed : IDisposable
{
    private readonly DispatcherQueue _dispatcher;
    private readonly GraphRequestCoordinator _graphCoordinator;
    private readonly GraphConsumerState _graphState = new();
    private readonly DispatcherQueueTimer _fast;
    private readonly DispatcherQueueTimer _slow;
    private readonly Action<string> _onStoreChanged;
    private int _fastInFlight; // Interlocked: reset in a background finally
    private int _slowInFlight;
    private readonly QuotaPoller _quotaPoller;
    private readonly Action<AgentUsagePayload, long> _onQuotaFetched;
    private bool _disposed;

    public UsagePayload? Graph { get; private set; }

    public IReadOnlyList<TraceBucket> Trace { get; private set; } = [];

    public TrayTotals? VisibleTotals { get; private set; }

    public double? TokensPerMin { get; private set; }

    public AgentUsagePayload? Quota { get; private set; }

    public bool CostAuthoritative => _graphState.CostAuthoritative;

    private bool _hasTrace;
    private string? _cachedQuotaSelection;
    private double? _cachedQuotaRemaining;

    /// <summary>The age source for <see cref="QuotaStale"/>, updated only by
    /// <see cref="ResolveRemaining"/> (and seeded at cold start): with a
    /// payload, the resolve that produced <see cref="QuotaRemaining"/>'s own
    /// resolved-at (null if that resolve found nothing to date); with no
    /// payload, the persisted stamp. Caching this here — instead of
    /// re-resolving on every read — is what keeps a render from re-running
    /// the payload resolve three times over (once for the value, once each
    /// for two independent staleness reads).</summary>
    private DateTimeOffset? _resolvedAt;

    /// <summary>Resolved remaining % for the selected quota window. Boots
    /// from the persisted last reading only when its selection identity matches
    /// the current effective selection.</summary>
    public double? QuotaRemaining { get; private set; }

    /// <summary>Whether <see cref="QuotaRemaining"/> is older than
    /// <see cref="QuotaStaleness.StaleAfter"/> (macOS #8 parity).</summary>
    public bool QuotaStale => QuotaStaleness.IsStale(_resolvedAt, DateTimeOffset.UtcNow);

    public event Action? Changed;

    public TrayFeed(
        DispatcherQueue dispatcher,
        GraphRequestCoordinator graphCoordinator)
    {
        _dispatcher = dispatcher;
        _graphCoordinator = graphCoordinator;
        _quotaPoller = new QuotaPoller(
            async () => await AgentUsageFetchCoordinator.Shared.FetchAsync().ConfigureAwait(false),
            action => _dispatcher.TryEnqueue(() => action()),
            ApplyQuota,
            SettleQuota,
            ex => DevLog.Write($"tray quota refresh failed: {ex.Message}"),
            RefilterQuota);
        _graphCoordinator.Started += OnGraphStarted;
        _graphCoordinator.Published += OnGraphPublished;
        _graphCoordinator.Completed += OnGraphCompleted;
        var persistedSelection = AppSettings.Store.GetString(
            "tokenbar.quota.lastSelection");
        var currentSelection = AppSettings.Store.GetString(
            "tokenbar.quota.source", QuotaResolver.Auto) ?? QuotaResolver.Auto;
        var persisted = AppSettings.Store.GetDouble("tokenbar.quota.lastRemaining", double.NaN);
        _cachedQuotaRemaining = QuotaSelectionPolicy.MatchingLastGoodRemaining(
            QuotaSelectionPolicy.EffectiveSelection(null, currentSelection),
            persistedSelection,
            double.IsNaN(persisted) ? null : persisted);
        _cachedQuotaSelection = _cachedQuotaRemaining is null ? null : persistedSelection;
        QuotaRemaining = _cachedQuotaRemaining;
        // No payload yet at cold start, so age comes from the persisted
        // stamp — same source ResolveRemaining falls back to later.
        _resolvedAt = QuotaStaleness.PersistedResolvedAt(AppSettings.Store);

        _fast = dispatcher.CreateTimer();
        _fast.Interval = TimeSpan.FromSeconds(30);
        _fast.Tick += (_, _) => RefreshFast();
        _fast.Start();
        _slow = dispatcher.CreateTimer();
        _slow.Interval = TimeSpan.FromSeconds(300);
        _slow.Tick += (_, _) => RefreshSlow();
        _slow.Start();
        AttachGraph();
        RefreshFast();
        // Adopt every payload the shared coordinator fetches, the flyout's
        // included, so the tray (and Settings, which reads quota through this
        // feed) does not lag the flyout by up to a slow tick. Same epoch rule
        // as QuotaPoller. The reading's age comes from the payload
        // (ResolveRemaining), not from when it arrived.
        _onQuotaFetched = (quota, epoch) => _ = _dispatcher.TryEnqueue(() =>
        {
            if (_disposed || QuotaEpoch.Current != epoch || ReferenceEquals(Quota, quota))
            {
                return;
            }

            ApplyQuota(quota);
            SettleQuota();
        });
        AgentUsageFetchCoordinator.Shared.Fetched += _onQuotaFetched;
        RefreshQuota();

        _onStoreChanged = key =>
        {
            if (key == "tokenbar.quota.source")
            {
                _ = _dispatcher.TryEnqueue(() =>
                {
                    ResolveRemaining(); // re-pick from the cached payload
                    Changed?.Invoke();
                });
            }
            else if (key is ClientRegistry.TabHiddenKey or ClientRegistry.LimitsHiddenKey)
            {
                _ = _dispatcher.TryEnqueue(() =>
                {
                    RecomputeVisibleUsage();
                    ResolveRemaining();
                    Changed?.Invoke();
                });
            }
        };
        AppSettings.Store.Changed += _onStoreChanged;
        AntigravityAccounts.Changed += OnAntigravityAccountsChanged;
    }

    /// <summary>A changed captured-account list reached the core, or agy's
    /// current account changed: refetch the quota now, as DashboardModel does
    /// (macOS RegistryChange wakes both pollers). A fetch already in flight
    /// absorbs this (QuotaPoller and the shared coordinator coalesce).</summary>
    private void OnAntigravityAccountsChanged() => _dispatcher.TryEnqueue(() =>
    {
        if (!_disposed)
        {
            RefreshQuota();
        }
    });

    /// <summary>Stop polling and unsubscribe so the feed can't raise Changed
    /// into a disposed tray icon after shutdown.</summary>
    public void Dispose()
    {
        _disposed = true; // fences any in-flight lane's enqueued callback
        _graphState.Dispose();
        _quotaPoller.Dispose();
        AgentUsageFetchCoordinator.Shared.Fetched -= _onQuotaFetched;
        _graphCoordinator.Started -= OnGraphStarted;
        _graphCoordinator.Published -= OnGraphPublished;
        _graphCoordinator.Completed -= OnGraphCompleted;
        _fast.Stop();
        _slow.Stop();
        AppSettings.Store.Changed -= _onStoreChanged;
        AntigravityAccounts.Changed -= OnAntigravityAccountsChanged;
    }

    private void RefreshFast()
    {
        if (Interlocked.Exchange(ref _fastInFlight, 1) == 1)
        {
            return;
        }

        _ = Task.Run(() =>
        {
            try
            {
                using var boost = ProcessPower.Boost(); // live-tail parse
                var trace = TbCore.UsageTrace(TraceCollapse.WindowSecs);
                _ = _dispatcher.TryEnqueue(() =>
                {
                    if (_disposed)
                    {
                        return; // don't touch the tray icon after shutdown
                    }

                    Trace = trace;
                    _hasTrace = true;
                    RecomputeVisibleUsage();
                    Changed?.Invoke();
                });
            }
            catch (Exception ex)
            {
                DevLog.Write($"tray rate failed: {ex.Message}");
            }
            finally
            {
                Volatile.Write(ref _fastInFlight, 0);
            }
        });
    }

    // Forced full re-read cadence (tokenbar.refresh.intervalMin, default 30):
    // the cached path keeps data fresh continuously; this is the macOS title
    // loop's belt against anything the incremental scan misses. An instance
    // field, so restarting timers never triggers an immediate re-read.
    private long _lastFullRefreshTicks = DateTimeOffset.UtcNow.Ticks;
    private long _forcedRefreshGeneration;

    private void RefreshSlow()
    {
        if (Interlocked.Exchange(ref _slowInFlight, 1) == 1)
        {
            return;
        }

        var intervalMin = Math.Max(1, AppSettings.Store.GetInt("tokenbar.refresh.intervalMin", 30));
        var lastFullRefresh = new DateTimeOffset(
            Volatile.Read(ref _lastFullRefreshTicks), TimeSpan.Zero);
        var force = DateTimeOffset.UtcNow - lastFullRefresh
            >= TimeSpan.FromMinutes(intervalMin);

        _graphCoordinator.Request(null, force, requestId =>
        {
            OnGraphStarted(requestId);
            if (force)
            {
                Volatile.Write(ref _forcedRefreshGeneration, requestId.Generation);
            }
        });
        RefreshQuota();
    }

    private void AttachGraph()
    {
        Interlocked.Exchange(ref _slowInFlight, 1);
        var attachment = _graphCoordinator.Attach(null, OnGraphRequestStarted);
        if (!attachment.InFlight)
        {
            Volatile.Write(ref _slowInFlight, 0);
        }

        if (attachment.Latest is { } latest)
        {
            OnGraphPublished(latest);
        }
    }

    private void OnGraphStarted(GraphRequestId requestId)
    {
        if (requestId.Query.Year is not null || !_graphState.Begin(requestId))
        {
            return;
        }

        // Revoke cost authority before the graph callback lands; token/rate/
        // quota projections remain usable from the retained topology.
        _ = _dispatcher.TryEnqueue(() =>
        {
            if (!_disposed && _graphState.IsCurrent(requestId))
            {
                Changed?.Invoke();
            }
        });
    }

    private void OnGraphRequestStarted(GraphRequestId requestId) =>
        OnGraphStarted(requestId);

    private void OnGraphPublished(GraphPublication publication)
    {
        if (!_graphState.TryAcceptGraph(
                publication.RequestId, publication.Payload, publication.Stage))
        {
            return;
        }

        _ = _dispatcher.TryEnqueue(() =>
        {
            // Repeat the exact request/generation/disposal gate after dispatch.
            if (_disposed || !_graphState.TryAcceptGraph(
                    publication.RequestId, publication.Payload, publication.Stage))
            {
                return;
            }

            Graph = publication.Payload;
            RecomputeVisibleUsage();
            ResolveRemaining();
            Changed?.Invoke();
        });
    }

    private void OnGraphCompleted(GraphRequestCompletion completion)
    {
        if (!_graphState.IsCurrent(completion.RequestId))
        {
            return;
        }

        Volatile.Write(ref _slowInFlight, 0);
        var forcedGeneration = Volatile.Read(ref _forcedRefreshGeneration);
        var forcedRequest = new GraphRequestId(
            GraphQuery.Normalize(null), forcedGeneration);
        if (forcedGeneration != 0
            && completion.IsSuccessfulRicherFor(forcedRequest)
            && Interlocked.CompareExchange(
                ref _forcedRefreshGeneration, 0, forcedGeneration)
                == forcedGeneration)
        {
            Interlocked.Exchange(
                ref _lastFullRefreshTicks, DateTimeOffset.UtcNow.Ticks);
        }
    }

    private void RefreshQuota() => _quotaPoller.Request();

    // Dispatcher side of the quota poll. Applied only for a payload fetched
    // at the current epoch (QuotaPoller), or the held one re-filtered
    // (RefilterQuota); a null is a failed fetch. A payload
    // already applied (Fetched delivers it before the poller's own await
    // resumes, or the other way round) is applied once, whichever path wins.
    private void ApplyQuota(AgentUsagePayload? quota)
    {
        if (_disposed || quota is null || ReferenceEquals(Quota, quota))
        {
            return;
        }

        Quota = quota;
        var persistedSelection = AppSettings.Store.GetString(
            "tokenbar.quota.source", QuotaResolver.Auto) ?? QuotaResolver.Auto;
        if (QuotaSelectionPolicy.MigrationToPersist(quota, persistedSelection)
            is { } migrated)
        {
            AppSettings.Store.SetString("tokenbar.quota.source", migrated);
        }

        RecomputeVisibleUsage();
    }

    // Dispatcher side of a QuotaEpoch change (QuotaPoller epochChanged): the
    // Cursor quota switch turned off drops the Cursor cards this feed already
    // holds at once, since a failed refetch would keep Quota as it is. Other
    // providers' cached cards stay; with the switch on nothing changes.
    private void RefilterQuota()
    {
        if (_disposed || Quota is not { } held)
        {
            return;
        }

        var shown = CursorQuotaGate.DropCursorWhileOff(held, CursorQuotaGate.Store);
        if (!ReferenceEquals(shown, held))
        {
            ApplyQuota(shown);
            SettleQuota();
        }
    }

    // Runs after every posted quota action, applied or discarded. Re-resolve
    // and re-render even without a new payload: the value doesn't change, but
    // its age can cross the stale threshold (macOS TrayAnimator.swift:
    // 477-481, "nothing changed but the reading's age").
    private void SettleQuota()
    {
        if (_disposed)
        {
            return;
        }

        ResolveRemaining();
        Changed?.Invoke();
    }

    private void RecomputeVisibleUsage()
    {
        // Client ids, not tab ids: a stored hide of the "antigravity" tab
        // must still exclude "antigravity-cli"'s tokens from these usage
        // totals, and a legacy "antigravity-cli" hide must still exclude
        // "antigravity". HiddenTabClients folds both directions.
        var hidden = ClientRegistry.HiddenTabClients(AppSettings.Store);
        VisibleTotals = Graph?.TrayTotals(hidden, Format.TodayKey());
        TokensPerMin = _hasTrace ? TraceCollapse.TotalRate(Trace, hidden) : null;
    }

    private void ResolveRemaining()
    {
        var persistedSelection = AppSettings.Store.GetString(
            "tokenbar.quota.source", QuotaResolver.Auto) ?? QuotaResolver.Auto;
        var hidden = ClientRegistry.QuotaExcludedClients(AppSettings.Store);
        var reading = QuotaSelectionPolicy.ResolveReading(
            Quota, persistedSelection, hidden, _cachedQuotaSelection, _cachedQuotaRemaining);

        if (reading.CacheWrite == QuotaCacheWrite.Write
            && reading.Remaining != QuotaRemaining && reading.Remaining is { } resolved)
        {
            DevLog.Write(
                $"tray quota pick: {reading.PickedClientId}|{reading.PickedCardId}"
                + $"{(reading.PickedOtherAccount ? " (other account)" : "")} {resolved:F1}%");
        }

        QuotaRemaining = reading.Remaining;
        // Age source for QuotaStale (macOS TrayAnimator.swift:298-313): a
        // payload always decides its own resolve's age (null if nothing
        // resolved from it — never the stamp); only with no payload at all
        // does the persisted stamp apply. Cached here instead of re-resolved
        // on every QuotaStale read.
        _resolvedAt = Quota is not null
            ? (reading.CacheWrite == QuotaCacheWrite.Write ? reading.ResolvedAt : null)
            : QuotaStaleness.PersistedResolvedAt(AppSettings.Store);

        switch (reading.CacheWrite)
        {
            case QuotaCacheWrite.Write:
                _cachedQuotaSelection = reading.EffectiveSelection;
                _cachedQuotaRemaining = reading.Remaining;
                // Write-through pair (+ resolved-at) so the next launch boots
                // only for this selection (the store no-ops when values have
                // not changed).
                AppSettings.Store.SetDouble("tokenbar.quota.lastRemaining", reading.Remaining!.Value);
                AppSettings.Store.SetString("tokenbar.quota.lastSelection", reading.EffectiveSelection);
                if (reading.ResolvedAt is { } resolvedAt)
                {
                    AppSettings.Store.SetDouble(
                        QuotaStaleness.LastResolvedAtKey, resolvedAt.ToUnixTimeMilliseconds());
                }
                else
                {
                    AppSettings.Store.Remove(QuotaStaleness.LastResolvedAtKey);
                }

                break;
            case QuotaCacheWrite.Clear:
                // Payload arrived but the selection didn't resolve from it
                // (terminal failure, or an explicit pick the payload doesn't
                // contain): clear the pair and the stamp together.
                _cachedQuotaSelection = null;
                _cachedQuotaRemaining = null;
                AppSettings.Store.Remove("tokenbar.quota.lastRemaining");
                AppSettings.Store.Remove("tokenbar.quota.lastSelection");
                AppSettings.Store.Remove(QuotaStaleness.LastResolvedAtKey);
                break;
            case QuotaCacheWrite.Unchanged:
            default:
                // No payload (cached scalar shown as-is) or all AUTO
                // candidates hidden (display suppressed only): leave the
                // pair and the stamp untouched.
                break;
        }
    }
}
