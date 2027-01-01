using System.Reflection;
using System.Runtime.InteropServices;
using System.Text.Json;
using Microsoft.UI.Xaml;

namespace TokenBar.App;

public partial class App : Application
{
    private static Mutex? _singleInstance;

    private TrayService? _tray;
    private FlyoutWindow? _flyout;
    private GraphRequestCoordinator? _graphCoordinator;
    private bool _started;
    private bool _startupSmokeRequested;
    private string? _startupSmokePath;
    private string? _startupSmokeError;
    private int _updateCheckStarted;

    public App()
    {
        InitializeComponent();
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        // A stray UI-thread exception (a render / hover / animation callback)
        // shouldn't take the whole tray-resident app down once it's up; during
        // startup we let it propagate so a broken launch stays visible.
        UnhandledException += OnUnhandledException;

        // Before any view is built: macOS reads its language once per launch
        // and requires a relaunch to change it, and this port keeps that
        // contract rather than rebuilding every view against a swapped table.
        AppLanguage.Apply(
            AppSettings.Store,
            System.IO.Path.Combine(AppContext.BaseDirectory, "Assets"));

        var startupSmoke = ParseStartupSmokeArguments();
        _startupSmokeRequested = startupSmoke.Requested;
        _startupSmokePath = startupSmoke.Path;
        _startupSmokeError = startupSmoke.Error;

        // Tray-resident app: no window shows at launch; the tray icon owns
        // the flyout's lifetime (mirrors the macOS NSStatusItem shell).
        // Single instance: a second launch (autostart + manual, say) exits
        // quietly; the mutex lives for the process lifetime.
        _singleInstance = new Mutex(true, @"Local\TokenBar.App.SingleInstance", out var isFirst);
        if (!isFirst)
        {
            if (_startupSmokeRequested)
            {
                Environment.ExitCode = 1;
            }
            DevLog.Write("launch: another instance is running, exiting");
            Current.Exit();
            return;
        }

        ProcessPower.EnsureNormalPriority();
        Program.StartInstallDirectoryBackstop();

        // Before the graph coordinator: its scans, its snapshot id and the
        // shared quota fetch wait for this push of the saved extra Claude
        // accounts, off the UI thread (ClaudeExtraRoots.AwaitLaunch names the
        // lanes that do not).
        StartClaudeExtraRoots();
        StartAntigravityAccounts();

        // The core's consent registry is in-memory and empty at launch; the
        // stored answers (Grok Bot and Cursor) are re-installed as one composed
        // payload. Synchronously here, BEFORE StartCursorSync, so a stored
        // Cursor "yes" is in the core before Cursor sync's first round opens a
        // sealed sign-in (C3/C4 launch order).
        AppSettings.KeychainConsent.InstallComposedIfAnyGranted();
        StartCursorSync();
        StartCursorQuota();

        // The remote-usage agent, so sharing resumes after every restart. After
        // StartClaudeExtraRoots: its start waits (off this thread) for that
        // launch push, as macOS starts the agent after ExtraScanRoots.apply.
        StartRemoteAgent();

        // And still the RunBeforeFirstFetch hook, so a stored "yes" is in the
        // core before the first agent-usage fetch too, whichever surface starts
        // it (the hook re-installs the same composed payload; idempotent).
        global::TokenBar.Core.AgentUsageFetchCoordinator.Shared.RunBeforeFirstFetch(
            AppSettings.KeychainConsent.InstallComposedIfAnyGranted);
        global::TokenBar.Core.AgentUsageFetchCoordinator.Shared.Log = DevLog.Write;

        try
        {
            DevLog.Write("launch: creating graph coordinator");
            _graphCoordinator = GraphRequestCoordinator.CreateForApp(
                boost: ProcessPower.Boost);
            // The one device overlay of the process, handed to the dashboard and
            // to Settings. Never built in a test run (startup smoke, icon dump,
            // 3D harnesses), as StartRemoteAgent: it reads the peer list and
            // would fetch from linked devices.
            DeviceOverlayState? deviceOverlay = OnboardingSetup.IsUserRuntime(Environment.GetCommandLineArgs())
                ? new DeviceOverlayState(new TbDeviceSource(), AppSettings.Store)
                : null;
            DevLog.Write("launch: creating flyout");
            _flyout = new FlyoutWindow(_graphCoordinator, deviceOverlay);
            DevLog.Write("launch: creating tray");
            _tray = new TrayService(_flyout, _graphCoordinator, deviceOverlay);
            DevLog.Write("launch: tray up");
            // The quota readings of the last minutes are only in memory. Shutdown
            // and sign-out do not go through QuitApp.
            _sessionEndWatcher = SessionEndWatcher.TryStart(
                WinRT.Interop.WindowNative.GetWindowHandle(_flyout),
                () =>
                {
                    DevLog.Write("session ends: saving");
                    Interop.TbCore.FlushCaches();
                });

            // Debug flag, macOS --settings parity.
            if (Environment.GetCommandLineArgs().Contains("--settings"))
            {
                _tray.ShowSettings();
            }

            // Debug flag, same convention as the macOS --open-popover: pop the
            // flyout right away so remote verification needs no tray click.
            if (Environment.GetCommandLineArgs().Contains("--open-flyout"))
            {
                _flyout.ShowFlyout();
                DevLog.Write($"launch: flyout shown, visible={_flyout.AppWindow.IsVisible}, " +
                    $"pos={_flyout.AppWindow.Position.X},{_flyout.AppWindow.Position.Y} " +
                    $"size={_flyout.AppWindow.Size.Width}x{_flyout.AppWindow.Size.Height}");
            }

            // Debug flag, same convention as --settings / --open-flyout /
            // --graph3d. The update dialog is otherwise unreachable without a
            // Velopack-installed build AND a newer published release, which
            // makes its layout and its changelog rendering impossible to
            // inspect. The action published here only writes a log line: this
            // path cannot download, verify or hand off anything.
            if (Environment.GetCommandLineArgs().Contains("--update-dialog-demo"))
            {
                PublishDemoUpdate(_tray);
            }

            _started = true;

            // The opt-in startup probe deliberately runs through one
            // DispatcherQueue turn after both windows/services are constructed.
            // The normal launch path is untouched when the flag is absent.
            if (_startupSmokeRequested)
            {
                QueueStartupSmoke();
            }

            StartUpdateCheckOnce();

            // Dev-only 3D panel (Phase 8 Gate 0). --graph3d mounts and shows
            // it for manual inspection; --soak3d runs the device-lifecycle
            // soak (50 cycles, or --soak3d-minutes duration mode) and exits
            // with a pass/fail code.
            if (Environment.GetCommandLineArgs().Contains("--graph3d"))
            {
                _flyout.EnableGraph3D();
                _flyout.ShowFlyout();
            }

            if (Environment.GetCommandLineArgs().Contains("--soak3d"))
            {
                Soak3D.Run(_flyout);
            }
        }
        catch (Exception ex)
        {
            DevLog.Write($"launch FAILED: {ex}");
            throw;
        }
    }

