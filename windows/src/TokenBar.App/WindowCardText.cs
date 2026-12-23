using TokenBar.Core;
using TokenBar.Interop;

namespace TokenBar.App;

/// <summary>Which of the Session-window card's states applies. Ported from
/// <c>WindowUsageCard.swift</c>'s five-case <c>WindowCardState</c>, minus the
/// two-stage split macOS needs for a scan that lands after the quota half:
/// Windows fetches both lanes through <c>DashboardModel</c>'s snapshot, so a
/// chart with no messages yet simply draws no bars.</summary>
public enum WindowCardState
{
    /// <summary>The persisted-curve read has not settled. Distinct from having
    /// no history, and it is the first paint of every cold start.</summary>
    Loading,

    /// <summary>Nothing recorded for this window at all, so there is no line to
    /// draw.</summary>
    NoQuotaHistory,

    /// <summary>The quota-history read was attempted and threw — distinct
    /// from <see cref="NoQuotaHistory"/>, which claims the read landed and
    /// genuinely found nothing for this window. Round 8's finding: a failed
    /// read used to collapse into <see cref="NoQuotaHistory"/> because
    /// <c>State</c> took only a <c>bool attempted</c>, which cannot carry
    /// this distinction.</summary>
    HistoryFetchFailed,

    /// <summary>The stored series has no running cycle AND the live reset is
    /// recent enough to trust: it passed no more than one window length ago
    /// and none of this subscription's usage came after it (macOS
    /// <c>WindowResolver.resolve</c>, WindowResolution.swift:21-35, the
    /// <c>.idle</c> branch). Exactly that one branch: every other way of
    /// having no running cycle is <see cref="Unplaceable"/>.</summary>
    Idle,

    /// <summary>The window cannot be placed: its reset is more than one window
    /// length away in either direction (a live window with no reset or
    /// duration has empty ChartSamples and says NoQuotaHistory first) (macOS <c>.unavailable</c>,
    /// WindowResolution.swift:21-29). Not <see cref="Idle"/>: that one says
    /// the user stopped working, and this one says the provider stopped
    /// answering — or, under a store's LearningDuration, that a window is
    /// running whose cycle the store has not yet grouped.</summary>
    Unplaceable,

    /// <summary>Stage 1 of macOS's two-stage load (<c>placementPending</c>,
    /// WindowCardLoading.swift:23-26): the quota half says "idle" or "inferred
    /// from own usage", but the local-usage read that would confirm it has not
    /// landed or does not reach back to the window. Said as pending so the card
    /// never states "no window running" and then replaces it.</summary>
    PlacementPending,

    /// <summary>Windows-only (no macOS counterpart: macOS has no rule 6): the
    /// last window ended, but this account's local usage can NEVER be
    /// attributed (Claude Desktop, another provider's extra account — not a
    /// Claude config directory, which has its own scan — a grouped
    /// tab whose owner differs, a tab with no local records), so whether a new
    /// window started is unknowable. Never pending: no scan would ever settle
    /// it. An attributable account whose own scan has not landed is not this:
    /// it is <see cref="PlacementPending"/>.</summary>
    IdleUnattributed,

    Chart,
}

/// <summary>What the local-usage read says about the selected card, as
/// <see cref="WindowCardText.State"/> needs it. <paramref name="FromMs"/> is the
/// start of the scan's bound; null = an unbounded read that covers everything.
/// A pass that scanned nothing must record a bound that covers nothing (see
/// <see cref="QuotaEquivalenceFold.ScanFromMs"/>), never null.</summary>
public readonly record struct LocalScan(
    WindowEquivalence.FetchOutcome Outcome, long? FromMs, bool Unattributed)
{
    /// <summary>A landed, attributed read that reaches back far enough.</summary>
    public static readonly LocalScan Covering = new(WindowEquivalence.FetchOutcome.Succeeded, null, false);

    /// <summary>macOS <c>scan.covers(start:)</c>: a scan that starts after
    /// <paramref name="startMs"/> cannot say what happened before it.</summary>
    public bool Covers(long startMs) => FromMs is not { } from || from <= startMs;
}

/// <summary>One sub-tab of the Session-window card: a window of the selected
/// client, and the cycle running inside it.</summary>
/// <param name="HasHistory">Whether a stored series was found for this window
/// at all. Distinct from <paramref name="Active"/> being null: that also
/// happens when a series EXISTS but its last window simply ended, which is
/// <see cref="WindowCardState.Idle"/>, not <see cref="WindowCardState.NoQuotaHistory"/>
/// — two different facts a shared null would collapse into one.</param>
/// <param name="LiveResetMs">The live window's own reset instant (unix ms),
/// the macOS <c>resetsAt</c> input of <see cref="WindowCardText.Resolve"/>.
/// Null on the store-fallback path (no live window) and when the payload
/// carries none.</param>
/// <param name="LiveDurationMs">The live window's own length in ms, from
/// <c>UsageWindow.DurationSeconds</c> (null under a store's
/// LearningDuration). Null on the store-fallback path.</param>
/// <param name="Inferred">True when <see cref="Active"/> was not read from the
/// store but inferred from the first own usage after the live reset
/// (<see cref="WindowCardText.Infer"/>); such a cycle carries
/// <paramref name="ChartSamples"/>.</param>
/// <param name="ChartSamples">The readings the chart draws on the live path
/// (<see cref="QuotaHistoryFold.RangeSamples"/>: stored readings inside the
/// payload window plus the live reading). Empty means macOS's
/// <c>noQuotaHistory</c>; null on the store-fallback path, which has no
/// payload window to range by.</param>
/// <param name="RemainingPercent">The live window's own remaining percent,
/// for <see cref="QuotaLensProjection"/>'s "most depleted" default-selection
/// tiebreak — mirroring macOS's <c>$0.remainingPercent</c> scan in
/// <c>WindowCardLoader.pick</c>. Null on the store-fallback path (no live
/// <c>UsageWindow</c> to read it off).</param>
public sealed record WindowCardTab(
    QuotaWindowIdentity Id, string? Label, QuotaActiveCycle? Active, bool HasHistory,
    double? RemainingPercent = null,
    long? LiveResetMs = null, long? LiveDurationMs = null, bool Inferred = false,
    IReadOnlyList<QuotaSample>? ChartSamples = null);

