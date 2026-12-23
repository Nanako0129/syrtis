using System.Diagnostics;
using TokenBar.App;

namespace TokenBar.Core.Tests;

public sealed class ExitFlushTests
{
    [Fact]
    public void Flush_runs_off_the_exiting_thread_and_a_finished_one_does_not_delay_the_exit()
    {
        var caller = Environment.CurrentManagedThreadId;
        var flushedOn = caller;
        var stopped = false;
        var clock = Stopwatch.StartNew();

        ExitFlush.Run(
            () => flushedOn = Environment.CurrentManagedThreadId,
            () => stopped = true,
            TimeSpan.FromSeconds(30),
            _ => { });

        Assert.True(stopped);
        Assert.NotEqual(caller, flushedOn);
        Assert.True(clock.Elapsed < TimeSpan.FromSeconds(15), $"took {clock.Elapsed}");
    }

    [Fact]
    public async Task A_hanging_flush_is_given_up_at_the_bound()
    {
        using var release = new ManualResetEventSlim();
        var lines = new List<string>();
        try
        {
            // On a thread of its own, so that an exit that waits for the
            // flush fails here instead of hanging the run.
            await Task.Run(() => ExitFlush.Run(
                () => release.Wait(),
                () => { },
                TimeSpan.FromMilliseconds(100),
                lines.Add)).WaitAsync(TimeSpan.FromSeconds(10));

            Assert.Equal(["exit: cache flush still running"], lines);
        }
        finally
        {
            release.Set();
        }
    }
}