    private readonly CancellationTokenSource _updateCheckCts = new();

    private void StartUpdateCheckOnce()
    {
        if (Interlocked.Exchange(ref _updateCheckStarted, 1) != 0)
        {
            return;
        }

        try
        {
            TrayService.CheckForUpdates = CheckForUpdatesAndShowAsync;
            if (_tray is { } tray)
            {
                tray.Disposing += CancelBackgroundUpdateChecks;
            }

            // B29: macOS also checks when the popover opens or the Mac wakes.
            if (_flyout is { } flyout)
            {
                flyout.Shown += () => _ = Task.Run(ProbeForUpdateIfStaleAsync);
            }

            _resumeWatcher = ResumeWatcher.TryStart(
                () => _ = Task.Run(ProbeForUpdateAfterResumeAsync));

            _ = Task.Run(RunPeriodicUpdateChecksAsync);
        }
        catch (Exception ex)
        {
            LogUpdateFailure("update-check", ex);
        }
    }

    private void CancelBackgroundUpdateChecks()
    {
        try
        {
            _updateCheckCts.Cancel();
        }
        catch (ObjectDisposedException)
        {
        }
    }

    private async Task RunPeriodicUpdateChecksAsync()
    {
        try
        {
            await PendingUpdateAction.RunBackgroundCheckLoopAsync(
                check: () => CheckForUpdatesAsync(userInitiated: false),
                delay: Task.Delay,
                canContinue: () => _tray is { CanHandoff: true },
                cancellationToken: _updateCheckCts.Token).ConfigureAwait(false);
        }
        catch (Exception ex)
        {
            LogUpdateFailure("update-check", ex);
        }
    }

    private readonly UpdateProbeGate _updateProbe = new();
    private ResumeWatcher? _resumeWatcher;
    private SessionEndWatcher? _sessionEndWatcher;

    /// <summary>A background check, so it never opens a window and
    /// <see cref="PublishUpdate"/> does not repeat an offer already made.</summary>
    private async Task ProbeForUpdateIfStaleAsync()
    {
        try
        {
            if (_tray is { CanHandoff: true } && _updateProbe.IsStale(DateTimeOffset.Now))
            {
                await CheckForUpdatesAsync(userInitiated: false).ConfigureAwait(false);
            }
        }
        catch (Exception ex)
        {
            LogUpdateFailure("update-check", ex);
        }
    }