/// <summary>
/// Every state choice and every string on the Session-window card (port of
/// <c>WindowUsageCard.swift</c>; the WinUI layout lives in
/// <c>DashboardView.Quota.cs</c>).
/// <para>
/// Pulled into <c>TokenBar.Core.Tests</c> via &lt;Compile Include&gt; for the
/// same reason as <see cref="QuotaLensText"/> and
/// <see cref="WindowEquivalenceText"/>: <c>DashboardView.Quota.cs</c> is
/// compiled by no test project, so a branch decided there is untested by
/// construction.
/// </para>
/// </summary>
public static class WindowCardText
{
    /// <summary>The used/remaining direction is one preference shared with the
    /// Agent-limits card, the same <c>@AppStorage("tokenbar.limits.asUsed")</c>
    /// macOS reads on both. Two toggles over two keys would let one card count
    /// up while the card below it counted down.</summary>
    public const string AsUsedKey = "tokenbar.limits.asUsed";

    /// <summary>Which window of this client the card is showing. Its own key,
    /// not the heatmap's: those are different lists (the heatmap drops windows
    /// with no movement) and one stored value would name a window the other
    /// picker does not offer.</summary>
    public const string TabKey = "tokenbar.windowcard.window";

    /// <summary>Per-client choice of which account the card shows; the value
    /// is the account key, "" = primary. Append the quota OWNER client id.</summary>
    public const string AccountKeyPrefix = "tokenbar.windowcard.account.";

    /// <summary>Per-client memory of the PRIMARY agent's history scope from the
    /// last payload (append the quota owner client id). The value is the same
    /// opaque string the quota-history store already writes as
    /// <c>AccountScope</c> (a keyed digest, never an email, key or path). It
    /// lets the store-fallback card, which has no payload to name the scope,
    /// show one account's series instead of every account's.</summary>
    public const string PrimaryScopeKeyPrefix = "tokenbar.windowcard.primaryscope.";

    /// <summary>The (client, scope) pairs a payload names for primary agents,
    /// for persisting under <see cref="PrimaryScopeKeyPrefix"/>.</summary>
    public static IEnumerable<(string ClientId, string Scope)> PrimaryScopes(AgentUsagePayload quota) =>
        quota.Agents
            .Where(a => a.Account.AccountKey is null && a.HistoryReadScope?.Scope is { Length: > 0 })
            .Select(a => (a.ClientId, a.HistoryReadScope!.Scope!));

    /// <summary>The card's blocked body, or null when it draws tabs. Ports
    /// macOS <c>WindowCardLoader.quotaHalf</c> (WindowCardLoader.swift:148-189)
    /// and its blocked card (WindowUsageCard.swift:89-101): no usable payload
    /// once the fetch was attempted, agent missing from the report, the agent's
    /// own error text (even when the core re-sent last-good windows, :174-176),
    /// or no window. Windows deviation: with no payload the retained history is
    /// still drawn (before the first payload, or offline) when a cycle in it
    /// is still running — <paramref name="fallbackTabs"/> is
    /// <see cref="Tabs"/>' answer for a null payload.</summary>
    public static string? Blocked(
        AgentUsagePayload? quota, string clientId, string? accountKey, bool attempted,
        IReadOnlyList<WindowCardTab> fallbackTabs)
    {
        if (quota is null)
        {
            return attempted && !fallbackTabs.Any(tab => tab.Active is not null)
                ? "Quota could not be loaded.".Localized()
                : null;
        }

        var identity = AccountIdentity.Of(clientId, accountKey);
        if (quota.Agents.FirstOrDefault(a => a.Account == identity) is not { } agent)
        {
            return "Not in the latest quota report.".Localized();
        }

        if (agent.Error is { } error)
        {
            return error;
        }

        return agent.UniqueCardWindows.Count == 0
            ? "This agent reported no quota windows.".Localized()
            : null;
    }

    /// <summary>The CLIENT's display name, not the tab's (macOS
    /// WindowUsageCard.swift:94 <c>ClientRegistry.style(clientId).displayName</c>):
    /// the card is the owner's, so a grouped tab reads "Grok Build window",
    /// not "Grok Build &amp; Bot window".</summary>
    public static string BlockedTitle(string ownerClientId) =>
        "{0} window".Localized(ClientRegistry.Style(ownerClientId).DisplayName);

    public static string BlockedSubtitle() => "Quota unavailable".Localized();

    /// <summary>Rule 6: local usage is attributed to the primary account and
    /// to a Claude config directory's own scan; any other account (Claude
    /// Desktop, another provider's extra account) has none, so it says so.</summary>
    public static string LocalUsageUnattributed() =>
        "Local usage can't be attributed to this account yet.".Localized();

    /// <summary>The line under the window chart: rule 6 for an account whose
    /// usage cannot be attributed, else the live equivalence. Null when there
    /// is no equivalence row (the projection builds none without a placed
    /// running cycle); the card then draws no line.</summary>
    public static string? LiveLine(bool unattributed, WindowEquivalence.Row? row) =>
        unattributed ? LocalUsageUnattributed()
        : row is { } live ? WindowEquivalenceText.Line(live)
        : null;

    /// <summary>The header label naming the resolved account: null for the
    /// primary (header unchanged), else the same label the pills use — shown
    /// with or without pills, right after the card title on its line
    /// (macOS <c>DashCard.titleAccessory</c>), not in the subtitle.</summary>
    public static string? HeaderAccountLabel(AgentUsagePayload? quota, string clientId, string? accountKey) =>
        accountKey is null ? null : AccountLabel.Of(new AccountIdentity(clientId, accountKey), quota);

    /// <summary>One account pill: <see cref="Key"/> null = primary.</summary>
    public sealed record AccountPill(string? Key, string Label);

