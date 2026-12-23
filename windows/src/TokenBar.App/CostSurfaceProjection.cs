using TokenBar.Core;
using TokenBar.Interop;

namespace TokenBar.App;

/// <summary>One authority-aware policy for every cost-bearing surface. The
/// graph metadata, accepted by GraphConsumerState, is the only authority input;
/// a numeric cost is never used to infer readiness.</summary>
public static class CostSurfaceProjection
{
    // Properties, not consts: a const cannot call Localized(), and the table is
    // loaded after these would already have been baked into every call site.
    public static string Checking => "Checking".Localized();

    public static string ChartChecking => "Checking cost…".Localized();

    public static bool CanUseCost(bool authoritative) => authoritative;

    /// <summary>The Agents lens row name. The engine folds every message no
    /// sub-agent claimed into one bucket named exactly "Main"
    /// (tokscale-core lib.rs:3329-3344), a UI word rather than a name, so it is
    /// localized; every other entry is the user's own agent name and is shown
    /// as received.</summary>
    public static string AgentLabel(string agent) =>
        agent == MainAgentBucket ? "Main".Localized() : agent;

    private const string MainAgentBucket = "Main";

    public static bool IsChartCostChecking(
        bool authoritative, ChartMetric requested) =>
        !authoritative && requested == ChartMetric.Cost;

    /// <summary>Partial counts as authoritative. The engine's coverage fold
    /// reports Partial when at least one message priced and at least one did
    /// not, so the total is every cost it could resolve with the rest folded in
    /// at zero — the same number macOS displays, since macOS has no coverage
    /// gate at all. Only None is withheld: there the total really would be a
    /// fabricated $0. Treating Partial as unauthoritative made the cost surface
    /// read "Checking" permanently on any profile holding one unpriced model,
    /// because Partial is a terminal state, not a loading one.</summary>
    public static bool IsAuthoritative(UsagePayload? graph) =>
        graph?.Meta.PricingMode == PricingMode.BestEffort
        && graph.Meta.CostCoverage != CostCoverage.None;

    public static string CostText(double cost, bool authoritative) =>
        authoritative ? Format.Usd(cost) : Checking;

    /// <summary>
    /// A cost shown beside the token count it was charged for — the shape of a
    /// per-model row, where a model the engine could not price must not read
    /// as a free one.
    /// <para>
    /// Two questions, answered by two layers that cannot substitute for each
    /// other. <paramref name="authoritative"/> is whole-graph: it is true as
    /// soon as ANY message priced (<see cref="IsAuthoritative"/> counts
    /// Partial on purpose), so it cannot say that THIS row did not. That half
    /// comes from the row itself through <see cref="Format.Money"/> — tokens
    /// with no cost is usage nobody could price, and reads as a dash.
    /// </para>
    /// <para>
    /// Reported 2026-09-23: a model released that day was absent from both
    /// pricing sources while the rest of the profile priced normally, so
    /// coverage was Partial, <paramref name="authoritative"/> was true, and
    /// the two-argument overload rendered that model's row "$0.00".
    /// </para>
    /// </summary>
    public static string CostText(long tokens, double cost, bool authoritative) =>
        authoritative ? Format.Money(tokens, cost) : Checking;

    /// <summary>
    /// The warning for a Models row whose reported cost the local price estimate
    /// cannot justify, or null when there is nothing to warn about. One wording,
    /// used both for the row's glyph (as its accessible name) and for the line in
    /// its hover card: the card is summoned by a pointer only, so the glyph has
    /// to say the same thing itself for a keyboard or screen-reader user.
    /// <para>
    /// Null whenever <paramref name="authoritative"/> is false. The row renders
    /// its cost as "Checking" then — a gate macOS does not have — and a line
    /// saying that cost is "about Nx the estimate" beside a cost nobody can see
    /// would state a number that is not on screen.
    /// </para>
    /// <para>
    /// Takes a row of <see cref="ModelReportFold.TabEntries"/>.
    /// <see cref="CostPlausibility.ImplausibleRatio"/> is only meaningful on a
    /// row whose cost and estimate were summed together: a one-client tab's row
    /// joins that client's providers, a multi-client tab's row is one provider's
    /// (a flagged one is never merged).
    /// </para>
    /// </summary>
    public static string? CostWarning(ModelReportEntry entry, bool authoritative) =>
        authoritative && CostPlausibility.ImplausibleRatio(entry) is { } ratio
            ? "Cost reported by the client, about {0}x the local price estimate"
                .Localized(Format.CompactRatio(ratio))
            : null;