    private async Task ProbeForUpdateAfterResumeAsync()
    {
        try
        {
            await Task.Delay(UpdateProbeGate.ResumeProbeDelay, _updateCheckCts.Token)
                .ConfigureAwait(false);
        }
        catch (OperationCanceledException)
        {
            return;
        }

        await ProbeForUpdateIfStaleAsync().ConfigureAwait(false);
    }

    private sealed class UpdateCheckAttempt
    {
        internal bool Published;

        /// <summary>A person asked for it, or joined it while it ran.</summary>
        internal volatile bool ForUser;
    }

    private readonly object _updateCheckGate = new();
    private Task<UpdateCheckResult>? _updateCheckInFlight;
    private UpdateCheckAttempt? _updateCheckAttempt;
    private bool _updateCheckInFlightForUser;

    /// <summary>The single update check. Startup fires it and drops the
    /// result; settings' "Check now" awaits it for the line it shows.
    ///
    /// One entry point rather than two, because two produced three separate
    /// races: opening settings during the startup check ran a second
    /// UpdateFlow against the same feed, and if both found a version both
    /// published — two notifications, and the second replacing the first's
    /// pending action. Guarding the publisher only covers the window after an
    /// action is taken; a concurrent check has to be prevented before it
    /// starts, which is what returning the in-flight task does.</summary>
    /// <param name="userInitiated">Whether a person asked. A skipped version is
    /// withheld from the automatic check and offered again to a manual one —
    /// Sparkle does exactly this, applying the skipped version only when the
    /// check is a background one (SUAppcastDriver.m:228,
    /// <c>background ? skippedUpdateForHost : nil</c>). Skip means "stop
    /// nagging me", not "never show me this again": without the distinction a
    /// mis-clicked Skip leaves no way back except editing settings.json.
    ///
    /// <para>A user-initiated call that joins an in-flight background check
    /// still re-offers, because the offer decision is made per caller after
    /// the shared check resolves, not inside it.</para></param>
    private Task<UpdateCheckResult> CheckForUpdatesAsync(bool userInitiated)
    {
        Task<UpdateCheckResult> shared;
        UpdateCheckAttempt attempt;
        bool alreadyForUser;
        lock (_updateCheckGate)
        {
            if (_updateCheckInFlight is { IsCompleted: false } running
                && _updateCheckAttempt is { } activeAttempt)
            {
                shared = running;
                attempt = activeAttempt;
                alreadyForUser = _updateCheckInFlightForUser;
            }
            else
            {
                attempt = new UpdateCheckAttempt();
                alreadyForUser = userInitiated;
                _updateCheckAttempt = attempt;
                _updateCheckInFlightForUser = userInitiated;
                shared = _updateCheckInFlight = RunUpdateCheckAsync(attempt, userInitiated);
            }

            // Also when a person joins a check in the background: the dialog
            // opens for them, so its notification is left out.
            attempt.ForUser |= userInitiated;
        }

        // Only when a manual caller joined an in-flight background check: give
        // it a second pass in case either background filter (skipped version or
        // same version already pending) suppressed publication. When the
        // in-flight check is already user-initiated, RunUpdateCheckAsync
        // publishes with userInitiated: true once.
        return userInitiated && !alreadyForUser
            ? ReofferIfSuppressedAsync(shared, attempt)
            : shared;
    }

    private async Task<UpdateCheckResult> ReofferIfSuppressedAsync(
        Task<UpdateCheckResult> shared, UpdateCheckAttempt attempt)
    {
        var result = await shared.ConfigureAwait(true);
        if (result.State != UpdateCheckState.Available
            || _lastCandidate is not { } pending
            || !string.Equals(pending.Candidate.Version, result.Version, StringComparison.Ordinal))
        {
            return result;
        }

        // Queued onto the same FIFO UI dispatcher behind RunUpdateCheckAsync's
        // PublishUpdate turn: only publishes when the shared background turn
        // did not already publish, avoiding duplicate notifications.
        _ = QueueUpdateUi(() =>
        {
            if (!attempt.Published)
            {
                attempt.Published = PublishUpdate(
                    pending.Flow, pending.Candidate, userInitiated: true, notify: false);
            }
        });
        return result;
    }