    /// <summary>The account pills for a client: payload order, one per card
    /// with live windows, and only when there are at least two — otherwise
    /// empty and the card is exactly the single-account card.
    /// <para>The primary's pill names its <c>identity.email</c> when the
    /// payload carries one (macOS <c>CardAccountContext.pillLabel</c>). Only
    /// here: <see cref="AccountLabel.Of(AccountIdentity, AgentUsagePayload?, bool)"/>
    /// also feeds the tray menu and tooltip, which must not show an
    /// email.</para></summary>
    public static IReadOnlyList<AccountPill> AccountPills(AgentUsagePayload? quota, string clientId)
    {
        var pills = (quota?.Agents ?? [])
            .Where(a => a.ClientId == clientId && a.Windows.Count > 0)
            .Select(a => new AccountPill(
                a.Account.AccountKey,
                a.Account.AccountKey is null && a.Identity?.Email?.Trim() is { Length: > 0 } email
                    ? email
                    : AccountLabel.Of(a.Account, quota)))
            .ToList();
        return pills.Count >= 2 ? pills : [];
    }

    /// <summary>The account scope a live window's tab carries when neither a
    /// stored series nor the live payload itself can supply one — the live
    /// agent's own <see cref="AgentUsageSnapshot.HistoryScope"/> resolution
    /// failed (or this snapshot predates the field), so there is no real HMAC
    /// to compare against and this placeholder is the only identity left to
    /// name the tab with. Last resort, not the common case: whenever the live
    /// scope IS known, <see cref="Tabs"/> uses it directly.</summary>
    private const string PrimaryAccountScope = "primary";

