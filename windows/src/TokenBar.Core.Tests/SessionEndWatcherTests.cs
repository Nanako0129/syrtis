using System.Runtime.InteropServices;
using TokenBar.App;

namespace TokenBar.Core.Tests;

public sealed class SessionEndWatcherTests
{
    private const uint QueryEndSession = 0x0011;
    private const uint EndSession = 0x0016;

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern nint CreateWindowExW(
        uint extendedStyle, string className, string title, uint style,
        int x, int y, int width, int height, nint parent, nint menu, nint instance, nint data);

    [DllImport("user32.dll")]
    private static extern bool DestroyWindow(nint window);

    [DllImport("user32.dll")]
    private static extern nint SendMessageW(nint window, uint message, nint wParam, nint lParam);

    [Fact]
    public void The_callback_runs_once_and_only_when_the_session_really_ends()
    {
        if (!OperatingSystem.IsWindows())
        {
            return;
        }

        // Never shown, as the flyout is when Windows shuts down.
        var window = CreateWindowExW(0, "STATIC", "", 0, 0, 0, 10, 10, 0, 0, 0, 0);
        Assert.NotEqual(0, window);
        try
        {
            var saves = 0;
            using (var watcher = SessionEndWatcher.TryStart(window, () => saves++))
            {
                Assert.NotNull(watcher);
                // Asked first, and the app does not object.
                Assert.NotEqual(0, SendMessageW(window, QueryEndSession, 0, 0));
                Assert.Equal(0, saves);
                // Another program stopped the shutdown.
                _ = SendMessageW(window, EndSession, 0, 0);
                Assert.Equal(0, saves);
                _ = SendMessageW(window, EndSession, 1, 0);
                Assert.Equal(1, saves);
            }

            _ = SendMessageW(window, EndSession, 1, 0);
            Assert.Equal(1, saves);
        }
        finally
        {
            _ = DestroyWindow(window);
        }
    }
}
