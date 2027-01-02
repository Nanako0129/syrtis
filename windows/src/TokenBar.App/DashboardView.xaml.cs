using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using TokenBar.Core;
using TokenBar.Interop;
using Windows.UI;
// TokenBar.Core.Grid (the contribution-grid builder) collides with the XAML
// Grid — same clash the macOS port hit with SwiftUI's GridLayout.
using Grid = Microsoft.UI.Xaml.Controls.Grid;

namespace TokenBar.App;

/// <summary>
/// The dashboard shell: global header, lens switch, and the seven lenses of
/// the macOS AppView router, each built in code from the current snapshot.
/// </summary>
public sealed partial class DashboardView : UserControl
{
    private DashboardModel.Snapshot? _snapshot;

    /// <summary>A content rebuild was asked for while a limits card was being
    /// dragged (<see cref="LimitsDrag.InProgress"/>); it runs when the drag
    /// ends.</summary>
    private bool _renderHeldForDrag;
    private DashboardModel? _model;
    private AppView _view = AppView.Overview;
    private readonly Dictionary<AppView, Button> _tabs = [];
    private IReadOnlyList<string> _displayClients = [];
    private IReadOnlyList<string> _presentTabs = []; // every tab, hidden ones too
    private IReadOnlyList<string> _selectedClients = [];
    private HashSet<string> _selectedSet = new(StringComparer.Ordinal);
    private UsageStats? _selectedStats;

    // The client slice the usage surfaces being built read: this PC's selection
    // above, or the device overlay's own slice while WithFrame builds an
    // overlay lens (DashboardView.Devices.cs). The _selected* fields stay this
    // PC's; header, quota and trace read them directly.
    private IReadOnlyList<string> SliceClients => _frame?.Clients ?? _selectedClients;
    private HashSet<string> SliceSet => _frame?.Set ?? _selectedSet;
    private UsageStats? SliceStats => _frame is { } frame ? frame.Stats : _selectedStats;

    // One model, one colour: an overlay lens colours with the overlay's own map
    // when it has one (Models, Stats, Overview's combined cards), else this PC's.
    private ModelColorMap SliceColors(DashboardModel.Snapshot snapshot) =>
        _frame?.Colors ?? new ModelColorMap(snapshot.Models, snapshot.ModelsRankByCost);
    private string _activeClientTab = ClientRegistry.OverviewTab;
    private string _clientTabsSignature = "";
    private string? _expandedDay; // Daily drill-down state
    private string? _expandedMonth; // Monthly drill-down state
    private string? _openProject; // Projects drill-down state
    private bool _allProjects;
    private readonly KeptFocus<FocusState> _keptFocus = new(); // see KeepsFocus
    private HourlyMode _hourlyMode =
        HourlyLens.ParseMode(AppSettings.Store.GetString(HourlyLens.ModeKey));
    private int _hourlyWindow = HourlyLens.TimelineInitial; // Timeline rows shown
    private bool _modelsExpanded; // Overview Models card; not persisted (macOS @State)
    // Chart toggles, persisted with the macOS rawValue strings.
    private StackBy _chartStackBy =
        AppSettings.Store.GetString("tokenbar.chart.stackBy") == "agent"
            ? StackBy.Agent : StackBy.Model;
    private ChartMetric _chartMetric =
        AppSettings.Store.GetString("tokenbar.chart.metric") == "cost"
            ? ChartMetric.Cost : ChartMetric.Tokens;
    private ChartView _chartView =
        ChartViews.Parse(AppSettings.Store.GetString(ChartViews.Key, "2d"));
    // Ctrl-held number hints on the tab row (macOS cmdHeld/cmdHintTask).
    private readonly CtrlHintGate _hintGate = new();
    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _hintTimer;
    // The heatmap's horizontal scroller while it is on screen, so the wheel
    // router can scroll it like the tab rows; null otherwise.
    private ScrollViewer? _heatmapScroll;

    /// <summary>The heatmap is rebuilt on every snapshot (about every 10 s), so
    /// its horizontal position is kept here and restored, and it is re-anchored
    /// to the most recent column only when the year or cutoff day changes, as
    /// macOS does (ContributionHeatmap.swift:413-415).</summary>
    private string? _heatmapAnchor;
    private double? _heatmapOffset;

    public DashboardView()
    {
        InitializeComponent();
        // The wordmark reads Σύρτις; a screen reader names the product.
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(ProductTitle, ProductIdentity.Name);
        SetLiveRate(0);
        // Hover tooltips stay inside the cards' scroll area, so none sits
        // under the header or the footer (macOS popoverScrollViewport).
        Loaded += (_, _) =>
        {
            if (XamlRoot is { } root)
            {
                HoverTip.RegisterViewport(root, () => HoverTip.BoundsInRoot(CardsScroll));
            }
        };
        // WinUI otherwise synthesizes a tooltip containing "Esc" for the
        // dashboard-wide Escape accelerator whenever the pointer rests over
        // the graph. The accelerator remains active; only its automatic
        // tooltip chrome is suppressed.
        KeyboardAcceleratorPlacementMode =
            Microsoft.UI.Xaml.Input.KeyboardAcceleratorPlacementMode.Hidden;

        foreach (var view in Enum.GetValues<AppView>())
        {
            var button = new Button
            {
                // AppViews.Label, not view.ToString(): the settings page already
                // routes through it, and the enum name alone renders English.
                Content = AppViews.Label(view),
                FontSize = 11,
                Padding = new Thickness(8, 4, 8, 4),
                Background = new SolidColorBrush(Colors.Transparent),
                BorderThickness = new Thickness(0),
            };
            button.Click += (_, _) => SwitchTo(view);
            _tabs[view] = button;
            TabsPanel.Children.Add(button);
        }

        ApplyLensVisibility();
        UpdateTabChrome();

        AddHandler(
            PointerWheelChangedEvent,
            new Microsoft.UI.Xaml.Input.PointerEventHandler(OnWheel),
            handledEventsToo: true);

        // XAML attribute values cannot call Localized(), and adding x:Uid/PRI
        // resources for five strings would mean shipping a second translation
        // system beside the JSON table. They are assigned here instead, at
        // construction, before the control is ever measured.
        TodayCaption.Text = "today".Localized();
        TotalCaption.Text = "total".Localized();
        RateCaption.Text = "tok/min".Localized();
        YearButton.Content = "All".Localized();
        QuitButton.Content = "Quit".Localized();

        InitDeviceMenu();

        RefreshButton.Click += (_, _) => TryRefresh();
        HoverTip.Attach(RefreshButton, () => RefreshTip.Text(_model?.Current?.RestoredAt, DateTimeOffset.Now));

        SettingsButton.Click += (_, _) => TrayService.OpenSettings?.Invoke();
        HoverTip.Attach(SettingsButton, () => "Settings".Localized());
        QuitButton.Click += (_, _) => TrayService.QuitApp?.Invoke();

        // Limits/trace settings re-render the open flyout live (the macOS
        // panel's right-column preview equivalent is the flyout itself).
        LimitsDrag.Finished += () =>
        {
            // Queued, not inline: Finished fires inside the grip's own pointer
            // handler, and rebuilding the panel there would detach the
            // element whose handler is still running.
            if (_renderHeldForDrag)
            {
                _renderHeldForDrag = false;
                _ = DispatcherQueue.TryEnqueue(() => RenderContent(animated: false));
            }
        };

        // The Cursor sync notice card: its visibility depends on the presence
        // probe, which answers off the UI thread after launch (the Overview may
        // already be drawn), and on the stored answer, which Settings can give.
        // Re-render only when that visibility flips, not on every sync tick.
        if (CursorSyncController.Shared is { } cursorSync)
        {
            // Start from the real visibility: the probe and the launch push may
            // already have answered before this subscription exists.
            var noticeShown = CursorSync.NoticeVisible(
                AppSettings.Store, Environment.GetCommandLineArgs(), () => cursorSync.CursorPresent);
            cursorSync.StateChanged += () => DispatcherQueue.TryEnqueue(() =>
            {
                var visible = CursorSync.NoticeVisible(
                    AppSettings.Store, Environment.GetCommandLineArgs(), () => cursorSync.CursorPresent);
                if (visible != noticeShown)
                {
                    noticeShown = visible;
                    RenderContent(animated: false);
                }
            });
        }

        AppSettings.Store.Changed += key =>
        {
            if (key is ClientRegistry.TabHiddenKey or ClientRegistry.TabOrderKey)
            {
                _ = DispatcherQueue.TryEnqueue(() => RefreshSelection(animated: false));
            }
            else if (key == AppViews.HiddenKey)
            {
                _ = DispatcherQueue.TryEnqueue(ApplyLensVisibility);
            }
            else if (key == GrokBotConsent.StorageKey)
            {
                // The card's buttons and the Settings switch both land here,
                // after the core took the answer. The refetch is not asked for
                // here: a changed grant signals QuotaEpoch (GrokBotConsent),
                // which wakes both quota pollers. Either answer re-renders the
                // card.
                _ = DispatcherQueue.TryEnqueue(() =>
                {
                    if (AppSettings.GrokBotConsent.Stored == true)
                    {
                        // A yes from the Settings switch keeps the last
                        // consent card drawn (Declined stays one line), or
                        // the one line if none was; after the card's own
                        // Allow this is a no-op.
                        _grokBotWaiting.GrantedElsewhere();
                    }

                    RenderContent(animated: false);
                });
            }
            else if (key.StartsWith("tokenbar.limits.", StringComparison.Ordinal)
                || key == "tokenbar.trace.detailed"
                || key == OverviewCards.HiddenKey
                || key.StartsWith("tokenbar.usage.attribution.", StringComparison.Ordinal))
            {
                _ = DispatcherQueue.TryEnqueue(() => RenderContent(animated: false));
            }
        };

        // In-flyout shortcuts, the macOS ⌘ set on Ctrl: Esc/Ctrl+W close,
        // Ctrl+R refresh, Ctrl+, settings, Ctrl+Q quit, Ctrl+G chart view,
        // Ctrl+1..9 select tab, Ctrl+[ / Ctrl+] previous/next tab. "Tab" is
        // the client tab row (Overview first), as on macOS — not the lenses.
        // Esc yields to an open transient (the year menu): light-dismiss
        // should collapse the popup, not slide the whole flyout away.
        var escape = new Microsoft.UI.Xaml.Input.KeyboardAccelerator
        {
            Key = Windows.System.VirtualKey.Escape,
        };
        escape.Invoked += (_, e) =>
        {
            // Yield only to a REAL transient (the year MenuFlyout). The HoverTip
            // tooltip is also an open popup for this XamlRoot but must not
            // swallow Esc, or Esc silently fails to close the flyout whenever a
            // tooltip happens to be showing.
            if (Microsoft.UI.Xaml.Media.VisualTreeHelper
                .GetOpenPopupsForXamlRoot(XamlRoot).Any(p => !HoverTip.IsHoverPopup(p)))
            {
                return; // unhandled: the real popup takes it
            }

            HideRequested?.Invoke();
            e.Handled = true;
        };
        KeyboardAccelerators.Add(escape);
        AddAccel(Windows.System.VirtualKey.W, Windows.System.VirtualKeyModifiers.Control,
            () => HideRequested?.Invoke());
        // Same busy condition as the visible control: the shortcut cannot
        // start a refresh the disabled button would refuse (macOS ⌘R guard).
        AddAccel(Windows.System.VirtualKey.R, Windows.System.VirtualKeyModifiers.Control,
            TryRefresh);
        AddAccel(Windows.System.VirtualKey.G, Windows.System.VirtualKeyModifiers.Control,
            ToggleChartView);
        AddAccel(Windows.System.VirtualKey.Q, Windows.System.VirtualKeyModifiers.Control,
            () => TrayService.QuitApp?.Invoke());
        for (var n = 1; n <= TabShortcuts.MaxNumbered; n++)
        {
            var number = n;
            AddAccel(Windows.System.VirtualKey.Number1 + (number - 1),
                Windows.System.VirtualKeyModifiers.Control, () => SelectTabByNumber(number));
        }

        // WinRT's VirtualKey enum has no OEM members, so casting VK_OEM_4 /
        // VK_OEM_6 / VK_OEM_COMMA into it hands KeyboardAccelerator a value it
        // never matches — which is exactly why the numeric accelerators worked (Number1 is a
        // real member) while Ctrl+[ , Ctrl+] and Ctrl+, silently did nothing.
        // KeyDown carries the raw Win32 virtual-key code, so compare the
        // underlying integer instead. handledEventsToo keeps this working even
        // if a child control has already marked the event handled.
        AddHandler(
            KeyDownEvent,
            new Microsoft.UI.Xaml.Input.KeyEventHandler(OnOemShortcut),
            handledEventsToo: true);
        // Ctrl held alone for 400 ms shows the number hints; any release or
        // extra modifier hides them (macOS handleFlagsChanged).
        AddHandler(
            KeyDownEvent,
            new Microsoft.UI.Xaml.Input.KeyEventHandler((_, _) => UpdateHints(CtrlHeldAlone())),
            handledEventsToo: true);
        AddHandler(
            KeyUpEvent,
            new Microsoft.UI.Xaml.Input.KeyEventHandler((_, _) => UpdateHints(CtrlHeldAlone())),
            handledEventsToo: true);

        ActualThemeChanged += (_, _) =>
        {
            UpdateGraph3DData(_snapshot);
            // The heatmap's empty-day fill is chosen for the theme when it is
            // built; without a rebuild those cells stay the other theme's
            // colour and nearly vanish until the next snapshot.
            if (_chartView == ChartView.Heatmap && _snapshot is not null)
            {
                RenderContent(animated: false);
            }
        };
    }

    /// <summary>The flyout owns hiding (Esc/Ctrl+W land here).</summary>
    public event Action? HideRequested;

    // ── 3D contribution graph ────────────────────────────────────────────

    private Graph3DPanel? _graph3d;
    private Border? _graph3dContentHost;
    private bool _graph3dDevMode;
    private bool _flyoutVisible;

    /// <summary>Mount the 3D contribution-graph panel and reveal its host.
    /// Dev-only Gate 0 path used by --graph3d / --soak3d. The normal product
    /// path mounts the same panel inside the Token Usage card.</summary>
    public void EnableGraph3D()
    {
        if (_graph3dDevMode)
        {
            return;
        }

        _graph3dDevMode = true;
        var panel = EnsureGraph3D();
        DetachGraph3DContentHost();
        _graph3d = panel;
        Graph3DHost.Child = _graph3d;
        Graph3DHost.Visibility = Visibility.Visible;
        UpdateGraph3DData(_snapshot);
        SyncGraph3DActivity();
    }

    /// <summary>Flyout show/hide hooks — the renderer holds no GPU resources
    /// while the flyout is away.</summary>
    public void OnFlyoutShown()
    {
        _flyoutVisible = true;
        SyncGraph3DActivity();
        SetLiveRate(_ledRate); // the render just before ran while still hidden
        // The peer list is read on every open, next to the first ensure.
        _sync?.Opened();
        SyncOverlay();
        UpdateDeviceMenu();
        UpdateRateCaption();
    }

    public void OnFlyoutHidden()
    {
        _flyoutVisible = false;
        _sync?.Closed();
        DeviceButton.Flyout?.Hide();
        LimitsDrag.CancelActive();
        _ledTimer?.Stop(); // Hide() does not unload, so Unloaded never fires
        _graph3d?.Release();
        UpdateHints(false); // a Ctrl release while hidden is never seen
    }

    private Graph3DPanel EnsureGraph3D() => _graph3d ??= new Graph3DPanel();

    private bool Graph3DShouldBeActive =>
        _graph3dDevMode || (_chartView == ChartView.ThreeD
            && _view is AppView.Overview or AppView.Stats);

    private void SyncGraph3DActivity()
    {
        if (_flyoutVisible && Graph3DShouldBeActive)
        {
            EnsureGraph3D().Activate();
        }
        else
        {
            _graph3d?.Release();
        }
    }

    private void UpdateGraph3DData(DashboardModel.Snapshot? snapshot)
    {
        if (snapshot is null || _graph3d is null)
        {
            return;
        }

        // An overlay chart on screen owns the panel: its own frame, not this
        // PC's snapshot (a theme change or a local render must not put this
        // PC's days back into a combined chart).
        if (_threeDFrame is { } frame)
        {
            var panel = _graph3d;
            _ = WithFrame(frame, () =>
            {
                panel.SetData(
                    CurrentGrid(frame.Snapshot),
                    ActualTheme == ElementTheme.Dark,
                    frame.Snapshot.CostAuthoritative);
                return 0;
            });
            return;
        }

        _graph3d.SetData(
            CurrentGrid(snapshot),
            ActualTheme == ElementTheme.Dark,
            snapshot.CostAuthoritative);
    }

    private void DetachGraph3DContentHost()
    {
        if (_graph3dContentHost is not null
            && ReferenceEquals(_graph3dContentHost.Child, _graph3d))
        {
            _graph3dContentHost.Child = null;
        }

        _graph3dContentHost = null;
    }

    private string GridYear => _model?.Year ?? Format.TodayKey()[..4];

    /// <summary>The year grid for the selected clients. The 3D graph and the
    /// flat heatmap both read it, so they cannot show different data.</summary>
    private TokenBar.Core.GridLayout CurrentGrid(DashboardModel.Snapshot snapshot)
    {
        var stats = SliceStats ?? new UsageStats(snapshot.Graph, SliceSet);
        return TokenBar.Core.Grid.Build(GridYear, stats.PerDayMap);
    }

    private void ToggleChartView() => SetChartView(_chartView.Next());

    private void SetChartView(ChartView view)
    {
        if (_chartView == view)
        {
            return;
        }

        var started = System.Diagnostics.Stopwatch.GetTimestamp();
        _chartView = view;
        AppSettings.Store.SetString(ChartViews.Key, view.Raw());
        RenderContent(animated: false);
        SyncGraph3DActivity();
        var elapsed = System.Diagnostics.Stopwatch.GetElapsedTime(started).TotalMilliseconds;
        DevLog.Write($"graph3d: toggle view={view.Raw()} "
            + $"elapsed={elapsed:F1}ms");
    }

    private void SelectTabByNumber(int number)
    {
        // Before the first snapshot the tab row is empty, so every target would
        // resolve to Overview and overwrite the saved tab with nothing visible.
        if (_snapshot is null)
        {
            return;
        }

        if (TabShortcuts.Target(TabShortcuts.Tabs(_displayClients), number) is { } id)
        {
            SelectClientTab(id);
        }
    }

    private void StepTab(int step)
    {
        if (_snapshot is null)
        {
            return; // same reason as SelectTabByNumber
        }

        SelectClientTab(TabShortcuts.Step(
            TabShortcuts.Tabs(_displayClients), _activeClientTab, step));
    }

    private static bool IsKeyDown(Windows.System.VirtualKey key) =>
        Microsoft.UI.Input.InputKeyboardSource.GetKeyStateForCurrentThread(key)
            .HasFlag(Windows.UI.Core.CoreVirtualKeyStates.Down);

    private static bool CtrlHeldAlone() =>
        IsKeyDown(Windows.System.VirtualKey.Control)
        && !IsKeyDown(Windows.System.VirtualKey.Shift)
        && !IsKeyDown(Windows.System.VirtualKey.Menu)
        && !IsKeyDown(Windows.System.VirtualKey.LeftWindows)
        && !IsKeyDown(Windows.System.VirtualKey.RightWindows);

    private void UpdateHints(bool ctrlAlone)
    {
        // A hidden flyout never shows hints: Ctrl+W hides it synchronously and
        // a KeyDown for the same press may still arrive with Ctrl held, which
        // would start the timer behind a window whose KeyUp never comes back.
        switch (_hintGate.Update(ctrlAlone && _flyoutVisible))
        {
            case HintStep.StartTimer:
                if (_hintTimer is null)
                {
                    _hintTimer = DispatcherQueue.CreateTimer();
                    _hintTimer.Interval = TimeSpan.FromMilliseconds(TabShortcuts.HintDelayMs);
                    _hintTimer.IsRepeating = false;
                    _hintTimer.Tick += (_, _) =>
                    {
                        if (!_flyoutVisible)
                        {
                            _hintGate.Update(ctrlAlone: false);
                            return;
                        }

                        _hintGate.Fire();
                        UpdateClientTabs();
                    };
                }

                _hintTimer.Start();
                break;
            case HintStep.CancelAndHide:
                _hintTimer?.Stop();
                UpdateClientTabs(); // no-op unless the hints were showing
                break;
        }
    }