    /// <summary>
    /// One tab per window the client is CURRENTLY reporting, each carrying
    /// the running cycle a stored series has for it.
    /// <para>
    /// Enumerated from the live side — <c>AgentUsageSnapshot.UniqueCardWindows</c>
    /// — the same shape as macOS's <c>uniqueCardWindows</c>-driven
    /// <c>candidates</c> list, and for the same reason: the live payload names
    /// each window once, with the provider's own label, while the store can
    /// hold several series for what is now one window (a rename, a re-carded
    /// provider revision). Enumerating the store side instead is what
    /// produced the duplicate and raw-key tabs this replaces — several stored
    /// series mapping to one live window each drew their own tab, and a
    /// series matching no live label fell back to printing its raw store key.
    /// </para>
    /// <para>
    /// A stored series with no live window (the provider stopped reporting
    /// it) deliberately produces no tab: macOS cannot show a window its own
    /// live payload no longer offers either. Only with NO payload at all
    /// (pending, or the fetch produced none) does this enumerate the store's
    /// own series instead: one tab per WindowKey, from the primary's
    /// remembered scope (<see cref="PrimaryScopeKeyPrefix"/>) or, with none,
    /// the most recently sampled series. A payload that is present but names
    /// no usable agent (missing, errored, no windows) is not a tab question:
    /// <see cref="Blocked"/> answers it and the card draws no tabs.
    /// </para>
    /// <para>
    /// <see cref="QuotaHistorySeries.ProviderId"/> is — despite the field name
    /// inherited from the wire — already a registered CLIENT id, the
    /// quota-tracked subscription owner, which is what
    /// <see cref="QuotaEquivalenceFold"/> already relies on. So the per-client
    /// filter is that equality and nothing else; no join table, and no
    /// second id space to drift.
    /// </para>
    /// <para>
    /// The store can hold several series under one
    /// <c>(providerId, windowKey)</c> that differ only in
    /// <see cref="QuotaHistorySeries.AccountScope"/>. The live agent's
    /// <see cref="AgentUsageSnapshot.HistoryScope"/> is the exact key the
    /// writer is recording under right now, so a series is only eligible for
    /// this join when its <c>AccountScope</c> equals it; any other series is
    /// excluded outright, not merely deprioritised. Joining by
    /// <c>WindowKey</c> alone would leave the choice to dictionary iteration
    /// order.
    /// </para>
    /// <para>
    /// What that filter isolates depends on the provider, because the history
    /// scope does (Rust <c>resolve_history_scope</c>). Codex and the
    /// Antigravity local IDE key history on an authoritative owner ID (the
    /// ChatGPT account ID; the signed-in email), so two accounts there keep
    /// two series and the previous account's series stays out of the new
    /// one's tab. Claude, Copilot, Grok, Kiro and Antigravity's remote OAuth
    /// route have no owner ID in anything fetched, so their history scope is one
    /// constant per installation and provider: every account signed in on
    /// this installation records into, and is shown, the same series. That
    /// is macOS's trade, accepted for Windows on 2026-09-25 — the curve
    /// models the operator, not the billing account — and it is what stops a
    /// credential rotation from starting the history over. Before it, those
    /// providers except Kiro (added after, never lineage-keyed) keyed history
    /// on the credential lineage and this filter
    /// isolated accounts for them too; the series that rule left behind are
    /// merged into the history-scope series once, by the Rust store's
    /// one-time schema-3 fold (a window whose merge fails validation keeps
    /// its old series, which this filter then no longer shows).
    /// </para>
    /// <para>
    /// <see cref="AgentUsageSnapshot.AccountScope"/> is deliberately not used
    /// here: for a provider without an owner ID it is the credential lineage,
    /// which no longer names any stored series. When the history scope itself
    /// could not be resolved (an <see cref="AccountScopeStatus.Error"/>, or an
    /// older payload that predates the field) there is no signal to filter by
    /// at all, so every series is kept and the live join below falls back to
    /// first-wins.
    /// </para>
    /// </summary>
    public static IReadOnlyList<WindowCardTab> Tabs(
        IReadOnlyList<QuotaHistorySeries>? history,
        AgentUsagePayload? quota,
        string clientId,
        string? accountKey = null,
        long? nowMs = null,
        string? persistedPrimaryScope = null)
    {
        var now = nowMs ?? DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        // The snapshot is selected by (clientId, accountKey); accountKey null
        // is the primary. A stored series belongs to it only when
        // series.AccountScope == its HistoryScope.Scope. A non-primary
        // account is STRICT: no scope, no series, never "every series". The
        // primary filters by its scope whenever it has one (the core gives
        // the Claude primary one on every outcome), else by the scope
        // remembered from the last payload; with neither (fresh install, no
        // payload yet) one series per WindowKey is chosen below.
        var identity = AccountIdentity.Of(clientId, accountKey);
        var agent = quota?.Agents.FirstOrDefault(a => a.Account == identity);
        var liveScope = agent?.HistoryReadScope?.Scope;
        // With no payload the primary's scope is the one remembered from the
        // last payload (PrimaryScopeKeyPrefix); only that account's series are
        // eligible, so other accounts' series do not appear before the payload.
        var filterScope = liveScope ?? (quota is null ? persistedPrimaryScope : null);
        var strict = identity.AccountKey is not null;

        // Every stored series this client's own scope-filtered set contains —
        // restricted to the live history scope first (see the doc
        // comment above), but every (AccountScope, WindowKey) pair inside
        // that filtered set kept, not collapsed. The fallback loop below
        // needs exactly this: with no live window to join against, it has no
        // reason to drop a second account's distinct history for the same
        // WindowKey.
        var matching = new List<QuotaHistorySeries>();
        foreach (var series in history ?? [])
        {
            if (series.ProviderId != clientId)
            {
                continue;
            }

            if ((filterScope is not null || strict) && series.AccountScope != filterScope)
            {
                continue;
            }

            matching.Add(series);
        }

        // Keyed by the store's WindowKey alone — the join PaceStatus.WindowKey
        // can reach — so a live window finds its own running cycle without
        // needing to know the store's AccountScope half up front. When
        // liveScope was resolved, `matching` already holds only that one
        // account's series, so no two entries can share a WindowKey and
        // TryAdd never actually discards anything; when it was not, this
        // collapse is the live payload's own limitation (PaceStatus carries
        // no AccountScope to join by), not a shortcut taken here. Either
        // way, this dictionary stays reserved for the live join below — the
        // fallback path has no live scope to join against and must not go
        // through this collapsed view.
        var byWindowKey = new Dictionary<string, QuotaHistorySeries>();
        foreach (var series in matching)
        {
            byWindowKey.TryAdd(series.WindowKey, series);
        }

        var tabs = new List<WindowCardTab>();
        if (quota is null)
        {
            // No payload (pending, or the fetch failed before producing one):
            // draw the store's own series, one tab per WindowKey. With a
            // remembered scope `matching` already holds that account only;
            // without one (fresh install) the series with the most recent
            // sample wins each WindowKey, so accounts never multiply the pills.
            // No live label exists, so the title falls back to the window key.
            foreach (var group in matching.GroupBy(series => series.WindowKey))
            {
                var series = group.OrderByDescending(s => s.Samples.Count == 0 ? 0 : s.Samples.Max(x => x.SampledAt)).First();
                var active = QuotaHistoryFold.Active(series.Samples);
                long? endedReset = null;
                long? endedDuration = null;
                // An ended stored cycle is never drawn as a chart ("Resets in
                // now"): placed by its own reset/duration, it is Active only
                // while Resolve says so. Otherwise the tab keeps no Active and
                // carries the ended reset, so State answers Idle / pending /
                // unplaceable exactly as it does for a live window.
                if (active is { IsPlaced: true } stored)
                {
                    var duration = stored.ResetAtMs!.Value - stored.StartMs!.Value;
                    if (Resolve(stored.ResetAtMs, duration, now, null).Kind != WindowResolutionKind.Active)
                    {
                        endedReset = stored.ResetAtMs;
                        endedDuration = duration;
                        active = null;
                    }
                }

                tabs.Add(new WindowCardTab(
                    new QuotaWindowIdentity(clientId, series.AccountScope, series.WindowKey),
                    Label: null,
                    active,
                    HasHistory: true,
                    LiveResetMs: endedReset,
                    LiveDurationMs: endedDuration));
            }
        }
        else
        {
            foreach (var window in agent?.UniqueCardWindows ?? [])
            {
                var series = window.PaceStatus.WindowKey is { } key
                    ? byWindowKey.GetValueOrDefault(key)
                    : null;
                long? liveResetMs = window.ResetsAt is { } resetsAt
                    && UsagePace.ParseRfc3339(resetsAt) is { } reset
                    ? reset.ToUnixTimeMilliseconds()
                    : null;
                long? liveDurationMs = window.DurationSeconds * 1000;
                // Placement follows macOS WindowCardLoader.resolution(window:)
                // (WindowCardLoader.swift:122-129, called at :220-228): reset and
                // duration come from the payload window, never the store, and
                // the running cycle is placed from them ONLY when
                // WindowResolver.resolve says Active (reset ahead within one
                // duration). Past that moment the store's group may still be
                // open (the engine keeps it for its rollover grace), but the
                // window is over: Active stays null so Infer and State's
                // Active==null branch decide idle / inferred / pending /
                // unplaceable. The samples are macOS's curveSamples (range of
                // the payload window + live reading). The store-fallback path
                // above has no payload and keeps the stored Active.
                var chartSamples = series is null
                    ? null
                    : QuotaHistoryFold.RangeSamples(
                        series.Samples, liveResetMs, liveDurationMs, window.UsedPercent, now);
                var active = series is null ? null : QuotaHistoryFold.Active(series.Samples);
                if (active is not null)
                {
                    active = Resolve(liveResetMs, liveDurationMs, now, null) is
                        { Kind: WindowResolutionKind.Active } placed
                        ? active with { ResetAtMs = placed.End, StartMs = placed.Start }
                        : null;
                }

                tabs.Add(new WindowCardTab(
                    // The store's own WindowKey when a series was found — that is
                    // what BuildWindowHistoryCard joins back against to find this
                    // window's past cycles — else the live PaceStatus.WindowKey
                    // (still the real dotted key, just not one the store has
                    // recorded yet), and the live CardId (`<client>|<window>`,
                    // per QuotaLabels) only as the last-resort identity for a
                    // window with neither — where no join and no dot-component
                    // read (IsSessionClass) is possible anyway. The account half
                    // prefers the matched series' own scope, then the live scope
                    // (a window the store has nothing under yet, yet the live
                    // agent still names an account), then the last-resort
                    // placeholder.
                    new QuotaWindowIdentity(
                        clientId,
                        series?.AccountScope ?? liveScope ?? PrimaryAccountScope,
                        series?.WindowKey ?? window.PaceStatus.WindowKey ?? window.CardId),
                    window.Label,
                    active is null ? null : active with { Samples = chartSamples! },
                    HasHistory: series is not null,
                    RemainingPercent: window.RemainingPercent,
                    LiveResetMs: liveResetMs,
                    LiveDurationMs: liveDurationMs,
                    ChartSamples: chartSamples));
            }
        }

        // Tab order is the provider's own order (live UniqueCardWindows order,
        // or the store's order on the fallback path) — never re-sorted here.
        // Which tab OPENS first is a separate question, answered by
        // QuotaLensProjection's default-selection logic, the same split
        // macOS's WindowCardLoader keeps between `candidates` (display order)
        // and `pick` (which one is shown first).
        return tabs;
    }

