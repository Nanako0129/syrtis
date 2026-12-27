using System.Globalization;
using TokenBar.Interop;

namespace TokenBar.Core;

/// <summary>Text color a limits-card label takes, named rather than a hex so
/// the decision stays in Core and the brush stays in the App.</summary>
public enum LimitsTone
{
    Secondary,
    Tertiary,
    Red,
    Green,
}

/// <summary>The per-client status badge on the right of a limits-card
/// header.</summary>
public sealed record LimitsBadge(string Text, LimitsTone Tone);

/// <summary>One row's recent-trend indicator: the arrow, read on the axis the
/// row shows, plus at most one short phrase.</summary>
public sealed record LimitsTrendLabel(QuotaTrendDirection Direction, string? Text, LimitsTone Tone);

/// <summary>One card on the Agent-limits card: a quota snapshot, or a
/// placeholder for a client known to carry limits that has none yet
/// (<see cref="Snapshot"/> null; always a primary).</summary>
public sealed record LimitsRow(string ClientId, AgentUsageSnapshot? Snapshot)
{
    public bool IsPrimary => Snapshot?.Account.AccountKey is null;

    public static LimitsRow Of(AgentUsageSnapshot snapshot) => new(snapshot.ClientId, snapshot);
}

/// <summary>Placeholder rows for clients known to carry quotas before their
/// first snapshot arrives (macOS <c>AgentLimitsCard.placeholderRows</c>
/// :228-234, <c>known</c> :437-439, the rows themselves :784-787).</summary>
public static class LimitsPlaceholders
{
    /// <summary>The window labels each client's placeholder draws, in the
    /// order macOS draws them (LIMIT_ROWS in the web card).</summary>
    public static readonly IReadOnlyDictionary<string, IReadOnlyList<string>> Labels =
        new Dictionary<string, IReadOnlyList<string>>(StringComparer.Ordinal)
        {
            ["codex"] = ["Session", "Weekly"],
            ["claude"] = ["Session", "Weekly"],
            ["gemini"] = ["Pro", "Flash"],
            ["grok"] = ["Weekly"],
            ["grok-bot"] = ["Weekly"],
        };

    /// <summary>The ids that get a placeholder row, for
    /// <see cref="ClientRegistry.KnownLimitsClients"/>.</summary>
    public static readonly IReadOnlySet<string> Clients = Labels.Keys.ToHashSet(StringComparer.Ordinal);

    /// <summary>macOS <c>known(_:)</c>: a client can show a row when it has
    /// a placeholder or its primary account has a snapshot. Cursor is also
    /// known by a keyed snapshot alone (macOS #602 <c>rowClientIds</c>): with
    /// two or more Cursor logins every card is keyed and there is no primary,
    /// and its client tab must still list them. Only Cursor (macOS extends
    /// it to every client): a keyed-only card of any other client keeps
    /// today's rule, pinned for copilot in AgentLimitsTextTests.</summary>
    public static bool Known(string clientId, IReadOnlyList<AgentUsageSnapshot> agents) =>
        Labels.ContainsKey(clientId)
        || agents.Any(a => a.ClientId == clientId
            && (a.Account.AccountKey is null || clientId == CursorQuotaGate.ClientId));

