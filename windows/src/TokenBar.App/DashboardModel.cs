using Microsoft.UI.Dispatching;
using TokenBar.Core;
using TokenBar.Interop;

namespace TokenBar.App;

/// <summary>
/// Polling engine, mirroring the macOS DashboardModel cadence: while the
/// flyout is open, the graph refreshes every 30s, quota every 60s and the live
/// trace/rate every 10s; everything runs off-thread (the FFI blocks) and lands back on the UI
/// thread via the DispatcherQueue. A process-lifetime snapshot survives
/// flyout close/reopen so the UI never flashes a loading state.
/// </summary>
public sealed class DashboardModel
{
    private static Snapshot? _lastSnapshot; // process lifetime, like macOS

    private readonly DispatcherQueue _dispatcher;
    private readonly GraphRequestCoordinator _graphCoordinator;
    private readonly GraphConsumerState _graphState = new();
    private DispatcherQueueTimer? _slowTimer;
    private DispatcherQueueTimer? _quotaTimer;
    private DispatcherQueueTimer? _fastTimer;
    // 0/1 via Interlocked throughout: every gate is entered on the UI thread
    // (timer tick) but reset in a background Task.Run's finally, so a plain
    // bool's reset isn't guaranteed visible back on the dispatcher — on ARM64
    // (a CI/test target) that can wedge a lane permanently "in flight".
    private int _slowInFlight;
    private int _fastInFlight;
    private readonly QuotaPoller _quotaPoller;
    // Latest quota fetch, kept outside the snapshot so a fetch that lands
    // before the first graph parse isn't lost — the first snapshot seeds
    // from it (quota is usually done in ~1s, the cold parse in seconds).
    private volatile AgentUsagePayload? _latestQuota;

    /// <summary>Whether a quota fetch has ever finished, held outside the
    /// snapshot for the same reason <see cref="_latestQuota"/> is.
    ///
    /// <para>Publish drops a graph-less update while Current is null, so on a
    /// cold start where the quota request fails before the graph lane seeds
    /// the first snapshot, publishing the completion is not enough — it is
    /// discarded, and the snapshot the graph then builds carries the record's
    /// default of false. The loading line therefore survived the very failure
    /// it was fixed not to survive, until the next 60-second tick. Seeded into
    /// the baseline below.</para></summary>
    private volatile bool _quotaAttempted;

    /// <summary>How many quota fetches have thrown, seeded into the baseline
    /// like <see cref="_quotaAttempted"/>. Snapshot.QuotaFailures.</summary>
    private int _quotaFailures;

    // Year filter for every lens (macOS DashboardModel.year); null = all
    // time. Fetch lanes capture it per pass and drop slices fetched for a
    // stale filter, so a late old-year payload can never overwrite the new
    // selection's data. Writes go through _yearGate: the vanish-clear runs
    // on a lane thread and must not clobber a pick the user made mid-flight.
    private readonly object _yearGate = new();
    private volatile string? _year = ResolveYear();
    private volatile List<string> _knownYears = [];
    private volatile UsagePayload? _allTimeGraph;
    private GraphRequestId? _snapshotRequestId;

    /// <summary>The last graph request whose completion the UI thread has
    /// applied. A restored snapshot published for it after that point (the
    /// restore runs beside the live pipeline and can land after a failed
    /// live pass completed) is marked failed on arrival.</summary>
    private GraphRequestId? _settledRequestId;
    private GraphRequestId? _pendingModelRequestId;
    private ModelReport? _pendingModel;

    // A refresh of a complete snapshot is assembled here and swapped in whole.
    private readonly RefreshHold _hold = new();
    // The refresh on open, waiting for the replayed result's model report:
    // a new request started at once would discard that result, so a first
    // open would paint nothing from it.
    private GraphRequestId? _refreshAfterReplay;

    // Hourly/Agents are already aggregated across clients, so their FFI scans
    // capture one immutable selection generation. Graph/Models stay all-client.
    private readonly object _selectionGate = new();
    private string[] _selectedClients = [];
    private HashSet<string> _selectedSet = new(StringComparer.Ordinal);
    private HashSet<string> _hiddenClients = new(StringComparer.Ordinal);
    private string? _singleClient;
    private long _selectionGeneration;
    private bool _selectionInitialized;
    private int _lazyInFlight;
    private int _lazyPending;
    private GraphRequestId? _lazyGraphRequestId;

    public string? Year => _year;

    /// <summary>Union of the payload's years across loads — a year-filtered
    /// payload only reports the selected year, so the picker remembers the
    /// rest (macOS knownYears). An all-time graph can additionally remove years
    /// whose activity belongs only to hidden clients.</summary>
    public IReadOnlyList<string> KnownYears
    {
        get
        {
            var years = _knownYears;
            if (_allTimeGraph is not { } graph)
            {
                return years;
            }

            HashSet<string> hidden;
            lock (_selectionGate)
            {
                hidden = new HashSet<string>(_hiddenClients, StringComparer.Ordinal);
            }

            var visible = UsageStatsVisibility.YearsWithVisibleActivity(
                graph.Contributions, hidden);
            return years.Where(visible.Contains).ToList();
        }
    }

    /// <summary>Install the canonical Dashboard selection for pre-aggregated
    /// lazy reports. Reordering updates the immutable capture order but does not
    /// invalidate membership or trigger another scan.</summary>
    /// <param name="singleClient">The open client tab, null on Overview.</param>
    public bool SetClientSelection(IReadOnlyList<string> clients, string? singleClient)
    {
        var canonical = clients
            .Select(ClientRegistry.CanonicalClient)
            .Distinct(StringComparer.Ordinal)
            .ToArray();
        // Client ids: fold through HiddenTabClients so a stored tab-level
        // hide (or a legacy member-level one) excludes every group member's
        // activity from the year-visibility filter, not just the id as
        // stored.
        var hidden = ClientRegistry.HiddenTabClients(AppSettings.Store)
            .Select(ClientRegistry.CanonicalClient)
            .ToHashSet(StringComparer.Ordinal);
        bool changed;
        lock (_selectionGate)
        {
            changed = !_selectionInitialized || !_selectedSet.SetEquals(canonical)
                || _singleClient != singleClient || !_hiddenClients.SetEquals(hidden);
            _singleClient = singleClient;
            _selectionInitialized = true;
            _selectedClients = canonical;
            _selectedSet = canonical.ToHashSet(StringComparer.Ordinal);
            _hiddenClients = hidden;
            if (changed)
            {
                _selectionGeneration++;
            }
        }

        if (changed)
        {
            ClearLazyReports(emptySelection: canonical.Length == 0);
            RequestLazyRefresh();
        }

        var year = _year;
        if (year is not null && Current is { } current
            && !UsageStatsVisibility.HasVisibleActivity(current.Graph.Contributions, hidden))
        {
            _ = _dispatcher.TryEnqueue(() =>
            {
                HashSet<string> latestHidden;
                lock (_selectionGate)
                {
                    latestHidden = new HashSet<string>(_hiddenClients, StringComparer.Ordinal);
                }

                if (_year == year && Current is { } latest
                    && !UsageStatsVisibility.HasVisibleActivity(
                        latest.Graph.Contributions, latestHidden))
                {
                    SetYear(null);
                }
            });
        }

        return changed;
    }

    /// <summary>The `--year=` debug flag wins over the persisted selection
    /// (and is itself never persisted), macOS resolveYear parity.</summary>
    private static string? ResolveYear()
    {
        var flag = Environment.GetCommandLineArgs()
            .FirstOrDefault(a => a.StartsWith("--year=", StringComparison.Ordinal));
        var year = flag is not null
            ? flag["--year=".Length..]
            : AppSettings.Store.GetString("tokenbar.dashboard.year");
        return GraphQuery.Normalize(year).Year;
    }

