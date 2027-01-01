using System.Runtime.InteropServices;

namespace TokenBar.App;

/// <summary>Raises a callback when the Windows session ends: sign-out, restart,
/// shutdown. Windows then ends the process without the app's own exit, so this
/// is the last chance to save. Every top-level window is told, hidden or not.
/// The callback runs on the window's thread; the process may end as soon as it
/// returns, and Windows waits about five seconds for it.</summary>
internal sealed class SessionEndWatcher : IDisposable
{
    private const uint EndSession = 0x0016; // WM_ENDSESSION

    [UnmanagedFunctionPointer(CallingConvention.Winapi)]
    private delegate nint SubclassProc(
        nint window, uint message, nint wParam, nint lParam, nuint id, nuint data);

    [DllImport("comctl32.dll")]
    private static extern bool SetWindowSubclass(
        nint window, SubclassProc callback, nuint id, nuint data);

    [DllImport("comctl32.dll")]
    private static extern bool RemoveWindowSubclass(nint window, SubclassProc callback, nuint id);

    [DllImport("comctl32.dll")]
    private static extern nint DefSubclassProc(nint window, uint message, nint wParam, nint lParam);

    // Held for the life of the subclass: Windows keeps a raw pointer to it.
    private readonly SubclassProc _callback;
    private readonly nint _window;

    private SessionEndWatcher(nint window, Action ending)
    {
        _window = window;
        _callback = (hwnd, message, wParam, lParam, _, _) =>
        {
            // wParam is zero when another program stopped the shutdown.
            if (message == EndSession && wParam != 0)
            {
                ending();
            }

            return DefSubclassProc(hwnd, message, wParam, lParam);
        };
    }

    /// <summary>Null when Windows refuses. Call on the window's thread.</summary>
    internal static SessionEndWatcher? TryStart(nint window, Action ending)
    {
        var watcher = new SessionEndWatcher(window, ending);
        return SetWindowSubclass(window, watcher._callback, 1, 0) ? watcher : null;
    }

    public void Dispose() => _ = RemoveWindowSubclass(_window, _callback, 1);
}