    /// <summary>The rows the card draws: the requested clients that are
    /// known, then every other client with a snapshot (macOS
    /// <c>baseClients</c>), each as its snapshot rows plus, for a client in
    /// <see cref="Labels"/> with no primary snapshot at all, one placeholder
    /// (a client outside Labels with only extra accounts draws just those).
    /// <paramref name="visible"/> is the
    /// already-filtered snapshot list (<see cref="LimitsCardFilter.Visible"/>);
    /// a placeholder obeys the same hide rules a primary does — the limits
    /// toggle everywhere, tab visibility on the multi-client card only — so
    /// a switched-off client does not come back as a placeholder.</summary>
    /// <param name="requested">The clients the surface was asked for: the
    /// tab's clients on the multi-client card, the one owner on a client
    /// tab.</param>
    /// <param name="all">The whole payload, hidden cards included: a client
    /// whose snapshot exists but is hidden must not get a placeholder
    /// instead.</param>
    public static IReadOnlyList<LimitsRow> Rows(
        IReadOnlyList<AgentUsageSnapshot> visible,
        IReadOnlyList<AgentUsageSnapshot> all,
        IReadOnlyList<string> requested,
        bool multiClient,
        IReadOnlySet<string> tabHidden,
        IReadOnlySet<string> limitsHidden)
    {
        // A placeholder is drawn only for a client macOS has placeholder rows
        // for (Labels), and only when its primary has no snapshot at all —
        // hidden or not, a primary snapshot is never replaced. An extra
        // account's snapshot does not stand in for the primary, which still
        // gets its placeholder (macOS expandedWithExtraAccounts); a client
        // with only extra accounts and no Labels entry gets no invented card.
        var primaryIds = all.Where(static a => a.Account.AccountKey is null)
            .Select(static a => a.ClientId).ToHashSet(StringComparer.Ordinal);
        var seen = new HashSet<string>(StringComparer.Ordinal);
        // macOS baseClients: the multi-client card appends every other client
        // with a snapshot (:449-451); a restricted (client-tab) card lists
        // clients.filter(known) only (:444-447), so a member known by neither a
        // placeholder nor a primary snapshot draws nothing, extras included.
        var ids = requested.Where(id => Known(id, all))
            .Concat(multiClient ? visible.Select(static a => a.ClientId) : [])
            .Where(seen.Add);
        var rows = new List<LimitsRow>();
        foreach (var id in ids)
        {
            if (Labels.ContainsKey(id)
                && !primaryIds.Contains(id)
                && !LimitsCardFilter.Hides(id, isPrimary: true, multiClient, tabHidden, limitsHidden))
            {
                rows.Add(new LimitsRow(id, null));
            }

            rows.AddRange(visible.Where(a => a.ClientId == id).Select(LimitsRow.Of));
        }

        return rows;
    }
}

/// <summary>The line under a limits-card header.</summary>
public sealed record LimitsDetail(string Text, bool IsError);

/// <summary>What an unconfigured card asks the user to do: prose and
/// commands to copy, in reading order.</summary>
public sealed record LimitsSetupPrompt(IReadOnlyList<LimitsSetupPart> Parts)
{
    public LimitsSetupPrompt(string text)
        : this([new LimitsSetupPart(text, IsCommand: false)])
    {
    }

    /// <summary>Equal when the parts are, in order (a record compares a list
    /// by reference).</summary>
    public bool Equals(LimitsSetupPrompt? other) =>
        other is not null && Parts.SequenceEqual(other.Parts);

    public override int GetHashCode() => Parts.Count;
}

/// <summary>One piece of a setup prompt: prose, or a command shown in a
/// copyable box.</summary>
public sealed record LimitsSetupPart(string Text, bool IsCommand);