    public static string HeaderCostLine(
        double todayCost, UsageStats stats, bool authoritative) =>
        authoritative
            ? "{0} today · {1} all time · {2} active days".Localized(
                Format.Usd(todayCost), Format.Usd(stats.TotalCost), stats.ActiveDays)
            : "{0} · {1} active days".Localized(Checking, stats.ActiveDays);

    public static string HeaderCostLine(UsageStats stats, bool authoritative) =>
        HeaderCostLine(
            stats.PerDayMap.TryGetValue(Format.TodayKey(), out var today)
                ? today.Cost
                : 0,
            stats,
            authoritative);

    /// <summary>The Models lens total line, "N models · tokens · $" (macOS
    /// <c>ModelsView</c>).</summary>
    public static string ModelsSubtitle(
        IReadOnlyList<ModelReportEntry> entries, bool authoritative)
    {
        var tokens = entries.Aggregate(0L, (sum, e) => sum.SaturatingAdd(e.Total));
        // One key per plural form, as macOS ModelsView does ("%lld model · %@ · %@"
        // / "%lld models · %@ · %@"), so English reads "1 model".
        // Distinct models, not rows: a multi-client tab has a row per provider.
        var models = entries.ModelCount();
        return (models == 1 ? "{0} model · {1} · {2}" : "{0} models · {1} · {2}").Localized(
            models,
            Format.CompactTokens(tokens),
            authoritative ? Format.Money(tokens, entries.Sum(e => e.Cost)) : Checking);
    }

