using System.Diagnostics;

namespace TokenBar.App;

/// <summary>
/// The waiting part of a normal exit: the core writes what it still holds in
/// memory (<c>tb_flush_caches</c>) while the remote-usage agent stops, and both
/// share one bound (macOS AppDelegate, one stop deadline). The quota readings of
/// the last minutes are written first; the rest is read again at the next launch
/// if it is not written in time.
/// </summary>
internal static class ExitFlush
{
    public static void Run(Action flush, Action stop, TimeSpan bound, Action<string> log)
    {
        var clock = Stopwatch.StartNew();
        var flushing = Task.Run(() =>
        {
            try
            {
                flush();
            }
            catch (Exception ex)
            {
                log($"exit: cache flush failed {ex.GetType().Name}");
            }
        });
        stop();
        var left = bound - clock.Elapsed;
        if (!flushing.Wait(left > TimeSpan.Zero ? left : TimeSpan.Zero))
        {
            log("exit: cache flush still running");
        }
    }
}
