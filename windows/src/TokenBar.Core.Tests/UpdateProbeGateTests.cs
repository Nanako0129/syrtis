using TokenBar.App;

namespace TokenBar.Core.Tests;

public class UpdateProbeGateTests
{
    private static readonly DateTimeOffset Now = new(2026, 12, 23, 12, 0, 0, TimeSpan.Zero);

    private static bool Stale(UpdateProbeGate gate, int seconds) =>
        gate.IsStale(Now + TimeSpan.FromSeconds(seconds));

    [Fact]
    public void NothingIsProbedBeforeTheStartupCheck() =>
        Assert.False(Stale(new UpdateProbeGate(), 24 * 3600));

    [Fact]
    public void ACheckIsRepeatedOnlyAfterFifteenMinutes()
    {
        var gate = new UpdateProbeGate();
        gate.Started(Now);
        Assert.False(Stale(gate, 899));
        Assert.True(Stale(gate, 900));

        gate.Finished(UpdateCheckState.UpToDate, Now + TimeSpan.FromSeconds(5));
        Assert.False(Stale(gate, 904));
        Assert.True(Stale(gate, 905));
    }

    [Theory]
    [InlineData((int)UpdateCheckState.Failed)]
    [InlineData((int)UpdateCheckState.RateLimited)]
    public void AFailedCheckIsRetriedAfterAMinute(int state)
    {
        var gate = new UpdateProbeGate();
        gate.Started(Now);
        gate.Finished((UpdateCheckState)state, Now);
        Assert.False(Stale(gate, 59));
        Assert.True(Stale(gate, 60));
    }

    [Fact]
    public void AnUnmanagedInstallIsNeverProbed()
    {
        var gate = new UpdateProbeGate();
        gate.Started(Now);
        gate.Finished(UpdateCheckState.Unmanaged, Now);
        Assert.False(Stale(gate, 24 * 3600));
    }

    [Fact] // checks the P/Invoke signature against the real Windows API
    public void WindowsAcceptsTheResumeRegistration()
    {
        if (!OperatingSystem.IsWindows())
        {
            return;
        }

        using var watcher = ResumeWatcher.TryStart(() => { });
        Assert.NotNull(watcher);
    }
}