    /// <summary>Settings' "Check Now": an update that is found opens its
    /// dialog, as on the Mac. A check in the background only notifies.</summary>
    private async Task<UpdateCheckResult> CheckForUpdatesAndShowAsync()
    {
        var result = await CheckForUpdatesAsync(userInitiated: true).ConfigureAwait(true);
        if (result.State == UpdateCheckState.Available)
        {
            // Queued behind the turn that publishes the offer, on the same
            // FIFO dispatcher. Nothing opens while a download is running:
            // there is no pending offer then.
            _ = QueueUpdateUi(() =>
            {
                try
                {
                    _ = _tray?.TryOpenUpdateDialog();
                }
                catch (Exception ex)
                {
                    LogUpdateFailure("update-dialog", ex);
                }
            });
        }

        return result;
    }

    private (UpdateFlow Flow, UpdateCandidate Candidate)? _lastCandidate;

    private async Task<UpdateCheckResult> RunUpdateCheckAsync(
        UpdateCheckAttempt attempt, bool userInitiated)
    {
        _updateProbe.Started(DateTimeOffset.Now);
        var result = await FindUpdateAsync(attempt, userInitiated).ConfigureAwait(false);
        _updateProbe.Finished(result.State, DateTimeOffset.Now);
        return result;
    }

    private async Task<UpdateCheckResult> FindUpdateAsync(
        UpdateCheckAttempt attempt, bool userInitiated)
    {
        try
        {
            var flow = new UpdateFlow();
            var candidate = await flow.CheckForUpdatesAsync().ConfigureAwait(false);
            if (candidate is null)
            {
                DevLog.Write("update-check: none");
                _lastCandidate = null;
                return UpdateCheckResult.UpToDate;
            }

            // Retained so a manual caller that joined this check can re-offer a
            // suppressed version without running a second UpdateFlow.
            _lastCandidate = (flow, candidate);
            _ = QueueUpdateUi(() =>
                attempt.Published = PublishUpdate(
                    flow, candidate, userInitiated, notify: !attempt.ForUser));
            return UpdateCheckResult.Available(candidate.Version);
        }
        catch (UnmanagedInstallException)
        {
            // Not a failure. Caught before the general handler so it is not
            // logged as one and so the user is not sent looking for a network
            // problem that does not exist.
            DevLog.Write("update-check: unmanaged install");
            _lastCandidate = null;
            return UpdateCheckResult.Unmanaged;
        }
        catch (Exception ex)
        {
            LogUpdateFailure("update-check", ex);
            _lastCandidate = null;
            return UpdateCheckResult.FromFailure(ex);
        }
    }

    /// <summary>Where the app decides <b>whether to offer</b> a found update.
    ///
    /// <para>The skip gate belongs here and nowhere else. Putting it in
    /// <see cref="RunUpdateCheckAsync"/> would suppress
    /// <c>UpdateCheckResult.Available</c>, and <c>CheckForUpdatesAsync</c> is
    /// the single entry shared by the startup check and Settings' "Check now" —
    /// so Settings would report "You are up to date." while an update existed,
    /// the exact shape <c>release-notes/windows/v0.2.2.md</c> describes as a
    /// bug. Putting it in <c>TrayService.PublishUpdate</c> would conflate
    /// "skipped" with "already downloading". A skipped version still reports
    /// honestly to a manual check; it is only not <em>offered</em>.</para>
    /// </summary>
    private bool PublishUpdate(
        UpdateFlow flow, UpdateCandidate candidate, bool userInitiated, bool notify)
    {
        try
        {
            var tray = _tray;
            if (tray is null || !tray.CanHandoff)
            {
                return false;
            }

            if (!PendingUpdateAction.ShouldOffer(
                candidate.Version,
                AppSettings.Store.GetString(PendingUpdateAction.SkippedVersionKey),
                userInitiated))
            {
                DevLog.Write($"update-available: v{candidate.Version} skipped by user");
                return false;
            }

            if (!PendingUpdateAction.ShouldPublishOffer(
                candidate.Version,
                tray.PendingUpdateVersion,
                userInitiated))
            {
                return false;
            }

            if (tray.PublishUpdate(
                new UpdateOffer(
                    candidate.Version, candidate.InstalledVersion, candidate.Notes),
                () => StartUpdateDownload(flow, candidate),
                notify))
            {
                DevLog.Write($"update-available: v{candidate.Version}");
                return true;
            }

            return false;
        }
        catch (Exception ex)
        {
            LogUpdateFailure("update-check", ex);
            return false;
        }
    }