    /// <summary>Which account's card the per-client window card shows, first
    /// match wins: the stored account (<paramref name="storedAccountKey"/>,
    /// null/"" = primary, as stored) when it is in the payload and live; the
    /// primary when it is live; the first non-primary card of the client
    /// (payload order) that is live. With nothing live, an error card is shown
    /// with its own error: the stored account if it has windows, else the
    /// primary if it has windows, else the first other account with windows.
    /// A card is live when it has windows to draw AND no error: the core
    /// re-sends last-good windows beside an error, and selecting such a card
    /// would stick on the blocked card (macOS filters <c>error == nil</c>).
    /// Returns the account key (null = primary), for <see cref="Tabs"/>.
    /// The stored value is never touched here, so the selection
    /// returns when the account recovers; the pills
    /// (<see cref="AccountPills"/>) keep listing an errored account.</summary>
    public static string? WindowCardAccount(
        AgentUsagePayload? quota, string clientId, string? storedAccountKey = null)
    {
        var cards = (quota?.Agents ?? []).Where(a => a.ClientId == clientId).ToList();
        var stored = AccountIdentity.Normalize(storedAccountKey);
        if (storedAccountKey is not null
            && cards.Any(a => a.Account.AccountKey == stored && IsLive(a)))
        {
            return stored;
        }

        if (cards.Any(a => a.Account.AccountKey is null && IsLive(a)))
        {
            return null;
        }

        if (cards.FirstOrDefault(a => a.Account.AccountKey is not null && IsLive(a)) is { } other)
        {
            return other.Account.AccountKey;
        }

        // Nothing is live: show an error card anyway (its own error, as before
        // the liveness rule). The stored choice if it has windows, else the
        // primary if it has, else the first other account that has.
        if (storedAccountKey is not null
            && cards.Any(a => a.Account.AccountKey == stored && a.Windows.Count > 0))
        {
            return stored;
        }

        return cards.Any(a => a.Account.AccountKey is null && a.Windows.Count > 0)
            ? null
            : cards.FirstOrDefault(a => a.Account.AccountKey is not null && a.Windows.Count > 0)?.Account.AccountKey;
    }

    /// <summary>Windows to draw and no error (see <see cref="WindowCardAccount"/>).</summary>
    internal static bool IsLive(AgentUsageSnapshot agent) => agent.Error is null && agent.Windows.Count > 0;

    /// <summary>Whether <paramref name="windowKey"/> names a session-class
    /// window — a dot-COMPONENT match, so <c>weekly_scoped.fable.v1</c> does
    /// not qualify despite containing the substring nowhere. Mirrors macOS's
    /// <c>WindowCardLoader.isSessionClass</c> exactly, including the reason:
    /// a substring match would let a provider's own naming (e.g. a scoped
    /// weekly window) pass for the window the card was built to prefer.
    /// </summary>
    internal static bool IsSessionClass(string? windowKey) =>
        windowKey is not null && windowKey.Split('.').Contains("session");

    /// <summary>Messages this window's own subscription is answerable for.
    /// Same rule as <see cref="QuotaEquivalenceFold.Cycles"/>: a message is
    /// this window's evidence precisely when the user's confirmed
    /// classification resolves it to the window's own client id. An
    /// unclassified machine therefore draws no bars — deliberately, because
    /// bars under this line are a claim about which subscription paid.</summary>
    public static IReadOnlyList<WindowMessage> Mine(
        IReadOnlyList<WindowMessage> messages,
        string clientId,
        IReadOnlyList<UsageAttribution.Record> confirmed) =>
        [.. messages.Where(message =>
        {
            var state = UsageAttribution.Resolve(
                message.Client, message.ProviderId, message.ModelId, confirmed);
            return state.Kind == UsageAttribution.StateKind.Assigned
                && state.Target == clientId;
        })];

    /// <summary>The Chart state's own <c>≈</c> line — the live counterpart of
    /// <see cref="WindowHistoryText.Equivalence"/>'s pooled one. Takes the
    /// window's own quota readings (the same ones the chart draws) and
    /// <paramref name="mine"/>, <see cref="Mine"/>'s already-attributed
    /// messages, so this card and the chart above it can never disagree about
    /// which usage counts.
    /// <para>
    /// <paramref name="declared"/> and <paramref name="attempt"/> are the
    /// same two facts <see cref="WindowHistoryText.Equivalence"/> already
    /// requires for its pooled line, required here for the same reason:
    /// <see cref="WindowEquivalence.LiveRow"/> cannot accept a call that
    /// omits either, so this wrapper cannot either.
    /// </para>
    /// </summary>
    public static WindowEquivalence.Row LiveEquivalence(
        IReadOnlyList<QuotaSample> samples,
        IReadOnlyList<WindowMessage> mine,
        bool declared,
        WindowEquivalence.FetchOutcome attempt) =>
        WindowEquivalence.LiveRow(
            declared,
            attempt,
            [.. samples.Select(sample => new WindowEquivalence.Sample(sample.AtMs, sample.UsedPercent))],
            mine);

    public enum WindowResolutionKind { Active, Idle, Inferred, Unavailable }

    /// <summary>Port of macOS <c>WindowResolver.resolve</c>
    /// (WindowResolution.swift:21-35), same branches and same
    /// <c>&lt;=</c>/<c>&gt;</c> boundaries. <c>Start</c>/<c>End</c> are only
    /// meaningful for <see cref="WindowResolutionKind.Active"/> and
    /// <see cref="WindowResolutionKind.Inferred"/>.</summary>
    public readonly record struct WindowResolution(WindowResolutionKind Kind, long Start = 0, long End = 0);