    /// <summary>Switch the year filter and re-fetch every lens for the new
    /// slice (served from the engine's per-year cache when fresh).</summary>
    public void SetYear(string? year)
    {
        year = GraphQuery.Normalize(year).Year;
        lock (_yearGate)
        {
            if (year == _year)
            {
                return;
            }

            _year = year;
            if (year is null)
            {
                AppSettings.Store.Remove("tokenbar.dashboard.year");
            }
            else
            {
                AppSettings.Store.SetString("tokenbar.dashboard.year", year);
            }
        }

        // Drop the old year's lazy lenses now. The next exact graph request
        // publication schedules their replacement once for that request.
        ClearLazyReports(emptySelection: SelectionIsEmpty());

        _refreshing = true; // macOS setYear spins the header control too
        RefreshSlow(); // an in-flight lane re-runs itself when the year flips
    }

    // Manual-refresh state: _forceRequested makes the next slow pass bypass
    // the engine cache (tb_refresh_graph); _refreshing drives the header
    // spinner and holds until the pass that serves the request completes.
    private int _forceRequested;
    private volatile bool _refreshing;
    private volatile bool _polling;

    public bool Refreshing => _refreshing;

    /// <summary>A graph request is running, whoever started it (initial
    /// load, the 30 s poll, a year switch, a manual refresh). The header
    /// control spins and is disabled for all of them (macOS
    /// <c>backgroundRefresh</c>).</summary>
    public bool GraphInFlight => Volatile.Read(ref _slowInFlight) == 1;

    /// <summary>Manual refresh (the header button; macOS refresh()): forces
    /// a full log re-read. No-op while one is already running.</summary>
    public void RefreshForce()
    {
        if (_refreshing)
        {
            return;
        }

        _refreshing = true;
        Volatile.Write(ref _forceRequested, 1);
        Updated?.Invoke();
        RefreshSlow();
    }

    public DashboardModel(
        DispatcherQueue dispatcher,
        GraphRequestCoordinator graphCoordinator)
    {
        _dispatcher = dispatcher;
        _graphCoordinator = graphCoordinator;
        _quotaPoller = new QuotaPoller(
            async () => await AgentUsageFetchCoordinator.Shared.FetchAsync().ConfigureAwait(false),
            action => _dispatcher.TryEnqueue(() => action()),
            ApplyQuota,
            log: ex => DevLog.Write($"agentUsage refresh failed: {ex.Message}"),
            epochChanged: RefilterQuota);
        _graphCoordinator.Started += OnGraphStarted;
        _graphCoordinator.Published += OnGraphPublished;
        _graphCoordinator.Completed += OnGraphCompleted;
        if (_lastSnapshot is not null)
        {
            Current = _lastSnapshot;
            // The restored snapshot carries its own request, so the first
            // Begin compares queries instead of treating it as same-query.
            _snapshotRequestId = _lastSnapshot.RequestId;
        }

        if (ClaudeExtraRoots.Shared is { } roots)
        {
            roots.Pushed += OnClaudeRootsPushed;
        }

        AntigravityAccounts.Changed += OnAntigravityAccountsChanged;
        if (CursorSyncController.Shared is { } cursor)
        {
            cursor.DataChanged += OnCursorSyncDataChanged;
        }
    }

    /// <summary>A Cursor sync wrote new usage, or a switch / D6 answer moved
    /// the takeover: the core already dropped its scan caches (lib.rs
    /// recheck_cursor_takeover), so ask again the way an extra-roots push
    /// does, forced so an in-flight scan of the old roots cannot absorb it.</summary>
    private void OnCursorSyncDataChanged() => _dispatcher.TryEnqueue(() =>
    {
        Interlocked.Increment(ref _rootsGeneration);
        Volatile.Write(ref _forceRequested, 1);
        RefreshSlow();
        RequestLazyRefresh();
    });

    /// <summary>A changed captured-account list reached the core, or agy's
    /// current account changed: refetch the quota so the cards and the dedup
    /// follow now rather than at the next tick. A fetch already in flight
    /// absorbs this (the shared coordinator and QuotaPoller coalesce), and
    /// the next tick catches up.</summary>
    private void OnAntigravityAccountsChanged() => _dispatcher.TryEnqueue(RefreshQuota);

    /// <summary>The native setters already dropped every scan cache and the
    /// removed accounts' state; ask again so an added account's card and usage
    /// appear, and a removed one's disappear, without waiting for the next
    /// tick. Forced: a graph request already in flight was scanned with
    /// the old roots and must not absorb this one, and a new generation also
    /// stops that scan's snapshot write. With the flyout closed the force
    /// waits for <see cref="Start"/>. A launch push its readers waited for is
    /// skipped (<see cref="ClaudeExtraRoots.ReadersAlreadyWaited"/>).</summary>
    private void OnClaudeRootsPushed(ClaudeRootsPush push)
    {
        if (ClaudeExtraRoots.ReadersAlreadyWaited(push))
        {
            return;
        }

        _dispatcher.TryEnqueue(() =>
        {
            Interlocked.Increment(ref _rootsGeneration);
            Volatile.Write(ref _forceRequested, 1);
            RefreshSlow();
            RefreshQuota();
            RequestLazyRefresh();
        });
    }

    public Snapshot? Current { get; private set; }

    public event Action? Updated;

    private int _rootsGeneration;

    /// <summary>Counts the changes of what this PC scans that force a graph
    /// refresh (the extra Claude roots pushed, a Cursor takeover re-query). The
    /// dashboard passes it to the device overlay, whose pages carry this PC's
    /// share and are stale after one; the overlay holds nothing else of the
    /// model.</summary>
    public int RootsGeneration => Volatile.Read(ref _rootsGeneration);

    /// <summary>The 30 s usage tick fired (UI thread). The dashboard re-reads
    /// the linked-device list on it; nothing of the device overlay is held
    /// here.</summary>
    public event Action? SlowTicked;