/// <summary>Card order on the multi-client Agent-limits card (macOS
/// <c>AgentLimitsCard.visibleClients</c> :471-491 and the drag's
/// <c>onEnded</c> :693-706). The order lives in
/// <see cref="ClientRegistry.TabOrderKey"/>, shared with the client tab row,
/// so dragging a card also moves its tab and the other way round.</summary>
public static class LimitsCardOrder
{
    /// <summary>Primary rows sorted by the saved order (unsaved ids keep
    /// their incoming order at the end); each primary's extra accounts follow
    /// it; an extra whose primary is absent (hidden) keeps its relative place
    /// at the end. Extra accounts are never part of the saved order. A
    /// placeholder row is a primary.</summary>
    public static IReadOnlyList<LimitsRow> Apply(IReadOnlyList<LimitsRow> rows, string orderRaw)
    {
        // A list for the incoming order (Dictionary enumeration order is not
        // a contract), a dictionary for lookup. One primary per client.
        var primaryList = rows.Where(static r => r.IsPrimary).DistinctBy(static r => r.ClientId).ToList();
        var primaries = primaryList.ToDictionary(static r => r.ClientId);
        var ordered = ClientRegistry.OrderedClients([.. primaryList.Select(static r => r.ClientId)], orderRaw);
        var output = new List<LimitsRow>(rows.Count);
        foreach (var id in ordered)
        {
            output.Add(primaries[id]);
            output.AddRange(rows.Where(r => r.ClientId == id && !r.IsPrimary));
        }

        output.AddRange(rows.Where(r => !r.IsPrimary && !primaries.ContainsKey(r.ClientId)));
        return output;
    }

    /// <summary>The order to save after dropping <paramref name="from"/> on
    /// <paramref name="to"/>. <paramref name="visible"/> is the on-screen
    /// primary order; ids off screen (hidden tabs, clients with no quota) keep
    /// their saved slots instead of falling out of the key.</summary>
    public static string Dropped(string orderRaw, IReadOnlyList<string> visible, string from, string to) =>
        string.Join(',', ClientRegistry.MergeReorder(ClientRegistry.ParseIdList(orderRaw), visible, from, to));

    /// <summary>One card group's vertical extent while dragging.</summary>
    public readonly record struct Span(string Id, double Top, double Bottom);

    /// <summary>The group a release at <paramref name="y"/> drops onto (the
    /// dragged one itself means "no move"). The drop line is drawn in the gap
    /// on the side the card moves toward — under the target when dragging
    /// down, over it when dragging up — so each gap belongs to the group
    /// whose line it shows: below the dragged group's top, the last group
    /// whose top is at or above the pointer; above it, the first group whose
    /// bottom is at or below it. Every point maps to a group, so there is no
    /// dead zone where the line vanishes and a release silently does
    /// nothing.</summary>
    public static string DropTarget(IReadOnlyList<Span> spans, string dragged, double y)
    {
        var ordered = spans.OrderBy(static span => span.Top).ToList();
        var from = ordered.First(span => span.Id == dragged);
        // Never empty: the dragged group satisfies whichever side applies.
        return y >= from.Top
            ? ordered.Last(span => span.Top <= y).Id
            : ordered.First(span => span.Bottom >= y).Id;
    }

    /// <summary>Whether the drop line sits under the target (dragging down)
    /// rather than over it — the direction-aware insert
    /// <see cref="ClientRegistry.Reorder"/> performs.</summary>
    public static bool DropsBelow(IReadOnlyList<string> visible, string from, string to)
    {
        List<string> list = [.. visible];
        return list.IndexOf(from) < list.IndexOf(to);
    }
}

/// <summary>Display decisions of macOS <c>AgentLimitsCard</c> (945dbcc2) that
/// the Windows card draws: the status badge (:963-992), the trend indicator
/// (:1185-1250) and its tooltip (:599-617). DashboardView compiles under no
/// test project, so each decision lives here.</summary>
public static class AgentLimitsText
{
    /// <summary>The badge key for a card waiting on the user, or null for any
    /// other card (macOS <c>AgentUsageSnapshot.setupBadgeKey</c>). Decided
    /// beside the source list so a new placeholder source cannot half-land:
    /// "Set up" is wrong for a login that exists and only needs
    /// authorizing.</summary>
    public static string? SetupBadgeKey(AgentUsageSnapshot snapshot) => snapshot.Source switch
    {
        "unconfigured" or CursorQuotaGate.NeedsKeySource => "Set up",
        "keychain-consent" or "keychain-denied" => "Allow",
        _ => null,
    };