    public static WindowResolution Resolve(
        long? resetsAtMs, long? durationMs, long nowMs, long? firstUsageAfterReset)
    {
        if (resetsAtMs is not { } reset || durationMs is not { } duration)
        {
            return new(WindowResolutionKind.Unavailable);
        }

        if (reset > nowMs)
        {
            return reset - nowMs <= duration
                ? new(WindowResolutionKind.Active, reset - duration, reset)
                : new(WindowResolutionKind.Unavailable);
        }

        if (nowMs - reset > duration)
        {
            return new(WindowResolutionKind.Unavailable);
        }

        return firstUsageAfterReset is { } first
            ? new(WindowResolutionKind.Inferred, first, first + duration)
            : new(WindowResolutionKind.Idle);
    }

    /// <summary>When the stored series has no running cycle but the live
    /// window resolves to a placeable interval, the tab with that interval as
    /// its <see cref="WindowCardTab.Active"/>; else null. <c>inferred</c>
    /// (reset passed within one window length, own usage since) also sets
    /// <see cref="WindowCardTab.Inferred"/>; <c>active</c> (reset ahead within
    /// one window length, e.g. a new session the quota payload already shows
    /// before the next history read records it) is placed at
    /// [reset - duration, reset), the interval macOS resolves. <paramref name="subscription"/>
    /// is attribution-scoped only, never model-scoped (macOS <c>isMine</c>).
    /// The cycle carries the tab's <see cref="WindowCardTab.ChartSamples"/>
    /// (range of the payload window plus the live reading, as macOS).</summary>
    public static WindowCardTab? Infer(
        WindowCardTab tab, IReadOnlyList<WindowMessage> subscription, long nowMs)
    {
        // ChartSamples is null only on the store-fallback path: with no payload
        // there is no live reset to infer from, and the ended stored reset a
        // fallback tab carries must stay Idle/Unplaceable, not become an empty chart.
        if (tab.Active is not null || !tab.HasHistory || tab.ChartSamples is null
            || tab.LiveResetMs is not { } reset)
        {
            return null;
        }

        long? first = null;
        foreach (var message in subscription)
        {
            if (message.Timestamp >= reset && message.Timestamp <= nowMs
                && (first is null || message.Timestamp < first))
            {
                first = message.Timestamp;
            }
        }

        var resolved = Resolve(reset, tab.LiveDurationMs, nowMs, first);
        return resolved.Kind is WindowResolutionKind.Inferred or WindowResolutionKind.Active
            ? tab with
            {
                Active = new QuotaActiveCycle(resolved.End, resolved.Start, tab.ChartSamples ?? []),
                Inferred = resolved.Kind == WindowResolutionKind.Inferred,
            }
            : null;
    }

    /// <summary>Which state the card is in. With no running cycle in the
    /// stored series, macOS's rule decides (WindowResolution.swift:21-35):
    /// <see cref="WindowCardState.Idle"/> only when
    /// <see cref="Resolve"/> over the live reset and duration says idle (reset
    /// passed within one window length, no own usage since — the caller
    /// replaces an active or inferred tab beforehand via <see cref="Infer"/>); any other
    /// resolution is <see cref="WindowCardState.Unplaceable"/>. On the live
    /// path a missing live reset or duration leaves ChartSamples empty, which
    /// answers <see cref="WindowCardState.NoQuotaHistory"/> first, so
    /// Unplaceable there is a reset out of range or the store-fallback path.</summary>
    public static WindowCardState State(
        WindowCardTab? tab, WindowEquivalence.FetchOutcome outcome, DateTimeOffset now,
        LocalScan? localScan = null)
    {
        var scan = localScan ?? LocalScan.Covering;
        // No tab at all (nothing to select) and a tab with no stored series
        // (a live window the store has nothing recorded for) are the same
        // fact from this card's point of view, and `outcome` still decides
        // whether that is a wait, a failure, or an answer either way. A series
        // whose readings are all empty after range + live reading joins them
        // (macOS: `guard !samples.isEmpty else { return .noQuotaHistory }`).
        if (tab is null || !tab.HasHistory || tab.ChartSamples is { Count: 0 })
        {
            return outcome switch
            {
                WindowEquivalence.FetchOutcome.NotAttempted => WindowCardState.Loading,
                WindowEquivalence.FetchOutcome.Failed => WindowCardState.HistoryFetchFailed,
                _ => WindowCardState.NoQuotaHistory,
            };
        }

        return tab.Active switch
        {
            // Idle is a claim about local usage since the reset, so it needs a
            // read that landed and reaches back to the reset (macOS stage 1 ->
            // placementPending). An unattributed account has no such read to
            // wait for, so it says what it cannot know instead.
            null when Resolve(tab.LiveResetMs, tab.LiveDurationMs, now.ToUnixTimeMilliseconds(), null).Kind
                == WindowResolutionKind.Idle =>
                scan.Unattributed ? WindowCardState.IdleUnattributed
                : scan.Outcome != WindowEquivalence.FetchOutcome.Succeeded || !scan.Covers(tab.LiveResetMs!.Value)
                    ? WindowCardState.PlacementPending
                    : WindowCardState.Idle,
            null => WindowCardState.Unplaceable,
            { IsPlaced: false } => WindowCardState.Unplaceable,
            // macOS WindowCardLoader.swift:310: an inferred interval a scan
            // starting after it cannot vouch for stays at stage 1.
            { StartMs: { } start } when tab.Inferred && !scan.Covers(start) => WindowCardState.PlacementPending,
            _ => WindowCardState.Chart,
        };
    }

    /// <summary>The card's own heading. The window half goes through
    /// <see cref="ShortWindow"/>, shared with the tab pill above it, so the
    /// two cannot disagree about what the same window is called.</summary>
    public static string Title(WindowCardTab? tab) =>
        tab is null
            ? "Session window".Localized()
            : "{0} window".Localized(ShortWindow(tab));

