using TokenBar.App;
using TokenBar.Core;
using TokenBar.Interop;
using Xunit;

namespace TokenBar.Core.Tests;

// DashboardModel.cs is compiled by no test project, so these drive
// RefreshHold, the type its begin, publication, model and completion handlers
// call.
public class RefreshHoldTests
{
    private static readonly GraphQuery AllTime = new(null);
    private static readonly GraphQuery Y2025 = new("2025");
    private static readonly GraphRequestId One = new(AllTime, 1);
    private static readonly GraphRequestId Two = new(AllTime, 2);
    private static readonly GraphRequestId Three = new(AllTime, 3);

    private static readonly UsagePayload Local = RetainedGraphStartupTests.SnapshotPayload("2026-01-01");
    private static readonly UsagePayload Richer = RetainedGraphStartupTests.SnapshotPayload("2026-02-01");
    private static readonly ModelReport Old = new([], 0, 0, 0, 0, 0, 1);
    private static readonly ModelReport New = new([], 0, 0, 0, 0, 0, 2);

    // The complete snapshot of request 1.
    private static readonly ModelsLineage Shown =
        new ModelsLineage(null, null, null, false, false)
            .Publish(One, Old, graphAuthoritative: true);

    private static RefreshHold Held()
    {
        var hold = new RefreshHold();
        hold.Begin(Two, shownComplete: true);
        return hold;
    }

    // L = local graph (no prices), R = richer graph, M = model report.
    private static RefreshHold.Arrived? Send(RefreshHold hold, char step, GraphRequestId id) => step switch
    {
        'L' => hold.Graph(id, Local, authoritative: false),
        'R' => hold.Graph(id, Richer, authoritative: true),
        'M' => hold.Model(id, New),
        'm' => hold.Model(id, null),
        'u' => hold.Graph(id, Richer, authoritative: false),
        'E' => hold.PipelineEnded(id),
        _ => throw new ArgumentOutOfRangeException(nameof(step)),
    };

    // Asserts that exactly the last step releases.
    private static RefreshHold.Arrived ReleasesAtLastStep(RefreshHold hold, string steps)
    {
        for (var i = 0; i < steps.Length - 1; i++)
        {
            Assert.Null(Send(hold, steps[i], Two));
            Assert.True(hold.Holds(Two));
        }

        var arrived = Send(hold, steps[^1], Two);
        Assert.NotNull(arrived);
        Assert.False(hold.Holds(Two));
        Assert.Equal(Two, arrived.RequestId);
        return arrived;
    }

    [Theory]
    [InlineData("LRM")]
    [InlineData("LMR")]
    [InlineData("MLR")]
    public void CompleteRequestReplacesTheSnapshotInOneStep(string steps)
    {
        var hold = Held();
        var arrived = ReleasesAtLastStep(hold, steps);
        Assert.Same(Richer, arrived.Graph);
        var shown = arrived.Onto(Shown);
        Assert.Equal(Two, shown.RequestId);
        Assert.Same(New, shown.Models);
        Assert.True(shown.ModelsCostAuthoritative);
        // Released once: the pipeline ending afterwards changes nothing.
        Assert.Null(hold.PipelineEnded(Two));
    }

    [Fact]
    public void ReportAfterThePipelineEndedReleases()
    {
        var arrived = ReleasesAtLastStep(Held(), "LREM");
        Assert.True(arrived.Onto(Shown).ModelsCostAuthoritative);
    }

    // Every order of begin, local graph, richer graph and report (the richer
    // graph never precedes the local one: GraphConsumerState refuses that).
    // What arrives before the request begins is not the hold's.
    [Theory]
    [InlineData("BLRM")]
    [InlineData("BLMR")]
    [InlineData("BMLR")]
    [InlineData("LBRM")]
    [InlineData("LBMR")]
    [InlineData("MBLR")]
    [InlineData("LRBM")]
    [InlineData("LMBR")]
    [InlineData("MLBR")]
    [InlineData("LRMB")]
    [InlineData("LMRB")]
    [InlineData("MLRB")]
    public void EveryOrderOfTheFourEvents(string order)
    {
        var hold = new RefreshHold();
        RefreshHold.Arrived? arrived = null;
        var seen = new HashSet<char>();
        foreach (var step in order)
        {
            if (step == 'B')
            {
                hold.Begin(Two, shownComplete: true);
                seen.Clear();
                continue;
            }

            var released = Send(hold, step, Two);
            seen.Add(step);
            var nowComplete = order.IndexOf('B') < order.IndexOf(step)
                && seen.Contains('R') && seen.Contains('M');
            Assert.Equal(nowComplete, released is not null);
            arrived ??= released;
        }

        arrived ??= hold.PipelineEnded(Two);
        var bAt = order.IndexOf('B');
        var complete = order.IndexOf('R') > bAt && order.IndexOf('M') > bAt;
        if (complete)
        {
            Assert.True(arrived!.Onto(Shown).ModelsCostAuthoritative);
        }
        else if (order.IndexOf('R') > bAt)
        {
            // The report came before the request began: it is not waited for
            // again here (DashboardModel holds it and hands it over).
            Assert.Null(arrived);
        }
    }