    /// <summary>Setup first: every placeholder state also carries an error,
    /// and <see cref="AgentUsageSnapshot.Source"/> is the only field that
    /// tells them apart.</summary>
    public static LimitsBadge StatusBadge(AgentUsageSnapshot? snapshot, bool isLive)
    {
        if (snapshot is not null && SetupBadgeKey(snapshot) is { } key)
        {
            return new(key.Localized(), LimitsTone.Secondary);
        }

        if (snapshot?.Error is not null)
        {
            return new("Error".Localized(), LimitsTone.Red);
        }

        if (snapshot is not null && (snapshot.UniqueCardWindows.Count > 0 || CreditBalance(snapshot) is not null))
        {
            // Backend-reported source ("oauth", "api", …): data, not copy.
            return new(snapshot.Source.ToUpperInvariant(), LimitsTone.Secondary);
        }

        return isLive
            ? new("Live".Localized(), LimitsTone.Green)
            : new("No quota".Localized(), LimitsTone.Secondary);
    }

    /// <summary>Saves a Claude setup-token as a user environment variable,
    /// which is where Windows reads it: CLAUDE_CODE_OAUTH_TOKEN from the user
    /// (then machine) environment in the registry on every refresh
    /// (claude_direct_env_token), not from the process environment; the macOS
    /// Keychain item has no Windows counterpart. <c>Read-Host</c> prompts for
    /// the token, so it never lands on a command line or in shell history —
    /// the reason macOS ends its <c>security</c> command with a bare
    /// <c>-w</c>.</summary>
    public const string ClaudeSetupCommand =
        "[Environment]::SetEnvironmentVariable('CLAUDE_CODE_OAUTH_TOKEN', (Read-Host 'Claude setup-token'), 'User')";

    /// <summary>Removes the variable <see cref="ClaudeSetupCommand"/> sets. A
    /// user variable reaches every process the user starts, and the claude
    /// CLI, like Syrtis, prefers it over a stored /login, so the prompt says
    /// how to undo it (user decision, 2026-10-04) — the macOS Keychain item
    /// is read by Syrtis alone and needs no such note.</summary>
    public const string ClaudeRemoveCommand =
        "[Environment]::SetEnvironmentVariable('CLAUDE_CODE_OAUTH_TOKEN', $null, 'User')";

    /// <summary>What an unconfigured card shows (macOS
    /// <c>AgentUsageSnapshot.setupInstructions</c>): Claude's setup-token
    /// instructions for Claude only — they name Claude's own variable — and
    /// every other provider's own one-line instruction from its error ("Run
    /// `codex` to log in"). Null for any other card, or an unconfigured one
    /// with nothing to say. Copy approved by the user, 2026-10-04.</summary>
    public static LimitsSetupPrompt? Setup(AgentUsageSnapshot snapshot)
    {
        if (snapshot.Source != "unconfigured")
        {
            return null;
        }

        if (snapshot.ClientId == "claude")
        {
            List<LimitsSetupPart> parts =
            [
                new("Using a Claude `setup-token`? Syrtis reads `CLAUDE_CODE_OAUTH_TOKEN` from your Windows environment variables. Save the token as a user environment variable with this PowerShell command. The token is stored unencrypted in your Windows user environment."
                    .Localized(), IsCommand: false),
                new(ClaudeSetupCommand, IsCommand: true),
            ];
            // One entry with {0} where the command goes, so a language can
            // place words after it; a pair of keys could not leave either side
            // empty. Nothing follows it today: the token is read live, so
            // there is no reopen to ask for.
            // Text, command, text: a translation that lost its {0} still
            // shows the command, after the whole sentence.
            var removal = "The claude CLI reads this variable too and prefers it over /login. To stop using it, run:{0}"
                .Localized().Split("{0}", 2);
            parts.Add(new(removal[0].Trim(), IsCommand: false));
            parts.Add(new(ClaudeRemoveCommand, IsCommand: true));
            if (removal.Length > 1 && removal[1].Trim() is { Length: > 0 } after)
            {
                parts.Add(new(after, IsCommand: false));
            }

            return new(parts);
        }

        return string.IsNullOrEmpty(snapshot.Error) ? null : new LimitsSetupPrompt(snapshot.Error.Localized());
    }