    public sealed record Snapshot(
        UsagePayload Graph,
        ModelReport? Models,
        AgentUsagePayload? Quota,
        double TokensPerMin,
        IReadOnlyList<TraceBucket> Trace,
        DateTimeOffset FetchedAt,
        bool CostAuthoritative = false)
    {
        /// <summary>The graph request this snapshot was last advanced to, and
        /// the one <see cref="Models"/> were fetched for (#247). Kept on the
        /// snapshot so a restored <c>_lastSnapshot</c> knows its own query.</summary>
        public GraphRequestId? RequestId { get; init; }

        public GraphRequestId? ModelsRequestId { get; init; }

        public bool ModelsRankByCost { get; init; }

        private ModelsLineage Lineage =>
            new(Models, RequestId, ModelsRequestId, CostAuthoritative, ModelsRankByCost);

        /// <summary>Costs, shares and warnings of the Models surfaces.</summary>
        public bool ModelsCostAuthoritative => Lineage.ModelsCostAuthoritative;

        internal Snapshot WithLineage(ModelsLineage l) => this with
        {
            Models = l.Models,
            RequestId = l.RequestId,
            ModelsRequestId = l.ModelsRequestId,
            CostAuthoritative = l.GraphAuthoritative,
            ModelsRankByCost = l.RankByCost,
        };

        internal ModelsLineage ToLineage() => Lineage;

        /// <summary>Capture time of the persisted snapshot <see cref="Graph"/>
        /// came from; null once a live pass has published (macOS
        /// <c>restoredSnapshot</c>).</summary>
        public DateTimeOffset? RestoredAt { get; init; }

        /// <summary>The live pass for the restored graph on screen settled
        /// without replacing it, so nothing is running to fix stale data
        /// (macOS <c>restoredSnapshot.failed</c>). Cleared with
        /// <see cref="RestoredAt"/> by the next graph publication.</summary>
        public bool RestoreFailed { get; init; }

        // Lazily-loaded lenses (macOS ensureData parity): fetched on first
        // visit, then refreshed by the slow lane like everything else.
        public HourlyReport? Hourly { get; init; }

        /// <summary>Whether the hourly READ has finished, whatever it
        /// returned — the same fact-about-the-request as
        /// <see cref="QuotaHistoryAttempted"/>, kept for the same reason:
        /// <c>Hourly is not null</c> cannot tell a read that has not landed
        /// yet from one that landed and found nothing.</summary>
        public bool HourlyAttempted { get; init; }

        /// <summary>The two facts <see cref="HourlyAttempted"/> and
        /// <see cref="Hourly"/> collapse to: not attempted yet, attempted and
        /// nothing is retained (the only way <see cref="Hourly"/> can still be
        /// null once attempted, since a completed-and-empty read always
        /// publishes a non-null empty report), or attempted with something to
        /// show. A separate <c>HourlyFetchFailed</c> flag used to carry "the
        /// MOST RECENT attempt threw" independently of <see cref="Hourly"/>'s
        /// own nullness, on the theory that a failed retry retaining a prior
        /// good report needed to render as failed rather than succeeded. It
        /// does not: every reader of this outcome checks <see cref="Hourly"/>
        /// for data first and falls back to this enum only when there is none
        /// to draw (retained data wins), so once <see cref="Hourly"/> is
        /// non-null the distinction that flag drew was never read.</summary>
        public WindowEquivalence.FetchOutcome HourlyOutcome =>
            LazyLaneFold.Outcome(HourlyAttempted, Hourly);

        public AgentsReport? Agents { get; init; }

        /// <summary>Same fact as <see cref="HourlyAttempted"/>, for the
        /// Agents lane.</summary>
        public bool AgentsAttempted { get; init; }

        /// <summary>Same collapse as <see cref="HourlyOutcome"/>, for the
        /// Agents lane, for the same reason.</summary>
        public WindowEquivalence.FetchOutcome AgentsOutcome =>
            LazyLaneFold.Outcome(AgentsAttempted, Agents);

        /// <summary>For <see cref="DashboardModel.ProjectsRange"/>.</summary>
        public ProjectsReport? Projects { get; init; }

        public bool ProjectsAttempted { get; init; }

        public WindowEquivalence.FetchOutcome ProjectsOutcome =>
            LazyLaneFold.Outcome(ProjectsAttempted, Projects);

        /// <summary>Whether a quota fetch has finished, whatever it returned.
        ///
        /// <para>A fact about the request, not about the result, and that is
        /// the whole reason it exists. Inferring it from <c>Quota is not
        /// null</c> conflates "still asking" with "asked and it failed":
        /// RefreshQuota publishes nothing when the fetch throws, so a payload
        /// that never arrives is indistinguishable from one that has not
        /// arrived yet, and the Overview sat on "Loading quotas…"
        /// forever. macOS passes the same signal in as `usageAttempted` rather
        /// than deriving it; this port had let it degrade into a
        /// derivation.</para></summary>
        public bool QuotaAttempted { get; init; }

        /// <summary>The three states this lane can be in, derived the same way
        /// <see cref="HourlyOutcome"/> is — see that property's doc comment for
        /// why a separate <c>QuotaFetchFailed</c> flag carried no information.
        /// <para>The reason it holds for this lane too, which is the one the
        /// deleted flag's own comment doubted: <see cref="Quota"/> is null
        /// exactly when there is nothing retained to show. A first fetch that
        /// throws leaves it null, so the card renders the failure rather than
        /// "asked, and nothing reported a window"; a completed-and-empty read
        /// publishes a non-null payload, so that case still reads as
        /// Succeeded; and a failed retry after a success keeps the earlier
        /// payload, which is the one case where this derivation deliberately
        /// answers Succeeded — retained data wins, the same rule
        /// <see cref="QuotaSummaryText.State"/> and
        /// <c>QuotaSummaryText.LimitsState</c> already apply by checking their
        /// payload before ever consulting this.</para></summary>
        public WindowEquivalence.FetchOutcome QuotaOutcome =>
            LazyLaneFold.Outcome(QuotaAttempted, Quota);

        /// <summary>Count of quota fetches that threw. A failed retry keeps
        /// <see cref="Quota"/> (retained data wins), so neither the payload
        /// nor <see cref="QuotaOutcome"/> changes; this is the only sign one
        /// completed. The Grok Bot card's Waiting state ends on it
        /// (GrokBotConsent.WaitingState).</summary>
        public int QuotaFailures { get; init; }

        /// <summary>The persisted quota curves, for the Quota lens's two
        /// cards. A third lazy lens, read straight from the store — it does not
        /// depend on the client selection the way Hourly/Agents do.</summary>
        public IReadOnlyList<QuotaHistorySeries>? QuotaHistory { get; init; }

        /// <summary>Whether the history READ has finished, whatever it
        /// returned — the same fact-about-the-request as
        /// <see cref="QuotaAttempted"/>, and a separate one: that flag reports
        /// the agent-usage lane, this one the store lane, and a lens that read
        /// the wrong lane's progress would announce "nothing recorded yet"
        /// while its own fetch was still in flight.
        ///
        /// <para><c>QuotaHistory is not null</c> cannot answer it: a read that
        /// returned no series and a read that has not happened both leave it
        /// null.</para></summary>
        public bool QuotaHistoryAttempted { get; init; }

        /// <summary>The two facts <see cref="QuotaHistoryAttempted"/> and
        /// <see cref="QuotaHistory"/> collapse to, the same way
        /// <see cref="HourlyOutcome"/> collapses its own pair (see that
        /// property's own doc comment for why the separate
        /// <c>QuotaHistoryFetchFailed</c> flag this used to also read was
        /// redundant and has been deleted): not attempted yet, attempted with
        /// nothing retained, or attempted with something to show. A failed
        /// read keeps the prior <see cref="QuotaHistory"/> so a card still has
        /// something to draw, which is exactly why <c>QuotaHistory is null</c>
        /// alone is sufficient here — every reader on the equivalence path
        /// checks for retained data before ever falling back to this
        /// enum.</summary>
        public WindowEquivalence.FetchOutcome QuotaHistoryOutcome =>
            LazyLaneFold.Outcome(QuotaHistoryAttempted, QuotaHistory);

        /// <summary>The LATEST quota-history read threw, whatever is retained
        /// in <see cref="QuotaHistory"/> (unchanged when a pass did not ask).
        /// <see cref="QuotaHistoryOutcome"/> is Failed only with nothing
        /// retained, so it misses an earlier empty read kept under a later
        /// throw; macOS decides "could not be read" per publication from the
        /// latest read (DashboardModel.swift:1670-1712, :1845-1862).</summary>
        public bool QuotaHistoryReadFailed { get; init; }

        /// <summary>The per-message rows behind the Quota lens's ≈ lines
        /// (5d-1's export). A fourth lazy lens, fetched only once
        /// <see cref="QuotaHistory"/> has told this lane how far back to ask —
        /// the export is expensive enough (macOS's own probe: 67s over 15
        /// days) that it must never be called with an unbounded range.</summary>
        public Interop.WindowUsage? WindowUsage { get; init; }

        /// <summary>Each extra Claude account's own window usage
        /// (<c>tb_window_usage(accountKey)</c>), by account key, from the same
        /// bounded fetch as <see cref="WindowUsage"/>. Only successful scans
        /// are present: an account missing here stays unattributed (spec rule
        /// 6). A failed rescan keeps the account's prior rows.</summary>
        public IReadOnlyDictionary<string, Interop.WindowUsage> AccountWindowUsage { get; init; } =
            new Dictionary<string, Interop.WindowUsage>();

        /// <summary>Whether the window-usage READ has finished, whatever it
        /// returned — the same fact-about-the-request as
        /// <see cref="QuotaHistoryAttempted"/>, and a separate one: a fetch
        /// that found no window to bound itself against still has to report
        /// completion, or the equivalence lines wait forever for an answer
        /// that was never going to come.</summary>
        public bool WindowUsageAttempted { get; init; }

        /// <summary>Start of the bound the retained <see cref="WindowUsage"/>
        /// was scanned from. With no history to bound a fetch by, nothing is
        /// scanned and this is "now", which covers no past window. A window
        /// starting before this is not answered by the scan (macOS
        /// <c>scan.covers(start:)</c>); travels with the data it describes, so
        /// a failed refetch keeps the pair.</summary>
        public long? WindowUsageFromMs { get; init; }

        /// <summary>The same bound for <see cref="AccountWindowUsage"/>, which
        /// is replaced on its own schedule (the main read can fail while the
        /// account scans succeed), so it carries its own.</summary>
        public long? AccountWindowUsageFromMs { get; init; }

        /// <summary>
        /// The two facts <see cref="WindowUsageAttempted"/> and
        /// <see cref="WindowUsage"/> collapse to, so a call site reads one
        /// signal instead of re-deriving it: not attempted yet, attempted
        /// with nothing retained (the no-bound-window path still publishes a
        /// non-null empty payload, so this can only mean the fetch threw), or
        /// attempted with something to show.
        /// <para>
        /// A caller that instead read <c>WindowUsageAttempted</c> alone and
        /// defaulted <c>WindowUsage?.Messages</c> to <c>[]</c> could not tell
        /// a completed empty scan from a scan that never ran — the exact
        /// ambiguity <see cref="WindowEquivalence.FetchOutcome"/> exists to
        /// remove. That ambiguity is what <see cref="WindowUsage"/>'s own
        /// nullness resolves; a separate <c>WindowUsageFetchFailed</c> flag
        /// used to also distinguish a failed retry that RETAINS a prior
        /// success's data from a fresh success, on the theory that stale
        /// retained messages must not be read as current evidence. Every
        /// reader on the equivalence path (<see cref="WindowEquivalence.LiveRow"/>,
        /// <see cref="QuotaLensProjection.BuildHistory"/>,
        /// <see cref="QuotaLensProjection.BuildOverview"/>) instead checks
        /// this outcome and only falls back to the retained payload once it
        /// reads <see cref="WindowEquivalence.FetchOutcome.Succeeded"/> — so
        /// with the flag gone, a failed refetch that retains messages now
        /// reads as <c>Succeeded</c> and those three sites render from the
        /// retained data, the same data the card drawing the bars right above
        /// the equivalence line already draws from unconditionally (see
        /// <c>DashboardView.Quota.cs</c>'s own <c>BuildClientQuota</c>/
        /// <c>BuildHistory</c> use of <see cref="QuotaLensProjection.Client.Mine"/>).
        /// Staleness is not flagged anywhere else on these cards either, so
        /// this stops being a distinction the model can afford to keep making
        /// on its own.
        /// </para>
        /// </summary>
        public WindowEquivalence.FetchOutcome WindowUsageOutcome =>
            LazyLaneFold.Outcome(WindowUsageAttempted, WindowUsage);
    }