    /// <summary>--update-dialog-demo. Publishes a synthetic offer through the
    /// real tray path and opens the dialog on it, so the three buttons act on a
    /// genuine PendingUpdateAction — Later leaves the menu item, Skip removes it
    /// and writes the skip key, Install takes the action — while the action
    /// itself does nothing but log.</summary>
    private static void PublishDemoUpdate(TrayService tray)
    {
        const string notes = """
            # What's new

            **This build is a demo of the update dialog.** Nothing here is real, and *Install Update* only writes a log line. This paragraph is deliberately long enough to wrap, and it is hard-wrapped in the source to exercise the soft-wrap join.
            The second source line of the same paragraph.

            ## Fixed

            - A `RichTextBlock` no longer renders `#39` as a heading
            - Ordered lists render as bullets, with the numbering lost
            - [Links keep their text](https://example.invalid/discarded) and lose the URL

            1. First
            2. Second

            ## Known issues

            **Unsigned.** Windows SmartScreen will warn on first run. Choose
            *More info* → *Run anyway*.

            | Machine | File |
            |---|---|
            | x64 | Setup.exe |
            """;
        try
        {
            // The same gate the real path applies, so a Skip taken in the demo
            // is observable on the next launch: no dialog, no menu item, one
            // log line. Clear tokenbar.update.skippedVersion from settings.json
            // to get the offer back.
            // Background semantics, so a Skip taken in the demo is observable
            // on the next launch the way a real one would be.
            if (!PendingUpdateAction.ShouldOffer(
                "9.9.9",
                AppSettings.Store.GetString(PendingUpdateAction.SkippedVersionKey),
                userInitiated: false))
            {
                DevLog.Write("update-dialog-demo: v9.9.9 skipped by user");
                return;
            }

            if (tray.PublishUpdate(
                new UpdateOffer("9.9.9", "0.0.0", notes),
                RunDemoProgress))
            {
                _ = tray.TryOpenUpdateDialog();
            }
        }
        catch (Exception ex)
        {
            LogUpdateFailure("update-dialog-demo", ex);
        }
    }

    /// <summary>--update-dialog-demo's Install. Walks the progress states with
    /// no download, so the phase copy and the in-place switch can be looked at
    /// on a dev build — the real path needs an installed Velopack build and a
    /// published newer version, which is a fifteen-minute round trip per look.
    ///
    /// <para>Nothing is downloaded, verified or applied; the app does not
    /// quit.</para></summary>
    private static void RunDemoProgress()
    {
        DevLog.Write("update-dialog-demo: install invoked");
        _ = Task.Run(async () =>
        {
            for (var percent = 0; percent <= 100; percent += 10)
            {
                UpdateDialog.Report(UpdateDialogText.Downloading(), percent);
                await Task.Delay(250).ConfigureAwait(false);
            }

            UpdateDialog.Report(UpdateDialogText.Restarting(), null);
            // The real path stays on this phase until the process exits, which
            // in a demo is indistinguishable from a hang. Close instead.
            await Task.Delay(1500).ConfigureAwait(false);
            DevLog.Write("update-dialog-demo: the real path would restart here");
            UpdateDialog.CloseIfOpen();
        });
    }

    private void StartUpdateDownload(UpdateFlow flow, UpdateCandidate candidate)
    {
        try
        {
            _ = Task.Run(() => DownloadUpdateAsync(flow, candidate));
        }
        catch (Exception ex)
        {
            RestoreUpdateAction("update-download");
            LogUpdateFailure("update-download", ex);
        }
    }

    /// <summary>How long "Installing update…" is held on screen before the
    /// hand-off ends this process.
    ///
    /// <para>Not cosmetic padding. The hand-off is queued on the same
    /// dispatcher as the phase switch and tears the process down in the next
    /// callback, so without a pause the text is set and never reaches a frame:
    /// the first real round trip logged the two one millisecond apart, and the
    /// phase was invisible. What follows it is several seconds with no window
    /// at all — this process is gone and Velopack is applying — so this line is
    /// the only account the user gets of that gap, and it has to be seen.</para>
    /// </summary>
    private static readonly TimeSpan RestartingDwell = TimeSpan.FromMilliseconds(900);

    private async Task DownloadUpdateAsync(
        UpdateFlow flow,
        UpdateCandidate candidate)
    {
        DevLog.Write($"update-download: start v{candidate.Version}");
        UpdateDialog.Report(UpdateDialogText.Downloading(), 0);
        try
        {
            await flow.DownloadAndVerifyAsync(
                candidate,
                new Progress<int>(p => UpdateDialog.Report(UpdateDialogText.Downloading(), p)))
                .ConfigureAwait(false);
            DevLog.Write($"update-download: verified v{candidate.Version}");
            // Verification and the nuspec check are already done by the line
            // above; what remains is the hand-off, which ends this process
            // while Velopack applies the update. Nothing this process draws
            // survives that, so the only honest thing it can do is say so
            // before it goes.
            UpdateDialog.Report(UpdateDialogText.Restarting(), null);
            await Task.Delay(RestartingDwell).ConfigureAwait(false);
            if (!QueueUpdateUi(() => HandoffUpdate(flow, candidate)))
            {
                throw new InvalidOperationException();
            }
        }
        catch (Exception ex)
        {
            LogUpdateFailure("update-download", ex);
            _ = QueueUpdateUi(() => RestoreUpdateAction("update-download"));
        }
    }