    [Theory]
    [InlineData("LME")] // richer failed
    [InlineData("LEM")] // richer failed, report slower than the pipeline
    [InlineData("MLE")]
    public void FailedRicherGraphShowsTheLocalOneWhenEverythingEnded(string steps)
    {
        var arrived = ReleasesAtLastStep(Held(), steps);
        Assert.Same(Local, arrived.Graph);
        var shown = arrived.Onto(Shown);
        Assert.Same(New, shown.Models);
        Assert.False(shown.GraphAuthoritative);
        Assert.False(shown.ModelsCostAuthoritative);
    }

    [Theory]
    [InlineData("LRmE")]
    [InlineData("LmRE")]
    [InlineData("mLRE")]
    [InlineData("LREm")]
    public void FailedReportShowsTheNewGraphWithTheOldModelsUnpromoted(string steps)
    {
        var arrived = ReleasesAtLastStep(Held(), steps);
        Assert.Same(Richer, arrived.Graph);
        var shown = arrived.Onto(Shown);
        Assert.Same(Old, shown.Models);
        Assert.True(shown.GraphAuthoritative);
        Assert.False(shown.ModelsCostAuthoritative);
    }

    [Theory]
    [InlineData("LuME")]
    [InlineData("LMuE")]
    [InlineData("LuEM")]
    public void UnpricedRicherGraphIsShownWhenEverythingEnded(string steps)
    {
        var arrived = ReleasesAtLastStep(Held(), steps);
        Assert.Same(Richer, arrived.Graph);
        Assert.False(arrived.Onto(Shown).GraphAuthoritative);
    }

    [Fact]
    public void NothingArrivedSaysTheShownFiguresAreOld()
    {
        var arrived = ReleasesAtLastStep(Held(), "E");
        Assert.Null(arrived.Graph);
        var shown = arrived.Onto(Shown);
        Assert.Same(Old, shown.Models);
        Assert.False(shown.GraphAuthoritative);
        Assert.False(shown.ModelsCostAuthoritative);
    }

    [Fact]
    public void IncompleteSnapshotIsNotHeld()
    {
        var hold = new RefreshHold();
        hold.Begin(Two, shownComplete: false);
        Assert.False(hold.Holds(Two));
        foreach (var step in "LRME")
        {
            Assert.Null(Send(hold, step, Two));
        }
    }

    [Fact]
    public void NewerRequestTakesOverAndTheOlderOneCannotRelease()
    {
        var hold = Held();
        Assert.Null(Send(hold, 'L', Two));
        Assert.Null(Send(hold, 'M', Two));
        hold.Begin(Three, shownComplete: true);
        foreach (var step in "RME")
        {
            Assert.Null(Send(hold, step, Two));
        }

        // Nothing of request 2 carries over: its report does not complete 3.
        Assert.Null(Send(hold, 'R', Three));
        var arrived = Send(hold, 'M', Three);
        Assert.Equal(Three, arrived!.RequestId);
    }

    [Fact]
    public void SecondTakeoverInARowIsNotHeld()
    {
        var hold = Held();
        hold.Begin(Three, shownComplete: true);
        Assert.True(hold.Holds(Three));
        var four = new GraphRequestId(AllTime, 4);
        hold.Begin(four, shownComplete: true);
        Assert.False(hold.Holds(four));
        Assert.False(hold.Holds(Three));
    }

    [Fact]
    public void ReleaseOrDropStartsTheTakeoverCountAgain()
    {
        var four = new GraphRequestId(AllTime, 4);
        var hold = Held();
        hold.Begin(Three, shownComplete: true);
        Assert.Null(Send(hold, 'R', Three));
        Assert.NotNull(Send(hold, 'M', Three));
        hold.Begin(four, shownComplete: true);
        hold.Begin(new(AllTime, 5), shownComplete: true);
        Assert.True(hold.Holds(new(AllTime, 5)));

        hold.Drop();
        hold.Begin(new(AllTime, 6), shownComplete: true);
        hold.Begin(new(AllTime, 7), shownComplete: true);
        Assert.True(hold.Holds(new(AllTime, 7)));
    }

    [Fact]
    public void NewerRequestStartsWithoutTheOlderPipelineEnd()
    {
        var hold = Held();
        Assert.Null(Send(hold, 'L', Two));
        Assert.Null(Send(hold, 'E', Two));
        hold.Begin(Three, shownComplete: true);
        Assert.Null(Send(hold, 'L', Three));
        Assert.Null(Send(hold, 'M', Three));
    }

    [Fact]
    public void NewerRequestOverAnIncompleteSnapshotEndsTheHold()
    {
        var hold = Held();
        hold.Begin(Three, shownComplete: false);
        Assert.False(hold.Holds(Two));
        Assert.False(hold.Holds(Three));
    }

    [Fact]
    public void YearChangeMidRefreshDropsWhatWasAssembled()
    {
        var hold = Held();
        Assert.Null(Send(hold, 'R', Two));
        var year = new GraphRequestId(Y2025, 3);
        Assert.True(ModelsLineage.DropsSnapshot(Two, year));
        hold.Drop();
        hold.Begin(year, shownComplete: false);
        foreach (var step in "LRME")
        {
            Assert.Null(Send(hold, step, Two));
            Assert.Null(Send(hold, step, year));
        }
    }

    [Fact]
    public void RepeatedBeginKeepsWhatArrived()
    {
        var hold = Held();
        Assert.Null(Send(hold, 'R', Two));
        hold.Begin(Two, shownComplete: true);
        Assert.NotNull(Send(hold, 'M', Two));
    }
}