    private volatile bool _hourlyWanted;
    private volatile bool _agentsWanted;
    private volatile bool _quotaHistoryWanted;
    private volatile bool _windowUsageWanted;
    private volatile bool _projectsWanted;
    private ProjectsRange _projectsRange = ProjectsLens.Stored(AppSettings.Store);
    private bool _splitWorktrees = AppSettings.Store.GetBool(ProjectsLens.SplitKey, false);

    public ProjectsRange ProjectsRange
    {
        get { lock (_selectionGate) return _projectsRange; }
    }

    public bool SplitWorktrees
    {
        get { lock (_selectionGate) return _splitWorktrees; }
    }

    /// <summary>An answer for what was asked before is dropped like one for an
    /// earlier client selection: by the generation.</summary>
    public void SetProjects(ProjectsRange range, bool splitWorktrees)
    {
        lock (_selectionGate)
        {
            if (_projectsRange == range && _splitWorktrees == splitWorktrees)
            {
                return;
            }

            _projectsRange = range;
            _splitWorktrees = splitWorktrees;
            _selectionGeneration++;
        }

        AppSettings.Store.SetString(ProjectsLens.RangeKey, ProjectsLens.Id(range));
        AppSettings.Store.SetBool(ProjectsLens.SplitKey, splitWorktrees);
        ClearLazyReports(emptySelection: SelectionIsEmpty());
        RequestLazyRefresh();
    }

    /// <summary>Tells the model which lens is now open, so its lazy lanes
    /// track the currently-active lens instead of accumulating forever — see
    /// <see cref="LazyLaneActivation"/>'s own doc comment. Fetches once for
    /// whichever lanes the new lens wants; later slow refreshes keep them
    /// current for as long as the lens stays open.</summary>
    public void SetActiveView(AppView view)
    {
        var wanted = LazyLaneActivation.For(view);
        _hourlyWanted = wanted.Hourly;
        _agentsWanted = wanted.Agents;
        _quotaHistoryWanted = wanted.QuotaHistory;
        _windowUsageWanted = wanted.WindowUsage;
        _projectsWanted = wanted.Projects;
        RequestLazyRefresh();
    }

    private void RequestLazyRefresh()
    {
        if (!_hourlyWanted && !_agentsWanted && !_quotaHistoryWanted && !_windowUsageWanted && !_projectsWanted)
        {
            return;
        }

        Volatile.Write(ref _lazyPending, 1);
        if (Interlocked.CompareExchange(ref _lazyInFlight, 1, 0) != 0)
        {
            return;
        }

        _ = Task.Run(() =>
        {
            try
            {
                while (Interlocked.Exchange(ref _lazyPending, 0) == 1)
                {
                    FetchLazyWanted();
                }
            }
            finally
            {
                Volatile.Write(ref _lazyInFlight, 0);
                if (Volatile.Read(ref _lazyPending) == 1)
                {
                    RequestLazyRefresh();
                }
            }
        });
    }

