using TokenBar.Core;
using TokenBar.Interop;

namespace TokenBar.App;

/// <summary>The days the Projects lens counts.</summary>
public enum ProjectsRange
{
    Week,
    Month,
    Year,
}

/// <summary>What the Projects lens asks for and lists (macOS ProjectsView).
/// Every row is in <see cref="Listed"/>, so they add up to its total.</summary>
public static class ProjectsLens
{
    /// <summary>The same key and ids as macOS.</summary>
    public const string RangeKey = "tokenbar.projects.range";
    public const string SplitKey = "tokenbar.projects.splitWorktrees";

    /// <summary>Rows and models drawn at first. A year on a busy PC has hundreds
    /// of folders, and the small ones answer nothing at a glance.</summary>
    public const int FirstProjects = 20;
    public const int FirstModels = 8;
    public const int MostClients = 4;

    public static ProjectsRange Stored(SettingsStore store) =>
        Enum.GetValues<ProjectsRange>().FirstOrDefault(range => Id(range) == store.GetString(RangeKey));

    public static string Id(ProjectsRange range) => range.ToString().ToLowerInvariant();

    /// <param name="year">Null while the dashboard shows every year.</param>
    public static string Label(ProjectsRange range, string? year) => range switch
    {
        ProjectsRange.Week => "7 days".Localized(),
        ProjectsRange.Month => "30 days".Localized(),
        _ => year ?? "All years".Localized(),
    };

    /// <summary>The first day counted, today being one of the days; null for the
    /// dashboard's year.</summary>
    public static string? FirstDay(ProjectsRange range, DateTime? now = null)
    {
        var daysAgo = range switch
        {
            ProjectsRange.Week => 6,
            ProjectsRange.Month => 29,
            _ => (int?)null,
        };
        return daysAgo is { } days ? Format.TodayKey((now ?? DateTime.Now).AddDays(-days)) : null;
    }

    public static string? Year(ProjectsRange range, string? year) =>
        range == ProjectsRange.Year ? year : null;

    /// <summary>The clients to count, null for all. <paramref name="inYear"/>
    /// has only the ones used in the dashboard's year, and the last days may
    /// have others.</summary>
    public static IReadOnlyList<string>? Clients(
        ProjectsRange range, IReadOnlyList<string> inYear, string? singleClient, IReadOnlySet<string> hidden) =>
        range == ProjectsRange.Year ? inYear : DeviceOverlayRequests.ClientsArgument(singleClient, hidden);

    /// <param name="Others">What belongs to no project, below the list.</param>
    public sealed record Listed(
        IReadOnlyList<ProjectEntry> Projects, IReadOnlyList<ProjectEntry> Others, double Scale, double Sum);

    /// <summary>Ordered and measured by cost once costs are confirmed, by tokens
    /// before, like the Agents lens.</summary>
    public static Listed List(ProjectsReport report, bool authoritative)
    {
        var ordered = report.Entries
            .OrderByDescending(entry => Measure(entry, authoritative))
            .ThenBy(entry => entry.Key, StringComparer.Ordinal)
            .ToList();
        var projects = ordered.Where(entry => entry.IsProject).ToList();
        return new Listed(
            projects,
            [.. ordered.Where(entry => !entry.IsProject)],
            Math.Max(
                projects.Count == 0 ? 0 : Measure(projects[0], authoritative), authoritative ? 0.000001 : 1),
            ordered.Sum(entry => Measure(entry, authoritative)));
    }

    public static double Measure(ProjectEntry entry, bool authoritative) =>
        authoritative ? (double.IsFinite(entry.Cost) ? entry.Cost : 0) : entry.Total;

    public static string Share(ProjectEntry entry, Listed listed, bool authoritative)
    {
        var share = listed.Sum > 0 ? Measure(entry, authoritative) / listed.Sum * 100 : 0;
        return share.ToString("0.0", System.Globalization.CultureInfo.InvariantCulture) + "%";
    }

    public static string Title(bool authoritative) =>
        (authoritative ? "Projects by cost" : "Projects by tokens").Localized();

    /// <param name="split">Worktrees on their own are no projects.</param>
    public static string Header(ProjectsReport report, Listed listed, bool authoritative, bool split) =>
        ((split, listed.Projects.Count == 1) switch
        {
            (false, true) => "{0} project · {1}",
            (false, false) => "{0} projects · {1}",
            (true, true) => "{0} folder · {1}",
            (true, false) => "{0} folders · {1}",
        }).Localized(
            listed.Projects.Count,
            CostSurfaceProjection.CostText(Sum(report.Entries).Cost, authoritative));

    public static string OtherName(ProjectEntry entry) =>
        (entry.Kind == "temporary" ? "Temporary folders" : "No project recorded").Localized();

    public static (long Total, double Cost) Sum(IEnumerable<ProjectEntry> entries) =>
        Sum(entries.Select(entry => (entry.Total, entry.Cost)));

    public static (long Total, double Cost) Sum(IEnumerable<ProjectModelEntry> models) =>
        Sum(models.Select(model => (model.Total, model.Cost)));

    private static (long Total, double Cost) Sum(IEnumerable<(long Total, double Cost)> parts)
    {
        var (total, cost) = (0L, 0.0);
        foreach (var part in parts)
        {
            // Saturating, as in the engine: a damaged source can carry long.MaxValue.
            total = total > long.MaxValue - part.Total ? long.MaxValue : total + part.Total;
            cost += double.IsFinite(part.Cost) ? part.Cost : 0;
        }

        return (total, cost);
    }
}