    /// <summary>A model's share of the listed models' total cost, "12.3%"
    /// (macOS <c>ModelsView.row</c>: 0% when nothing is priced). Null while
    /// cost is still being checked, when no share can be stated.</summary>
    public static string? ModelShare(
        ModelReportEntry entry, IReadOnlyList<ModelReportEntry> entries, bool authoritative)
    {
        if (!authoritative)
        {
            return null;
        }

        var total = entries.Sum(e => FiniteOrZero(e.Cost));
        var share = total > 0 ? FiniteOrZero(entry.Cost) / total * 100 : 0;
        return share.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture) + "%";
    }

    /// <summary>The dim In·Out·CR·CW line under a model's name (macOS
    /// <c>ModelsView.kinds</c>). Labels are <see cref="Ui.TokenKinds"/>'
    /// untranslated chip labels; reasoning is left to the tooltip.</summary>
    public static IReadOnlyList<(string Label, string Value)> ModelTokenSplit(ModelReportEntry entry) =>
    [
        ("In", Format.CompactTokens(entry.Input)),
        ("Out", Format.CompactTokens(entry.Output)),
        ("CR", Format.CompactTokens(entry.CacheRead)),
        ("CW", Format.CompactTokens(entry.CacheWrite)),
    ];

    public static IReadOnlyList<ModelReportEntry> OrderModels(
        IEnumerable<ModelReportEntry> entries, bool authoritative)
    {
        var query = entries
            .OrderByDescending(e => authoritative ? FiniteOrZero(e.Cost) : e.Total)
            .ThenBy(e => e.Provider, StringComparer.Ordinal)
            .ThenBy(e => e.Model, StringComparer.Ordinal)
            .ThenBy(e => e.Client, StringComparer.Ordinal);
        return [.. query];
    }

    /// <summary>The favorite model's costliest row (tokens while cost is
    /// unconfirmed): the model whose rows sum highest, so a provider split does
    /// not let one component win. Ordered first so ties break as the list does.</summary>
    public static ModelReportEntry? FavoriteModel(
        IEnumerable<ModelReportEntry> entries, bool authoritative) =>
        OrderModels(entries, authoritative).FavoriteRow(authoritative);

    public static IReadOnlyList<ContributionClient> OrderContributionClients(
        IEnumerable<ContributionClient> clients, bool authoritative)
    {
        var query = clients
            .OrderByDescending(e => authoritative ? FiniteOrZero(e.Cost) : e.Tokens.Total)
            .ThenBy(e => e.ProviderId, StringComparer.Ordinal)
            .ThenBy(e => e.ModelId, StringComparer.Ordinal)
            .ThenBy(e => e.Client, StringComparer.Ordinal);
        return [.. query];
    }

    public static string BestDayText((string Date, double Cost)? bestDay, bool authoritative) =>
        !authoritative ? Checking
        : bestDay is { } best ? Format.MonthDay(best.Date) : "—";

    public static ChartMetric EffectiveMetric(bool authoritative, ChartMetric requested) =>
        authoritative || requested != ChartMetric.Cost ? requested : ChartMetric.Tokens;

    public static string ChartCostLabel(bool authoritative) =>
        authoritative ? "Price".Localized() : "Price · Checking".Localized();

    public static IReadOnlyList<DaySegment> OrderDaySegments(
        IEnumerable<DaySegment> segments,
        bool authoritative,
        ChartMetric requested)
    {
        var metric = EffectiveMetric(authoritative, requested);
        // Unpriced segments all cost 0; tokens order them, as macOS does.
        var query = metric == ChartMetric.Cost
            ? segments.OrderByDescending(s => s.Cost).ThenByDescending(s => s.Tokens)
            : segments.OrderByDescending(s => s.Tokens);
        return [.. query.ThenBy(s => s.Key, StringComparer.Ordinal)];
    }

    public static IReadOnlyList<AgentReportEntry> OrderAgents(
        IEnumerable<AgentReportEntry> entries, bool authoritative)
    {
        var query = entries
            .OrderByDescending(e => authoritative ? FiniteOrZero(e.Cost) : e.Total)
            .ThenBy(e => e.Agent, StringComparer.Ordinal);
        return [.. query];
    }

    public static double AgentScale(
        IReadOnlyList<AgentReportEntry> entries, bool authoritative)
    {
        var max = entries.Count == 0
            ? 0
            : entries.Max(e => authoritative ? FiniteOrZero(e.Cost) : e.Total);
        return Math.Max(max, authoritative ? 0.0001 : 1);
    }

    public static double AgentBarValue(AgentReportEntry entry, bool authoritative) =>
        authoritative ? FiniteOrZero(entry.Cost) : entry.Total;

    /// <summary>An Agents row's share of the listed total, "12.3%", on the same
    /// measure as its bar: cost once costs are confirmed, tokens before (macOS
    /// AgentsView.swift:45, which has only the cost measure).</summary>
    public static string AgentShare(
        AgentReportEntry entry, IReadOnlyList<AgentReportEntry> entries, bool authoritative)
    {
        var total = entries.Sum(e => AgentBarValue(e, authoritative));
        var share = total > 0 ? AgentBarValue(entry, authoritative) / total * 100 : 0;
        return share.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture) + "%";
    }

    /// <summary>The Agents card's trailing "N agents · $" (AgentsView.swift:22).</summary>
    public static string AgentsHeader(IReadOnlyList<AgentReportEntry> entries, bool authoritative) =>
        (entries.Count == 1 ? "{0} agent · {1}" : "{0} agents · {1}").Localized(
            entries.Count, CostText(entries.Sum(e => FiniteOrZero(e.Cost)), authoritative));

    public static string AgentsTitle(bool authoritative) =>
        authoritative ? "Agents by cost".Localized() : "Agents by tokens".Localized();

    public static string TrayTitle(
        TrayMode mode,
        TrayTotals? totals,
        double? tokensPerMin,
        double? quotaRemaining,
        bool authoritative) =>
        !authoritative
            && mode is (TrayMode.TodayCost or TrayMode.TotalCost)
            ? Checking
            : mode.Title(totals, tokensPerMin, quotaRemaining);

    /// <summary>An Hourly row, which renders "&lt;tokens&gt; · &lt;cost&gt;"
    /// unconditionally, so an hour whose usage all failed to price must read
    /// "—" beside its tokens rather than "$0.00". macOS draws a blank there
    /// instead (its row omits a zero cost), which is why the two apps differ in
    /// shape while applying the same rule.</summary>
    public static string HourlyCost(long tokens, double cost, bool authoritative) =>
        CostText(tokens, cost, authoritative);

    /// <summary>The usage chart's day tooltip — both the day's total and each
    /// model/agent segment in it are shown beside their own token count.</summary>
    public static string DayTipCost(long tokens, double cost, bool authoritative) =>
        CostText(tokens, cost, authoritative);

    /// <summary>The Models row's hover card. Token-aware for the same reason as
    /// the row it sits on: the two describe one model, and must not disagree
    /// about whether it has a price.</summary>
    public static string ModelTipCost(long tokens, double cost, bool authoritative) =>
        CostText(tokens, cost, authoritative);

    private static double FiniteOrZero(double value) => double.IsFinite(value) ? value : 0;
}