    private void FetchLazyWanted()
    {
        var hourly = _hourlyWanted;
        var agents = _agentsWanted;
        var quotaHistory = _quotaHistoryWanted;
        var windowUsage = _windowUsageWanted;
        var projects = _projectsWanted;
        ProjectsRange range;
        bool split;
        IReadOnlyList<string>? projectsClients;
        string[] clients;
        long generation;
        lock (_selectionGate)
        {
            if (!_selectionInitialized)
            {
                return;
            }

            clients = _selectedClients;
            generation = _selectionGeneration;
            range = _projectsRange;
            split = _splitWorktrees;
            projectsClients = ProjectsLens.Clients(range, clients, _singleClient, _hiddenClients);
        }

        var year = _year;
        HourlyReport? hourlyReport;
        AgentsReport? agentsReport;
        if (clients.Length == 0)
        {
            hourlyReport = hourly ? new HourlyReport([], 0) : null;
            agentsReport = agents ? new AgentsReport([], 0, 0) : null;
        }
        else
        {
            using var boost = ProcessPower.Boost();
            hourlyReport = hourly
                ? TryFetch(() => TbCore.HourlyReport(year, clients), "hourly") : null;
            agentsReport = agents
                ? TryFetch(() => TbCore.AgentsReport(year, clients), "agents") : null;
        }

        ProjectsReport? projectsReport = null;
        if (projects && projectsClients is { Count: 0 })
        {
            projectsReport = new ProjectsReport([]);
        }
        else if (projects)
        {
            using var boost = ProcessPower.Boost();
            projectsReport = TryFetch(
                () => TbCore.ProjectsReport(
                    ProjectsLens.Year(range, year), ProjectsLens.FirstDay(range), projectsClients, split),
                "projects");
        }

        // Selection-independent: the store is keyed by provider/account/window,
        // not by the client tabs, so this is read outside the branch above and
        // survives the staleness check below.
        var history = quotaHistory
            ? TryFetch(TbCore.QuotaHistory, "quotaHistory")
            : null;

        // Bounded by whichever history is freshest: this pass's own read when
        // one was taken, the last-published one otherwise. Never unbounded —
        // 5d-1's export scans the whole local corpus when its cache is cold,
        // which macOS's own probe measured at 67s over 15 days.
        Interop.WindowUsage? usage = null;
        IReadOnlyDictionary<string, Interop.WindowUsage>? accountUsage = null;
        long? scanFromMs = null;
        long? accountFromMs = null;
        var accountKeptPrior = false;
        if (windowUsage)
        {
            var forBound = history ?? Current?.QuotaHistory ?? [];
            var now = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
            // The store's bound or the payload windows' start, whichever is
            // earlier (a new client has no stored cycle yet).
            var fromMs = QuotaEquivalenceFold.ScanFromMs(forBound, now, _latestQuota ?? Current?.Quota);
            if (fromMs >= now)
            {
                usage = new Interop.WindowUsage([], 0, 0);
                // Nothing scanned: must not read as covering.
                scanFromMs = now;
            }
            else
            {
                // The scan this export can trigger is CPU-bound, not I/O-bound
                // like the quota-history read above — the same reason the
                // hourly/agents fetch above it boosts.
                using var boost = ProcessPower.Boost();
                scanFromMs = fromMs;
                accountFromMs = fromMs;
                usage = TryFetch(() => TbCore.WindowUsage(fromMs, now), "windowUsage");
                accountUsage = FetchAccountWindows(fromMs, now, Current?.AccountWindowUsage, out accountKeptPrior);
            }
        }

        if (!SelectionStillValid(year, generation))
        {
            RequestLazyRefresh();
            return;
        }

        Publish(s =>
        {
            // Same retain-on-failure fold QuotaHistory/WindowUsage already
            // apply below, given its own name now that a second pair of
            // lanes needs it — see LazyLaneFold's own doc comment for the
            // defect this closes (round 9: neither lane retained on
            // failure, so a transient throw overwrote good cached data with
            // null and the view could not tell that apart from a cold
            // start).
            var hourlyFold = LazyLaneFold.Apply(hourly, hourlyReport, s.Hourly, s.HourlyAttempted);
            var agentsFold = LazyLaneFold.Apply(agents, agentsReport, s.Agents, s.AgentsAttempted);
            var projectsFold = LazyLaneFold.Apply(projects, projectsReport, s.Projects, s.ProjectsAttempted);
            return s with
            {
                Hourly = hourlyFold.Value,
                HourlyAttempted = hourlyFold.Attempted,
                Agents = agentsFold.Value,
                AgentsAttempted = agentsFold.Attempted,
                Projects = projectsFold.Value,
                ProjectsAttempted = projectsFold.Attempted,
                // A failed read keeps whatever was already there rather than
                // replacing a complete set with an empty one — the "absent because
                // we could not ask" mistake, arriving as a partial result. Whether
                // THIS pass's own read failed no longer needs a field of its own:
                // see Snapshot.WindowUsageOutcome's own doc comment.
                QuotaHistory = history ?? s.QuotaHistory,
                // A failed read publishes completion with nothing to show, for the
                // same reason the agent-usage lane does: a lens that reads null as
                // "not yet" would wait forever for an answer that already came back.
                QuotaHistoryAttempted = quotaHistory || s.QuotaHistoryAttempted,
                QuotaHistoryReadFailed = LazyLaneFold.LatestReadFailed(quotaHistory, history, s.QuotaHistoryReadFailed),
                // Same failed-read and same completion rules as QuotaHistory,
                // immediately above, and for the same reason.
                WindowUsage = usage ?? s.WindowUsage,
                WindowUsageFromMs = usage is null ? s.WindowUsageFromMs : scanFromMs,
                AccountWindowUsage = accountUsage ?? s.AccountWindowUsage,
                AccountWindowUsageFromMs = QuotaEquivalenceFold.NextAccountBound(
                    s.AccountWindowUsageFromMs, accountFromMs, accountUsage is not null, accountKeptPrior),
                WindowUsageAttempted = windowUsage || s.WindowUsageAttempted,
            };
        }, graph: null, stillValid: () => SelectionStillValid(year, generation));
    }

    /// <summary>One window per extra Claude account on the latest quota
    /// cards, keyed only by what the registry reported
    /// (<see cref="ClaudeExtraRoots.AttributableAccountKeys"/>). A failed scan
    /// keeps that account's prior rows; an account no longer on the cards is
    /// dropped.</summary>
    // ponytail: one account after another, at most 8 scans (the registry's cap); run them
    // in parallel or only for the shown card if a many-account setup is slow.
    private IReadOnlyDictionary<string, Interop.WindowUsage> FetchAccountWindows(
        long fromMs, long untilMs, IReadOnlyDictionary<string, Interop.WindowUsage>? prior, out bool keptPrior)
    {
        keptPrior = false;
        var result = new Dictionary<string, Interop.WindowUsage>(StringComparer.Ordinal);
        foreach (var key in ClaudeExtraRoots.AttributableAccountKeys(_latestQuota))
        {
            try
            {
                result[key] = TbCore.WindowUsage(key, fromMs, untilMs);
            }
            catch (Exception ex)
            {
                // Type only: the key is a directory path (review R6).
                DevLog.Write($"accountWindowUsage refresh failed: {ex.GetType().Name}");
                if (prior is not null && prior.TryGetValue(key, out var kept))
                {
                    result[key] = kept;
                    keptPrior = true;
                }
            }
        }

        return result;
    }

    private bool SelectionStillValid(string? year, long generation)
    {
        lock (_selectionGate)
        {
            return _year == year && _selectionGeneration == generation;
        }
    }

    private bool SelectionIsEmpty()
    {
        lock (_selectionGate)
        {
            return _selectionInitialized && _selectedClients.Length == 0;
        }
    }

    private void ClearLazyReports(bool emptySelection)
    {
        if (Current is not { } current)
        {
            return;
        }

        // QuotaHistory is deliberately untouched: it is not filtered by the
        // client selection, so clearing it here would drop a valid read and
        // send the Quota lens back to its loading line for no reason.
        //
        // Hourly/AgentsAttempted reset alongside the reports themselves: this
        // path means "this lane's data is for the wrong selection now", which
        // is a fact about the OLD selection's fetch, not the new one — the
        // new selection has not been asked about yet, attempted or
        // otherwise. Left alone (as round 9 deliberately did, since nothing
        // read HourlyOutcome/AgentsOutcome yet), a prior successful attempt
        // would survive the clear and HourlyOutcome would keep reporting
        // Succeeded about a lane that now holds either a synthesized empty
        // placeholder or null.
        Current = current with
        {
            Hourly = emptySelection ? new HourlyReport([], 0) : null,
            HourlyAttempted = false,
            Agents = emptySelection ? new AgentsReport([], 0, 0) : null,
            AgentsAttempted = false,
            // Its last days count clients that the selection does not have.
            Projects = null,
            ProjectsAttempted = false,
        };
        _lastSnapshot = Current;
    }