    /// <summary>The line under a client header (macOS <c>detailText</c>
    /// :994-999): the error when there is one, drawn red; otherwise
    /// "email · plan" with whichever part is present. Email belongs on this
    /// card only — <see cref="AccountLabel"/> and the tray never carry
    /// it. An error with an entry in the string tables is translated: those
    /// that ask to install agy or to sign in to it.</summary>
    public static LimitsDetail? Detail(AgentUsageSnapshot snapshot)
    {
        if (snapshot.Error is { } error)
        {
            return new(error.Localized(), IsError: true);
        }

        var parts = new[] { snapshot.Identity?.Email, snapshot.Identity?.Plan }.OfType<string>().ToList();
        return parts.Count == 0 ? null : new(string.Join(" · ", parts), IsError: false);
    }

    /// <summary>The windows a card draws as bars, whether or not it carries
    /// an error (macOS AgentLimitsCard.swift:771-787 draws the red detail and
    /// then <c>uniqueWindows</c>). A transient failure after a success comes
    /// back from the core as the last-good snapshot with the error stamped on
    /// it (agent_usage.rs <c>apply_account_outcome_with</c>), so its bars stay
    /// under the red line; a failure with nothing cached has no windows and
    /// draws only the red line.</summary>
    public static IReadOnlyList<UsageWindow> BarWindows(AgentUsageSnapshot snapshot) =>
        snapshot.UniqueCardWindows;

    /// <summary>Whether a card with no <see cref="BarWindows"/> draws the
    /// placeholder rows ("Checking…" / "No data"). An errored card draws only
    /// its red detail line (limits-card shared spec §1, both platforms).</summary>
    public static bool DrawsPlaceholderRows(AgentUsageSnapshot snapshot) =>
        snapshot.Error is null && CreditBalance(snapshot) is null;

    /// <summary>The credit balance a card shows under its windows, or null
    /// (macOS <c>shownCreditBalance</c>). Perplexity only: it reports a balance
    /// without a total, so there is no percentage to draw. Other providers send
    /// <c>credits</c> too (Codex a balance, Claude dollars of extra usage), and
    /// no card has shown those.</summary>
    public static double? CreditBalance(AgentUsageSnapshot snapshot) =>
        snapshot is { ClientId: "perplexity", Credits.Remaining: >= 0 and var remaining } ? remaining : null;

    /// <summary>A balance as the card writes it: whole credits, rounded down so
    /// that it never says more than is left.</summary>
    public static string CreditsLeft(double balance) =>
        "{0} left".Localized(Math.Floor(balance).ToString("N0", CultureInfo.CurrentCulture));

    /// <summary>Clients whose live tail shows activity right now.</summary>
    public static IReadOnlySet<string> LiveClients(IReadOnlyList<TraceBucket>? trace) =>
        (trace ?? []).Where(static b => b.TokensPerMin > 0)
            .Select(b => NormalizeTraceClient(b.Client))
            .ToHashSet(StringComparer.Ordinal);

    /// <summary>macOS <c>normalizeTraceClient</c>: an explicit alias wins;
    /// otherwise a trailing <c>-cli</c> is dropped, then the result is folded to
    /// its quota owner (macOS <c>normalizeTraceClient</c> via
    /// <c>quotaOwner</c>), so antigravity-extension reaches <c>antigravity</c>.</summary>
    public static string NormalizeTraceClient(string id)
    {
        var canonical = ClientRegistry.CanonicalClient(id);
        if (canonical != id)
        {
            return canonical;
        }

        return ClientRegistry.QuotaOwner(id.EndsWith("-cli", StringComparison.Ordinal) ? id[..^4] : id);
    }