    private void HandoffUpdate(UpdateFlow flow, UpdateCandidate candidate)
    {
        var tray = _tray;
        if (tray is null || !tray.CanHandoff)
        {
            return;
        }

        try
        {
            var quit = TrayService.QuitApp
                ?? throw new InvalidOperationException();
            DevLog.Write($"update-handoff: start v{candidate.Version}");
            if (flow.TryHandoff(
                candidate,
                () => tray.CanHandoff,
                () =>
                {
                    tray.CompleteUpdateAction();
                    quit();
                }))
            {
                DevLog.Write($"update-handoff: started v{candidate.Version}");
            }
        }
        catch (Exception ex)
        {
            RestoreUpdateAction("update-handoff");
            LogUpdateFailure("update-handoff", ex);
        }
    }

    private void RestoreUpdateAction(string stage)
    {
        try
        {
            _tray?.RestoreUpdateAction();
        }
        catch (Exception ex)
        {
            LogUpdateFailure(stage, ex);
        }
    }

    private bool QueueUpdateUi(Action action) =>
        _flyout?.DispatcherQueue.TryEnqueue(() => action()) == true;

    private static void LogUpdateFailure(string stage, Exception exception)
    {
        var type = exception.GetType().Name;
        if (type.Length > 64)
        {
            type = type[..64];
        }

        DevLog.Write($"{stage}: failed {type}");
    }

    private static (bool Requested, string? Path, string? Error)
        ParseStartupSmokeArguments()
    {
        var args = Environment.GetCommandLineArgs();
        var indexes = args
            .Select((value, index) => (value, index))
            .Where(item => string.Equals(
                item.value, "--startup-smoke", StringComparison.Ordinal))
            .Select(item => item.index)
            .ToList();
        if (indexes.Count == 0)
        {
            return (false, null, null);
        }

        if (indexes.Count != 1)
        {
            return (true, null, "--startup-smoke must appear exactly once");
        }

        var index = indexes[0];
        if (index + 1 >= args.Length)
        {
            return (true, null, "--startup-smoke requires a sentinel path");
        }

        var path = args[index + 1];
        if (string.IsNullOrWhiteSpace(path)
            || path.StartsWith("--", StringComparison.Ordinal))
        {
            return (true, null, "--startup-smoke requires a non-empty sentinel path");
        }

        return (true, path, null);
    }

    private void QueueStartupSmoke()
    {
        if (_flyout is null || _tray is null)
        {
            FailStartupSmoke("startup services were not constructed");
            return;
        }

        if (!_flyout.DispatcherQueue.TryEnqueue(async () =>
            await CompleteStartupSmokeAsync(_startupSmokePath, _startupSmokeError)
                .ConfigureAwait(true)))
        {
            FailStartupSmoke("DispatcherQueue rejected the startup probe");
        }
    }

    private async Task CompleteStartupSmokeAsync(string? path, string? parseError)
    {
        try
        {
            if (parseError is not null)
            {
                throw new InvalidOperationException(parseError);
            }

            if (path is null)
            {
                throw new InvalidOperationException(
                    "--startup-smoke sentinel path is missing");
            }

            // Hard gate: await the single terminal result (bounded by the readiness ceiling).
            await _tray!.AssertTrayReadyAsync().ConfigureAwait(true);

            WriteStartupSmokeSentinel(path);
            Environment.ExitCode = 0;
            DevLog.Write("startup-smoke: success stage=tray-ready");
        }
        catch (Exception ex)
        {
            Environment.ExitCode = 1;
            DevLog.Write($"startup-smoke: FAILED {ex.Message}");
        }
        finally
        {
            // Route shutdown through the existing tray owner so feed/timers,
            // tray resources, and owned GDI handles are released first.
            TrayService.QuitApp?.Invoke();
        }
    }

    private void FailStartupSmoke(string message)
    {
        Environment.ExitCode = 1;
        DevLog.Write($"startup-smoke: FAILED {message}");
        TrayService.QuitApp?.Invoke();
    }