    /// <summary>Begin polling (flyout opened). Fires an immediate refresh of
    /// every cadence, then 30s (usage) / 60s (quota) / 10s (live) timers.</summary>
    public void Start()
    {
        _polling = true;
        if (_slowTimer is null)
        {
            _slowTimer = _dispatcher.CreateTimer();
            _slowTimer.Interval = GraphResumePolicy.OpenPollInterval;
            _slowTimer.Tick += (_, _) =>
            {
                RefreshSlow();
                SlowTicked?.Invoke();
            };
            _quotaTimer = _dispatcher.CreateTimer();
            _quotaTimer.Interval = TimeSpan.FromSeconds(60);
            _quotaTimer.Tick += (_, _) => RefreshQuota();
            _fastTimer = _dispatcher.CreateTimer();
            _fastTimer.Interval = TimeSpan.FromSeconds(10);
            _fastTimer.Tick += (_, _) => RefreshFast();
        }

        _slowTimer.Start();
        _quotaTimer!.Start();
        _fastTimer!.Start();
        AttachGraph(_year);
        // Extra Claude roots changed while the flyout was closed: the
        // retained graph predates them.
        if (Volatile.Read(ref _forceRequested) == 1)
        {
            RefreshSlow();
        }

        RefreshQuota();
        RefreshFast();
    }

    /// <summary>Stop polling (flyout hidden). State stays for instant reopen.</summary>
    public void Stop()
    {
        _polling = false;
        _slowTimer?.Stop();
        _quotaTimer?.Stop();
        _fastTimer?.Stop();
    }

    public void Dispose()
    {
        Stop();
        _quotaPoller.Dispose();
        _graphState.Dispose();
        _pendingModelRequestId = null;
        _pendingModel = null;
        _graphCoordinator.Started -= OnGraphStarted;
        _graphCoordinator.Published -= OnGraphPublished;
        _graphCoordinator.Completed -= OnGraphCompleted;
        if (ClaudeExtraRoots.Shared is { } roots)
        {
            roots.Pushed -= OnClaudeRootsPushed;
        }

        AntigravityAccounts.Changed -= OnAntigravityAccountsChanged;
        if (CursorSyncController.Shared is { } cursor)
        {
            cursor.DataChanged -= OnCursorSyncDataChanged;
        }
    }

    private void RefreshSlow()
    {
        if (!_polling)
        {
            return;
        }

        // The coordinator coalesces duplicate same-query requests; do not use
        // one global lane gate here because a year switch must supersede an
        // older query immediately.
        Volatile.Write(ref _slowInFlight, 1);
        var year = _year;
        var force = Interlocked.Exchange(ref _forceRequested, 0) == 1;
        _graphCoordinator.Request(
            year,
            force,
            OnGraphRequestStarted,
            OnGraphPublished);
    }

    private void AttachGraph(string? year)
    {
        Interlocked.Exchange(ref _slowInFlight, 1);
        var attachment = _graphCoordinator.Attach(year, OnGraphRequestStarted);
        if (!attachment.InFlight)
        {
            Volatile.Write(ref _slowInFlight, 0);
            // A request that finished while the dashboard was not polling
            // (the tray started it) never reached OnGraphCompleted here; if
            // its only publication is the restore, replaying it below must
            // apply it as failed.
            _settledRequestId = attachment.RequestId;
        }

        var fetchingBefore = _graphState.ModelStarted;
        if (attachment.Latest is { } latest)
        {
            OnGraphPublished(latest);
        }

        // The replay just started a model fetch, whose end comes back here.
        var replaying = !fetchingBefore && _graphState.ModelStarted;
        if (!attachment.InFlight)
        {
            // No completion will arrive for this request here. Queued behind
            // the replayed publication.
            _ = _dispatcher.TryEnqueue(() => EndHeldPipeline(attachment.RequestId));
        }

        if (GraphResumePolicy.ShouldRefreshAfterAttach(attachment))
        {
            if (replaying)
            {
                _refreshAfterReplay = attachment.RequestId;
            }
            else
            {
                RefreshSlow();
            }
        }
    }

    private void OnGraphStarted(GraphRequestId requestId)
    {
        if (!_polling || _year != requestId.Query.Year)
        {
            return;
        }

        OnGraphRequestStarted(requestId);
    }

    private void OnGraphRequestStarted(GraphRequestId requestId)
    {
        if (!_polling || _year != requestId.Query.Year
            || !_graphState.Begin(requestId))
        {
            return;
        }

        if (_dispatcher.HasThreadAccess)
        {
            ApplyGraphRequestStart(requestId);
        }
        else
        {
            _ = _dispatcher.TryEnqueue(() => ApplyGraphRequestStart(requestId));
        }
    }

    private void ApplyGraphRequestStart(GraphRequestId requestId)
    {
        if (!_graphState.IsCurrent(requestId))
        {
            return;
        }

        var previous = _snapshotRequestId;
        _snapshotRequestId = requestId;
        if (_pendingModelRequestId is { } pending
            && pending != requestId)
        {
            _pendingModelRequestId = null;
            _pendingModel = null;
        }

        if (ModelsLineage.DropsSnapshot(previous, requestId))
        {
            _hold.Drop();
            // Year payloads cannot reconstruct hidden-only year visibility.
            // Keep the retained all-time graph while clearing the rendered query.
            Current = null;
            _lastSnapshot = null;
            Updated?.Invoke();
            return;
        }

        var current = Current;
        _hold.Begin(
            requestId,
            current is { ModelsCostAuthoritative: true, RestoredAt: null });
        if (current is null)
        {
            return;
        }

        // Same query, complete snapshot: leave it as it is until the request
        // delivers (RefreshHold). The repaint is for the header spinner.
        if (_hold.Holds(requestId))
        {
            Updated?.Invoke();
            return;
        }

        // Same query, incomplete snapshot: keep the previous Models and rank
        // basis, revoke cost authority (ModelsLineage.Begin). Models costs
        // stay "Checking" until the report for this request lands.
        var lineage = current.ToLineage().Begin(requestId);
        Current = current.WithLineage(lineage) with { FetchedAt = DateTimeOffset.Now };
        _lastSnapshot = Current;
        Updated?.Invoke();
    }