    /// <summary>The recent-trend fold resolved against the window's own
    /// bounds; null for no duration, no parseable reset, or too few samples —
    /// never a fabricated zero.
    /// <para>Only while the window is running (start ≤ now &lt; reset), as
    /// macOS <c>WindowResolver.resolve</c> with no first-usage anchor: a reset
    /// already passed is <c>.idle</c> there, and here the fold would instead
    /// project over zero remaining time and draw a bare arrow for a window
    /// that has ended. Like macOS, there is no duration fallback: a window
    /// without <c>DurationSeconds</c> has no trend on either side.</para></summary>
    public static QuotaTrend? Trend(UsageWindow window, IReadOnlyList<QuotaSample>? samples, long nowMs) =>
        samples is { Count: > 0 }
            && UsagePace.WindowBoundsMs(window) is { } bounds
            && nowMs < bounds.EndMs
            ? QuotaTrendFold.Trend(window.UsedPercent, bounds.StartMs, bounds.EndMs, nowMs, samples)
            : null;

    /// <summary>The arrow and the delta it still costs, on the axis the row
    /// shows: on the remaining axis consuming 18 more points reads "18% less
    /// left", worded rather than signed because a minus beside "left" reads as
    /// a negative remainder. Past 100% projected the delta is larger than the
    /// axis has room for, so the state is named instead. Flat, or a delta that
    /// rounds to zero, shows the arrow alone.</summary>
    public static LimitsTrendLabel? TrendLabel(QuotaTrend? trend, bool asUsed)
    {
        if (trend is null)
        {
            return null;
        }

        var direction = asUsed ? trend.Direction : trend.Direction switch
        {
            QuotaTrendDirection.Rising => QuotaTrendDirection.Falling,
            QuotaTrendDirection.Falling => QuotaTrendDirection.Rising,
            _ => QuotaTrendDirection.Flat,
        };
        if (trend.RunsOutEarly)
        {
            return new(direction, "Recently: runs out".Localized(), LimitsTone.Red);
        }

        var tone = direction == QuotaTrendDirection.Flat ? LimitsTone.Tertiary : LimitsTone.Secondary;
        var rounded = (int)Math.Round(
            asUsed ? trend.ProjectedDeltaPercent : -trend.ProjectedDeltaPercent,
            MidpointRounding.AwayFromZero);
        if (direction == QuotaTrendDirection.Flat || rounded == 0)
        {
            return new(direction, null, tone);
        }

        var magnitude = $"{Math.Abs(rounded)}%";
        var text = asUsed
            ? "{0} used".Localized($"{(rounded > 0 ? "+" : "−")}{magnitude}")
            : (rounded < 0 ? "{0} less left" : "{0} more left").Localized(magnitude);
        return new(direction, text, tone);
    }

    /// <summary>Arrow glyph for a direction, read on the row's axis.</summary>
    public static string TrendGlyph(QuotaTrendDirection direction) => direction switch
    {
        QuotaTrendDirection.Rising => "↗",
        QuotaTrendDirection.Falling => "↘",
        _ => "→",
    };

    /// <summary>The hover text. Pace and this trend answer different
    /// questions (pace: the level against the usual pattern; trend: the
    /// current slope), and they disagreed on 3 of 7 live windows with both
    /// right, so the tooltip says so.</summary>
    public static string TrendTooltip(QuotaTrend trend)
    {
        var projected = (int)Math.Round(trend.ProjectedUsedPercent, MidpointRounding.AwayFromZero);
        var line = trend.ProjectedUsedPercent > 100
            ? "At this rate it runs out before reset · projected {0}% used".Localized(projected)
            : "At this rate it reaches {0}% used by reset".Localized(projected);
        return string.Join('\n',
            "Recent consumption".Localized(),
            line,
            "The pace line beside it compares you with your usual pattern instead.".Localized());
    }
}