    /// <summary>The note a model-scoped window shows when the scope join found
    /// none of this subscription's usage in it, though some unscoped usage
    /// is there (macOS WindowUsageCard.swift scopeNote). Empty bars under a
    /// moving curve would read as "you did no work", a claim the card has no
    /// evidence for; null when there is nothing to say.</summary>
    public static string? ScopeNote(bool scopeMatchedNothing, WindowCardTab? tab) =>
        scopeMatchedNothing && tab is not null
            ? "No local usage matched {0}, though this subscription has other usage in this window"
                .Localized(QuotaLabels.Window(tab.Label, tab.Id.WindowKey))
            : null;

    /// <summary>The tab pill's text. Same naming as <see cref="Title"/>, without
    /// the "window" noun the heading adds.</summary>
    public static string TabLabel(WindowCardTab tab) => ShortWindow(tab);

    /// <summary><see cref="QuotaLabels.Window"/>, with a live label shortened
    /// by <see cref="ShortLabel"/>. A window with no live label is named from
    /// its key, which is never the long grouped shape.</summary>
    private static string ShortWindow(WindowCardTab tab) =>
        string.IsNullOrWhiteSpace(tab.Label)
            ? QuotaLabels.Window(tab.Label, tab.Id.WindowKey)
            : ShortLabel(tab.Label);

    private const string LimitRemaining = " Limit Remaining";
    private const string Limit = " Limit";

    /// <summary>The card title and window pills are narrow; Antigravity's
    /// grouped buckets arrive as "Gemini Models · Weekly Limit Remaining",
    /// which overflowed the pill row. Port of macOS
    /// <c>WindowUsageCard.shortLabel</c>: shortens only the
    /// "&lt;group&gt; · &lt;bucket&gt; Limit Remaining" shape to
    /// "Gemini · Weekly", "Claude/GPT · 5h" (bucket localized), and a bucket
    /// that repeats its own group's name, "&lt;group&gt; · &lt;group&gt;
    /// &lt;bucket&gt; Limit" (agy /usage names the Argon bucket "Gemini 4
    /// Argon Weekly Limit"; macOS #553), to "Gemini 4 Argon · Weekly". A
    /// bucket naming another group, or with nothing between the group and
    /// " Limit", is not that shape. "Weekly Limit" and "Five Hour Limit"
    /// without "Remaining" are shortened too. Any other label is returned localized and
    /// unchanged. The Agent-limits card, history, heatmap, Overview, tray and
    /// tooltips keep the full name.</summary>
    public static string ShortLabel(string label)
    {
        var parts = label.Split(" · ");
        if (parts.Length != 2)
        {
            return label.Localized();
        }

        string bucket;
        if (parts[1].EndsWith(LimitRemaining, StringComparison.Ordinal))
        {
            bucket = parts[1][..^LimitRemaining.Length];
        }
        else if (parts[1].StartsWith(parts[0] + " ", StringComparison.Ordinal)
                 && parts[1].EndsWith(Limit, StringComparison.Ordinal)
                 && parts[1].Length > parts[0].Length + 1 + Limit.Length)
        {
            bucket = parts[1][(parts[0].Length + 1)..^Limit.Length];
        }
        else if (parts[1] is "Weekly Limit" or "Five Hour Limit")
        {
            // The local language server's summary can leave "Remaining" out.
            bucket = parts[1][..^Limit.Length];
        }
        else
        {
            return label.Localized();
        }

        var group = parts[0];
        foreach (var suffix in new[] { " Models", " models" })
        {
            if (group.EndsWith(suffix, StringComparison.Ordinal))
            {
                group = group[..^suffix.Length];
            }
        }

        group = group.Replace(" and ", "/", StringComparison.Ordinal);
        var window = bucket switch
        {
            "Weekly" => "Weekly".Localized(),
            "Five Hour" => "5h".Localized(),
            _ => bucket.Localized(),
        };
        return $"{group} · {window}";
    }

    /// <summary>The line under the title. Every state names itself, so the
    /// subtitle can never say "waiting" while the body says it gave up.</summary>
    public static string Subtitle(WindowCardState state, WindowCardTab? tab, DateTimeOffset now) =>
        state switch
        {
            WindowCardState.Loading => "Waiting for quota".Localized(),
            WindowCardState.NoQuotaHistory => "No quota history".Localized(),
            WindowCardState.HistoryFetchFailed => "Quota history could not be read. It will be retried.".Localized(),
            WindowCardState.Idle => "No window running".Localized(),
            WindowCardState.PlacementPending => "Placing the window".Localized(),
            WindowCardState.IdleUnattributed => "Window start unknown".Localized(),
            WindowCardState.Unplaceable => "Window unavailable".Localized(),
            _ => ResetsIn(tab!, now),
        };

    private static string ResetsIn(WindowCardTab tab, DateTimeOffset now)
    {
        var left = UsagePace.DurationText(
            Math.Max(0, (tab.Active!.ResetAtMs!.Value / 1000.0) - now.ToUnixTimeSeconds()));
        return tab.Inferred
            ? "Inferred window · resets in {0}".Localized(left)
            : "Resets in {0}".Localized(left);
    }

    /// <summary>The body copy for every state that draws no chart. Each one is
    /// its own sentence: "no history at all", "the window ended", and "the
    /// provider gave no reset time" are three different facts, and one shared
    /// line would report two of them as the third.</summary>
    public static string EmptyBody(WindowCardState state) => state switch
    {
        WindowCardState.Loading => "Waiting for quota…".Localized(),
        WindowCardState.NoQuotaHistory =>
            "This window has no recorded quota history, so there is no line to draw.".Localized(),
        WindowCardState.HistoryFetchFailed =>
            "Quota history could not be read. It will be retried.".Localized(),
        WindowCardState.Idle =>
            "The last window ended and nothing has been used since — no window is running."
                .Localized(),
        WindowCardState.PlacementPending => "Placing the window…".Localized(),
        WindowCardState.IdleUnattributed =>
            "The last window ended. Local usage can't be attributed to this account, so the current window's start can't be determined."
                .Localized(),
        _ => "This subscription did not report a usable reset time, so the window cannot be placed."
            .Localized(),
    };