    /// <summary>Ctrl shortcuts whose key has no VirtualKey member: [ and ]
    /// step the tab row, comma opens Settings. Kept as raw virtual-key codes
    /// rather than characters, so the binding follows the physical key the
    /// same way the accelerator-based shortcuts do.</summary>
    private void OnOemShortcut(object sender, Microsoft.UI.Xaml.Input.KeyRoutedEventArgs e)
    {
        const int VkOem4 = 0xDB;  // [
        const int VkOem6 = 0xDD;  // ]
        const int VkOemComma = 0xBC;

        var ctrl = Microsoft.UI.Input.InputKeyboardSource
            .GetKeyStateForCurrentThread(Windows.System.VirtualKey.Control)
            .HasFlag(Windows.UI.Core.CoreVirtualKeyStates.Down);
        if (!ctrl)
        {
            return;
        }

        switch ((int)e.Key)
        {
            case VkOem4:
                StepTab(-1);
                break;
            case VkOem6:
                StepTab(1);
                break;
            case VkOemComma:
                TrayService.OpenSettings?.Invoke();
                break;
            default:
                return;
        }

        e.Handled = true;
        DevLog.Write($"oem shortcut: key=0x{(int)e.Key:X2}");
    }

    private void AddAccel(
        Windows.System.VirtualKey key, Windows.System.VirtualKeyModifiers mods,
        Action action)
    {
        var accel = new Microsoft.UI.Xaml.Input.KeyboardAccelerator
        {
            Key = key,
            Modifiers = mods,
        };
        accel.Invoked += (_, e) =>
        {
            action();
            e.Handled = true;
        };
        KeyboardAccelerators.Add(accel);
    }

    /// <summary>Push the hidden-lens set into the tab row. Buttons are built
    /// once in the constructor, so this toggles Visibility rather than
    /// rebuilding, and then re-runs the current selection through SwitchTo —
    /// whose Effective() guard moves us off a lens that was just hidden.
    /// Hiding the lens you are looking at must not leave it on screen with no
    /// tab to return to.</summary>
    private void ApplyLensVisibility()
    {
        var visible = AppViews.Visible(AppSettings.Store);
        // Nine Chinese labels need 15 DIP more than the 400 DIP window has.
        var side = visible.Count > 8 ? 6 : 8;
        foreach (var (view, button) in _tabs)
        {
            button.Padding = new Thickness(side, 4, side, 4);
            button.Visibility = visible.Contains(view)
                ? Visibility.Visible
                : Visibility.Collapsed;
        }

        SwitchTo(_view);
    }

    /// <summary>Button and Ctrl+R. Refused while a request runs, but not
    /// for "nothing loaded yet": when a first load failed with no snapshot,
    /// a manual retry must stay possible (macOS refreshDisabled has no
    /// loading term either).</summary>
    private void TryRefresh()
    {
        if (_model is null
            || RefreshTip.Busy(loading: false, _model.Refreshing, _model.GraphInFlight))
        {
            return;
        }

        _model.RefreshForce();
        // The other devices are asked too, never waited for.
        _overlay?.ManualRefresh();
        UpdateRefreshControl(loading: _model.Current is null);
    }

    /// <summary>One control (macOS refreshButton): a spinner, disabled, while
    /// any graph request or the initial load runs; otherwise the glyph,
    /// tinted when restored data is on screen and its refresh failed.</summary>
    private void UpdateRefreshControl(bool loading = false)
    {
        var localBusy = RefreshTip.Busy(
            loading, _model?.Refreshing == true, _model?.GraphInFlight == true);
        // A local refresh hides and disables the button; the overlay's
        // fetch alone only spins it (the glyph hides under the spinner and the
        // button stays clickable).
        var (spinning, enabled) = DashboardDeviceLens.RefreshControl(localBusy, _overlay?.Fetching == true);
        // Not Collapsed: that would take the keyboard focus from it at every refresh.
        RefreshButton.Opacity = localBusy ? 0 : 1;
        RefreshButton.IsEnabled = enabled;
        RefreshGlyph.Opacity = spinning ? 0 : RefreshGlyphOpacity;
        RefreshSpinner.Visibility = spinning ? Visibility.Visible : Visibility.Collapsed;
        RefreshSpinner.IsActive = spinning;
        var current = _model?.Current;
        if (RefreshTip.ShowsStaleRestore(current?.RestoredAt, current?.RestoreFailed == true))
        {
            RefreshGlyph.Foreground = StaleRestoreBrush;
        }
        else
        {
            // Back to the inherited button foreground, as before this state
            // existed (and correct across a theme switch).
            RefreshGlyph.ClearValue(IconElement.ForegroundProperty);
        }
    }

    private const double RefreshGlyphOpacity = 0.75; // the XAML's own value

    /// <summary>macOS tints the glyph orange in this state; one brush, made
    /// once.</summary>
    private static readonly SolidColorBrush StaleRestoreBrush =
        new(Microsoft.UI.Colors.Orange);

    /// <summary>The model powers lazy lens loading, told which lens is
    /// active here and then by <see cref="SwitchTo"/>. Here because SwitchTo
    /// returns early for the lens already showing, and Overview is that lens
    /// at launch, so without this the model never learns Overview's lazy
    /// lanes (its quota history) until the user leaves and comes back. Cheap
    /// before the first selection: the lazy fetch returns until one exists,
    /// and the selection and every graph publication request it again.</summary>
    public void Bind(DashboardModel model)
    {
        _model = model;
        // The 30 s usage tick re-reads the peer list while the flyout is open.
        model.SlowTicked += () => _sync?.SlowTick();
        model.SetActiveView(_view);
    }

    /// <summary>Persist a requested client tab. The next selection pass validates
    /// it against the visible clients before any usage surface renders.</summary>
    public void SelectClientTab(string? clientId)
    {
        var requested = string.IsNullOrWhiteSpace(clientId)
            ? ClientRegistry.OverviewTab
            : ClientRegistry.CanonicalClient(clientId.Trim());
        AppSettings.Store.SetString(ClientRegistry.ActiveTabKey, requested);
        RefreshSelection(animated: false);
    }

    public void SwitchTo(AppView view)
    {
        // One guard for every caller, so a hidden lens (a stale selection, a
        // programmatic request) can never be shown with no tab to leave it by.
        view = AppViews.Effective(view, AppSettings.Store);
        if (_view == view)
        {
            return;
        }

        _view = view;
        _model?.SetActiveView(view);
        SyncOverlay();
        UpdateDeviceMenu();

        UpdateTabChrome();
        RenderContent(animated: true);
    }

    public void Render(DashboardModel.Snapshot? snapshot)
    {
        _snapshot = snapshot;
        UpdateRefreshControl(loading: snapshot is null);
        if (snapshot is null)
        {
            RenderLoadingState();
            return;
        }

        // Once per payload, whichever card is on screen (GrokBotConsent.WaitingState.Observe).
        _grokBotWaiting.Observe(snapshot.Quota);
        snapshot = ApplyClientSelection(snapshot);
        RenderHeader(snapshot);
        UpdateYearPicker();
        SyncOverlay();
        UpdateDeviceMenu();
        UpdateGraph3DData(snapshot);
        RenderContent(animated: false);
    }

    private void RenderLoadingState()
    {
        // Clears the content directly, past RenderContent's drag hold.
        LimitsDrag.CancelActive();
        TodayValue.Text = "—";
        TotalValue.Text = "—";
        RateValue.Text = "—";
        SetLiveRate(0);
        CostLine.Text = CostSurfaceProjection.Checking;
        FooterText.Text = "loading usage…".Localized();
        UpdateYearPicker();

        _displayClients = [];
        _selectedClients = [];
        _selectedSet = new HashSet<string>(StringComparer.Ordinal);
        _selectedStats = null;
        _activeClientTab = ClientRegistry.OverviewTab;
        _clientTabsSignature = "";
        ClientTabsPanel.Children.Clear();

        DetachGraph3DContentHost();
        _heatmapScroll = null;
        ContentHost.Content = null;
        if (!_graph3dDevMode)
        {
            _graph3d?.Release();
        }
    }

    private void RefreshSelection(bool animated)
    {
        if (_snapshot is not { } snapshot)
        {
            return;
        }

        snapshot = ApplyClientSelection(snapshot);
        RenderHeader(snapshot);
        UpdateYearPicker();
        SyncOverlay();
        UpdateDeviceMenu();
        UpdateGraph3DData(snapshot);
        RenderContent(animated);
    }

    private DashboardModel.Snapshot ApplyClientSelection(DashboardModel.Snapshot snapshot)
    {
        // Configured quota-only providers (Copilot etc.) belong in the tab row
        // even without local usage. Empty while no quota payload exists —
        // before the lane's first answer, and after fetches that only failed
        // (snapshot.Quota stays null then) — see the persistence guard below
        // for why that is handled rather than ignored.
        var quotaIds = snapshot.Quota?.ConfiguredClientIds ?? [];
        var storedActiveTab = AppSettings.Store.GetString(ClientRegistry.ActiveTabKey);
        var selection = ClientRegistry.ResolveSelection(
            snapshot.Graph.Summary.Clients, quotaIds, AppSettings.Store);
        _displayClients = selection.DisplayClients;
        _presentTabs = ClientRegistry.PresentTabs(snapshot.Graph.Summary.Clients, quotaIds);
        _selectedClients = selection.SelectedClients;
        _selectedSet = new HashSet<string>(selection.SelectedClients, StringComparer.Ordinal);
        _selectedStats = new UsageStats(snapshot.Graph, _selectedSet);
        _activeClientTab = selection.ActiveTab;
        UpdateClientTabs();

        if (_model?.SetClientSelection(
                selection.SelectedClients, OverviewScope.SingleClient(selection.ActiveTab)) == true
            && _model.Current is { } current)
        {
            // Membership changes clear stale pre-aggregated lazy reports in the
            // model before this same Dashboard render reaches Hourly/Agents.
            snapshot = current;
        }

        _snapshot = snapshot;

        // A stored active tab naming a quota-only provider (e.g. "copilot")
        // is unresolvable until a quota PAYLOAD arrives — ConfiguredClientIds
        // is empty, so ResolveSelection normalizes it to Overview. That holds
        // after a failed fetch too: the lane then reports attempted with no
        // payload, and a transient failure at startup is no evidence that the
        // provider stopped being configured. So the guard is "a payload
        // exists", not "the lane was attempted". This frame still RENDERS
        // Overview (_activeClientTab above), but must not persist that
        // normalisation: once the quota
        // payload lists the provider configured, the stored tab has to
        // resolve to it again rather than having been overwritten to
        // "overview" in the meantime. `selection.ActiveTab == storedActiveTab`
        // lets through every case where normalisation didn't actually change
        // anything (including the ordinary Overview-to-Overview no-op).
        var persistable = snapshot.Quota is not null || selection.ActiveTab == storedActiveTab;
        if (persistable && AppSettings.Store.GetString(ClientRegistry.ActiveTabKey) != selection.ActiveTab)
        {
            AppSettings.Store.SetString(ClientRegistry.ActiveTabKey, selection.ActiveTab);
        }

        return snapshot;
    }

    private void RenderHeader(DashboardModel.Snapshot snapshot)
    {
        var stats = _selectedStats ?? new UsageStats(snapshot.Graph, _selectedSet);
        stats.PerDayMap.TryGetValue(Format.TodayKey(), out var today);
        var rate = TraceCollapse.FilterByClients(snapshot.Trace, _selectedSet)
            .Sum(b => b.TokensPerMin);
        var combined = DashboardDeviceLens.Header(
            _overlay, _model?.Year, OverviewScope.SingleClient(_activeClientTab),
            DashboardDeviceLens.HiddenRaw(AppSettings.Store), DashboardDeviceLens.OrderRaw(AppSettings.Store));
        TodayValue.Text = combined?.Today ?? Format.CompactTokens(today?.Tokens ?? 0);
        TotalValue.Text = combined?.Total ?? Format.CompactTokens(stats.TotalTokens);
        RateValue.Text = Format.CompactTokens((long)rate);
        SetLiveRate(rate);
        CostLine.Text = combined?.CostLine ?? CostSurfaceProjection.HeaderCostLine(
            today?.Cost ?? 0, stats, snapshot.CostAuthoritative);
    }

    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _ledTimer;
    private double _ledRate;

    /// <summary>Drives the rate LED (macOS activityLED): dim grey and still
    /// while idle, a 90 ms flicker while tokens flow. The timer ticks only
    /// while tokens flow and the flyout is shown (<see cref="LiveLed.Runs"/>).</summary>
    private void SetLiveRate(double tokensPerMin)
    {
        _ledRate = tokensPerMin;
        if (!LiveLed.Active(tokensPerMin))
        {
            _ledTimer?.Stop();
            RateLed.Fill = (Brush)Application.Current.Resources["TextFillColorSecondaryBrush"];
            RateLed.Opacity = LedIdleOpacity;
            return;
        }

        RateLed.Fill = Ui.BrushFromHex(LedLitColor);
        RateLed.Opacity = 1; // lit from the first frame, not the idle 0.4
        if (!LiveLed.Runs(tokensPerMin, _flyoutVisible))
        {
            _ledTimer?.Stop();
            return;
        }

        if (_ledTimer is null)
        {
            _ledTimer = DispatcherQueue.CreateTimer();
            _ledTimer.Interval = TimeSpan.FromMilliseconds(LiveLed.SlotMs);
            _ledTimer.Tick += (_, _) => RateLed.Opacity = LiveLed.Lit(
                (ulong)(Environment.TickCount64 / LiveLed.SlotMs), _ledRate) ? 1 : LedOffOpacity;
        }

        _ledTimer.Start();
    }

    /// <summary>macOS activityLED: green when lit, 0.25 opacity between
    /// blinks, and an idle dot at 0.4 of the secondary color.</summary>
    private const string LedLitColor = "#22c55e";
    private const double LedOffOpacity = 0.25;
    private const double LedIdleOpacity = 0.4;

    private string _yearPickerSignature = "";

    /// <summary>Rebuilds the year menu only when the selection or the known
    /// years actually change, so the 10s fast lane's re-render never closes
    /// a menu the user has open.</summary>
    private void UpdateYearPicker()
    {
        var model = _model;
        var years = model?.KnownYears ?? [];
        if (model is null || years.Count == 0)
        {
            YearButton.Visibility = Visibility.Collapsed;
            return;
        }

        YearButton.Visibility = Visibility.Visible;
        var signature = $"{model.Year}|{string.Join(',', years)}";
        if (signature == _yearPickerSignature)
        {
            return;
        }

        _yearPickerSignature = signature;
        YearButton.Content = model.Year?.ToString() ?? "All".Localized();
        var flyout = new MenuFlyout();
        AddYearItem(flyout, "All years".Localized(), null, model);
        foreach (var year in years)
        {
            AddYearItem(flyout, year, year, model);
        }

        YearButton.Flyout = flyout;
    }

    private void AddYearItem(
        MenuFlyout flyout, string label, string? value, DashboardModel model)
    {
        // Radio (not Toggle): re-clicking the checked item must not flip its
        // checkmark off while the filter stays active.
        var item = new RadioMenuFlyoutItem
        {
            Text = label,
            IsChecked = model.Year == value,
            GroupName = "tokenbar.year",
        };
        item.Click += (_, _) =>
        {
            model.SetYear(value);
            UpdateYearPicker(); // reflect the pick before the new slice lands
            SyncOverlay(); // the other devices' pages follow the year at once
        };
        flyout.Items.Add(item);
    }

    public void ScrollBy(double delta) =>
        CardsScroll.ChangeView(
            null, CardsScroll.VerticalOffset + delta, null, disableAnimation: false);

    /// <summary>Route the flyout's WH_MOUSE_LL wheel event. Coordinates are
    /// physical pixels relative to the window; graph hit-testing happens in
    /// XAML DIPs, and only wheel events over the live 3D surface become zoom.</summary>
    public void RouteGlobalWheel(double windowPixelX, double windowPixelY, int delta)
    {
        var rasterScale = XamlRoot?.RasterizationScale ?? 1.0;
        var point = new Windows.Foundation.Point(
            windowPixelX / rasterScale, windowPixelY / rasterScale);
        if (!TryZoomGraphAt(point, delta) && !TryScrollTabRowAt(point, delta))
        {
            ScrollBy(-delta);
        }
    }

    /// <summary>A vertical wheel over either tab row (or the heatmap) scrolls it
    /// horizontally (macOS HorizontalWheelScroll). Returns false when the row
    /// is already at the end it is being pushed toward, so the wheel falls
    /// through to the dashboard's vertical scroll instead of dying under the
    /// cursor.</summary>
    private bool PointIsInside(FrameworkElement element, Windows.Foundation.Point point)
    {
        var origin = element.TransformToVisual(this)
            .TransformPoint(new Windows.Foundation.Point(0, 0));
        return point.X >= origin.X && point.X <= origin.X + element.ActualWidth
            && point.Y >= origin.Y && point.Y <= origin.Y + element.ActualHeight;
    }

    private bool TryScrollTabRowAt(Windows.Foundation.Point point, int delta)
    {
        foreach (var row in new[] { ClientTabsScroll, TabsScroll, _heatmapScroll })
        {
            if (row is null || row.Visibility != Visibility.Visible)
            {
                continue;
            }

            if (!PointIsInside(row, point))
            {
                continue;
            }

            // The heatmap lives inside CardsScroll and can be scrolled out of
            // sight; its bounds still extend under the header, so a wheel there
            // must reach the dashboard, not the hidden grid. The tab rows are
            // never clipped.
            if (row == _heatmapScroll && !PointIsInside(CardsScroll, point))
            {
                continue;
            }

            var (offset, moved) = WheelScroll.Clamped(
                row.HorizontalOffset, delta, row.ScrollableWidth);
            if (!moved)
            {
                return false;
            }

            row.ChangeView(offset, null, null, disableAnimation: true);
            return true;
        }

        return false;
    }

    private void OnWheel(object sender, Microsoft.UI.Xaml.Input.PointerRoutedEventArgs e)
    {
        // Graph3DPanel consumes native wheel events itself. This root handler is
        // registered with handledEventsToo for the rest of the dashboard, so
        // honor that flag or a focused 3D panel zooms twice per notch.
        if (e.Handled)
        {
            return;
        }

        var point = e.GetCurrentPoint(this);
        var delta = point.Properties.MouseWheelDelta;
        if (!TryZoomGraphAt(point.Position, delta)
            && !TryScrollTabRowAt(point.Position, delta))
        {
            ScrollBy(-delta);
        }

        e.Handled = true;
    }

    private bool TryZoomGraphAt(Windows.Foundation.Point point, int delta)
    {
        var panel = _graph3d;
        if (!Graph3DShouldBeActive || panel?.IsActive != true
            || panel.ActualWidth <= 0 || panel.ActualHeight <= 0)
        {
            return false;
        }

        try
        {
            var origin = panel.TransformToVisual(this)
                .TransformPoint(new Windows.Foundation.Point(0, 0));
            if (point.X < origin.X || point.Y < origin.Y
                || point.X >= origin.X + panel.ActualWidth
                || point.Y >= origin.Y + panel.ActualHeight)
            {
                return false;
            }

            panel.ZoomFromWheel(delta);
            return true;
        }
        catch (InvalidOperationException)
        {
            // The content presenter can detach the old chart between a model
            // refresh and this queued hook callback. Treat it as normal scroll.
            return false;
        }
    }

    private void UpdateTabChrome()
    {
        foreach (var (view, button) in _tabs)
        {
            var active = view == _view;
            button.FontWeight = active
                ? Microsoft.UI.Text.FontWeights.SemiBold
                : Microsoft.UI.Text.FontWeights.Normal;
            button.Opacity = active ? 1.0 : 0.6;
            button.Background = active
                ? (Brush)Application.Current.Resources["CardBackgroundFillColorDefaultBrush"]
                : new SolidColorBrush(Colors.Transparent);
            if (active)
            {
                // Where the row is wider than the window, the open lens's tab
                // must not be the one that is cut off.
                button.StartBringIntoView(new BringIntoViewOptions { AnimationDesired = false });
            }
        }
    }

    private void UpdateClientTabs()
    {
        if (_snapshot is null)
        {
            return; // loading: the row is empty on purpose
        }

        var signature =
            $"{_activeClientTab}|{_hintGate.Visible}|{string.Join(',', _displayClients)}";
        if (signature == _clientTabsSignature)
        {
            return;
        }

        _clientTabsSignature = signature;
        TakeKeptFocus(DrawnPart.ClientTabs);
        ClientTabsPanel.Children.Clear();
        // Overview is tab 1 and clients follow from 2, as DashboardTabs.swift.
        AddClientTab(ClientRegistry.OverviewTab, "Overview".Localized(), 1);
        for (var i = 0; i < _displayClients.Count; i++)
        {
            AddClientTab(_displayClients[i], ClientRegistry.TabLabel(_displayClients[i]), i + 2);
        }

        _keptFocus.EndDraw();
    }