    private void OnGraphPublished(GraphPublication publication)
    {
        if (!_graphState.TryAcceptGraph(
                publication.RequestId, publication.Payload, publication.Stage))
        {
            return;
        }

        if (_graphState.TryBeginModel(publication.RequestId))
        {
            StartModelReport(publication.RequestId);
        }

        _ = _dispatcher.TryEnqueue(() =>
        {
            // Dispatcher-delayed callbacks repeat the exact state check before
            // touching Current, so an old query/generation cannot repaint it.
            if (!_graphState.TryAcceptGraph(
                    publication.RequestId, publication.Payload, publication.Stage)
                || _year != publication.RequestId.Query.Year)
            {
                return;
            }

            // A request can begin on a worker completion path. If its
            // dispatcher begin callback is still queued behind this
            // publication, apply that revoke first so an old same-query
            // snapshot cannot receive the new generation's graph/model data.
            if (_snapshotRequestId != publication.RequestId)
            {
                ApplyGraphRequestStart(publication.RequestId);
            }

            if (!_graphState.IsCurrent(publication.RequestId)
                || _snapshotRequestId != publication.RequestId)
            {
                return;
            }

            var year = publication.RequestId.Query.Year;
            if (GraphYearPolicy.ShouldClearToAllTime(_year, publication))
            {
                SetYear(null);
                return;
            }

            var held = Current is not null && _hold.Holds(publication.RequestId);
            // A snapshot restored from disk is no newer than the complete one
            // being held.
            if (held && publication.RestoredFrom is not null)
            {
                return;
            }

            RememberYears(publication.Payload);
            LocalRecordClients.Record(AppSettings.Store, publication.Payload.Summary.Clients);
            if (year is null)
            {
                _allTimeGraph = publication.Payload;
            }

            var pendingModel = _pendingModelRequestId == publication.RequestId
                ? _pendingModel
                : null;
            if (pendingModel is not null)
            {
                _pendingModelRequestId = null;
                _pendingModel = null;
            }

            if (held)
            {
                if (pendingModel is not null)
                {
                    _ = _hold.Model(publication.RequestId, pendingModel);
                }

                ApplyHeld(_hold.Graph(
                    publication.RequestId, publication.Payload, _graphState.CostAuthoritative));
            }
            else
            {
                var baseline = Current;
                if (baseline is null)
                {
                    baseline = CreateBaseline(publication.Payload);
                    DevLog.Write("first snapshot ready");
                }

                Current = baseline.WithLineage(baseline.ToLineage().Publish(
                    publication.RequestId, pendingModel, _graphState.CostAuthoritative)) with
                {
                    Graph = publication.Payload,
                    FetchedAt = DateTimeOffset.Now,
                    RestoredAt = publication.RestoredFrom,
                    RestoreFailed = publication.RestoredFrom is not null
                        && _settledRequestId == publication.RequestId,
                };
                _lastSnapshot = Current;
                Updated?.Invoke();
            }

            if (GraphLazyRefreshPolicy.ShouldRequest(
                    _lazyGraphRequestId, publication.RequestId))
            {
                _lazyGraphRequestId = publication.RequestId;
                RequestLazyRefresh();
            }
        });
    }

    // Dispatcher side: a held request delivered everything it is going to.
    private void ApplyHeld(RefreshHold.Arrived? arrived)
    {
        if (arrived is null || Current is not { } current)
        {
            return;
        }

        Current = current.WithLineage(arrived.Onto(current.ToLineage())) with
        {
            Graph = arrived.Graph ?? current.Graph,
            FetchedAt = DateTimeOffset.Now,
        };
        _lastSnapshot = Current;
        Updated?.Invoke();
    }

    // The replayed result is on screen (or its model fetch failed).
    private void StartDeferredRefresh(GraphRequestId replayed)
    {
        if (_refreshAfterReplay == replayed)
        {
            _refreshAfterReplay = null;
            RefreshSlow();
        }
    }

    private void EndHeldPipeline(GraphRequestId requestId)
    {
        if (_graphState.IsCurrent(requestId))
        {
            ApplyHeld(_hold.PipelineEnded(requestId));
        }
    }

    private void StartModelReport(GraphRequestId requestId)
    {
        _ = Task.Run(() =>
        {
            var report = TryFetch(
                () => TbCore.ModelReport(requestId.Query.Year), "modelReport");
            // A failed fetch (null) goes on too: a held refresh waits for it.
            if (report is null
                ? !_graphState.IsCurrent(requestId)
                : !_graphState.TryAcceptModel(requestId, report))
            {
                return;
            }

            _ = _dispatcher.TryEnqueue(() =>
            {
                // Repeat the exact generation guard at the UI boundary.
                if ((report is null
                        ? !_graphState.IsCurrent(requestId)
                        : !_graphState.TryAcceptModel(requestId, report))
                    || _year != requestId.Query.Year)
                {
                    return;
                }

                if (Current is not null && _snapshotRequestId == requestId
                    && _hold.Holds(requestId))
                {
                    ApplyHeld(_hold.Model(requestId, report));
                    StartDeferredRefresh(requestId);
                    return;
                }

                if (report is null)
                {
                    StartDeferredRefresh(requestId);
                    return;
                }

                // ModelReport may beat the graph publication callback to the
                // dispatcher. Retain it for this exact generation instead of
                // dropping a valid once-only result when Current is still null
                // or still carries the prior same-query request.
                if (Current is null || _snapshotRequestId != requestId)
                {
                    _pendingModelRequestId = requestId;
                    _pendingModel = report;
                    return;
                }

                Current = Current.WithLineage(Current.ToLineage().Apply(requestId, report)) with
                {
                    FetchedAt = DateTimeOffset.Now,
                };
                _lastSnapshot = Current;
                Updated?.Invoke();
                StartDeferredRefresh(requestId);
            });
        });
    }

    private void OnGraphCompleted(GraphRequestCompletion completion)
    {
        var decision = GraphCompletionPolicy.Decide(
            _graphState.IsCurrent(completion.RequestId),
            _polling,
            _year == completion.RequestId.Query.Year,
            Volatile.Read(ref _forceRequested) == 1,
            _refreshing);
        if (!decision.IsCurrent)
        {
            return;
        }

        Volatile.Write(ref _slowInFlight, 0);
        if (decision.ShouldRerun)
        {
            RefreshSlow();
        }
        else if (decision.ClearRefreshing)
        {
            _refreshing = false;
        }

        // Always repaint on a settled request: the header spinner follows
        // GraphInFlight, and a live pass that ended without replacing a
        // restored graph marks it failed (macOS restoredSnapshot.failed).
        // Queued behind the live pipeline's own publications, so Current
        // already reflects any live graph it published. The restore is a
        // separate task and can publish after this; `_settledRequestId`
        // makes that late restore arrive already marked failed.
        var requestId = completion.RequestId;
        _ = _dispatcher.TryEnqueue(() =>
        {
            _settledRequestId = requestId;
            if (_graphState.IsCurrent(requestId)
                && Current is { RestoredAt: not null, RestoreFailed: false } restored)
            {
                Current = restored with { RestoreFailed = true };
                _lastSnapshot = Current;
            }

            EndHeldPipeline(requestId);
            Updated?.Invoke();
        });
    }

    private void RememberYears(UsagePayload graph)
    {
        var merged = _knownYears.Union(graph.Years.Select(y => y.Year))
            .OrderByDescending(y => y, StringComparer.Ordinal).ToList();
        if (!merged.SequenceEqual(_knownYears))
        {
            _knownYears = merged;
        }
    }

    /// <summary>The OAuth quota lane, macOS pollAgentUsage parity: fully
    /// independent of the parse lane so a slow provider (the fetch can hang
    /// for ~30s per agent) never delays the first paint, never holds the
    /// EcoQoS boost through a network wait, and never blocks the next
    /// graph tick behind <c>_slowInFlight</c>. The cycle (in-flight flag,
    /// epoch check, rerun, wake on a consent change) lives in
    /// <see cref="QuotaPoller"/>; <see cref="ApplyQuota"/> is its only writer.</summary>
    private void RefreshQuota() => _quotaPoller.Request();