    private static void WriteStartupSmokeSentinel(string path)
    {
        var fullPath = Path.GetFullPath(path);
        if (File.Exists(fullPath) || Directory.Exists(fullPath))
        {
            throw new IOException($"sentinel path already exists: {path}");
        }

        var parent = Path.GetDirectoryName(fullPath);
        if (string.IsNullOrEmpty(parent) || !Directory.Exists(parent))
        {
            throw new DirectoryNotFoundException(
                $"sentinel parent directory does not exist: {path}");
        }

        var version = typeof(App).Assembly
            .GetCustomAttribute<AssemblyInformationalVersionAttribute>()
            ?.InformationalVersion;
        if (string.IsNullOrEmpty(version))
        {
            throw new InvalidOperationException(
                "assembly informational version is missing");
        }

        var sentinel = new StartupSmokeSentinel(
            Environment.ProcessId,
            version,
            RuntimeInformation.ProcessArchitecture.ToString(),
            "tray-ready");
        var options = new JsonSerializerOptions
        {
            PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
            WriteIndented = true,
        };

        // Serialize and flush beside the destination, then atomically rename
        // without overwrite. A verifier can therefore treat appearance of the
        // final path as a complete record, while a racing existing destination
        // remains a hard failure.
        var tempPath = Path.Combine(
            parent,
            $".{Path.GetFileName(fullPath)}.{Environment.ProcessId}.{Guid.NewGuid():N}.tmp");
        try
        {
            using (var stream = new FileStream(
                tempPath,
                FileMode.CreateNew,
                FileAccess.Write,
                FileShare.None,
                bufferSize: 4096,
                options: FileOptions.WriteThrough))
            {
                JsonSerializer.Serialize(stream, sentinel, options);
                stream.Flush(flushToDisk: true);
            }

            File.Move(tempPath, fullPath, overwrite: false);
        }
        finally
        {
            if (File.Exists(tempPath))
            {
                File.Delete(tempPath);
            }
        }
    }

    private sealed record StartupSmokeSentinel(
        int Pid,
        string InformationalVersion,
        string ProcessArchitecture,
        string Stage);

    private void OnUnhandledException(
        object sender, Microsoft.UI.Xaml.UnhandledExceptionEventArgs e)
    {
        DevLog.Write($"UNHANDLED: {e.Message}\n{e.Exception}");

        // Keep the tray alive for steady-state faults (a stray render / hover /
        // animation throw); let startup faults surface by leaving them unhandled.
        if (_started)
        {
            e.Handled = true;
        }
    }

    /// <summary>Wires the captured Antigravity accounts. Their settings live
    /// in the non-roaming local store (slice W item 13), opened here first:
    /// on the first launch of this build on a PC it moves the roaming values
    /// this PC's Credential Manager backs (one probe per account on the
    /// thread pool, bounded by AntigravityLocalSettings.ProbeTimeout), before
    /// AntigravityAutoCapture is constructed and before any fetch can run.
    /// The only other native call here is the multi-account switch push at
    /// the end (an atomic store in the core, no I/O): the shared quota fetch
    /// installs the stored list before its first call (AntigravityFetch).</summary>
    private static void StartAntigravityAccounts()
    {
        var store = Core.AntigravityLocalSettings.Open(
            Core.AntigravityLocalSettings.DefaultPath,
            AppSettings.Store,
            Interop.TbCore.AntigravityAccountPresence,
            DevLog.Write);
        AppSettings.Antigravity = store;
        var installer = new Core.AntigravityAccountsInstaller(
            () => Core.AntigravityAccounts.PayloadJson(Core.AntigravityAccounts.Load(store)),
            Interop.TbCore.SetAntigravityAccounts,
            DevLog.Write);
        Core.AntigravityAccounts.Installer = installer;
        Core.AntigravityAutoCapture.Shared = new Core.AntigravityAutoCapture(
            new Core.AntigravityAutoCapture.Io(
                Interop.TbCore.AntigravityLoginMarker,
                Interop.TbCore.AntigravityAutoCapture,
                Interop.TbCore.AntigravityCapture,
                Interop.TbCore.AntigravityRemove,
                installer.Install),
            store,
            DevLog.Write);
        Core.AccountLabel.AntigravityLabel = key => Core.AntigravityAccounts.Label(store, key);
        Core.AccountLabel.AntigravityOrdinal = key => Core.AntigravityAccounts.Ordinal(store, key);
        // A change that lands while the shared fetch is in flight (the capture
        // PrepareForFetch started finishing during that same fetch) owes one
        // more fetch; the consumers' own refresh would be dropped by their
        // in-flight guard.
        Core.AntigravityAccounts.Changed += Core.AgentUsageFetchCoordinator.Shared.RequestFollowUp;
        // macOS #605: the core starts with captured accounts (Tier 3) off; the
        // stored choice goes in synchronously here, before the graph
        // coordinator and the tray exist, so before the first quota poll.
        Core.AntigravityGate.CapturedAccounts.Apply(
            store, Interop.TbCore.SetAntigravityCapturedAccountsEnabled, DevLog.Write);
    }