    /// <summary>The big number, or the reason there is none. Read off the last
    /// sample INSIDE the window rather than off the live payload, so it agrees
    /// with the dot the curve ends on.</summary>
    public static (string? Percent, string Caption) Headline(
        ChartGeometry geometry, QuotaMetric metric)
    {
        if (geometry.SamplePoints.Count == 0)
        {
            return (null, "No quota reading in this window".Localized());
        }

        var latest = geometry.SamplePoints[^1].Y;
        return (
            ((int)Math.Round(latest, MidpointRounding.AwayFromZero))
                .ToString(System.Globalization.CultureInfo.CurrentCulture) + "%",
            (metric == QuotaMetric.Used ? "used" : "remaining").Localized());
    }

    /// <summary>
    /// The stretches with no quota sample, as a series the chart DRAWS rather
    /// than as the space it leaves between two things it drew.
    /// <para>
    /// Hatch means one thing: no quota reading here, so no line. Both the
    /// pre-sampling stretch and the future qualify, so both get one weight;
    /// whether usage data exists is answered by the bars drawn over it. The
    /// distinction the region carries is "we did not look here", which is not
    /// "nothing happened here" — a gap says the second while meaning the
    /// first.
    /// </para>
    /// <para>Empty pairs are dropped: a window sampled from its first
    /// millisecond has no leading region, and a zero-width hatch is a
    /// rendering artefact rather than a statement.</para>
    /// </summary>
    public static IReadOnlyList<(double From, double To)> NoSampleRegions(ChartGeometry geometry) =>
        [.. new[] { (From: 0.0, To: geometry.FirstSampleX), (From: geometry.NowX, To: 1.0) }
            .Where(region => region.To > region.From)];

    public static string QuotaKey() => "Quota".Localized();

    public static string UsageKey() => "Usage".Localized();

    public static string NoSampleKey() => "No sample".Localized();

    public static string Readings(int count) =>
        "{0} readings".Localized(count);

    public static string MetricLabel(QuotaMetric metric) =>
        (metric == QuotaMetric.Used ? "Used" : "Remaining").Localized();

    /// <summary>Stated, not swallowed. The engine counts rows it could not
    /// place in time precisely so a consumer cannot present a window total as
    /// definitive while omitting them.
    /// <para>Worded as a fact about the SCAN, not about this card's totals: an
    /// undated row has no timestamp, so its window membership does not exist to
    /// be recovered, and "not in these totals" would claim this card had lost a
    /// row that may belong to another subscription entirely.</para></summary>
    public static string? UndatedNote(int undatedCount) =>
        undatedCount > 0
            ? "{0} scanned rows have no usable timestamp, so no window can count them"
                .Localized(undatedCount)
            : null;

    // ── Hover ────────────────────────────────────────────────────────────

    /// <summary><c>HH:mm – HH:mm</c> in the viewer's own zone. macOS's
    /// <c>Format.clockRange</c> is not in this slice's snapshot, so this is the
    /// shape the interval needs rather than a transcription of that
    /// function.</summary>
    public static string ClockRange(long fromMs, long toMs) =>
        $"{Clock(fromMs)} – {Clock(toMs)}";

    private static string Clock(long ms) =>
        DateTimeOffset.FromUnixTimeMilliseconds(ms).ToLocalTime().ToString(
            "HH:mm", System.Globalization.CultureInfo.CurrentCulture);

    /// <summary>The quota row of the hover. A zone with no closing sample is
    /// the hatched stretch, and must say so rather than show nothing.</summary>
    public static string ZoneQuota(HitZone zone, QuotaMetric metric) =>
        zone.ClosingSample is { } sample
            ? "Quota {0}% {1}".Localized(
                (int)Math.Round(metric.Value(sample.UsedPercent), MidpointRounding.AwayFromZero),
                (metric == QuotaMetric.Used ? "used" : "remaining").Localized())
            : "No quota reading in this interval".Localized();

    /// <summary>What this interval cost, signed the way the card is currently
    /// read. Null rather than zero when an end has no reading — an interval
    /// nobody measured is not an interval that consumed nothing.</summary>
    public static string? ZoneConsumed(HitZone zone, QuotaMetric metric)
    {
        if (zone.Consumed(metric) is not { } delta)
        {
            return null;
        }

        var rounded = Math.Round(delta, 2, MidpointRounding.AwayFromZero);
        return "{0}{1}% this interval".Localized(
            rounded > 0 ? "+" : string.Empty,
            rounded.ToString("0.##", System.Globalization.CultureInfo.CurrentCulture));
    }

    /// <summary>The tokens and money a zone's own messages carry, or the line
    /// that says it carries none. For a card whose local usage cannot be
    /// attributed (<paramref name="unattributed"/>), the fixed line instead:
    /// an empty list there means "unknown", not "none".</summary>
    public static (string? Tokens, string? Money, string? Empty) ZoneUsage(
        IReadOnlyList<WindowMessage> messages, bool unattributed = false)
    {
        if (unattributed)
        {
            return (null, null, LocalUsageUnattributed());
        }

        if (messages.Count == 0)
        {
            return (null, null, "No usage in this interval".Localized());
        }

        long tokens = 0;
        var cost = 0.0;
        foreach (var message in messages)
        {
            tokens = tokens.SaturatingAdd(message.Tokens);
            cost += message.Cost;
        }

        return ("{0} tokens".Localized(Format.Tokens(tokens, cost)), Format.Money(tokens, cost), null);
    }

    /// <summary>The messages inside one zone. Zone 0 owns its own lower bound,
    /// matching <see cref="WindowCardGeometry.UsageGeometry"/> — without this
    /// the bar drawn from a window-start message and the tooltip explaining
    /// that bar disagree about whether the message is in it.</summary>
    public static IReadOnlyList<WindowMessage> InZone(
        IReadOnlyList<WindowMessage> messages, HitZone zone) =>
        [.. messages.Where(message =>
            (zone.Index == 0
                ? message.Timestamp >= zone.LoMs
                : message.Timestamp > zone.LoMs)
            && message.Timestamp <= zone.HiMs)];
}