    private void AddClientTab(string id, string label, int number)
    {
        var active = id == _activeClientTab;
        // DashboardTabs.swift:91-96 — icon + label, icon omitted for the
        // Overview tab (macOS's `color != nil` check).
        UIElement content;
        if (id == ClientRegistry.OverviewTab)
        {
            content = new TextBlock { Text = label };
        }
        else
        {
            var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 5 };
            row.Children.Add(AgentIcon.Create(id, 14));
            row.Children.Add(new TextBlock { Text = label, VerticalAlignment = VerticalAlignment.Center });
            content = row;
        }

        if (_hintGate.Visible && number <= TabShortcuts.MaxNumbered)
        {
            // DashboardTabs.swift:100-108 — a small "⌘N" badge after the label.
            var withHint = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 5 };
            withHint.Children.Add(content);
            withHint.Children.Add(new Border
            {
                Background = new SolidColorBrush(Color.FromArgb(40, 128, 128, 128)),
                CornerRadius = new CornerRadius(3),
                Padding = new Thickness(3, 1, 3, 1),
                VerticalAlignment = VerticalAlignment.Center,
                Child = new TextBlock
                {
                    Text = $"Ctrl+{number}",
                    FontSize = 8,
                    FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
                    Opacity = 0.75,
                },
            });
            content = withHint;
        }

        var button = new Button
        {
            Content = content,
            FontSize = 11,
            Padding = TabPadding,
            FontWeight = active
                ? Microsoft.UI.Text.FontWeights.SemiBold
                : Microsoft.UI.Text.FontWeights.Normal,
            Opacity = active ? 1.0 : 0.6,
            Background = active
                ? (Brush)Application.Current.Resources["CardBackgroundFillColorDefaultBrush"]
                : new SolidColorBrush(Colors.Transparent),
            BorderThickness = new Thickness(0),
        };
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetAutomationId(
            button, $"ClientTab_{id}");
        KeepsFocus(button, $"client {id}", DrawnPart.ClientTabs);
        // Every tab press (Overview's too) starts a fresh gesture, so a drag
        // never swallows a later, unrelated click.
        button.AddHandler(PointerPressedEvent, new Microsoft.UI.Xaml.Input.PointerEventHandler(
            (_, _) => _tabDragMoved = false), handledEventsToo: true);
        button.Click += (_, _) =>
        {
            // A press that moved past the threshold was a drag, not a
            // selection — whichever order Button raises Click and its capture
            // release in.
            if (_tabDragMoved)
            {
                _tabDragMoved = false;
                return;
            }

            SelectClientTab(id);
        };
        if (id != ClientRegistry.OverviewTab)
        {
            HoverTip.Attach(button, () => ClientRegistry.TabDragHint.Localized());
            AttachTabDrag(button, id);
        }

        ClientTabsPanel.Children.Add(button);
    }

    // ── Client tab drag (macOS DashboardTabs.swift:124-178) ─────────────

    private string? _tabDragId;
    private string? _tabDragOver;
    private Windows.Foundation.Point _tabDragStart;
    private bool _tabDragging;
    private bool _tabDragMoved; // this press passed the threshold; cleared on the next press

    /// <summary>The drop line drawn on the hovered tab's leading or trailing
    /// edge: 2 px of the accent, as macOS draws an accent Capsule 2 wide.</summary>
    private const double TabDropLineWidth = 2;

    private static readonly Thickness TabPadding = new(9, 4, 9, 4);

    /// <summary>Drag a client tab onto another to reorder the row; the order is
    /// written to the same tabs.order key the Settings ↑/↓ buttons write, through
    /// <see cref="ClientRegistry.MoveTab"/>. Overview is neither draggable nor a
    /// target. Handlers see handled events too, because Button marks the press
    /// handled for its own Click.</summary>
    private void AttachTabDrag(Button button, string id)
    {
        button.AddHandler(PointerPressedEvent, new Microsoft.UI.Xaml.Input.PointerEventHandler((_, e) =>
        {
            if (!e.GetCurrentPoint(button).Properties.IsLeftButtonPressed)
            {
                return;
            }

            _tabDragId = id;
            _tabDragOver = null;
            _tabDragging = false;
            _tabDragStart = e.GetCurrentPoint(ClientTabsPanel).Position;
        }), handledEventsToo: true);
        button.AddHandler(PointerMovedEvent, new Microsoft.UI.Xaml.Input.PointerEventHandler((_, e) =>
        {
            if (_tabDragId != id)
            {
                return;
            }

            var at = e.GetCurrentPoint(ClientTabsPanel).Position;
            if (!_tabDragging
                && !ClientRegistry.IsTabDrag(at.X - _tabDragStart.X, at.Y - _tabDragStart.Y))
            {
                return;
            }

            _tabDragging = true;
            _tabDragMoved = true;
            var over = TabAt(at.X);
            _tabDragOver = over != null && over != id ? over : null;
            ShowTabDropLine();
        }), handledEventsToo: true);
        // Only the release drops. Button's own release handler may release
        // the capture before the handler added here runs, so a capture loss
        // does not end the gesture at once: it queues a cancel for after the
        // current dispatch. A release in the same dispatch drops first, and the
        // queued cancel then finds nothing to do. If no release follows (the
        // window lost focus mid-drag), the cancel cleans up and writes nothing.
        // This reads no button state inside the capture-loss event, whose
        // value at that moment is not documented.
        button.AddHandler(PointerReleasedEvent, new Microsoft.UI.Xaml.Input.PointerEventHandler(
            (_, _) => FinishTabDrag(id, drop: true)), handledEventsToo: true);
        button.PointerCaptureLost += (_, _) =>
            DispatcherQueue.TryEnqueue(() => FinishTabDrag(id, drop: false));
    }

    private void FinishTabDrag(string id, bool drop)
    {
        if (_tabDragId != id)
        {
            return;
        }

        var (dragging, over) = (_tabDragging, _tabDragOver);
        EndTabDrag();
        // The flag only has to outlive this release's own Click, which Button
        // raises inside the same pointer dispatch. A drop on another tab
        // raises none, and a keyboard or UIA click raises no press to clear
        // it. Clear it once this dispatch is over.
        DispatcherQueue.TryEnqueue(() => _tabDragMoved = false);
        if (drop && dragging && over is not null)
        {
            var store = AppSettings.Store;
            store.SetString(
                ClientRegistry.TabOrderKey,
                ClientRegistry.MoveTab(
                    store.GetString(ClientRegistry.TabOrderKey) ?? "",
                    _presentTabs, _displayClients, id, over));
        }
    }

    private void EndTabDrag()
    {
        _tabDragId = null;
        _tabDragOver = null;
        _tabDragging = false;
        ShowTabDropLine();
    }

    /// <summary>The client tab under <paramref name="x"/> (ClientTabsPanel
    /// coordinates), or null over Overview or a gap.</summary>
    private string? TabAt(double x)
    {
        foreach (var child in ClientTabsPanel.Children.OfType<Button>())
        {
            var id = TabIdOf(child);
            if (id is null || id == ClientRegistry.OverviewTab)
            {
                continue;
            }

            var left = child.TransformToVisual(ClientTabsPanel).TransformPoint(default).X;
            if (x >= left && x < left + child.ActualWidth)
            {
                return id;
            }
        }

        return null;
    }

    private static string? TabIdOf(Button button) =>
        Microsoft.UI.Xaml.Automation.AutomationProperties.GetAutomationId(button) is { } aid
            && aid.StartsWith("ClientTab_", StringComparison.Ordinal)
            ? aid["ClientTab_".Length..]
            : null;

    private void ShowTabDropLine()
    {
        var accent = (Brush)Application.Current.Resources["AccentFillColorDefaultBrush"];
        foreach (var child in ClientTabsPanel.Children.OfType<Button>())
        {
            var edge = TabIdOf(child) is { } id
                ? ClientRegistry.DropEdge(_tabDragId, _tabDragOver, id, _displayClients)
                : 0;
            child.BorderBrush = edge == 0 ? null : accent;
            child.BorderThickness = edge switch
            {
                -1 => new Thickness(TabDropLineWidth, 0, 0, 0),
                1 => new Thickness(0, 0, TabDropLineWidth, 0),
                _ => new Thickness(0),
            };
            // Give back the line's width from the padding on the same side,
            // so the tab does not grow 2 px and shift the hit boundary under
            // the pointer.
            child.Padding = edge switch
            {
                -1 => new Thickness(TabPadding.Left - TabDropLineWidth, TabPadding.Top, TabPadding.Right, TabPadding.Bottom),
                1 => new Thickness(TabPadding.Left, TabPadding.Top, TabPadding.Right - TabDropLineWidth, TabPadding.Bottom),
                _ => TabPadding,
            };
        }
    }

    private void RenderContent(bool animated)
    {
        if (_snapshot is null)
        {
            return;
        }

        if (LimitsDrag.InProgress)
        {
            _renderHeldForDrag = true;
            return;
        }

        // Captured before the overlay is read for this draw: a result that lands
        // while the content is being built then differs from it, and
        // OnOverlayChanged draws again instead of finding the signatures equal.
        var drawnSignature = OverlayRenderSignature();
        DetachGraph3DContentHost();
        _heatmapScroll = null;
        _threeDFrame = null;
        var local = _snapshot;
        // The footer names the lens on screen, as macOS's footer shows
        // effectiveView.label. Data freshness is the refresh button's job
        // (its tooltip), not the footer's.
        FooterText.Text = AppViews.Label(AppViews.Effective(_view, AppSettings.Store));
        // What this lens shows: this PC's snapshot, or the selected devices'
        // page held beside it (never inside it).
        var choice = DashboardDeviceLens.Choose<DashboardModel.Snapshot>(
            _snapshot, _view, _overlay, _model?.Year, OverviewScope.SingleClient(_activeClientTab),
            DashboardDeviceLens.HiddenRaw(AppSettings.Store), DashboardDeviceLens.OrderRaw(AppSettings.Store),
            () => new ModelColorMap(local.Models, local.ModelsRankByCost));
        _overviewMerge = choice.Merge;
        TakeKeptFocus(DrawnPart.Page);
        UIElement content = choice.Source != LensSource.Local
            ? BuildOverlayLens(choice, _snapshot)
            : _view switch
            {
                AppView.Quota => BuildQuota(_snapshot),
                AppView.Models => BuildModels(_snapshot),
                AppView.Monthly => BuildMonthly(_snapshot),
                AppView.Daily => BuildDaily(_snapshot),
                AppView.Hourly => BuildHourly(_snapshot),
                AppView.Stats => BuildStats(_snapshot),
                AppView.Agents => BuildAgents(_snapshot),
                AppView.Projects => BuildProjects(_snapshot),
                _ => BuildOverview(_snapshot),
            };
        content = WithDeviceHeader(content);
        _keptFocus.EndDraw();

        ContentHost.Content = content;
        _overlayRenderSignature = drawnSignature;
        SyncGraph3DActivity();
        if (animated)
        {
            CardsScroll.ChangeView(null, 0, null, disableAnimation: true);
            AnimateLensIn(content);
        }
    }

    /// <summary>Lens-switch transition, macOS parity: crossfade + subtle
    /// scale from the top (0.16s).</summary>
    private static void AnimateLensIn(UIElement element)
    {
        var visual = Microsoft.UI.Xaml.Hosting.ElementCompositionPreview.GetElementVisual(element);
        var compositor = visual.Compositor;
        visual.Opacity = 0f;
        visual.Scale = new System.Numerics.Vector3(0.985f, 0.985f, 1f);
        var easing = compositor.CreateCubicBezierEasingFunction(
            new System.Numerics.Vector2(0.2f, 0.8f), new System.Numerics.Vector2(0.2f, 1f));
        var fade = compositor.CreateScalarKeyFrameAnimation();
        fade.InsertKeyFrame(1f, 1f, easing);
        fade.Duration = TimeSpan.FromMilliseconds(160);
        var scale = compositor.CreateVector3KeyFrameAnimation();
        scale.InsertKeyFrame(1f, System.Numerics.Vector3.One, easing);
        scale.Duration = TimeSpan.FromMilliseconds(160);
        visual.StartAnimation("Opacity", fade);
        visual.StartAnimation("Scale", scale);
    }

    // ── Overview ─────────────────────────────────────────────────────────

    private UIElement BuildOverview(DashboardModel.Snapshot snapshot)
    {
        var stack = new StackPanel { Spacing = 10 };
        // Which client tab this render answers for — null on the Overview tab
        // itself, a client id on that client's own tab. See OverviewScope's
        // own doc comment for why that changes what below renders.
        var singleClient = OverviewScope.SingleClient(_activeClientTab);
        // The tab's own clients, and the list its card draws: the same, except
        // on the opencode tab, which draws its routed subscriptions
        // (OpencodeRoutes, macOS AgentLimitsCard.swift:421-440).
        var tabClients = OverviewScope.LimitsClients(singleClient);
        var limitsClients = tabClients is null ? null : OpencodeRoutes.LimitsClients(tabClients, snapshot.Quota);

        // First-run setup cards, at the top of the global Overview lens only
        // (macOS PopoverView.swift:712-720).
        if (OnboardingSetup.ShowsOn(_view, _activeClientTab))
        {
            foreach (var setupCard in BuildSetupCards(snapshot))
            {
                stack.Children.Add(setupCard);
            }
        }

        // Combined pages: the lines above them (capped totals, kept-last).
        if (_overviewMerge is { } mergeNotes && mergeNotes.NoteLines.Count > 0)
        {
            stack.Children.Add(DeviceNoteLines(mergeNotes.NoteLines));
        }

        // Order comes from OverviewCards.RenderOrder, not from the sequence of
        // these calls, so a test can see it. macOS got this same sequence wrong
        // once and its pinned order is what caught it; this arrived at the same
        // mistake independently, with the quota summary built directly above
        // the limits card and the chart therefore ahead of it.
        foreach (var card in OverviewCards.Visible(AppSettings.Store))
        {
            var element = card switch
            {
                OverviewCard.QuotaSummary => OverviewScope.ShowsQuotaSummary(singleClient)
                    ? WithQuotaNote(BuildQuotaSummary(snapshot))
                    : null,
                // A client tab whose client has no local records gets a line
                // saying so, not an empty chart (OverviewView.swift:101-107).
                OverviewCard.Chart when _overviewMerge is { } merge => BuildMergedChart(merge, snapshot),
                OverviewCard.Models when _overviewMerge is { } merge => BuildMergedModels(merge, snapshot, singleClient),
                OverviewCard.Streaks when _overviewMerge is { } merge => BuildMergedStreaks(merge, snapshot),
                OverviewCard.Chart => OverviewScope.HasNoLocalUsage(
                        singleClient, _selectedClients, (_selectedStats
                            ?? new UsageStats(snapshot.Graph, _selectedSet)).PresentClients)
                    ? Ui.Card(
                        "Token Usage".Localized(),
                        Ui.Dim("No local usage records in this range.".Localized()))
                    : BuildUsageChartCard(snapshot),
                OverviewCard.Limits => limitsClients is not null
                    && LimitsCardFilter.HidesClientCard(
                        snapshot.Quota?.Agents ?? [],
                        limitsClients,
                        ClientRegistry.HiddenLimitsClients(AppSettings.Store),
                        snapshot.QuotaAttempted,
                        OpencodeRoutes.HideClients(tabClients!, snapshot.Quota))
                    ? null
                    : Ui.Card(
                        // macOS "%@ limits" over tabDisplayName(singleClient)
                        // (OverviewView.swift:86, QuotaView.swift:72); the
                        // grouped tab keeps its label ("Grok Build & Bot").
                        singleClient is { } tab
                            ? "{0} limits".Localized(ClientRegistry.TabDisplayName(tab))
                            : "Agent limits".Localized(),
                        BuildLimits(
                            snapshot, limitsClients, _selectedClients,
                            opencodeView: tabClients is not null && OpencodeRoutes.IsView(tabClients))),
                // Absent when this tab is scoped to one client — the trace
                // answers "across everything right now", which a single-client
                // tab did not ask. With nothing running it stays and says so
                // (macOS OverviewView.swift:111-114).
                OverviewCard.Trace => OverviewScope.ShowsTrace(singleClient)
                    ? Ui.Card(
                        "Live session".Localized(),
                        BuildTrace(snapshot),
                        TraceCollapse.Header(snapshot.Trace, _selectedSet))
                    : null,
                OverviewCard.Models => Ui.Card(
                    OverviewScope.ModelsTitle(singleClient), BuildModelRows(snapshot, collapsible: true)),
                OverviewCard.Streaks => Ui.Card("Streaks".Localized(), BuildStreaks(snapshot)),
                _ => throw new InvalidOperationException($"Unhandled overview card: {card}"),
            };
            if (element is not null)
            {
                stack.Children.Add(element);
            }
        }

        // The per-device card closes Overview (macOS PopoverView :900-907).
        if (_overviewMerge is { } merged
            && DashboardDeviceLens.OverviewDevicesPage(_overlay, _model?.Year) is { } devices)
        {
            stack.Children.Add(BuildDeviceCard(
                devices.Devices, merged.ClientIds, CostSurfaceProjection.IsAuthoritative(devices.Payload)));
        }

        return stack;
    }

    /// <summary>The same persisted 2D/3D usage card is shared by Overview and
    /// Stats, matching the macOS UsageChartCard ownership. Keeping one builder
    /// also ensures the single Graph3DPanel is reparented through the same
    /// lifecycle path in both lenses.</summary>
    private Border BuildUsageChartCard(DashboardModel.Snapshot snapshot) =>
        Ui.Card(
            "Token Usage".Localized(),
            BuildChart(snapshot),
            (_chartView == ChartView.Bars ? "30 days" : "Full year").Localized(),
            BuildChartViewToggle());

    private FrameworkElement BuildChartViewToggle()
    {
        var row = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            Spacing = 2,
        };
        // Picker order is the Ctrl+G cycle order (bars, heatmap, 3D).
        foreach (var (view, label) in new[]
        {
            (ChartView.Bars, "Bars".Localized()),
            (ChartView.Heatmap, "Heatmap".Localized()),
            (ChartView.ThreeD, "3D"),
        })
        {
            var pill = LensPill($"chart {view}", label, _chartView == view);
            pill.Click += (_, _) => SetChartView(view);
            row.Children.Add(pill);
        }

        return row;
    }

    private FrameworkElement BuildChart(DashboardModel.Snapshot snapshot)
    {
        if (SliceClients.Count == 0)
        {
            return Ui.Dim("No visible client usage.".Localized());
        }

        if (_chartView == ChartView.ThreeD)
        {
            return BuildGraph3D(snapshot);
        }

        var heatmap = _chartView == ChartView.Heatmap;

        var holder = new StackPanel();

        // Stack-by + metric pills, the macOS UsageChartCard secondary row.
        var toggles = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            Spacing = 4,
            HorizontalAlignment = HorizontalAlignment.Right,
            Margin = new Thickness(0, 6, 0, 0),
        };
        var byTokens = LensPill("chart tokens", "Tokens".Localized(), _chartMetric == ChartMetric.Tokens);
        var costEnabled = CostSurfaceProjection.CanUseCost(
            snapshot.CostAuthoritative);
        var byCost = LensPill(
            "chart cost",
            CostSurfaceProjection.ChartCostLabel(costEnabled),
            _chartMetric == ChartMetric.Cost);
        byCost.IsEnabled = costEnabled;
        byTokens.Click += (_, _) => SetMetric(ChartMetric.Tokens);
        byCost.Click += (_, _) =>
        {
            if (costEnabled)
            {
                SetMetric(ChartMetric.Cost);
            }
        };
        if (!heatmap)
        {
            // Model/Agent stacking has nowhere to go in a one-colour cell.
            var byModel = LensPill("chart by model", "Model".Localized(), _chartStackBy == StackBy.Model);
            var byAgent = LensPill("chart by agent", "Agent".Localized(), _chartStackBy == StackBy.Agent);
            byModel.Click += (_, _) => SetStackBy(StackBy.Model);
            byAgent.Click += (_, _) => SetStackBy(StackBy.Agent);
            toggles.Children.Add(byModel);
            toggles.Children.Add(byAgent);
            toggles.Children.Add(new Border { Width = 8 });
        }

        toggles.Children.Add(byTokens);
        toggles.Children.Add(byCost);

        void SetStackBy(StackBy value)
        {
            _chartStackBy = value;
            AppSettings.Store.SetString("tokenbar.chart.stackBy",
                value == StackBy.Agent ? "agent" : "model");
            RenderContent(false);
        }

        void SetMetric(ChartMetric value)
        {
            if (value == ChartMetric.Cost && !costEnabled)
            {
                return;
            }

            _chartMetric = value;
            AppSettings.Store.SetString("tokenbar.chart.metric",
                value == ChartMetric.Cost ? "cost" : "tokens");
            RenderContent(false);
        }
        holder.Children.Add(toggles);
        if (CostSurfaceProjection.IsChartCostChecking(
                snapshot.CostAuthoritative, _chartMetric))
        {
            holder.Children.Add(Ui.Dim(CostSurfaceProjection.ChartChecking));
            return holder;
        }

        if (heatmap)
        {
            holder.Children.Add(BuildHeatmap(snapshot, _chartMetric));
            return holder;
        }

        var colors = SliceColors(snapshot);
        var metric = _chartMetric;
        var stats = SliceStats ?? new UsageStats(snapshot.Graph, SliceSet);
        var bars = DayBars.Build(
            snapshot.Graph,
            SliceClients,
            _chartStackBy,
            metric,
            colors,
            Format.TodayKey(),
            rangeEnd: stats.DateRange.End);
        var canvas = new Canvas { Height = 120 };
        holder.Children.Insert(0, canvas);

        // Wrapping legend, capped like the macOS FlowLayout (12 + "+N").
        var legend = new WrapRow { Margin = new Thickness(0, 8, 0, 0) };
        var allSegments = DayBars.Legend(bars, metric);
        foreach (var seg in allSegments.Take(12))
        {
            var item = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4 };
            item.Children.Add(Ui.Disc(seg.Color));
            item.Children.Add(Ui.Text(seg.Label, 10, 0.75));
            legend.Children.Add(item);
        }

        if (allSegments.Count > 12)
        {
            legend.Children.Add(Ui.Text($"+{allSegments.Count - 12}", 10, 0.6));
        }

        holder.Children.Add(legend);

        void Draw()
        {
            canvas.Children.Clear();
            var width = canvas.ActualWidth;
            var height = canvas.Height;
            if (width <= 0 || bars.Count == 0)
            {
                return;
            }

            // Bar length follows the metric toggle (tokens or spend).
            double SegValue(DaySegment s) =>
                metric == ChartMetric.Cost ? s.Cost : s.Tokens;
            double BarValue(DayBar b) =>
                metric == ChartMetric.Cost ? b.TotalCost : b.TotalTokens;
            var maxValue = Math.Max(bars.Max(BarValue), 1e-9);
            const double gap = 3;
            var barWidth = Math.Max(2, (width - gap * (bars.Count - 1)) / bars.Count);
            for (var i = 0; i < bars.Count; i++)
            {
                var bar = bars[i];
                var x = i * (barWidth + gap);
                var y = height;
                foreach (var seg in bar.Segments)
                {
                    var segHeight = height * SegValue(seg) / maxValue;
                    if (segHeight < 0.5)
                    {
                        continue;
                    }

                    y -= segHeight;
                    var rect = new Rectangle
                    {
                        Width = barWidth,
                        Height = segHeight,
                        Fill = Ui.BrushFromHex(seg.Color),
                        RadiusX = 1,
                        RadiusY = 1,
                    };
                    Canvas.SetLeft(rect, x);
                    Canvas.SetTop(rect, y);
                    canvas.Children.Add(rect);
                }

                if (bar.IsEmpty)
                {
                    var tick = new Rectangle
                    {
                        Width = barWidth,
                        Height = 2,
                        Fill = new SolidColorBrush(Color.FromArgb(40, 128, 128, 128)),
                    };
                    Canvas.SetLeft(tick, x);
                    Canvas.SetTop(tick, height - 2);
                    canvas.Children.Add(tick);
                }
                else
                {
                    var outline = new Rectangle
                    {
                        Width = barWidth,
                        Height = height - y,
                        Fill = new SolidColorBrush(Colors.Transparent),
                        Stroke = new SolidColorBrush(Colors.Transparent),
                        StrokeThickness = 1,
                        RadiusX = 1,
                        RadiusY = 1,
                        IsHitTestVisible = false,
                    };
                    Canvas.SetLeft(outline, x);
                    Canvas.SetTop(outline, y);
                    canvas.Children.Add(outline);

                    // Full-height hover column: ONE tooltip per day listing
                    // every segment with its color dot (the macOS layout),
                    // instead of sliver-sized per-segment targets.
                    var overlay = new Rectangle
                    {
                        Width = barWidth + gap,
                        Height = height,
                        Fill = new SolidColorBrush(Colors.Transparent),
                        Stroke = new SolidColorBrush(Colors.Transparent),
                        StrokeThickness = 2,
                    };
                    Canvas.SetLeft(overlay, x - gap / 2);
                    Canvas.SetTop(overlay, 0);
                    var capturedBar = bar;
                    AttachHoverOutline(overlay, hovered =>
                        outline.Stroke = hovered
                            ? HoverOutlineBrush()
                            : new SolidColorBrush(Colors.Transparent));
                    HoverTip.AttachRich(
                        overlay,
                        () => DayTip(capturedBar, snapshot.CostAuthoritative));
                    canvas.Children.Add(overlay);
                }
            }
        }

        canvas.SizeChanged += (_, _) => Draw();
        return holder;
    }

    /// <summary>The flat, Sunday-first year heatmap (macOS ContributionHeatmap):
    /// a cell per day of the same grid the 3D graph reads, a five-step blue ramp
    /// by the chosen metric, month labels above, opening scrolled to the most
    /// recent day. All decisions come from <see cref="HeatmapMath"/>.</summary>
    private FrameworkElement BuildHeatmap(DashboardModel.Snapshot snapshot, ChartMetric metric)
    {
        var grid = CurrentGrid(snapshot);
        var cutoff = HeatmapMath.Cutoff(GridYear, Format.TodayKey());
        var labels = HeatmapMath.MonthLabels(grid, cutoff);
        var max = HeatmapMath.MaxValue(grid, metric, cutoff);
        var dark = ActualTheme == ElementTheme.Dark;
        var canvas = new Canvas
        {
            Width = HeatmapMath.ContentWidth(HeatmapMath.VisibleCols(grid, cutoff), labels),
            Height = HeatmapMath.ContentHeight,
        };

        foreach (var (col, month) in labels)
        {
            var label = Ui.Text(HeatmapMath.MonthAbbrev[month - 1].Localized(), 10, 0.6);
            Canvas.SetLeft(label, HeatmapMath.GridLeading + col * HeatmapMath.Step);
            Canvas.SetTop(label, 0);
            canvas.Children.Add(label);
        }

        // One shared hover ring, sitting in the gap around the hovered cell
        // (macOS hoverRingInset -1).
        var ring = new Rectangle
        {
            Width = HeatmapMath.Cell + 2,
            Height = HeatmapMath.Cell + 2,
            RadiusX = 3,
            RadiusY = 3,
            Stroke = HoverOutlineBrush(),
            StrokeThickness = 1,
            Visibility = Visibility.Collapsed,
            IsHitTestVisible = false,
        };

        foreach (var cell in grid.Cells)
        {
            if (!HeatmapMath.IsRenderable(cell, cutoff))
            {
                continue;
            }

            var (a, r, g, b) = HeatmapMath.Fill(
                HeatmapMath.Level(HeatmapMath.Value(cell, metric), max), dark);
            var (x, y) = HeatmapMath.CellOrigin(cell.Col, cell.Row);
            var rect = new Rectangle
            {
                Width = HeatmapMath.Cell,
                Height = HeatmapMath.Cell,
                RadiusX = 2,
                RadiusY = 2,
                Fill = new SolidColorBrush(Color.FromArgb(a, r, g, b)),
            };
            Canvas.SetLeft(rect, x);
            Canvas.SetTop(rect, y);
            canvas.Children.Add(rect);

            if (HeatmapMath.HasData(cell, metric))
            {
                var captured = cell;
                AttachHoverOutline(rect, hovered =>
                {
                    Canvas.SetLeft(ring, x - 1);
                    Canvas.SetTop(ring, y - 1);
                    ring.Visibility = hovered ? Visibility.Visible : Visibility.Collapsed;
                });
                HoverTip.AttachRich(rect, () => HeatmapTip(captured, snapshot.CostAuthoritative));
            }
        }

        canvas.Children.Add(ring);

        var scroll = new ScrollViewer
        {
            Content = canvas,
            HorizontalScrollMode = ScrollMode.Enabled,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Hidden,
            VerticalScrollMode = ScrollMode.Disabled,
            VerticalScrollBarVisibility = ScrollBarVisibility.Disabled,
            Margin = new Thickness(0, 6, 0, 0),
        };
        // Land on the most recent columns, not Jan 1 (ChangeView clamps), the
        // first time and when the year or cutoff changes; otherwise keep the
        // position the user scrolled to.
        var anchor = HeatmapMath.Anchor(GridYear, cutoff);
        var restore = HeatmapMath.RestoreOffset(_heatmapAnchor, anchor, _heatmapOffset);
        _heatmapAnchor = anchor;
        scroll.Loaded += (_, _) => DispatcherQueue.TryEnqueue(
            Microsoft.UI.Dispatching.DispatcherQueuePriority.Low,
            () => scroll.ChangeView(restore ?? canvas.Width, null, null, disableAnimation: true));
        scroll.ViewChanged += (_, e) =>
        {
            if (!e.IsIntermediate)
            {
                _heatmapOffset = scroll.HorizontalOffset;
            }
        };
        _heatmapScroll = scroll;
        return scroll;
    }

    private UIElement HeatmapTip(TokenBar.Core.GridCell cell, bool costAuthoritative)
    {
        var panel = new StackPanel { Spacing = 5, MinWidth = 170 };
        panel.Children.Add(TipText(Format.MonthDay(cell.Date), 12, bold: true));
        panel.Children.Add(TipRow(
            TipText("{0} tokens".Localized(Format.ExactTokens(cell.Tokens)), 11, 0.9),
            CostSurfaceProjection.DayTipCost(cell.Tokens, cell.Cost, costAuthoritative), 0.9));
        return panel;
    }

    private FrameworkElement BuildGraph3D(DashboardModel.Snapshot snapshot)
    {
        const double chartHeight = 196;
        var root = new Grid { Height = chartHeight };
        var panel = EnsureGraph3D();
        // Null for this PC's own chart; an overlay chart's frame keeps the
        // panel on the overlay's days across theme changes and local renders.
        _threeDFrame = _frame;
        UpdateGraph3DData(snapshot);

        // --graph3d owns the panel through the fixed Gate 0 host. In normal
        // operation the same panel lives here, inside the product card.
        if (!_graph3dDevMode)
        {
            _graph3dContentHost = new Border
            {
                Height = chartHeight,
                Child = panel,
            };
            root.Children.Add(_graph3dContentHost);
        }

        var controls = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            Spacing = 4,
            Margin = new Thickness(6),
            HorizontalAlignment = HorizontalAlignment.Right,
            VerticalAlignment = VerticalAlignment.Top,
        };
        var fit = LensPill("3d fit", "Fit".Localized(), false);
        var reset = LensPill("3d reset", "Reset".Localized(), false);
        fit.Click += (_, _) => panel.FitToContent();
        reset.Click += (_, _) => panel.ResetCamera();
        HoverTip.Attach(fit, () => "Frame active days".Localized());
        HoverTip.Attach(reset, () => "Reset the saved 3D camera".Localized());
        controls.Children.Add(fit);
        controls.Children.Add(reset);
        root.Children.Add(controls);
        return root;
    }

    /// <summary>The all-agent Overview's opening statement: which
    /// subscription is closest to running out, whether anything is burning
    /// faster than its schedule allows, and today's totals. Port of the
    /// macOS QuotaSummaryLine — its own card, not a titled one, since it is
    /// prose rather than another labeled section (matches
    /// BuildUsageChartCard's neighbors only in background/padding, not in
    /// having a header row).
    ///
    /// A three-row label/value grid rather than a flowing sentence: Chinese
    /// breaks between any two characters, so a paragraph wraps mid-unit
    /// ("3 小時 23" then "分 後重置"). Short fragments in a fixed-width label
    /// column are a layout the width cannot break.</summary>
    private FrameworkElement BuildQuotaSummary(DashboardModel.Snapshot snapshot)
    {
        var excluding = ClientRegistry.QuotaExcludedClients(AppSettings.Store);
        var now = DateTimeOffset.Now;
        var summary = QuotaSummaryFold.Build(snapshot.Quota, excluding, CurrentPaceMode(), now);
        // The quota lane publishes its own Snapshot.Quota independently of
        // the graph lane that seeds the first snapshot, so Quota can still be
        // null on an otherwise-ready snapshot while the first fetch is in
        // flight. summary == null alone cannot tell that apart from "asked
        // and nothing reported a window" — QuotaSummaryText.State needs both.
        // Read from the snapshot rather than inferred from the payload: a
        // failed fetch publishes completion with no payload, and inferring
        // would render that as still-in-flight forever.
        var outcome = snapshot.QuotaOutcome;
        var allHidden = QuotaResolver.ExcludedAllCandidates(
            snapshot.Quota, QuotaResolver.Auto, excluding);

        _quotaSummaryHasToday = false;
        var stack = new StackPanel { Spacing = 7 };
        switch (QuotaSummaryText.State(summary, outcome, allHidden))
        {
            case QuotaSummaryState.AllHidden:
                // No card at all. The user hid these clients; saying so would
                // be a placeholder for a choice they already made.
                return new StackPanel();
            case QuotaSummaryState.Ready:
                BuildQuotaSummaryReady(stack, summary!, snapshot, now);
                _quotaSummaryHasToday = true; // its last row is "Today"
                break;
            case QuotaSummaryState.NoWindowReporting:
                stack.Children.Add(Ui.Dim(QuotaSummaryText.NoWindowReporting()));
                break;
            case QuotaSummaryState.Failed:
                stack.Children.Add(Ui.Dim(QuotaSummaryText.CouldNotCheckLimits()));
                break;
            default: // Loading
                stack.Children.Add(Ui.Dim(QuotaSummaryText.CheckingLimits()));
                break;
        }

        return new Border
        {
            Background = (Brush)Application.Current.Resources["CardBackgroundFillColorDefaultBrush"],
            CornerRadius = new CornerRadius(8),
            Padding = new Thickness(12),
            Child = stack,
        };
    }

    private void BuildQuotaSummaryReady(
        StackPanel stack, QuotaSummary summary, DashboardModel.Snapshot snapshot, DateTimeOffset now)
    {
        var tightest = new StackPanel { Spacing = 1 };
        tightest.Children.Add(Ui.Text(QuotaSummaryText.TightestHeadline(summary), 13, bold: true));
        tightest.Children.Add(Ui.Text(QuotaSummaryText.TightestDetail(summary, now), 11, 0.6));
        if (summary.OtherWindows > 0)
        {
            tightest.Children.Add(Ui.Text(QuotaSummaryText.OthersText(summary), 10, 0.45));
        }

        stack.Children.Add(QuotaSummaryRow("Tightest".Localized(), tightest));

        // "Burning fastest" replaces "Pace" whenever there is a burn
        // warning: a slot that is empty whenever nothing is wrong teaches
        // the user to ignore it, and on real data it is empty nearly always
        // — inverting it turns the most reliable fact here into something
        // worth reading. Gated on PaceCheckedWindows too: with pace off, or
        // the historical basis still learning, Compute returns null for
        // every window and Burning is null because nothing was asked, not
        // because nothing was wrong — printing the reassurance then would
        // vouch for a check that never ran.
        switch (QuotaSummaryText.SecondRow(summary))
        {
            case QuotaSummarySecondRow.Burning:
                var burning = summary.Burning!;
                var burn = new StackPanel { Spacing = 1 };
                burn.Children.Add(Ui.Text(QuotaSummaryText.BurnHeadline(burning), 11, bold: true));
                var detail = Ui.Text(QuotaSummaryText.BurnDetail(burning), 10);
                detail.Foreground = Ui.BrushFromHex(PaceOrange);
                burn.Children.Add(detail);
                stack.Children.Add(QuotaSummaryRow("Burning fastest".Localized(), burn));
                break;
            case QuotaSummarySecondRow.Reassurance:
                stack.Children.Add(QuotaSummaryRow(
                    "Pace".Localized(), Ui.Dim(QuotaSummaryText.PaceReassurance(), 10)));
                break;
            case QuotaSummarySecondRow.None:
                break;
        }

        // Today's totals mirror the header's own today figure: same PerDayMap
        // lookup, same cost-authority policy, and — the part this comment
        // previously claimed and did not deliver — the same treatment of a day
        // with no entry. The header renders `today?.Tokens ?? 0`, so it commits
        // to showing a zero; gating this row on TryGetValue made the two
        // surfaces disagree on exactly the inactive days, six centimetres
        // apart, while the comment above them asserted they could not.
        //
        // macOS omits its row here, and does not face the choice: its Overview
        // has no separate today field to contradict. Windows does, so agreeing
        // with the header that already ships beats matching a platform whose
        // header does not exist.
        var stats = _selectedStats ?? new UsageStats(snapshot.Graph, _selectedSet);
        stats.PerDayMap.TryGetValue(Format.TodayKey(), out var today);
        stack.Children.Add(QuotaSummaryRow(
            "Today".Localized(),
            Ui.Text(
                QuotaSummaryText.TodayText(
                    today?.Tokens ?? 0, today?.Cost ?? 0, snapshot.CostAuthoritative),
                11,
                0.85)));

    }

    /// <summary>Label column fixed width so the rows align, matching the
    /// macOS QuotaSummaryLine's 62pt column (widened slightly here for the
    /// longer zh-Hant labels this port also ships).</summary>
    private const double QuotaSummaryLabelWidth = 64;

    private static Grid QuotaSummaryRow(string label, UIElement content)
    {
        var grid = new Grid { ColumnSpacing = 8 };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(QuotaSummaryLabelWidth) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        var labelBlock = Ui.Text(label, 10, 0.6);
        labelBlock.VerticalAlignment = VerticalAlignment.Top;
        grid.Children.Add(labelBlock);
        Grid.SetColumn((FrameworkElement)content, 1);
        grid.Children.Add(content);
        return grid;
    }

    /// <summary>The user's saved pace policy (macOS PaceMode parity), shared
    /// by the Agent-limits card and the quota summary above it so the two
    /// surfaces can never disagree about whether a window is ahead of
    /// schedule.</summary>
    private static PaceMode CurrentPaceMode() =>
        AppSettings.Store.GetString("tokenbar.limits.paceMode", "historical") switch
        {
            "linear" => PaceMode.Linear,
            "off" => PaceMode.Off,
            _ => PaceMode.Historical,
        };

    /// <summary><paramref name="clientIds"/> narrows the card to one tab's
    /// subscriptions (a grouped tab has more than one) for a client tab and the
    /// per-client Quota lens (5e). A parameter rather than a second builder:
    /// this card answers "where does the allowance stand right now", and a copy
    /// of it would be free to disagree with the original on the same window.</summary>
    /// <param name="requested">The clients the multi-client card was asked
    /// for, for placeholder rows (macOS <c>clients</c>): the tab's selected
    /// clients on Overview and the Quota lens. A client tab asks for its own
    /// members (<paramref name="clientIds"/>), as macOS restrict mode lists
    /// <c>clients.filter(known)</c> over the tab's clients.</param>
    private FrameworkElement BuildLimits(
        DashboardModel.Snapshot snapshot, IReadOnlyList<string>? clientIds = null,
        IReadOnlyList<string>? requested = null, bool opencodeView = false)
    {
        var panel = new StackPanel { Spacing = 10 };
        // macOS AgentLimitsCard.swift:537-543: the opencode routing line, or on
        // the multi-client card the subscriptions opencode also taps.
        var opencodeSubs = snapshot.Quota?.OpencodeSubscriptions ?? [];
        if (OpencodeRoutes.HeaderLine(opencodeView, clientIds is not null, opencodeSubs) is { } routeLine)
        {
            panel.Children.Add(Ui.Dim(routeLine, 10));
        }

        var all = snapshot.Quota?.Agents ?? [];
        var tabHidden = ClientRegistry.HiddenTabClients(AppSettings.Store);
        var limitsHidden = ClientRegistry.HiddenLimitsClients(AppSettings.Store);
        // Narrowed to the tab's clients (every member of a grouped tab), then
        // the per-client limits toggle and (Overview only) tab visibility
        // applied, before any exit below reads the list (LimitsCardFilter, the
        // only snapshot filter).
        var agents = LimitsCardFilter.Visible(all, clientIds, tabHidden, limitsHidden);
        // Known clients with no snapshot yet get a placeholder card, under the
        // same hide rules (LimitsPlaceholders.Rows).
        IReadOnlyList<LimitsRow> rows = LimitsPlaceholders.Rows(
            agents, all, clientIds ?? requested ?? [],
            multiClient: clientIds is null, tabHidden, limitsHidden);

        // Round 11's P2 finding, corrected: retained data wins over a failed
        // refetch — QuotaSummaryText.LimitsState checks `agents.Count > 0`
        // before `snapshot.QuotaOutcome`, the same order this file's own
        // BuildQuotaSummary already applies to the sibling summary card. See
        // that method's own doc comment for why the earlier ordering (outcome
        // checked first) was wrong.
        // Overview with every card switched off while the payload has cards:
        // say so, not "No quota data yet" (macOS "No supported agents yet"
        // for an empty visible list). A client tab whose card is off draws no
        // card at all (LimitsCardFilter.HidesClientCard, at the callers: switched
        // off, or answered with nothing to draw).
        var payloadHasCards = all.Count > 0;
        if (clientIds is null && payloadHasCards && rows.Count == 0)
        {
            panel.Children.Add(Ui.Dim("No supported agents yet".Localized()));
            return panel;
        }

        switch (QuotaSummaryText.LimitsState(agents.Count > 0, snapshot.QuotaOutcome))
        {
            case AgentLimitsState.Failed:
                panel.Children.Add(Ui.Dim(QuotaSummaryText.CouldNotCheckLimits()));
                return panel;
            // Placeholder cards answer "still asking" themselves ("Checking…"),
            // as on macOS; the bare line is for when there is nothing to draw.
            case AgentLimitsState.Loading when rows.Count == 0:
                panel.Children.Add(Ui.Dim("No quota data yet.".Localized()));
                return panel;
            default:
                break;
        }

        // macOS windowRow settings: fill direction, density, pace policy.
        var asUsed = AppSettings.Store.GetBool("tokenbar.limits.asUsed", false);
        var layout = LimitsChartFold.ParseLayout(AppSettings.Store.GetString("tokenbar.limits.layout", "full"));
        var classic = layout == LimitsLayout.Classic;
        var metric = asUsed ? QuotaMetric.Used : QuotaMetric.Remaining;
        var paceMode = CurrentPaceMode();
        // macOS placeholderValueLabel: "No data" claims the provider was asked.
        var placeholderValue = (snapshot.QuotaAttempted ? "No data" : "Checking…").Localized();

        var now = DateTimeOffset.Now;
        var liveClients = AgentLimitsText.LiveClients(snapshot.Trace);
        // Only the multi-client card reorders, as on macOS (`reorderable`).
        var reorderable = clientIds is null;
        if (reorderable)
        {
            rows = LimitsCardOrder.Apply(
                rows, AppSettings.Store.GetString(ClientRegistry.TabOrderKey) ?? "");
        }

        var drag = reorderable ? new LimitsDrag(panel, rows) : null;
        foreach (var limitsRow in rows)
        {
            var agent = limitsRow.Snapshot;
            var id = limitsRow.ClientId;
            var section = new StackPanel { Spacing = 5 };
            // A Grid, not a horizontal StackPanel: the StackPanel measured the
            // label unbounded, so a long config-dir label was clipped with no
            // ellipsis. The label column is bounded and trims in the middle
            // (macOS AgentLimitsCard.swift:751), keeping the directory name.
            // Left-aligned so the header hugs a short label. The drag grip
            // takes the first column on a primary card of the multi-client
            // card; the plan is on the detail line ("email · plan"), as on
            // macOS, not in the header.
            var header = new Grid { ColumnSpacing = 6, HorizontalAlignment = HorizontalAlignment.Left };
            header.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            header.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            header.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            if (drag is not null && limitsRow.IsPrimary)
            {
                header.Children.Add(drag.Grip(id));
            }

            var icon = AgentIcon.Create(id, 14);
            Grid.SetColumn(icon, 1);
            header.Children.Add(icon);
            var account = agent?.Account ?? AccountIdentity.Of(id, null);
            var title = Ui.MiddleText(AccountLabel.Of(account, snapshot.Quota), 12, bold: true);
            title.HorizontalAlignment = HorizontalAlignment.Left;
            title.VerticalAlignment = VerticalAlignment.Center;
            ToolTipService.SetToolTip(title, AccountLabel.Detail(account) ?? title.Full);
            Grid.SetColumn(title, 2);
            header.Children.Add(title);

            var badge = AgentLimitsText.StatusBadge(agent, liveClients.Contains(id));
            section.Children.Add(Ui.Row(header, ToneText(badge.Text, 10, badge.Tone)));
            // Added before the section is filled; null when the card joined
            // its primary's drag group.
            if ((drag is null ? section : drag.Host(limitsRow, section)) is { } host)
            {
                panel.Children.Add(host);
            }

            // Above the main card's rows or error text, on a PC that had a
            // removed Antigravity route on.
            if (id == AccountLabel.AntigravityClientId && limitsRow.IsPrimary
                && AntigravityRemovedRoutesNotice.Shown(AppSettings.Antigravity))
            {
                section.Children.Add(Ui.Dim(AntigravityRemovedRoutesNotice.Text.Localized(), 11));
                var gotIt = new Button { Content = AntigravityRemovedRoutesNotice.Dismiss.Localized(), FontSize = 12 };
                gotIt.Click += (_, _) =>
                {
                    AntigravityRemovedRoutesNotice.Remove(AppSettings.Antigravity);
                    RenderContent(animated: false);
                };
                KeepsFocus(gotIt, "antigravity got it");
                section.Children.Add(gotIt);
            }

            if (agent is null)
            {
                if (id == "grok-bot")
                {
                    // macOS shows Grok Bot's sign-in line instead of rows.
                    section.Children.Add(Ui.Dim((snapshot.QuotaAttempted
                        ? "Sign in to Grok Bot on this PC, then refresh to see its weekly limits."
                        : "Loading Grok Bot limits…").Localized(), 10));
                    continue;
                }

                AddPlaceholderRows(section, id, classic, placeholderValue);
                continue;
            }

            // Ahead of the setup-placeholder branch below: "keychain-consent"
            // is a setup placeholder, and this card is its setup prompt.
            var consent = _grokBotWaiting.Decide(
                agent, AppSettings.GrokBotConsent.Stored, snapshot.Quota, snapshot.QuotaFailures);
            if (consent.Card != GrokBotConsent.Card.None)
            {
                section.Children.Add(BuildGrokBotConsent(consent, snapshot.Quota, snapshot.QuotaFailures));
                continue;
            }

            if (agent.IsSetupPlaceholder)
            {
                if (agent.Source == CursorQuotaGate.NeedsKeySource)
                {
                    // macOS #602: one secondary line, worded by whether Cursor
                    // sync is on (it is the only route to the sealed sign-in).
                    section.Children.Add(Ui.Dim(CursorQuotaGate.NeedsKeyLine(AppSettings.Store).Localized(), 10));
                }
                else if (AgentLimitsText.Setup(agent) is { } prompt)
                {
                    section.Children.Add(SetupPrompt(prompt));
                }
                else if (agent.Source != "unconfigured" && !string.IsNullOrEmpty(agent.Error))
                {
                    // ponytail: keychain-consent cards keep their raw error; their own prompt is W6a's.
                    section.Children.Add(Ui.Dim(agent.Error.Localized(), 11));
                }

                continue;
            }

            if (AgentLimitsText.Detail(agent) is { } detail)
            {
                var line = ToneText(detail.Text, 10, detail.IsError ? LimitsTone.Red : LimitsTone.Secondary);
                line.TextWrapping = TextWrapping.Wrap;
                line.MaxLines = 2;
                HoverTip.Attach(line, () => detail.Text);
                section.Children.Add(line);
            }

            // An error only colours the detail line and the badge: the core
            // returns the last-good windows with a transient error stamped on
            // them, and those still draw (macOS AgentLimitsCard.swift:771-787);
            // with nothing cached there are no windows, and the card shows the
            // red line alone.
            //
            // Chart layout draws each window's recorded quota history as a
            // curve instead of a bar. WindowCardText.Tabs — the same fold the
            // Session-window card already resolves its own samples through —
            // returns one WindowCardTab per live window in agent's own order
            // whenever the agent has windows (snapshot.Quota is non-null inside
            // this loop, so the live path runs even for an agent carrying an
            // error with last-good windows; the Session-window card blocks on
            // that error, this card keeps drawing them), so a
            // plain index zip against the same windows lines each tab up with
            // the window it belongs to.
            var windows = AgentLimitsText.BarWindows(agent);
            if (windows.Count == 0)
            {
                if (AgentLimitsText.DrawsPlaceholderRows(agent))
                {
                    AddPlaceholderRows(section, id, classic, placeholderValue);
                }

                AddCreditRow(section, agent);
                continue;
            }

            // The same tabs feed the trend, which is information rather than a
            // density option, so it appears in every layout and on every
            // surface — macOS passes the curves to the client tab's card too
            // (OverviewView.swift, QuotaView.swift:74).
            var tabs = WindowCardText.Tabs(
                snapshot.QuotaHistory, snapshot.Quota, agent.ClientId, agent.Account.AccountKey,
                now.ToUnixTimeMilliseconds());
            for (var i = 0; i < windows.Count; i++)
            {
                var window = windows[i];
                var row = UsagePace.RowPresentation(
                    window, paceMode, asUsed, classic, now);
                var samples = i < tabs.Count ? (tabs[i].ChartSamples ?? tabs[i].Active?.Samples) : null;
                var trend = AgentLimitsText.Trend(window, samples, now.ToUnixTimeMilliseconds());
                section.Children.Add(QuotaRow(
                    window, row, classic, metric,
                    layout == LimitsLayout.Chart ? samples : null, trend));
            }

            AddCreditRow(section, agent);
        }

        return panel;
    }

    /// <summary>A balance has no total, so it is a line of text and never a
    /// bar (macOS <c>creditRow</c>).</summary>
    private static void AddCreditRow(StackPanel section, AgentUsageSnapshot agent)
    {
        if (AgentLimitsText.CreditBalance(agent) is { } balance)
        {
            section.Children.Add(Ui.Row(
                Ui.Text("Credits".Localized(), 11, bold: true),
                Ui.Text(AgentLimitsText.CreditsLeft(balance), 10, 0.75)));
        }
    }

    /// <summary>macOS <c>placeholderRow</c> :1277-1296: the window label, an
    /// empty bar, and "No data" / "Checking…" (beside the label in Classic,
    /// under the bar otherwise).</summary>
    private static void AddPlaceholderRows(StackPanel section, string clientId, bool classic, string value)
    {
        foreach (var label in LimitsPlaceholders.Labels.GetValueOrDefault(clientId) ?? ["Limit"])
        {
            var root = new StackPanel { Spacing = 3 };
            root.Children.Add(Ui.Row(
                Ui.Text(label.Localized(), 11, bold: true),
                Ui.Text(classic ? value : "", 10, 0.5)));
            root.Children.Add(GaugeBar(0, 100, null, null, false));
            if (!classic)
            {
                root.Children.Add(Ui.Text(value, 10, 0.5));
            }

            section.Children.Add(root);
        }
    }

    // A grant the core accepted over a consent card; its card and exits live
    // in WaitingState.
    private readonly GrokBotConsent.WaitingState _grokBotWaiting = new();

    /// <summary>The Grok Bot consent prompt (source "keychain-consent"). On
    /// Windows this is the only question before Syrtis decrypts Grok Bot's
    /// sign-in — DPAPI never asks — so it states what is read and where it
    /// goes. After "Not now" it collapses to one line and keeps Allow: a
    /// decline has to be reversible where it was made. A grant keeps the card
    /// it was made on while the answer stays yes (GrokBotConsent.WaitingState);
    /// once Waiting ends, Allow is enabled again to re-send it. A stored yes
    /// with no grant recorded shows the full card (macOS parity).</summary>
    private FrameworkElement BuildGrokBotConsent(
        GrokBotConsent.Prompt prompt, AgentUsagePayload? shownQuota, int failedFetches)
    {
        var body = new StackPanel { Spacing = 6 };
        var text = Ui.Dim(prompt.Text.Localized(), 11);
        body.Children.Add(text);
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        var allow = new Button
        {
            Style = (Style)Application.Current.Resources["AccentButtonStyle"],
            FontSize = 12,
        };
        var notNow = new Button { Content = GrokBotConsent.Copy.NotNow.Localized(), FontSize = 12 };
        allow.Click += (_, _) =>
        {
            // A changed answer reaches the store's Changed handler, which
            // re-renders this card; the quota refetch comes from the
            // QuotaEpoch signal GrokBotConsent raises when the installed
            // grant changes (also when a stored yes the core never received
            // is allowed again). A failed setter leaves Allow enabled.
            if (!TryAnswerGrokBotConsent(true))
            {
                return;
            }

            _grokBotWaiting.Granted(prompt.Card, shownQuota, failedFetches);
            ApplyGrokBotButtons(prompt with { Waiting = true }, allow, notNow);
        };
        notNow.Click += (_, _) =>
        {
            if (!TryAnswerGrokBotConsent(false))
            {
                return;
            }

            text.Text = GrokBotConsent.Copy.Declined.Localized();
            notNow.Visibility = Visibility.Collapsed;
        };
        ApplyGrokBotButtons(prompt, allow, notNow);
        KeepsFocus(allow, "grok-bot allow");
        buttons.Children.Add(allow);
        if (prompt.ShowsNotNow)
        {
            KeepsFocus(notNow, "grok-bot not now");
            buttons.Children.Add(notNow);
        }

        body.Children.Add(buttons);
        return body;
    }

    // macOS: "Waiting for macOS…" with Not now disabled beside it.
    private static void ApplyGrokBotButtons(GrokBotConsent.Prompt prompt, Button allow, Button notNow)
    {
        allow.IsEnabled = !prompt.Waiting;
        allow.Content = prompt.Waiting
            ? GrokBotConsent.Copy.Waiting.Localized()
            : GrokBotConsent.Copy.Allow.LocalizedKey(GrokBotConsent.Copy.AllowEnglish);
        notNow.IsEnabled = prompt.NotNowEnabled;
    }

    private static bool TryAnswerGrokBotConsent(bool granted)
    {
        try
        {
            AppSettings.GrokBotConsent.Answer(granted);
            return true;
        }
        catch (Exception ex)
        {
            DevLog.Write($"grok-bot consent: answer failed: {ex.GetType().Name}");
            return false;
        }
    }

    private FrameworkElement BuildTrace(DashboardModel.Snapshot snapshot) =>
        Ui.TraceRows(
            snapshot.Trace,
            _selectedSet,
            AppSettings.Store.GetBool("tokenbar.trace.detailed", false));

    private FrameworkElement BuildStreaks(DashboardModel.Snapshot snapshot)
    {
        var stats = SliceStats ?? new UsageStats(snapshot.Graph, SliceSet);
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 24 };
        row.Children.Add(Metric("{0}d".Localized(stats.Streaks.Current), "current".Localized()));
        row.Children.Add(Metric("{0}d".Localized(stats.Streaks.Longest), "longest".Localized()));
        row.Children.Add(Metric(
            CostSurfaceProjection.BestDayText(
                stats.BestDay, snapshot.CostAuthoritative), "best day".Localized()));
        return row;
    }

    // ── Models lens ──────────────────────────────────────────────────────

    private UIElement BuildModels(DashboardModel.Snapshot snapshot)
    {
        var stack = new StackPanel { Spacing = 10 };
        var report = snapshot.Models;
        var entries = SelectedModelEntries(snapshot);
        var subtitleParts = new List<string>();
        if (report is not null)
        {
            subtitleParts.Add(CostSurfaceProjection.ModelsSubtitle(
                entries, snapshot.ModelsCostAuthoritative));
            if (snapshot.ModelsCostAuthoritative && report.PricingUpdatedAt is { } ts)
            {
                subtitleParts.Add("Prices updated {0}".Localized(Format.RelativeTime(ts)));
            }
        }

        // Token-kind legend header, the macOS Models card top row.
        var content = new StackPanel { Spacing = 10 };
        var legend = new WrapRow();
        (string Label, string Color)[] kinds =
        [
            ("Input".Localized(), Ui.TokenKinds[0].Color),
            ("Output".Localized(), Ui.TokenKinds[1].Color),
            ("Cache read".Localized(), Ui.TokenKinds[2].Color),
            ("Cache write".Localized(), Ui.TokenKinds[3].Color),
            ("Reasoning".Localized(), Ui.TokenKinds[4].Color),
        ];
        foreach (var (label, color) in kinds)
        {
            var item = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4 };
            item.Children.Add(new Microsoft.UI.Xaml.Shapes.Rectangle
            {
                Width = 8,
                Height = 8,
                RadiusX = 2,
                RadiusY = 2,
                Fill = Ui.BrushFromHex(color),
                VerticalAlignment = VerticalAlignment.Center,
            });
            item.Children.Add(Ui.Text(label, 10, 0.75));
            legend.Children.Add(item);
        }

        content.Children.Add(legend);
        content.Children.Add(BuildModelRows(snapshot, collapsible: false));
        stack.Children.Add(Ui.Card("Models".Localized(), content, string.Join(" · ", subtitleParts)));
        return stack;
    }

    /// <summary>Model rows for the current client selection
    /// (<see cref="ModelReportFold.TabEntries"/>): one row per <c>(client,
    /// model)</c> for one client, one per model and provider across several.
    /// One model can therefore be on several rows, so counts, the favorite and
    /// the provider label go through <see cref="ModelRows"/>.</summary>
    private List<ModelReportEntry> SelectedModelEntries(DashboardModel.Snapshot snapshot) =>
        [.. snapshot.Models?.TabEntries(SliceSet) ?? []];

    /// <summary>The model rows. <paramref name="collapsible"/> (the Overview
    /// card) caps them at <see cref="OverviewScope.ModelRowCap"/> behind a
    /// "Show N more" / "Show less" toggle; the Models lens lists every row,
    /// each with its cost share and an In·Out·CR·CW line (macOS ModelsView).</summary>
    private FrameworkElement BuildModelRows(DashboardModel.Snapshot snapshot, bool collapsible)
    {
        var panel = new StackPanel { Spacing = 8 };
        var entries = CostSurfaceProjection.OrderModels(
            SelectedModelEntries(snapshot), snapshot.ModelsRankByCost).ToList();
        var listed = entries;
        var toggle = (string?)null;
        if (collapsible)
        {
            (var shown, toggle) = OverviewScope.ModelRows(entries.Count, _modelsExpanded);
            entries = entries.Take(shown).ToList();
        }

        if (entries.Count == 0)
        {
            panel.Children.Add(Ui.Dim("No model usage in this range".Localized()));
            return panel;
        }

        var colors = SliceColors(snapshot);
        // From every row, not only the shown ones (macOS ModelBreakdownCard):
        // a collapsed card still labels a row whose other provider row is hidden.
        var repeated = listed.RepeatedModels();
        foreach (var entry in entries)
        {
            var block = new StackPanel { Spacing = 3 };
            // A Grid, not a horizontal StackPanel: a StackPanel measures the
            // name unbounded so it never trims, and a long model id would push
            // the share out of the column. Left-aligned so the share sits right
            // after a short name (macOS ModelsView: name truncates, share stays).
            // Centred, not stretched: the row stays one line high, so the disc
            // and the provider label sit on the name's line, and in the Overview
            // card (where Ui.Row gives it the two-line trailing column's height)
            // the whole row sits in the middle. At the top it read as part of
            // the row above: measured on host 188 at 200%, 26 px from the bar
            // above against 33 px to its own bar; centred it is 38 against 22.
            var name = new Grid
            {
                ColumnSpacing = 6,
                HorizontalAlignment = HorizontalAlignment.Left,
                VerticalAlignment = VerticalAlignment.Center,
            };
            name.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            name.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            name.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            // The provider column only on a row that shows one: an empty Auto
            // column would still add a ColumnSpacing gap before the share.
            var labelled = repeated.Contains(entry.Model);
            if (labelled)
            {
                name.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            }

            var (discHost, discGlow) = GlowingDisc(colors.Color(entry.Provider, entry.Model));
            // A transform, not a margin: the row's measured height stays the name's.
            discHost.RenderTransform = new TranslateTransform { Y = ModelDiscDrop };
            name.Children.Add(discHost);
            var modelText = Ui.MiddleText(entry.Model, 11);
            Grid.SetColumn(modelText, 1);
            name.Children.Add(modelText);
            if (labelled)
            {
                // Beside the name, as macOS: a model on several rows (one per
                // provider in a multi-client tab) needs it to tell them apart.
                // Auto column after the star one, so the name trims first.
                // Only the fixed key is localized: an engine provider id that
                // happens to equal a string-table key must stay as it is.
                var providerText = Ui.Text(
                    entry.Provider.Length == 0 ? entry.ProviderLabel().Localized() : entry.Provider, 10, 0.5);
                providerText.VerticalAlignment = VerticalAlignment.Center;
                providerText.TextWrapping = TextWrapping.NoWrap;
                providerText.TextTrimming = TextTrimming.CharacterEllipsis;
                Grid.SetColumn(providerText, 2);
                name.Children.Add(providerText);
            }

            if (!collapsible
                && CostSurfaceProjection.ModelShare(entry, listed, snapshot.ModelsCostAuthoritative) is { } share)
            {
                var shareText = Ui.Text(share, 10, 0.5);
                shareText.VerticalAlignment = VerticalAlignment.Center;
                Grid.SetColumn(shareText, labelled ? 3 : 2);
                name.Children.Add(shareText);
            }

            // Right column, macOS style: tokens over cost.
            var trailing = new StackPanel { HorizontalAlignment = HorizontalAlignment.Right };
            var tokensText = Ui.Text(Format.CompactTokens(entry.Total), 11, 0.9);
            tokensText.HorizontalAlignment = HorizontalAlignment.Right;
            // Token-aware: a model the engine could not price reads "—", not
            // "$0.00" beside its own token count.
            var costText = Ui.Text(
                CostSurfaceProjection.CostText(
                    entry.Total, entry.Cost, snapshot.ModelsCostAuthoritative), 10, 0.65);
            costText.HorizontalAlignment = HorizontalAlignment.Right;
            trailing.Children.Add(tokensText);
            trailing.Children.Add(ModelCostCell(
                costText,
                CostSurfaceProjection.CostWarning(entry, snapshot.ModelsCostAuthoritative)));
            if (collapsible)
            {
                block.Children.Add(Ui.Row(name, trailing));
            }
            else
            {
                // The name and its token split stack in the left column, beside
                // the two-line trailing column (macOS ModelsView's VStack). In
                // the stack the name row is one line high, so the share centres
                // on the name rather than on the taller row.
                // Indented past the disc (8) and its gap (6), under the name.
                var split = new StackPanel
                {
                    Orientation = Orientation.Horizontal,
                    Spacing = 8,
                    Margin = new Thickness(14, 0, 0, 0),
                };
                foreach (var (label, value) in CostSurfaceProjection.ModelTokenSplit(entry))
                {
                    var kind = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 3 };
                    kind.Children.Add(Ui.Text(label, 10, 0.45));
                    kind.Children.Add(Ui.Text(value, 10, 0.7));
                    split.Children.Add(kind);
                }

                var left = new StackPanel { Spacing = 2 };
                left.Children.Add(name);
                left.Children.Add(split);
                block.Children.Add(Ui.Row(left, trailing));
            }

            var tokenBar = TokenKindBar(entry);
            var barHost = new Grid { Height = 4 };
            // White alpha brightens each segment; the accent edge reads as a halo.
            var barGlow = new Border
            {
                Background = new SolidColorBrush(HoverGlowFill),
                BorderBrush = new SolidColorBrush(Colors.Transparent),
                BorderThickness = new Thickness(1),
                CornerRadius = new CornerRadius(1),
                IsHitTestVisible = false,
                Opacity = 0,
                RenderTransform = new ScaleTransform { ScaleX = 1, ScaleY = 1.75 },
                RenderTransformOrigin = new Windows.Foundation.Point(0.5, 0.5),
            };
            barHost.Children.Add(tokenBar);
            barHost.Children.Add(barGlow);
            block.Children.Add(barHost);
            var captured = entry;
            // One row target covers the disc and bar so their hover state cannot drift.
            AttachHoverOutline(block, hovered =>
            {
                if (hovered)
                {
                    var accent = HoverOutlineBrush();
                    barGlow.BorderBrush = accent;
                    discGlow.Stroke = accent;
                }

                barGlow.Opacity = hovered ? 1 : 0;
                discGlow.Opacity = hovered ? 1 : 0;
            });
            HoverTip.AttachRich(
                block,
                () => ModelTip(captured, colors, snapshot.ModelsCostAuthoritative));
            panel.Children.Add(block);
        }

        if (toggle is not null)
        {
            var more = LensPill("models more", toggle, false);
            more.HorizontalAlignment = HorizontalAlignment.Center;
            more.Click += (_, _) => { _modelsExpanded = !_modelsExpanded; RenderContent(false); };
            panel.Children.Add(more);
        }

        return panel;
    }

    // Hover brightening for the model bar and its disc. Tuned down from the
    // first attempt, which read as washed-out rather than lit; white over a
    // saturated fill loses colour faster than it gains brightness.
    private static readonly Color HoverGlowFill = Color.FromArgb(48, 255, 255, 255);

    /// <summary>A provider disc plus its hover glow. The fixed host keeps the
    /// disc's arranged size while the glow scales out, so lighting one up never
    /// moves the row. Used by the Models lens and by the per-model rows inside
    /// an expanded Daily entry, which must light up the same way.</summary>
    /// <summary>How far a model row's disc sits below the centre of the name's
    /// line box. Centred there it reads high: an 11 px line has more room above
    /// the lowercase letters than below, so the letters' middle is lower than
    /// the box's. Measured on host 188 at 200% (2026-11-12): with no drop the
    /// disc's centre was 5 px above the x-height's centre in every row, and
    /// with a drop of 2 it was still 1.5 px above.</summary>
    private const double ModelDiscDrop = 2.75;

    private static (Grid Host, Ellipse Glow) GlowingDisc(string hex, double size = 8)
    {
        var disc = Ui.Disc(hex, size);
        var glow = new Ellipse
        {
            Width = size,
            Height = size,
            Fill = new SolidColorBrush(HoverGlowFill),
            Stroke = new SolidColorBrush(Colors.Transparent),
            StrokeThickness = 1,
            IsHitTestVisible = false,
            Opacity = 0,
            RenderTransform = new ScaleTransform { ScaleX = 1.35, ScaleY = 1.35 },
            RenderTransformOrigin = new Windows.Foundation.Point(0.5, 0.5),
        };
        var host = new Grid
        {
            Width = size,
            Height = size,
            VerticalAlignment = VerticalAlignment.Center,
        };
        host.Children.Add(disc);
        host.Children.Add(glow);
        return (host, glow);
    }

    // Keep hover state attached to the target; visual changes do not alter
    // measured or arranged bounds while the tooltip follows the pointer.
    private static void AttachHoverOutline(
        FrameworkElement target, Action<bool> setVisible)
    {
        // A panel with no Background is hit-tested only where its children are,
        // so the gap between a row's left and right columns would fire
        // PointerExited while the pointer is still inside the lit row. Every
        // hover target routes through here, so one guard covers them all.
        if (target is Panel panel && panel.Background is null)
        {
            panel.Background = new SolidColorBrush(Colors.Transparent);
        }

        target.PointerEntered += (_, _) => setVisible(true);
        target.PointerExited += (_, _) => setVisible(false);
        target.Unloaded += (_, _) => setVisible(false);
    }

    private Brush HoverOutlineBrush() =>
        (Brush)Application.Current.Resources["AccentFillColorDefaultBrush"];

    // ── Daily lens ───────────────────────────────────────────────────────

    /// <summary>One model stripe inside an expanded Daily or Monthly card:
    /// provider-tinted disc, model (merged across clients by
    /// <see cref="DailyRows.ByModel"/>), tokens and cost, with the
    /// disc and the row outline lighting together on hover so the rich tooltip
    /// points at an unambiguous row. Shared so the two lenses cannot drift —
    /// the hover/glow/tooltip wiring is the fiddly part, and a copy of it is
    /// exactly where a divergence would hide.</summary>
    private FrameworkElement ModelStripeRow(
        ContributionClient client, ModelColorMap colors, bool authoritative)
    {
        var name = new Grid
        {
            ColumnSpacing = 6,
            Margin = new Thickness(12, 0, 0, 0),
        };
        name.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        name.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        var (subDiscHost, subDiscGlow) =
            GlowingDisc(colors.Color(client.ProviderId, client.ModelId), 6);
        name.Children.Add(subDiscHost);
        // Middle-trimmed (macOS DailyView.swift:210) in a bounded column.
        var subName = Ui.MiddleText(client.ModelId, 10, 0.85);
        Grid.SetColumn(subName, 1);
        name.Children.Add(subName);
        // Token-aware, like the Models row: this sub-row's hover card is the
        // same ModelTip (attached below), which reads "—" for an unpriced model,
        // and a row must not say "$0.00" while its own tooltip says "—".
        var row = Ui.Row(
            name,
            Ui.Text(
                $"{Format.CompactTokens(client.Tokens.Total)} · "
                    + CostSurfaceProjection.CostText(
                        client.Tokens.Total, client.Cost, authoritative),
                10,
                0.7));

        // Highlight the sub-row itself, not the card enclosing it: the tooltip
        // describes this model, and lighting the whole card points at the
        // wrong thing.
        var rowGlow = new Border
        {
            BorderBrush = new SolidColorBrush(Colors.Transparent),
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(3),
            IsHitTestVisible = false,
            Opacity = 0,
        };
        var rowHost = new Grid();
        rowHost.Children.Add(row);
        rowHost.Children.Add(rowGlow);
        AttachHoverOutline(rowHost, hovered =>
        {
            if (hovered)
            {
                var accent = HoverOutlineBrush();
                subDiscGlow.Stroke = accent;
                rowGlow.BorderBrush = accent;
            }

            subDiscGlow.Opacity = hovered ? 1 : 0;
            rowGlow.Opacity = hovered ? 0.55 : 0;
        });
        HoverTip.AttachRich(rowHost, () => ModelTip(client, colors, authoritative));
        return rowHost;
    }

    /// <summary>A day or a month: its line, which opens and closes it, and
    /// while it is open (<paramref name="clients"/> given) the models below.
    /// A row inside the lens card, as macOS lists them inside one DashCard: no
    /// card fill of its own.</summary>
    private StackPanel DrillDownRow(
        string title, string summary, string key, IReadOnlyList<ContributionClient>? clients,
        ModelColorMap colors, bool authoritative, Action change)
    {
        var line = Ui.Row(Ui.Text(title, 12, bold: true), Ui.Text(summary, 11, 0.8));
        line.Margin = new Thickness(0, 4, 0, 4);
        var row = new StackPanel();
        row.Children.Add(RowButton(line, $"{title}, {summary}", key, new Thickness(4, 0, 4, 0), change));
        if (clients is null)
        {
            return row;
        }

        var models = new StackPanel { Spacing = 4, Margin = new Thickness(0, 0, 0, 4) };
        foreach (var client in CostSurfaceProjection.OrderContributionClients(
            DailyRows.ByModel(clients), authoritative))
        {
            models.Children.Add(ModelStripeRow(client, colors, authoritative));
        }

        row.Children.Add(models);
        return row;
    }

    private UIElement BuildDaily(DashboardModel.Snapshot snapshot)
    {
        var panel = new StackPanel { Spacing = 6 };
        var colors = SliceColors(snapshot);
        var days = DailyRows.Build(snapshot.Graph, SliceClients);
        if (days.Count == 0)
        {
            panel.Children.Add(Ui.Dim("No usage in this range".Localized()));
        }
        else if (DrillDownSummary.ScopeLine(DailyRows.TurnScope(SliceClients)) is { } scope)
        {
            panel.Children.Add(Ui.Dim(scope));
        }

        foreach (var selectedDay in days)
        {
            var date = selectedDay.Date;
            var open = _expandedDay == date;
            panel.Children.Add(DrillDownRow(
                Format.MonthDay(date), DrillDownSummary.Text(selectedDay, snapshot.CostAuthoritative),
                $"day {date}", open ? selectedDay.Clients : null, colors, snapshot.CostAuthoritative,
                () => _expandedDay = open ? null : date));
        }

        return Ui.Card(
            "Daily".Localized(), panel, DrillDownSummary.ActiveDays(days.Count));
    }

    // ── Monthly lens ─────────────────────────────────────────────────────

    /// <summary>"Monthly" lens: one card per calendar month, most recent
    /// first, expanding to the model stripes folded across that month's days.
    /// Structurally a sibling of BuildDaily rather than a generalisation of it
    /// — macOS keeps DailyView and MonthlyView separate too — but the stripe
    /// row itself is shared so the drill-downs cannot drift.</summary>
    private UIElement BuildMonthly(DashboardModel.Snapshot snapshot)
    {
        var panel = new StackPanel { Spacing = 6 };
        var colors = SliceColors(snapshot);
        var months = MonthlyRows.Build(snapshot.Graph, SliceClients);
        if (months.Count == 0)
        {
            panel.Children.Add(Ui.Dim("No usage in this range".Localized()));
        }
        else if (DrillDownSummary.ScopeLine(DailyRows.TurnScope(SliceClients)) is { } scope)
        {
            panel.Children.Add(Ui.Dim(scope));
        }

        foreach (var month in months)
        {
            var key = month.Month;
            var open = _expandedMonth == key;
            panel.Children.Add(DrillDownRow(
                Format.MonthYear(key), DrillDownSummary.Text(month, snapshot.CostAuthoritative),
                $"month {key}", open ? month.Clients : null, colors, snapshot.CostAuthoritative,
                () => _expandedMonth = open ? null : key));
        }

        return Ui.Card(
            "Monthly".Localized(), panel, DrillDownSummary.ActiveMonths(months.Count));
    }

    // ── Hourly lens ──────────────────────────────────────────────────────

    private UIElement BuildHourly(DashboardModel.Snapshot snapshot)
    {
        var stack = new StackPanel { Spacing = 10 };
        if (snapshot.Hourly is not { } hourly)
        {
            // Round 11's P2 finding, same defect class as BuildLimits: a null
            // Hourly used to render as "Loading" unconditionally, so a lane
            // that asked and threw (HourlyOutcome == Failed) looked identical
            // to a cold-start read still in flight.
            var message = snapshot.HourlyOutcome == WindowEquivalence.FetchOutcome.Failed
                ? "Hourly usage could not be read. It will be retried.".Localized()
                : "Loading hourly data…".Localized();
            stack.Children.Add(Ui.Card("Hourly".Localized(), Ui.Dim(message)));
            return stack;
        }

        var toggle = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4 };
        foreach (var mode in new[] { HourlyMode.Timeline, HourlyMode.Profile })
        {
            var pill = LensPill(
                $"hourly {mode}",
                (mode == HourlyMode.Profile ? "Profile" : "Timeline").Localized(),
                _hourlyMode == mode);
            pill.Click += (_, _) =>
            {
                _hourlyMode = mode;
                AppSettings.Store.SetString(HourlyLens.ModeKey, HourlyLens.RawValue(mode));
                // macOS resets the window on a mode switch, so a long timeline
                // is not kept mounted (HourlyView.swift:134-138).
                _hourlyWindow = HourlyLens.TimelineInitial;
                RenderContent(false);
            };
            toggle.Children.Add(pill);
        }

        var timeline = HourlyLens.Timeline(hourly.Entries);
        var profile = HourlyLens.Profile(hourly.Entries);
        var authoritative = snapshot.CostAuthoritative;
        var panel = new StackPanel { Spacing = 3 };
        if (!HourlyLens.HasData(_hourlyMode, timeline, profile))
        {
            panel.Children.Add(Ui.Dim("No usage in this range".Localized()));
        }
        else if (_hourlyMode == HourlyMode.Profile)
        {
            var max = Math.Max(1, profile.Max(b => b.Tokens));
            for (var h = 0; h < 24; h++)
            {
                // No live highlight: an hour of day folds every date, so it is
                // not the live slot (macOS passes isCurrent: false here).
                panel.Children.Add(HourRow(
                    $"{h:D2}:00", 38, profile[h].Tokens, profile[h].Cost, max,
                    isCurrent: false, authoritative));
            }
        }
        else
        {
            // Invariant: the engine's entry.Hour keys are Gregorian "yyyy-MM-dd
            // HH:00"; a non-Gregorian ambient calendar (th-TH Buddhist, etc.)
            // would render a different year here and the current-hour highlight
            // would never match.
            var currentSlot = DateTime.Now.ToString(
                "yyyy-MM-dd HH:00", System.Globalization.CultureInfo.InvariantCulture);
            var max = Math.Max(1, timeline.Max(e => e.Total));
            foreach (var entry in timeline.Take(_hourlyWindow))
            {
                // "YYYY-MM-DD HH:00" → "MM-DD HH:00", as macOS labels the row.
                panel.Children.Add(HourRow(
                    entry.Hour.Length > 5 ? entry.Hour[5..] : entry.Hour, 74,
                    entry.Total, entry.Cost, max, entry.Hour == currentSlot, authoritative));
            }

            if (HourlyLens.ShowMore(_hourlyWindow, timeline.Count) is { } label)
            {
                var more = LensPill("hourly more", label, false);
                more.HorizontalAlignment = HorizontalAlignment.Center;
                more.Click += (_, _) =>
                {
                    _hourlyWindow = Math.Min(_hourlyWindow + HourlyLens.TimelineStep, timeline.Count);
                    RenderContent(false);
                };
                panel.Children.Add(more);
            }
        }

        var card = Ui.Card(
            HourlyLens.Title(_hourlyMode),
            panel,
            HourlyLens.Subtitle(_hourlyMode, timeline, profile, authoritative),
            toggle);
        stack.Children.Add(card);
        return stack;
    }

    /// <summary>One Hourly row, both modes (HourlyView.swift hourRow): label,
    /// token bar (green on the live hour), tokens, then cost. Zero tokens leave
    /// both columns blank so an idle hour reads as idle.</summary>
    private static Grid HourRow(
        string label, double labelWidth, long tokens, double cost, long max,
        bool isCurrent, bool authoritative)
    {
        var row = new Grid { ColumnSpacing = 8 };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(labelWidth) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(44) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(52) });
        var text = Ui.Text(label, 10, isCurrent ? 1.0 : 0.7);
        if (isCurrent)
        {
            text.Foreground = Ui.BrushFromHex("#22c55e");
        }

        row.Children.Add(text);
        var bar = Ui.ShareBar(tokens / (double)max, isCurrent ? "#22c55e" : "#3b82f6");
        bar.VerticalAlignment = VerticalAlignment.Center;
        Grid.SetColumn(bar, 1);
        row.Children.Add(bar);
        var count = Ui.Text(tokens > 0 ? Format.CompactTokens(tokens) : "", 10, 0.7);
        count.HorizontalAlignment = HorizontalAlignment.Right;
        Grid.SetColumn(count, 2);
        row.Children.Add(count);
        var money = Ui.Text(
            tokens > 0 || cost > 0 ? CostSurfaceProjection.HourlyCost(tokens, cost, authoritative) : "",
            10);
        money.HorizontalAlignment = HorizontalAlignment.Right;
        Grid.SetColumn(money, 3);
        row.Children.Add(money);
        return row;
    }

    // ── Stats lens ───────────────────────────────────────────────────────

    private UIElement BuildStats(DashboardModel.Snapshot snapshot)
    {
        var stack = new StackPanel { Spacing = 10 };
        stack.Children.Add(BuildUsageChartCard(snapshot));

        var stats = SliceStats ?? new UsageStats(snapshot.Graph, SliceSet);
        var authoritative = snapshot.CostAuthoritative;
        var summary = new StackPanel { Spacing = 12 };
        var sentence = new TextBlock { FontSize = 14, TextWrapping = TextWrapping.Wrap };
        sentence.Inlines.Add(new Microsoft.UI.Xaml.Documents.Run { Text = "Your total spending is ".Localized() });
        var amount = new Microsoft.UI.Xaml.Documents.Run
        {
            Text = StatsSummary.Spending(stats, authoritative),
            FontWeight = Microsoft.UI.Text.FontWeights.SemiBold,
        };
        if (authoritative)
        {
            amount.Foreground = Ui.BrushFromHex(StatsAccentGreen);
        }

        sentence.Inlines.Add(amount);
        summary.Children.Add(sentence);

        var grid = new Grid { ColumnSpacing = 16, RowSpacing = 10 };
        for (var c = 0; c < 3; c++)
        {
            grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        }

        var cells = StatsSummary.Cells(stats, authoritative);
        for (var i = 0; i < cells.Count; i++)
        {
            if (i % 3 == 0)
            {
                grid.RowDefinitions.Add(new RowDefinition());
            }

            var cell = Metric(cells[i].Value, cells[i].Label);
            if (cells[i].Accent)
            {
                ((TextBlock)cell.Children[0]).Foreground = Ui.BrushFromHex(StatsAccentGreen);
            }

            Grid.SetColumn(cell, i % 3);
            Grid.SetRow(cell, i / 3);
            grid.Children.Add(cell);
        }

        summary.Children.Add(grid);

        var lines = new StackPanel { Spacing = 5 };
        if (CostSurfaceProjection.FavoriteModel(SelectedModelEntries(snapshot), snapshot.ModelsRankByCost)
            is { } favorite)
        {
            // Label, then the dot and a name that trims rather than pushing
            // the label out: a model id can outrun the card (macOS truncates
            // it in the middle). The name's star column takes what the label
            // leaves, so it trims at any card width.
            var row = new Grid { ColumnSpacing = 8 };
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            row.Children.Add(Ui.Dim("Favorite model".Localized(), 11));
            var name = new Grid { ColumnSpacing = 5, HorizontalAlignment = HorizontalAlignment.Right };
            name.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            name.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            var disc = Ui.Disc(
                SliceColors(snapshot).Color(favorite.Provider, favorite.Model), 7);
            disc.VerticalAlignment = VerticalAlignment.Center;
            name.Children.Add(disc);
            var text = Ui.MiddleText(favorite.Model, 11);
            Grid.SetColumn(text, 1);
            name.Children.Add(text);
            Grid.SetColumn(name, 1);
            row.Children.Add(name);
            lines.Children.Add(row);
        }

        if (StatsSummary.BestDay(stats, authoritative) is { } bestDay)
        {
            lines.Children.Add(Ui.Row(Ui.Dim("Best day".Localized(), 11), Ui.Text(bestDay, 11)));
        }

        if (lines.Children.Count > 0)
        {
            summary.Children.Add(lines);
        }

        // The macOS summary card has no title (StatsView.swift:47-106), so it
        // is the Ui.Card body without the header row.
        stack.Children.Add(new Border
        {
            Background = (Brush)Application.Current.Resources["CardBackgroundFillColorDefaultBrush"],
            CornerRadius = new CornerRadius(8),
            Padding = new Thickness(12),
            Child = summary,
        });
        // macOS places the attribution card directly after the summary
        // (StatsView.swift:34-45). Streaks are two of the summary's cells, so
        // Stats has no Streaks card.
        // The selected devices' model report has not arrived: a fixed line, and
        // never this PC's own report in its place (macOS StatsView).
        stack.Children.Add(_frame?.ModelsNote is { } modelsNote
            ? Ui.Dim(modelsNote)
            : BuildAttributionCard(snapshot));
        return stack;
    }

    /// <summary>The Stats spend accent, macOS StatsView.swift's #22c55e.</summary>
    private const string StatsAccentGreen = "#22c55e";

    // ── usage-attribution breakdown card (UsageAttributionBreakdownCard.swift) ──

    // RowTint (UsageAttributionBreakdownCard.swift:112-135). `assigned` gets no
    // fill; the two non-subscription buckets are tinted because they mean
    // opposite things — excluded is money actually charged, unassigned is work
    // left for the user.
    private const double AttributionRowFillOpacity = 0.12; // .opacity(0.12)
    private const string AttributionUnassignedFillColor = "#3b82f6";
    private const string AttributionAmountGreen = "#22c55e";

    private UIElement BuildAttributionCard(DashboardModel.Snapshot snapshot)
    {
        var report = snapshot.Models;
        var confirmed = UsageAttribution.Confirmed(AppSettings.Store).Records;
        // ApplyGraphRequestStart drops the whole snapshot when the query (year)
        // changes, so Models is either null or from the same query as the
        // selected _model.Year. During a same-query refresh it may still be the
        // previous generation's report; its rows are kept, not re-fetched yet.
        var rows = report is null
            ? null
            : UsageAttributionBreakdown.Rows(report.Entries, SliceClients, confirmed);

        var range = string.IsNullOrEmpty(_model?.Year) ? "All years".Localized() : _model!.Year;
        var singleClient = OverviewScope.SingleClient(_activeClientTab);
        var subtitle = singleClient is null
            ? range
            : UsageAttributionPage.Copy.Source.Localized(range, ClientRegistry.ShortName(singleClient));

        UIElement content;
        if (rows is null)
        {
            // Windows has no ModelsAttempted flag the way Hourly/Agents do, so
            // "still loading" and "the request finished without one" collapse
            // into one state here.
            content = Ui.Dim("Loading…".Localized());
        }
        else if (rows.Count == 0)
        {
            content = Ui.Dim("No attributed usage in this range.".Localized());
        }
        else
        {
            var panel = new StackPanel { Spacing = 6 };
            if (confirmed.Count == 0)
            {
                // A link, as macOS makes it a button into Settings → Usage
                // attribution (UsageAttributionBreakdownCard.swift:95-104).
                panel.Children.Add(SettingsLink(
                    "Nothing is classified yet. Classify sources in Settings › Usage attribution.".Localized(),
                    () => TrayService.OpenAttributionSettings?.Invoke()));
            }

            foreach (var row in rows)
            {
                panel.Children.Add(BuildAttributionRow(row, snapshot.ModelsCostAuthoritative));
            }

            content = panel;
        }

        return Ui.Card("API-list-price equivalent".Localized(), content, subtitle);
    }

    private UIElement BuildAttributionRow(UsageAttributionBreakdown.Row row, bool costAuthoritative)
    {
        string label;
        string? fillHex;
        string amountHex;
        bool assignedStyle;
        switch (row.State.Kind)
        {
            case UsageAttribution.StateKind.Assigned:
                label = UsageAttributionPage.Copy.Assigned.Localized(
                    ClientRegistry.ShortName(row.State.Target!));
                fillHex = null;
                amountHex = AttributionAmountGreen;
                assignedStyle = true;
                break;
            case UsageAttribution.StateKind.Excluded:
                label = UsageAttributionPage.Copy.Excluded.Localized();
                fillHex = PaceOrange;
                amountHex = PaceOrange;
                assignedStyle = false;
                break;
            default:
                label = UsageAttributionPage.Copy.Unassigned.Localized();
                fillHex = AttributionUnassignedFillColor;
                amountHex = AttributionAmountGreen;
                assignedStyle = false;
                break;
        }

        var grid = new Grid { ColumnSpacing = 8 };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto, MinWidth = 52 });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto, MinWidth = 76 });

        var labelText = Ui.Text(label, 11, assignedStyle ? 0.6 : 1.0, bold: !assignedStyle);
        Grid.SetColumn(labelText, 0);
        grid.Children.Add(labelText);

        var tokensText = Ui.Text(Format.CompactTokens(row.Tokens), 11);
        tokensText.HorizontalAlignment = HorizontalAlignment.Right;
        Grid.SetColumn(tokensText, 1);
        grid.Children.Add(tokensText);

        var amountText = Ui.Text(
            CostSurfaceProjection.CostText(row.Tokens, row.Cost, costAuthoritative), 11);
        amountText.Foreground = Ui.BrushFromHex(amountHex);
        amountText.HorizontalAlignment = HorizontalAlignment.Right;
        Grid.SetColumn(amountText, 2);
        grid.Children.Add(amountText);

        Brush background;
        if (fillHex is null)
        {
            background = new SolidColorBrush(Colors.Transparent);
        }
        else
        {
            var brush = Ui.BrushFromHex(fillHex);
            brush.Opacity = AttributionRowFillOpacity;
            background = brush;
        }

        return new Border
        {
            Padding = new Thickness(6, 3, 6, 3),
            CornerRadius = new CornerRadius(6),
            Background = background,
            Child = grid,
        };
    }

    // ── Agents lens ──────────────────────────────────────────────────────

    private UIElement BuildAgents(DashboardModel.Snapshot snapshot)
    {
        var stack = new StackPanel { Spacing = 10 };
        if (snapshot.Agents is not { } agents)
        {
            // Same fix as BuildHourly, same reason: Failed and NotAttempted
            // both used to render "Loading agent data…".
            var message = snapshot.AgentsOutcome == WindowEquivalence.FetchOutcome.Failed
                ? "Agent usage could not be read. It will be retried.".Localized()
                : "Loading agent data…".Localized();
            stack.Children.Add(Ui.Card("Agents".Localized(), Ui.Dim(message)));
            return stack;
        }

        var panel = new StackPanel { Spacing = 8 };
        var entries = CostSurfaceProjection.OrderAgents(
            agents.Entries, snapshot.CostAuthoritative);
        var maxCost = CostSurfaceProjection.AgentScale(
            entries, snapshot.CostAuthoritative);
        foreach (var entry in entries)
        {
            // macOS AgentsView row: name and share, the bar, then the source
            // clients beside messages · tokens · cost.
            var block = new StackPanel { Spacing = 3 };
            block.Children.Add(Ui.Row(
                Ui.MiddleText(CostSurfaceProjection.AgentLabel(entry.Agent), 11, bold: true),
                Ui.Text(
                    CostSurfaceProjection.AgentShare(entry, entries, snapshot.CostAuthoritative),
                    10,
                    0.6)));
            block.Children.Add(Ui.ShareBar(
                CostSurfaceProjection.AgentBarValue(
                    entry, snapshot.CostAuthoritative) / maxCost,
                "#3b82f6"));
            block.Children.Add(Ui.Row(
                Ui.Dim(string.Join(" · ", entry.Clients.Select(ClientRegistry.ShortName)), 9),
                Ui.Text(
                    "{0} msgs".Localized(entry.Messages)
                        + $" · {Format.CompactTokens(entry.Total)} · "
                        + CostSurfaceProjection.CostText(
                            entry.Total, entry.Cost, snapshot.CostAuthoritative),
                    10,
                    0.75)));
            panel.Children.Add(block);
        }

        if (entries.Count == 0)
        {
            panel.Children.Add(Ui.Dim("No agent activity in this range".Localized()));
        }

        stack.Children.Add(Ui.Card(
            CostSurfaceProjection.AgentsTitle(snapshot.CostAuthoritative),
            panel,
            CostSurfaceProjection.AgentsHeader(entries, snapshot.CostAuthoritative)));
        return stack;
    }

    // ── shared pieces ────────────────────────────────────────────────────

    /// <summary>Secondary-colored underlined text that opens a Settings page:
    /// the macOS plain-style underlined button. A HyperlinkButton for the hand
    /// cursor and keyboard focus.</summary>
    private HyperlinkButton SettingsLink(string text, Action open)
    {
        var link = new HyperlinkButton
        {
            Content = new TextBlock
            {
                Text = text,
                FontSize = 11,
                TextWrapping = TextWrapping.Wrap,
                TextDecorations = Windows.UI.Text.TextDecorations.Underline,
            },
            Padding = new Thickness(0),
            Foreground = (Brush)Application.Current.Resources["TextFillColorSecondaryBrush"],
        };
        link.Click += (_, _) => open();
        KeepsFocus(link, $"link {text}");
        return link;
    }

    private static StackPanel Metric(string value, string label)
    {
        var cell = new StackPanel();
        cell.Children.Add(Ui.Text(value, 16, bold: true));
        cell.Children.Add(Ui.Dim(label, 10));
        return cell;
    }

    private Button LensPill(string key, string text, bool active)
    {
        var pill = new Button
        {
            Content = text,
            FontSize = 10,
            Padding = new Thickness(8, 3, 8, 3),
            Opacity = active ? 1.0 : 0.6,
            FontWeight = active
                ? Microsoft.UI.Text.FontWeights.SemiBold
                : Microsoft.UI.Text.FontWeights.Normal,
        };
        KeepsFocus(pill, key);
        return pill;
    }

    /// <summary>A whole row as a button, so the keyboard and a screen reader
    /// reach it.</summary>
    /// <param name="fill">How far its hover fill goes past the content. The
    /// margin takes that back, so the row stays where a plain one would be.</param>
    private Button RowButton(UIElement content, string name, string key, Thickness fill, Action change)
    {
        var button = new Button
        {
            Content = content,
            Background = new SolidColorBrush(Colors.Transparent),
            BorderThickness = new Thickness(0),
            Padding = fill,
            Margin = new Thickness(-fill.Left, -fill.Top, -fill.Right, -fill.Bottom),
            HorizontalAlignment = HorizontalAlignment.Stretch,
            HorizontalContentAlignment = HorizontalAlignment.Stretch,
        };
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(button, name);
        KeepsFocus(button, key);
        button.Click += (_, _) =>
        {
            change();
            RenderContent(animated: false);
        };
        return button;
    }

    private sealed record FocusKey(string Value);

    /// <summary>Every draw replaces the whole page, after a click and after each
    /// refresh, and the keyboard focus would go to some other button. The control
    /// drawn with the same key takes it over (see KeptFocus). The key names what
    /// the control is for, not its changing text, and no other control on the page
    /// has it. Only for a control that is put on the page: one that is not would
    /// never take the focus, and never give it up.</summary>
    private void KeepsFocus(Control control, string key, DrawnPart part = DrawnPart.Page)
    {
        control.Tag = new FocusKey(key);
        if (_keptFocus.Claim(part, key) is not { } state)
        {
            return;
        }

        void Refocus(object sender, RoutedEventArgs e)
        {
            control.Loaded -= Refocus;
            _keptFocus.Arrived();
            _ = control.Focus(state);
        }

        control.Loaded += Refocus;
    }

    private void TakeKeptFocus(DrawnPart part) =>
        _keptFocus.BeginDraw(
            part,
            ContentHost.XamlRoot is { } root
                && Microsoft.UI.Xaml.Input.FocusManager.GetFocusedElement(root) is Control { Tag: FocusKey key } control
                && control.FocusState != FocusState.Unfocused
                    ? (key.Value, control.FocusState)
                    : null);

    // ── rich tooltips (macOS hover-card layouts; explicit light foreground
    //    because the tip card is always dark) ─────────────────────────────

    private static TextBlock TipText(string text, double size = 11, double opacity = 1.0,
        bool bold = false) => new()
    {
        Text = text,
        FontSize = size,
        Opacity = opacity,
        FontWeight = bold ? Microsoft.UI.Text.FontWeights.SemiBold
            : Microsoft.UI.Text.FontWeights.Normal,
        Foreground = new SolidColorBrush(Color.FromArgb(255, 240, 240, 245)),
    };

    private static Grid TipRow(UIElement left, string right, double opacity = 0.75)
    {
        var grid = new Grid { ColumnSpacing = 16 };
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        grid.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        grid.Children.Add(left);
        var value = TipText(right, 11, opacity);
        value.HorizontalAlignment = HorizontalAlignment.Right;
        Grid.SetColumn(value, 1);
        grid.Children.Add(value);
        return grid;
    }

    private static StackPanel TipLabel(string hex, string text, bool square = false)
    {
        var label = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6 };
        if (square)
        {
            label.Children.Add(new Rectangle
            {
                Width = 8,
                Height = 8,
                RadiusX = 2,
                RadiusY = 2,
                Fill = Ui.BrushFromHex(hex),
                VerticalAlignment = VerticalAlignment.Center,
            });
        }
        else
        {
            label.Children.Add(Ui.Disc(hex, 7));
        }

        label.Children.Add(TipText(text, 11, 0.95));
        return label;
    }

    /// <summary>Whole-day chart tooltip: date, totals row, then one dotted
    /// line per segment — the macOS bar tooltip.</summary>
    private UIElement DayTip(DayBar bar, bool costAuthoritative)
    {
        var panel = new StackPanel { Spacing = 5, MinWidth = 200 };
        panel.Children.Add(TipText(Format.MonthDay(bar.Date), 12, bold: true));
        panel.Children.Add(TipRow(
            TipText("{0} tokens".Localized(Format.ExactTokens(bar.TotalTokens)), 11, 0.9),
            CostSurfaceProjection.DayTipCost(
                bar.TotalTokens, bar.TotalCost, costAuthoritative), 0.9));
        var ordered = CostSurfaceProjection.OrderDaySegments(
            bar.Segments, costAuthoritative, _chartMetric);
        foreach (var seg in ordered)
        {
            panel.Children.Add(TipRow(
                TipLabel(seg.Color, seg.Label),
                $"{Format.CompactTokens(seg.Tokens)} · "
                    + CostSurfaceProjection.DayTipCost(
                        seg.Tokens, seg.Cost, costAuthoritative)));
        }

        return panel;
    }

    /// <summary>Model-row tooltip: header disc + name, source line, totals,
    /// then per-kind colored rows with share percentages — the macOS
    /// ModelBreakdownCard hover.</summary>
    private static UIElement ModelTip(
        ContributionClient entry,
        ModelColorMap colors,
        bool costAuthoritative) =>
        ModelTip(new ModelReportEntry(
            entry.Client,
            entry.ModelId,
            entry.ProviderId,
            entry.Tokens.Input,
            entry.Tokens.Output,
            entry.Tokens.CacheRead,
            entry.Tokens.CacheWrite,
            entry.Tokens.Reasoning,
            entry.Tokens.Total,
            entry.Messages,
            entry.Cost),
            colors,
            costAuthoritative,
            includeZeroKinds: true);

    /// <summary>The warning line's wrap width in the hover card: the card is
    /// sized by its widest row, and an unwrapped sentence would widen every
    /// model's card to fit the one that carries it.</summary>
    private const double ModelTipWarningMaxWidth = 240;

    /// <summary>The glyph's size relative to the 10pt cost beside it: large
    /// enough to read as a mark, small enough not to push the cost out of line
    /// with the rows that carry none.</summary>
    private const double CostWarningGlyphSize = 10;

    /// <summary>
    /// A Models row's cost, with the implausible-cost glyph in front of it when
    /// <paramref name="warning"/> is non-null. The decision is
    /// <see cref="CostSurfaceProjection.CostWarning"/>'s, not this file's — this
    /// file is compiled by no test project. The glyph carries the warning as its
    /// accessible name, because the hover card that explains it is reachable by
    /// pointer only.
    /// </summary>
    private static FrameworkElement ModelCostCell(TextBlock costText, string? warning)
    {
        if (warning is null)
        {
            return costText;
        }

        var glyph = new FontIcon
        {
            Glyph = "\uE7BA", // Warning (Segoe Fluent Icons / MDL2)
            FontSize = CostWarningGlyphSize,
            Foreground = Ui.BrushFromHex(CostPlausibility.WarningColor),
            VerticalAlignment = VerticalAlignment.Center,
        };
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(glyph, warning);

        var cell = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            Spacing = 3,
            HorizontalAlignment = HorizontalAlignment.Right,
        };
        cell.Children.Add(glyph);
        cell.Children.Add(costText);
        return cell;
    }

    private static UIElement ModelTip(
        ModelReportEntry entry,
        ModelColorMap colors,
        bool costAuthoritative,
        bool includeZeroKinds = false)
    {
        long[] values =
            [entry.Input, entry.Output, entry.CacheRead, entry.CacheWrite, entry.Reasoning];
        // Same saturating aggregate TokenBreakdown.Total uses: a corrupt lane
        // clamped to long.MaxValue must not throw out of a tooltip, and
        // Enumerable.Sum over long is checked.
        var total = Math.Max(
            1, values.Aggregate(0L, (running, v) => running.SaturatingAdd(v)));
        var panel = new StackPanel { Spacing = 5, MinWidth = 200 };
        var head = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6 };
        head.Children.Add(Ui.Disc(colors.Color(entry.Provider, entry.Model), 7));
        head.Children.Add(TipText(entry.Model, 12, bold: true));
        panel.Children.Add(head);
        // A Daily/Monthly drill-down row is merged across clients
        // (DailyRows.ByModel) and has no client to name.
        // A row merged across the tab's clients names them in its parts below.
        panel.Children.Add(TipText(
            entry.Client.Length == 0 || entry.ClientParts is not null
                ? entry.Provider
                : $"{ClientRegistry.ShortName(entry.Client)} · {entry.Provider}",
            10,
            0.6));
        if (entry.ClientParts is { } parts)
        {
            foreach (var part in parts)
            {
                var share = (int)Math.Round(
                    part.Total / (double)Math.Max(1, entry.Total) * 100, MidpointRounding.AwayFromZero);
                panel.Children.Add(TipRow(
                    TipText(ClientRegistry.ShortName(part.Client), 10, 0.6),
                    $"{Format.CompactTokens(part.Total)} · {share}%", 0.6));
            }
        }
        panel.Children.Add(TipRow(
            TipText("{0} tokens".Localized(Format.CompactTokens(entry.Total)), 11, 0.9),
            CostSurfaceProjection.ModelTipCost(
                entry.Total, entry.Cost, costAuthoritative), 0.9));
        // The same wording as the row's glyph. Null for the drill-down, whose
        // entry is rebuilt from a ContributionClient with no estimate.
        if (CostSurfaceProjection.CostWarning(entry, costAuthoritative) is { } warning)
        {
            var line = TipText(warning, 10);
            line.Foreground = Ui.BrushFromHex(CostPlausibility.WarningColor);
            line.TextWrapping = TextWrapping.Wrap;
            line.MaxWidth = ModelTipWarningMaxWidth;
            panel.Children.Add(line);
        }
        (string Label, string Color)[] kinds =
        [
            ("Input".Localized(), Ui.TokenKinds[0].Color),
            ("Output".Localized(), Ui.TokenKinds[1].Color),
            ("Cache read".Localized(), Ui.TokenKinds[2].Color),
            ("Cache write".Localized(), Ui.TokenKinds[3].Color),
            ("Reasoning".Localized(), Ui.TokenKinds[4].Color),
        ];
        for (var i = 0; i < values.Length; i++)
        {
            if (includeZeroKinds || values[i] > 0)
            {
                panel.Children.Add(TipRow(
                    TipLabel(kinds[i].Color, kinds[i].Label, square: true),
                    $"{Format.CompactTokens(values[i])} · {100.0 * values[i] / total:F0}%"));
            }
        }

        return panel;
    }

    private static Grid TokenKindBar(ModelReportEntry entry)
    {
        long[] values =
            [entry.Input, entry.Output, entry.CacheRead, entry.CacheWrite, entry.Reasoning];
        var weights = values.Select(v => Math.Sqrt(v)).ToArray();
        var total = weights.Sum();
        var bar = new Grid { Height = 4, ColumnSpacing = 1 };
        if (total <= 0)
        {
            return bar;
        }

        for (var i = 0; i < values.Length; i++)
        {
            if (weights[i] <= 0)
            {
                continue;
            }

            bar.ColumnDefinitions.Add(new ColumnDefinition
            {
                Width = new GridLength(weights[i] / total, GridUnitType.Star),
            });
            var seg = new Rectangle
            {
                Fill = Ui.BrushFromHex(Ui.TokenKinds[i].Color),
                RadiusX = 1,
                RadiusY = 1,
            };
            Grid.SetColumn(seg, bar.ColumnDefinitions.Count - 1);
            bar.Children.Add(seg);
        }

        return bar;
    }

    internal const string PaceOrange = "#ff9500"; // macOS Color.orange

    /// <summary>Corner and fill of the command box: the macOS prompt's
    /// 6pt-radius, 6%-primary background, which reads as a code block without
    /// competing with the card.</summary>
    private const double SetupCommandCorner = 6;
    private const byte SetupCommandFillAlpha = 15;

    private static readonly FontFamily SetupCommandFont = new("Consolas, Cascadia Mono, monospace");

    /// <summary>An unconfigured card's instructions (macOS
    /// <c>claudeSetupPrompt</c> / <c>providerMessage</c>): prose, and each
    /// command in a selectable monospace box with a copy button, in the
    /// order Core gives them.</summary>
    private FrameworkElement SetupPrompt(LimitsSetupPrompt prompt)
    {
        var stack = new StackPanel { Spacing = 6 };
        foreach (var part in prompt.Parts)
        {
            stack.Children.Add(part.IsCommand ? SetupCommand(part.Text) : SetupProse(part.Text));
        }

        return stack;
    }

    /// <summary>`code` spans in monospace, as macOS Text renders the same
    /// copy's Markdown; the backticks themselves are not shown. Provider
    /// messages ("Run `codex` to log in") use the same markup.</summary>
    private static TextBlock SetupProse(string prose)
    {
        var text = Ui.Dim("", 10);
        var parts = prose.Split('`');
        for (var i = 0; i < parts.Length; i++)
        {
            var run = new Microsoft.UI.Xaml.Documents.Run { Text = parts[i] };
            if (i % 2 == 1)
            {
                run.FontFamily = SetupCommandFont;
            }

            text.Inlines.Add(run);
        }

        return text;
    }

    private Grid SetupCommand(string command)
    {
        var code = new Border
        {
            Padding = new Thickness(6),
            CornerRadius = new CornerRadius(SetupCommandCorner),
            Background = new SolidColorBrush(Color.FromArgb(SetupCommandFillAlpha, 128, 128, 128)),
            Child = new TextBlock
            {
                Text = command,
                FontFamily = SetupCommandFont,
                FontSize = 10,
                TextWrapping = TextWrapping.Wrap,
                IsTextSelectionEnabled = true,
            },
        };
        var copy = new Button
        {
            Content = new FontIcon { Glyph = "\uE8C8", FontSize = 11 }, // Copy (Segoe Fluent Icons / MDL2)
            Padding = new Thickness(6, 4, 6, 4),
            VerticalAlignment = VerticalAlignment.Top,
        };
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(copy, "Copy command".Localized());
        HoverTip.Attach(copy, () => "Copy command".Localized());
        KeepsFocus(copy, $"copy {command}");
        copy.Click += (_, _) =>
        {
            var package = new Windows.ApplicationModel.DataTransfer.DataPackage();
            package.SetText(command);
            Windows.ApplicationModel.DataTransfer.Clipboard.SetContent(package);
        };
        var row = new Grid { ColumnSpacing = 6 };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        row.Children.Add(code);
        Grid.SetColumn(copy, 1);
        row.Children.Add(copy);
        return row;
    }

    /// <summary>A limits-card label in Core's <see cref="LimitsTone"/>. Red and
    /// green are the gauge's own hexes.</summary>
    private static TextBlock ToneText(string text, double size, LimitsTone tone)
    {
        var block = Ui.Text(text, size, tone switch
        {
            LimitsTone.Secondary => 0.75,
            LimitsTone.Tertiary => 0.5,
            _ => 1.0,
        });
        if (tone is LimitsTone.Red or LimitsTone.Green)
        {
            block.Foreground = Ui.BrushFromHex(tone == LimitsTone.Red ? "#ef4444" : AttributionAmountGreen);
        }

        return block;
    }

    /// <summary>Render one complete quota window row from Core's precomputed
    /// display values. The responsive footer is built once and only toggles
    /// visibility when the actual row width crosses its measured threshold.</summary>
    internal static FrameworkElement QuotaRow(
        UsageWindow window, UsagePaceRowPresentation row, bool classic,
        QuotaMetric metric = QuotaMetric.Remaining,
        IReadOnlyList<QuotaSample>? chartSamples = null,
        QuotaTrend? trend = null)
    {
        var root = new StackPanel { Spacing = 3 };
        // Derive the countdown from the structured timestamp so it follows the
        // UI language; window.ResetText is the engine's English compatibility
        // field and only stands in when the timestamp will not parse. Same
        // precedence as macOS AgentLimitsCard.
        var resetText = UsagePace.ResetTextOr(window.ResetsAt, window.ResetText, DateTimeOffset.Now);
        var headerTrailing = Ui.Text(
            classic ? resetText ?? row.AmountText : resetText ?? "",
            10, 0.6);
        // Display only. The raw Label is what QuotaResolver matches a persisted
        // legacy selection against, so it must never be translated on that path.
        FrameworkElement headerLeading = Ui.Text(window.Label.Localized(), 11, bold: true);
        if (trend is not null
            && AgentLimitsText.TrendLabel(trend, metric == QuotaMetric.Used) is { } trendLabel)
        {
            var indicator = ToneText(
                AgentLimitsText.TrendGlyph(trendLabel.Direction)
                + (trendLabel.Text is { } text ? " " + text : ""),
                10, trendLabel.Tone);
            HoverTip.Attach(indicator, () => AgentLimitsText.TrendTooltip(trend));
            var leading = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 6 };
            leading.Children.Add(headerLeading);
            leading.Children.Add(indicator);
            headerLeading = leading;
        }

        root.Children.Add(Ui.Row(headerLeading, headerTrailing));

        // Chart layout: the line replaces the bar only when the row was
        // handed samples AND enough of them fall inside the window's current
        // interval (LimitsChartFold.SparklineInterval) — a window with fewer
        // keeps the bar, same as macOS's AgentLimitsCard.
        FrameworkElement? sparkline = null;
        if (chartSamples is { Count: > 0 })
        {
            var nowMs = DateTimeOffset.Now.ToUnixTimeMilliseconds();
            var bounds = UsagePace.WindowBoundsMs(window);
            if (LimitsChartFold.SparklineInterval(
                    bounds?.StartMs, bounds?.EndMs, nowMs, chartSamples) is { } interval)
            {
                sparkline = Sparkline(
                    interval.Start, interval.End, nowMs, chartSamples, metric,
                    GaugeColorHex(row.RemainingPercent),
                    classic ? null : row.ExpectedUsedPercent,
                    row.IsHistoricalDeficit);
            }
        }

        root.Children.Add(sparkline ?? GaugeBar(
            row.FillPercent,
            row.RemainingPercent,
            classic ? null : row.MarkerPercent,
            classic ? null : row.ExpectedUsedPercent,
            row.IsHistoricalDeficit));

        TextBlock AmountLabel() => Ui.Text(row.AmountText, 10, 0.75);
        TextBlock PaceLabel(string text)
        {
            var label = Ui.Text(text, 10, row.IsHistoricalDeficit ? 1.0 : 0.7);
            label.HorizontalAlignment = HorizontalAlignment.Right;
            label.TextAlignment = TextAlignment.Right;
            if (row.IsHistoricalDeficit)
            {
                label.Foreground = Ui.BrushFromHex(PaceOrange);
            }

            return label;
        }

        if (classic)
        {
            if (resetText is not null)
            {
                root.Children.Add(AmountLabel());
            }

            return root;
        }

        if (string.IsNullOrEmpty(row.ProjectionText))
        {
            if (string.IsNullOrEmpty(row.PaceText))
            {
                root.Children.Add(AmountLabel());
            }
            else
            {
                root.Children.Add(Ui.Row(AmountLabel(), PaceLabel(row.PaceText)));
            }

            return root;
        }

        var wideAmount = AmountLabel();
        var wideDetails = PaceLabel(string.Join(" · ",
            new[] { row.PaceText, row.ProjectionText }
                .Where(static text => !string.IsNullOrEmpty(text))));
        var wideFooter = Ui.Row(wideAmount, wideDetails);

        var narrowFooter = new StackPanel { Spacing = 1 };
        var narrowFirst = string.IsNullOrEmpty(row.PaceText)
            ? (FrameworkElement)AmountLabel()
            : Ui.Row(AmountLabel(), PaceLabel(row.PaceText));
        narrowFooter.Children.Add(narrowFirst);

        var narrowProjection = PaceLabel(row.ProjectionText);
        narrowProjection.TextWrapping = TextWrapping.Wrap;
        narrowProjection.TextTrimming = TextTrimming.None;
        narrowProjection.HorizontalAlignment = HorizontalAlignment.Right;
        narrowProjection.TextAlignment = TextAlignment.Right;
        var projectionRow = new Grid();
        projectionRow.ColumnDefinitions.Add(new ColumnDefinition
        {
            Width = new GridLength(1, GridUnitType.Star),
        });
        projectionRow.Children.Add(narrowProjection);
        narrowFooter.Children.Add(projectionRow);

        narrowFooter.Visibility = Visibility.Collapsed;
        root.Children.Add(wideFooter);
        root.Children.Add(narrowFooter);

        wideAmount.Measure(new Windows.Foundation.Size(
            double.PositiveInfinity, double.PositiveInfinity));
        wideDetails.Measure(new Windows.Foundation.Size(
            double.PositiveInfinity, double.PositiveInfinity));
        var requiredWidth = wideAmount.DesiredSize.Width
            + wideDetails.DesiredSize.Width + 8;
        var wideVisible = true;
        root.SizeChanged += (_, _) =>
        {
            var width = root.ActualWidth;
            if (!double.IsFinite(width) || width <= 0)
            {
                return;
            }

            var nextWide = wideVisible
                ? width >= requiredWidth
                : width > requiredWidth + 8;
            if (nextWide == wideVisible)
            {
                return;
            }

            wideVisible = nextWide;
            wideFooter.Visibility = nextWide ? Visibility.Visible : Visibility.Collapsed;
            narrowFooter.Visibility = nextWide ? Visibility.Collapsed : Visibility.Visible;
        };

        return root;
    }

    /// <summary>The quota bar: fills by used or remaining per the setting,
    /// colors by remaining either way (macOS gaugeColor), and carries the
    /// precomputed pace marker on the same axis. Internal: the settings
    /// window's preview column renders through the same bar.</summary>
    internal static FrameworkElement GaugeBar(
        double fillPercent,
        double remainingForColor,
        double? markerPercent,
        double? expectedUsedPercent,
        bool historicalDeficit)
    {
        var fill = double.IsFinite(fillPercent)
            ? Math.Clamp(fillPercent, 0, 100) : 0;
        var color = GaugeColorHex(remainingForColor);
        var track = new Grid
        {
            Height = 5,
            CornerRadius = new CornerRadius(2.5),
            Background = new SolidColorBrush(Color.FromArgb(36, 128, 128, 128)),
        };
        track.ColumnDefinitions.Add(new ColumnDefinition
        {
            Width = new GridLength(fill, GridUnitType.Star),
        });
        track.ColumnDefinitions.Add(new ColumnDefinition
        {
            Width = new GridLength(100 - fill, GridUnitType.Star),
        });
        track.Children.Add(new Border
        {
            Background = Ui.BrushFromHex(color),
            CornerRadius = new CornerRadius(2.5),
        });
        if (markerPercent is not { } markerValue || !double.IsFinite(markerValue))
        {
            return track;
        }

        // The shared row owns the axis; this renderer only places the tick.
        var markerPosition = Math.Clamp(markerValue, 0, 100);
        var holder = new Grid { Height = 9 };
        track.VerticalAlignment = VerticalAlignment.Center;
        holder.Children.Add(track);
        var lanes = new Grid();
        lanes.ColumnDefinitions.Add(new ColumnDefinition
        {
            Width = new GridLength(markerPosition, GridUnitType.Star),
        });
        lanes.ColumnDefinitions.Add(new ColumnDefinition
        {
            Width = new GridLength(100 - markerPosition, GridUnitType.Star),
        });
        var marker = new Rectangle
        {
            Width = 1.5,
            RadiusX = 0.75,
            RadiusY = 0.75,
            Fill = historicalDeficit ? Ui.BrushFromHex(PaceOrange)
                : new SolidColorBrush(Color.FromArgb(150, 160, 160, 160)),
            HorizontalAlignment = HorizontalAlignment.Right,
            Margin = new Thickness(0, 0, -0.75, 0),
        };
        Grid.SetColumn(marker, 0);
        lanes.Children.Add(marker);
        holder.Children.Add(lanes);
        if (expectedUsedPercent is { } expected && double.IsFinite(expected))
        {
            var expectedUsed = Math.Clamp(expected, 0, 100);
            HoverTip.Attach(marker, () =>
            "Expected {0}% used by now".Localized(expectedUsed.ToString(
                    "F0", System.Globalization.CultureInfo.CurrentCulture)));
        }

        return holder;
    }

    /// <summary>Quota-bar tint by how much is left (macOS AgentLimitsCard
    /// <c>gaugeColor</c>): red under 10%, amber under 25%, green otherwise.
    /// Shared by <see cref="GaugeBar"/> and <see cref="Sparkline"/> so the two
    /// row renderings a Chart-layout row can fall between never disagree about
    /// its color.</summary>
    private static string GaugeColorHex(double remainingForColor)
    {
        var remaining = double.IsFinite(remainingForColor)
            ? Math.Clamp(remainingForColor, 0, 100) : 100;
        return remaining <= 10 ? "#ef4444"
            : remaining <= 25 ? "#f59e0b" : "#22c55e";
    }

    // ── LimitsLayout.Chart: the window row's line, from AgentLimitsCard.swift
    // `Spark` (:104-131) — each constant here cites the source line it ports.
    private const double SparkHeight = 26; // Spark.height (:110)
    private const double SparkInset = 2; // Spark.inset (:112)
    private const double SparkLineWidth = 1.4; // Spark.lineWidth (:115)
    private const double SparkPaceWidth = 1; // Spark.paceWidth (:118)
    /// <summary>Tint under the curve. Spark.fillOpacity (:122-131) — measured
    /// load-bearing on macOS, not decoration: at this row height a flat 26px
    /// axis moves as little as 2.6-2.9px between two genuinely different
    /// readings, indistinguishable by height alone. The fill is what makes
    /// that move legible.</summary>
    private const double SparkFillOpacity = 0.22;

    /// <summary>The quota over the window's own time axis, in place of the
    /// bar. Port of <c>AgentLimitsCard.sparkline(samples:interval:color:pace:)</c>
    /// (:1311-1358): fixed 0…100 axis (never rescaled — see that method's own
    /// comment for why), filled area under the curve in the gauge color, and a
    /// dashed pace/projection line from the window's start to where the pace
    /// estimate expects usage to sit right now.</summary>
    private static FrameworkElement Sparkline(
        long intervalStartMs, long intervalEndMs, long nowMs,
        IReadOnlyList<QuotaSample> samples, QuotaMetric metric, string colorHex,
        double? expectedUsedPercent, bool historicalDeficit)
    {
        var canvas = new Canvas { Height = SparkHeight };
        var accent = Ui.BrushFromHex(colorHex).Color;

        void Draw()
        {
            canvas.Children.Clear();
            var width = canvas.ActualWidth;
            if (width <= 0)
            {
                return;
            }

            var clampedNow = Math.Min(nowMs, intervalEndMs);
            var geometry = WindowCardGeometry.QuotaGeometry(
                intervalStartMs, intervalEndMs, clampedNow, samples, metric);

            Windows.Foundation.Point At(CurvePoint p) => new(
                p.X * width,
                SparkInset + ((1 - (p.Y / 100)) * (SparkHeight - (SparkInset * 2))));

            if (expectedUsedPercent is { } expected)
            {
                var paceLine = new PointCollection();
                paceLine.Add(At(new CurvePoint(0, metric.Value(0))));
                paceLine.Add(At(new CurvePoint(
                    geometry.NowX, metric.Value(Math.Clamp(expected, 0, 100)))));
                canvas.Children.Add(new Polyline
                {
                    Points = paceLine,
                    Stroke = new SolidColorBrush(historicalDeficit
                        ? Ui.BrushFromHex(PaceOrange).Color
                        : Tint(Colors.Gray, 0.55)),
                    StrokeThickness = SparkPaceWidth,
                    StrokeDashArray = new DoubleCollection { 3, 2 }, // Spark.paceDash (:119)
                    IsHitTestVisible = false,
                });
            }

            if (geometry.Curve.Count <= 1)
            {
                return;
            }

            // Area first, line on top — the fill is what carries the reading
            // at this height (see SparkFillOpacity).
            var floorY = At(new CurvePoint(0, 0)).Y;
            var area = new Polygon
            {
                Fill = new SolidColorBrush(Tint(accent, SparkFillOpacity)),
                IsHitTestVisible = false,
            };
            foreach (var point in geometry.Curve)
            {
                area.Points.Add(At(point));
            }

            area.Points.Add(new Windows.Foundation.Point(At(geometry.Curve[^1]).X, floorY));
            area.Points.Add(new Windows.Foundation.Point(At(geometry.Curve[0]).X, floorY));
            canvas.Children.Add(area);

            var line = new Polyline
            {
                Stroke = new SolidColorBrush(accent),
                StrokeThickness = SparkLineWidth,
                StrokeLineJoin = PenLineJoin.Round,
                StrokeStartLineCap = PenLineCap.Round,
                StrokeEndLineCap = PenLineCap.Round,
                IsHitTestVisible = false,
            };
            foreach (var point in geometry.Curve)
            {
                line.Points.Add(At(point));
            }

            canvas.Children.Add(line);
        }

        canvas.SizeChanged += (_, _) => Draw();
        return canvas;
    }
}