    // Runs on the dispatcher, only for a payload the poller found current
    // (or the held one re-filtered by RefilterQuota).
    // The baseline sources (_latestQuota, _quotaAttempted) are written here,
    // so they hold a payload that was current when written; a signal after
    // this can still reach CreateBaseline with it before the rerun lands
    // (bounded: the rerun's payload replaces it).
    private void ApplyQuota(AgentUsagePayload? quota)
    {
        // Recorded before publishing, and outside the snapshot: the
        // publish below is dropped entirely if the graph lane has not
        // seeded Current yet, and this is the only thing that survives
        // that window. The payload is written BEFORE the flag, and
        // CreateBaseline reads the flag before the payload (both
        // fields are volatile, so the order holds): a baseline taken
        // between the two writes must never see "attempted" without
        // the quota, because LazyLaneFold.Outcome(QuotaAttempted,
        // Quota) reads exactly that pair as a failed fetch, and a
        // fetch that succeeded would render as failed for a frame.
        // QuotaPoller checked the epoch for this call; Publish is one more
        // dispatcher hop, so it re-checks there: a consent answer in between
        // must not see this pre-answer payload (or failure) published.
        // Re-reading Current here (not the poller's captured epoch) is
        // exact only because every Signal comes from the UI thread
        // (GrokBotConsent.Answer from the card and Settings).
        var epoch = QuotaEpoch.Current;
        bool StillCurrent() => QuotaEpoch.Current == epoch;
        var accountsChanged = false;
        var scanNeeded = false;
        var failures = 0;
        if (quota is not null)
        {
            accountsChanged = !ClaudeExtraRoots.AttributableAccountKeys(quota)
                .SequenceEqual(ClaudeExtraRoots.AttributableAccountKeys(_latestQuota));
            _latestQuota = quota;
            // Remember each primary's history scope for the store-fallback card
            // (WindowCardText.PrimaryScopeKeyPrefix); written only on change.
            foreach (var (clientId, scope) in WindowCardText.PrimaryScopes(quota))
            {
                var key = WindowCardText.PrimaryScopeKeyPrefix + clientId;
                if (AppSettings.Store.GetString(key) != scope)
                {
                    AppSettings.Store.SetString(key, scope);
                }
            }
            // The new payload may start earlier than the published scan
            // reached. Only while the Quota lens wants window usage: no other
            // view publishes a scan bound, so the predicate would see null and
            // re-run that view's lazy lanes on every quota tick. Switching to
            // the Quota lens already requests a lazy pass (SetActiveView).
            scanNeeded = _windowUsageWanted && QuotaEquivalenceFold.NeedsRescan(
                QuotaEquivalenceFold.PayloadStartMs(quota, DateTimeOffset.UtcNow.ToUnixTimeMilliseconds()),
                Current?.WindowUsageFromMs);
        }
        else
        {
            // Counter before the flag, like the payload: a baseline
            // that sees "attempted" also sees this failure counted.
            failures = Interlocked.Increment(ref _quotaFailures);
        }

        _quotaAttempted = true;
        if (quota is not null)
        {
            Publish(s => s with { Quota = quota, QuotaAttempted = true }, graph: null, StillCurrent);
            // An extra Claude account appeared or went (its window scan
            // keys off these cards), or the new payload starts before the
            // published scan bound: fetch now rather than after the next
            // graph publication.
            if (accountsChanged || scanNeeded)
            {
                RequestLazyRefresh();
            }
        }
        else
        {
            // Publish the completion even though there is nothing to
            // show. Without this the failure is silent in exactly the
            // way that matters: Quota stays null, and a surface that
            // reads null as "not yet" waits forever for an answer that
            // already came back.
            Publish(s => s with { QuotaAttempted = true, QuotaFailures = failures }, graph: null, StillCurrent);
        }
    }

    // Dispatcher side of a QuotaEpoch change (QuotaPoller epochChanged): the
    // Cursor quota switch turned off drops the Cursor cards already held at
    // once, since a failed refetch keeps the previous Quota. The held payload
    // goes through ApplyQuota like a fetched one; the published snapshot (also
    // one restored from an earlier model) is re-filtered where it is shown.
    // Other providers' cards stay; with the switch on nothing changes.
    private void RefilterQuota()
    {
        static AgentUsagePayload Shown(AgentUsagePayload payload) =>
            CursorQuotaGate.DropCursorWhileOff(payload, CursorQuotaGate.Store);

        if (_latestQuota is { } held)
        {
            var shown = Shown(held);
            if (!ReferenceEquals(shown, held))
            {
                ApplyQuota(shown);
            }
        }

        // Always, not only when no payload is held: ApplyQuota's publication
        // is dropped when a second epoch change lands before it runs, and
        // the held payload is by then already filtered.
        if (Current?.Quota is { } published && !ReferenceEquals(Shown(published), published))
        {
            Publish(s => s.Quota is { } quota ? s with { Quota = Shown(quota) } : s, graph: null);
        }
    }

    private static T? TryFetch<T>(Func<T> fetch, string label) where T : class
    {
        try
        {
            return fetch();
        }
        catch (Exception ex)
        {
            DevLog.Write($"{label} refresh failed: {ex.Message}");
            return null;
        }
    }

    private void RefreshFast()
    {
        if (Interlocked.Exchange(ref _fastInFlight, 1) == 1)
        {
            return;
        }

        _ = Task.Run(() =>
        {
            using var boost = ProcessPower.Boost(); // live-tail parse
            try
            {
                var rate = TbCore.TokensPerMin();
                var trace = TbCore.UsageTrace(TraceCollapse.WindowSecs);
                Publish(s => s with { TokensPerMin = rate, Trace = trace }, graph: null);
            }
            catch (Exception ex)
            {
                DevLog.Write($"trace refresh failed: {ex.Message}");
            }
            finally
            {
                Volatile.Write(ref _fastInFlight, 0);
            }
        });
    }

    /// <summary>Merge a partial update into the snapshot on the UI thread.
    /// The first slow refresh creates the snapshot; fast-lane results before
    /// that are parked on a placeholder graph-less state (dropped — the slow
    /// lane lands within a second on a warm cache).</summary>
    /// <summary>The first snapshot, from whichever lane gets there first.
    ///
    /// <para>One function because there were two, and they had already drifted:
    /// the reachable one seeded the quota payload and the cost-authority flag,
    /// the other seeded the quota payload and the attempt flag, and neither
    /// seeded all three. The attempt flag was added to the unreachable one —
    /// every Publish caller passes a null graph, so only OnGraphPublished ever
    /// builds a baseline — which is why a failed cold-start fetch went on
    /// rendering as a request still in flight after being "fixed".</para>
    ///
    /// <para>Everything held outside the snapshot is seeded here, and nowhere
    /// else. A second construction site is what let a field be remembered on
    /// one path and forgotten on the other.</para></summary>
    private Snapshot CreateBaseline(UsagePayload graph)
    {
        // Flag first, payload second — the mirror of ApplyQuota's write
        // order; see the comment there.
        var attempted = _quotaAttempted;
        var quota = _latestQuota;
        return new(graph, null, quota, 0, [], DateTimeOffset.Now, _graphState.CostAuthoritative)
        {
            QuotaAttempted = attempted,
            QuotaFailures = Volatile.Read(ref _quotaFailures),
        };
    }

    private void Publish(
        Func<Snapshot, Snapshot> update, UsagePayload? graph,
        Func<bool>? stillValid = null)
    {
        _ = _dispatcher.TryEnqueue(() =>
        {
            // Re-checked on the dispatcher: the year can flip between a
            // lane's own staleness check and this callback running.
            if (stillValid?.Invoke() == false)
            {
                return;
            }

            var baseline = Current;
            if (baseline is null)
            {
                if (graph is null)
                {
                    return; // fast lane cannot seed the snapshot
                }

                baseline = CreateBaseline(graph);
                DevLog.Write("first snapshot ready"); // cold-parse timing anchor
            }

            Current = update(baseline) with { FetchedAt = DateTimeOffset.Now };
            _lastSnapshot = Current;
            Updated?.Invoke();
        });
    }
}
