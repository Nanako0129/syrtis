using TokenBar.App;
using TokenBar.Core;
using TokenBar.Interop;

namespace TokenBar.Core.Tests;

public class ProjectsLensTests
{
    private static ProjectEntry Entry(string key, string kind, long total, double cost) =>
        new(key, kind, key, null, 0, [], total, cost, 1, []);

    private static readonly ProjectsReport Report = new(
    [
        Entry("big", "project", 10, 6), Entry("none", "none", 500, 3),
        Entry("many", "project", 400, 1),
    ]);

    [Fact]
    public void SevenDaysEndTodayAndIgnoreTheDashboardsYear()
    {
        var now = new DateTime(2027, 1, 3, 0, 5, 0);
        Assert.Equal("2026-12-28", ProjectsLens.FirstDay(ProjectsRange.Week, now));
        Assert.Equal("2026-12-05", ProjectsLens.FirstDay(ProjectsRange.Month, now));
        Assert.Null(ProjectsLens.FirstDay(ProjectsRange.Year, now));
        Assert.Null(ProjectsLens.Year(ProjectsRange.Week, "2025"));
        Assert.Equal("2025", ProjectsLens.Year(ProjectsRange.Year, "2025"));
        Assert.Equal("2025", ProjectsLens.Label(ProjectsRange.Year, "2025"));
        Assert.Equal("All years".Localized(), ProjectsLens.Label(ProjectsRange.Year, null));
    }

    [Theory]
    [InlineData(null, ProjectsRange.Week)]
    [InlineData("month", ProjectsRange.Month)]
    [InlineData("year", ProjectsRange.Year)]
    [InlineData("decade", ProjectsRange.Week)]
    public void TheRangeIsKeptUnderTheIdsMacOsUses(string? stored, ProjectsRange expected)
    {
        var store = new SettingsStore(Path.Combine(Path.GetTempPath(), Guid.NewGuid().ToString("N"), "settings.json"));
        if (stored is not null)
        {
            store.SetString(ProjectsLens.RangeKey, stored);
        }

        Assert.Equal(expected, ProjectsLens.Stored(store));
    }

    [Fact]
    public void TheLastDaysCountClientsThatTheDashboardsYearDoesNotHave()
    {
        IReadOnlySet<string> none = new HashSet<string>(), codexHidden = new HashSet<string> { "codex" };
        Assert.Null(ProjectsLens.Clients(ProjectsRange.Week, ["claude"], null, none));
        var visible = ProjectsLens.Clients(ProjectsRange.Month, ["claude"], null, codexHidden);
        Assert.Contains("gemini", visible!);
        Assert.DoesNotContain("codex", visible!);
        Assert.Equal(["zed"], ProjectsLens.Clients(ProjectsRange.Week, ["claude"], "zed", none));
        Assert.Equal(["claude"], ProjectsLens.Clients(ProjectsRange.Year, ["claude"], null, none));
    }

    // Shares are of everything that was used, so the rows and the ones below the
    // list add up to 100%; bars are against the largest project.
    [Fact]
    public void WhatBelongsToNoProjectStaysBelowTheListAndInTheSum()
    {
        var listed = ProjectsLens.List(Report, authoritative: true);
        Assert.Equal(["big", "many"], listed.Projects.Select(e => e.Key));
        Assert.Equal(["none"], listed.Others.Select(e => e.Key));
        Assert.Equal(6, listed.Scale);
        Assert.Equal("60.0%", ProjectsLens.Share(listed.Projects[0], listed, authoritative: true));
        Assert.Contains("$10.00", ProjectsLens.Header(Report, listed, authoritative: true, split: false));
    }

    [Fact]
    public void BeforeCostsAreConfirmedTokensOrderTheRows()
    {
        var listed = ProjectsLens.List(Report, authoritative: false);
        Assert.Equal(["many", "big"], listed.Projects.Select(e => e.Key));
        Assert.Equal("44.0%", ProjectsLens.Share(listed.Projects[0], listed, authoritative: false));
        Assert.DoesNotContain("$", ProjectsLens.Header(Report, listed, authoritative: false, split: false));
    }

    [Fact]
    public void AWorktreeOnItsOwnIsNamedAfterItsProjectAndCountedAsAFolder()
    {
        var report = new ProjectsReport(
        [
            Entry("app", "project", 3, 3), Entry("fix-1", "project", 2, 2) with { WorktreeOf = "app" },
        ]);
        Assert.Equal(["app", "app / fix-1"], report.Entries.Select(e => e.Title));
        var listed = ProjectsLens.List(report, authoritative: true);
        Assert.Equal(
            "{0} folders · {1}".Localized(2, "$5.00"),
            ProjectsLens.Header(report, listed, authoritative: true, split: true));
    }

    [Fact]
    public void ADamagedCountDoesNotOverflowTheSum()
    {
        var sum = ProjectsLens.Sum([Entry("a", "project", long.MaxValue, double.NaN), Entry("b", "project", 5, 2)]);
        Assert.Equal((long.MaxValue, 2.0), sum);
    }

    [Fact]
    public void TheReportDecodesAsTheEngineWritesIt()
    {
        var report = TbCore.DecodeEnvelope<ProjectsReport>(
            """
            {"ok":true,"data":{"entries":[{"key":"C:/code/app","kind":"project","name":"app","path":"C:/code/app",
             "worktrees":2,"clients":["claude"],"total":7,"cost":1.5,"messages":3,
             "worktreeOf":"main","models":[{"model":"m","provider":"p","total":7,"cost":1.5}]},
             {"key":"none","kind":"none","name":"","path":null,"worktrees":0,"clients":[],"total":0,"cost":0,
              "messages":0,"models":[]}]}}
            """);
        Assert.True(report.Entries[0].IsProject);
        Assert.Equal(("C:/code/app", 2, 3), (report.Entries[0].Path, report.Entries[0].Worktrees, report.Entries[0].Messages));
        Assert.Equal(new ProjectModelEntry("m", "p", 7, 1.5), report.Entries[0].Models.Single());
        Assert.Equal("main / app", report.Entries[0].Title);
        Assert.False(report.Entries[1].IsProject);
        Assert.Null(report.Entries[1].Path);
    }
}