    /// <summary>The Cursor quota switch (macOS #602). After
    /// StartAntigravityAccounts, whose machine-bound store holds it (R4), and
    /// synchronously here, before the graph coordinator and the tray exist,
    /// so before the first quota poll: the e-mail label resolver, then the
    /// push (on only in a user run with the stored choice on, R3). An atomic
    /// store in the core; no I/O.</summary>
    private static void StartCursorQuota()
    {
        var store = AppSettings.Antigravity;
        Core.CursorQuotaGate.Store = store;
        Core.AccountLabel.CursorEmail = key => Core.CursorAccountEmails.Email(store, key);
        Core.CursorQuotaGate.ApplyAtLaunch(
            store, Environment.GetCommandLineArgs(), Interop.TbCore.SetCursorQuota, DevLog.Write);
    }

    /// <summary>Cursor desktop sync. The core switch is in-memory and starts
    /// off, so the stored preference is re-applied here and the 30-minute
    /// schedule starts if the one-time notice was answered. In a non-user run
    /// the controller holds no native calls (its constructor), so nothing below
    /// reaches the core; <c>--dump-tray-icons</c> returns in Program.Main
    /// before this, and TokenBar.Smoke never constructs a controller.</summary>
    private static void StartCursorSync()
    {
        // An accepted configuration push changes what sharing scans
        // (macOS CursorSync.swift :144); a refused one throws before this.
        var io = Core.CursorSyncController.Native with
        {
            SetConfig = json =>
            {
                var config = Interop.TbCore.SetCursorSync(json);
                RemoteAgentLifecycle.Shared?.InputsChanged();
                return config;
            },
        };
        var controller = new Core.CursorSyncController(
            io,
            AppSettings.Store,
            Environment.GetCommandLineArgs(),
            DevLog.Write);
        Core.CursorSyncController.Shared = controller;
        controller.Reconfigure(refresh: false);
        _ = controller.ProbeCursorPresent();
    }

    /// <summary>Starts the embedded remote-usage agent on the thread pool
    /// (<see cref="RemoteAgentLifecycle"/>); a failure is logged as its class
    /// string only. Owner-input pushes restart it through
    /// <see cref="RemoteAgentLifecycle.InputsChanged"/>; TrayService.QuitApp
    /// stops it with a bound.</summary>
    private static void StartRemoteAgent()
    {
        // Never in a test run (startup smoke, icon dump, 3D harnesses): it
        // would bind the listener and answer linked devices from a test
        // process. Shared stays null, so QuitApp has nothing to stop.
        if (!OnboardingSetup.IsUserRuntime(Environment.GetCommandLineArgs()))
        {
            return;
        }

        var agent = new RemoteAgentLifecycle(
            Interop.TbCore.RemoteStart, Interop.TbCore.RemoteStop, DevLog.Write);
        RemoteAgentLifecycle.Shared = agent;
        agent.Launch(Core.ClaudeExtraRoots.AwaitLaunch);
    }

    private static void StartClaudeExtraRoots()
    {
        var store = AppSettings.Store;
        Core.ClaudeExtraRoots.Log = DevLog.Write;
        Core.ClaudeRootsPusher pusher = null!;
        pusher = new Core.ClaudeRootsPusher(
            () => Core.ClaudeExtraRoots.Load(store),
            Interop.TbCore.SetClaudeConfigDirs,
            // One full-replace registry: Claude's roots travel with the Pi and
            // DSH folders (macOS ExtraScanRoots).
            roots => Interop.TbCore.SetExtraScanPaths(Core.ExtraScanRoots.Payload(roots, pusher.Folders)),
            DevLog.Write)
        {
            LoadFolders = () => Core.ExtraScanRoots.Load(store),
        };
        Core.ClaudeExtraRoots.Shared = pusher;
        // A push that reached both setters changed what sharing scans
        // (macOS ClaudeExtraRoots.swift :588).
        pusher.Pushed += _ => RemoteAgentLifecycle.Shared?.InputsChanged();
        if (Core.ClaudeExtraRoots.Load(store).Count > 0 || Core.ExtraScanRoots.Load(store).Any)
        {
            Core.ClaudeExtraRoots.StartLaunch(pusher);
        }

        store.Changed += key =>
        {
            if (key is Core.ClaudeExtraRoots.Key or Core.ExtraScanRoots.PiKey or Core.ExtraScanRoots.DshKey)
            {
                _ = pusher.Request();
            }
        };
    }
}
