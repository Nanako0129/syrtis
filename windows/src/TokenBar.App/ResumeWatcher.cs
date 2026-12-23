using System.Runtime.InteropServices;

namespace TokenBar.App;

/// <summary>Raises a callback when Windows resumes from sleep. Uses the
/// powrprof callback registration, which needs no window. The callback arrives
/// on a system thread and must return at once.</summary>
internal sealed class ResumeWatcher : IDisposable
{
    private const uint DeviceNotifyCallback = 2;
    private const uint ResumeAutomatic = 0x12; // PBT_APMRESUMEAUTOMATIC: sent on every resume

    [UnmanagedFunctionPointer(CallingConvention.Winapi)]
    private delegate uint PowerCallback(IntPtr context, uint type, IntPtr setting);

    [StructLayout(LayoutKind.Sequential)]
    private struct SubscribeParameters
    {
        public PowerCallback Callback;
        public IntPtr Context;
    }

    [DllImport("powrprof.dll")]
    private static extern uint PowerRegisterSuspendResumeNotification(
        uint flags, ref SubscribeParameters recipient, out IntPtr handle);

    [DllImport("powrprof.dll")]
    private static extern uint PowerUnregisterSuspendResumeNotification(IntPtr handle);

    // Held for the life of the registration: Windows keeps a raw pointer to it.
    private readonly PowerCallback _callback;
    private IntPtr _handle;

    private ResumeWatcher(Action resumed) =>
        _callback = (_, type, _) =>
        {
            if (type == ResumeAutomatic)
            {
                resumed();
            }

            return 0;
        };

    /// <summary>Null when Windows refuses the registration.</summary>
    internal static ResumeWatcher? TryStart(Action resumed)
    {
        var watcher = new ResumeWatcher(resumed);
        var parameters = new SubscribeParameters { Callback = watcher._callback };
        return PowerRegisterSuspendResumeNotification(
            DeviceNotifyCallback, ref parameters, out watcher._handle) == 0
            ? watcher
            : null;
    }

    public void Dispose()
    {
        if (_handle != IntPtr.Zero)
        {
            _ = PowerUnregisterSuspendResumeNotification(_handle);
            _handle = IntPtr.Zero;
        }
    }
}
