using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using System.Reflection;
using TokenBar.Core;
using TokenBar.Interop;
// TokenBar.Core.Grid (the contribution-grid builder) collides with the XAML
// Grid — same clash DashboardView notes.
using Grid = Microsoft.UI.Xaml.Controls.Grid;

namespace TokenBar.App;

/// <summary>
/// The settings window (macOS SettingsWindowController + SettingsPanel):
/// single instance, Mica backdrop, fixed size, closing hides so position
/// survives. Content rebuilds on every Show — and, deferred, on every
/// settings write — so the panel always reflects live state (autostart is
/// re-read from the registry, quota windows from the tray feed). Every
/// control binds the same tokenbar.* keys the cards and tray read.
/// </summary>
public sealed partial class SettingsWindow : Window
{
    private static SettingsWindow? _shared;

    /// <summary>Quit closes the window. The close box only hides it.</summary>
    internal static void CloseForExit()
    {
        var window = _shared;
        _shared = null;
        window?.Close();
    }

    private readonly Func<AgentUsagePayload?> _quota;
    private readonly Func<UsagePayload?> _graph;
    private readonly Func<IReadOnlyList<TraceBucket>> _trace;
    private readonly ScrollViewer _scroll = new()
    {
        VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
        Padding = new Thickness(20, 12, 16, 20),
    };

    // The macOS panel's right column: a live preview that tracks every
    // settings write, so picking an icon style or pace mode shows its
    // effect immediately.
    private readonly StackPanel _preview = new()
    {
        Spacing = 12,
        Width = 280,
        Margin = new Thickness(4, 12, 20, 20),
        VerticalAlignment = VerticalAlignment.Top,
    };

    // Sidebar (macOS SettingsPanel.Page): one NavigationView built once, its
    // seven items (Menu bar, Dashboard, Attribution, Accounts, Devices, General, About)
    // never rebuilt. Rebuild() only regenerates each page's
    // StackPanel and re-attaches whichever one matches _selectedTag — the
    // NavigationView's own SelectedItem is untouched by a rebuild, which is
    // what keeps the user on the same page across a settings write and
    // across hide/show (the window is hidden, never destroyed, so this
    // singleton's state simply survives).
    private readonly NavigationView _nav = new()
    {
        PaneDisplayMode = NavigationViewPaneDisplayMode.Left,
        IsSettingsVisible = false,
        IsBackButtonVisible = NavigationViewBackButtonVisible.Collapsed,
        // The window is fixed at 900x640 and not resizable, so collapsing the
        // pane buys nothing — and the items carry no icons, so the compact
        // state has nothing to fall back to and just clips the labels to
        // "Menu"/"Dash"/"Gene"/"Abou". macOS has no such control either.
        // "Accounts" / 帳號 are shorter than the existing "Attribution" and
        // "Dashboard" labels. The page was rendered on 188 in zh-Hant
        // (2026-11-02, screenshot) and the maintainer approved it; the other
        // languages' labels were not measured.
        IsPaneToggleButtonVisible = false,
        // NavigationView's default is 320, which would eat the width the 732
        // -> 900 widening was meant to give the content column: 900 - 304
        // (preview) - 320 - 36 (scroll padding) leaves ~240 for a panel whose
        // MaxWidth is 380, i.e. NARROWER than before the widening. 180 is the
        // macOS sidebar width (170pt) rounded to the Fluent metric, and keeps
        // the content column at its pre-existing ~380.
        OpenPaneLength = 180,
    };
    private readonly NavigationViewItem _menuBarItem = new() { Content = "Tray".Localized(), Tag = "menubar" };
    private readonly NavigationViewItem _dashboardItem = new() { Content = "Dashboard".Localized(), Tag = "dashboard" };
    private readonly NavigationViewItem _attributionItem = new()
    {
        Content = UsageAttributionPage.Copy.Section.Localized(),
        Tag = "attribution",
    };
    private readonly NavigationViewItem _accountsItem = new()
    {
        Content = SettingsCopy.AccountsPage.Localized(),
        Tag = "accounts",
    };
    // SA-4f: after Accounts, as on macOS (SettingsPanel, SA-3c).
    private readonly NavigationViewItem _devicesItem = new() { Content = DevicesCopy.Page.Localized(), Tag = "devices" };
    private readonly NavigationViewItem _generalItem = new() { Content = "General".Localized(), Tag = "general" };
    private readonly NavigationViewItem _aboutItem = new() { Content = "About".Localized(), Tag = "about" };
    private readonly Dictionary<string, StackPanel> _pages = new(StringComparer.Ordinal);
    private string _selectedTag = "menubar";

    /// <param name="showDashboard">Open on the Dashboard page, where the tab
    /// row's visibility lives — the setup card's "Choose tabs…" (macOS
    /// <c>show(scrollingTo: .dashboard)</c>). Navigation only.</param>
    /// <param name="showDiscord">Open on the General page scrolled to the
    /// Discord section — the setup card's "Set up in Settings…" (macOS
    /// <c>show(scrollingTo: .discord)</c>). Navigation only; it writes
    /// nothing.</param>
    /// <param name="peersChanged">Raised with DevicesModel.PeersChanged (a
    /// device linked, removed or re-paired here). Kept from the call that
    /// creates the window.</param>
    public static void Present(
        Func<AgentUsagePayload?> quota, Func<UsagePayload?> graph,
        Func<IReadOnlyList<TraceBucket>> trace, bool showDiscord = false,
        bool showAttribution = false, bool showDashboard = false,
        DeviceOverlayState? deviceOverlay = null, Action? peersChanged = null)
    {
        _shared ??= new SettingsWindow(quota, graph, trace, deviceOverlay, peersChanged);
        if (showDashboard)
        {
            _shared._selectedTag = "dashboard";
            _shared._nav.SelectedItem = _shared._dashboardItem;
        }

        if (showAttribution)
        {
            _shared._selectedTag = "attribution";
            _shared._nav.SelectedItem = _shared._attributionItem;
        }

        if (showDiscord)
        {
            _shared._selectedTag = "general";
            _shared._nav.SelectedItem = _shared._generalItem;
        }

        _shared.Rebuild();
        _shared.AppWindow.Show();
        _shared.SyncPreviewTimer();
        _shared.SyncDevicesPage();
        // Activate() alone cannot bring the window forward when the opener
        // has no foreground rights (tray/schtasks context, the flyout's old
        // lesson) — hoist it in z-order explicitly.
        _shared.AppWindow.MoveInZOrderAtTop();
        _shared.Activate();
        DevLog.Write($"settings: shown visible={_shared.AppWindow.IsVisible} " +
            $"pos={_shared.AppWindow.Position.X},{_shared.AppWindow.Position.Y} " +
            $"size={_shared.AppWindow.Size.Width}x{_shared.AppWindow.Size.Height}");
        if (showDiscord)
        {
            _shared.ScrollToDiscord();
        }

        _ = _shared.DispatcherQueue.TryEnqueue(
            Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
            DevLog.Write($"settings layout: scroll={_shared._scroll.ActualWidth:F0}x" +
                $"{_shared._scroll.ActualHeight:F0} page={_shared._selectedTag} children=" +
                $"{(_shared._scroll.Content as StackPanel)?.Children.Count ?? -1}"));
    }

    private SettingsWindow(
        Func<AgentUsagePayload?> quota, Func<UsagePayload?> graph,
        Func<IReadOnlyList<TraceBucket>> trace, DeviceOverlayState? deviceOverlay, Action? peersChanged)
    {
        _deviceOverlay = deviceOverlay;
        _peersChanged = peersChanged;
        _quota = quota;
        _graph = graph;
        _trace = trace;
        Title = "{0} Settings".Localized(ProductIdentity.Name);
        SystemBackdrop = new MicaBackdrop();
        var root = new Grid();
        root.ColumnDefinitions.Add(new ColumnDefinition
        {
            Width = new GridLength(1, GridUnitType.Star),
        });
        root.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

        // NavigationView paints its content region with an opaque theme brush,
        // which reads as a lighter slab between the Mica pane and the Mica
        // preview column — one window showing two materials. The pane and the
        // preview column are both already transparent to the MicaBackdrop, so
        // clearing this one brush is what makes the whole window one surface.
        _nav.Resources["NavigationViewContentBackground"] =
            new SolidColorBrush(Microsoft.UI.Colors.Transparent);
        _nav.Content = _scroll;
        _nav.PaneFooter = BuildFooter();
        _nav.MenuItems.Add(_menuBarItem);
        _nav.MenuItems.Add(_dashboardItem);
        _nav.MenuItems.Add(_attributionItem);
        _nav.MenuItems.Add(_accountsItem);
        _nav.MenuItems.Add(_devicesItem);
        _nav.MenuItems.Add(_generalItem);
        _nav.MenuItems.Add(_aboutItem);
        _nav.SelectedItem = _menuBarItem;
        _nav.SelectionChanged += (_, e) =>
        {
            if (e.SelectedItem is NavigationViewItem { Tag: string tag })
            {
                _selectedTag = tag;
                ShowPage(tag);
                SyncDevicesPage();
            }
        };
        root.Children.Add(_nav);
        Grid.SetColumn(_preview, 1);
        root.Children.Add(_preview);
        Content = root;

        // ApplicationIcon only reaches the executable; the title bar reads its
        // icon from the window. Fail soft — a missing asset should leave the
        // default icon, not take the settings window down with it.
        try
        {
            AppWindow.SetIcon(Path.Combine(
                AppContext.BaseDirectory, "Assets", "syrtis.ico"));
        }
        catch (Exception ex)
        {
            DevLog.Write($"settings icon: {ex.Message}");
        }

        var presenter = (OverlappedPresenter)AppWindow.Presenter;
        presenter.IsResizable = false;
        presenter.IsMaximizable = false;
        ApplySize();
        // Something in the show path renormalizes the size on a non-96-DPI
        // monitor (observed 525x800 → 420x640 at 125%); re-apply once the
        // window actually has focus and its final DPI.
        Activated += (_, _) => ApplySize();
        AppWindow.Closing += (_, e) =>
        {
            e.Cancel = true; // hide, macOS isReleasedWhenClosed=false parity
            AppWindow.Hide();
            SyncPreviewTimer();
            // Stops the Devices poll and puts an open invitation away.
            SyncDevicesPage();
            // Singleton across hide/show (see AttributionReportGate's own doc
            // comment): reset the fetch guard here so the next visit to the
            // attribution page refetches, instead of a provider first observed
            // after the one fetch this process ever made staying unclassifiable
            // until restart.
            _attributionGate.Reset();
        };

        // A write from any control may change which sub-controls apply
        // (animate vs coloring, paceMode hidden in classic) — rebuild after
        // the click's event stack unwinds.
        AppSettings.Store.Changed += key =>
        {
            if (!key.StartsWith("tokenbar.", StringComparison.Ordinal)
                || key is "tokenbar.quota.lastRemaining" or "tokenbar.quota.lastResolvedAt"
                    or "tokenbar.popover.height" or LocalRecordClients.Key)
            {
                return;
            }

            // A fresh stamp lands beside lastRemaining on every quota poll, so
            // excluding it here keeps those writes from rebuilding the pages.
            // A new payload redraws the preview once, through
            // OnQuotaMaybeChanged. The stale rule reads the clock instead: _previewTimer redraws the
            // preview every 60 s while the window is shown, as macOS does
            // (SettingsPreviewRefresh, Syrtis #440).

            // Changed fires on the writing thread — and a vanished-year clear
            // runs Store.Remove on a background parse lane — so hop to the UI
            // thread BEFORE touching AppWindow or any XAML. Only the keys that
            // change which sub-controls exist rebuild the whole panel (a
            // full rebuild drops keyboard focus and scroll position, breaking
            // arrow-key radio navigation); everything else refreshes the
            // preview column in place.
            var rebuildAll = key is "tokenbar.tray.animationStyle"
                or "tokenbar.tray.animate"
                or "tokenbar.limits.layout"
                or OverviewCards.LimitsEnabledKey
                or MenuBarTextColor.StorageKey
                or ClientRegistry.TabHiddenKey
                or ClientRegistry.TabOrderKey;
            _ = DispatcherQueue.TryEnqueue(() =>
            {
                if (!AppWindow.IsVisible)
                {
                    return;
                }

                if (key == GrokBotConsent.StorageKey)
                {
                    // Answered on the card while Settings is open.
                    SyncGrokBotSwitch();
                }

                if (rebuildAll)
                {
                    Rebuild();
                }
                else
                {
                    RebuildPreview();
                }

                // Picking another source drops the unavailable row, which was
                // only listed because it was the selection (macOS recomputes
                // availableClientIds + [selected] per render). Without one,
                // a pick leaves the page alone (focus, arrow keys).
                if (key == "tokenbar.quota.source" && !rebuildAll && _menuBarHasUnavailable)
                {
                    _pages["menubar"] = BuildMenuBarPage(AppSettings.Store);
                    if (_selectedTag == "menubar")
                    {
                        ShowPage(_selectedTag);
                    }
                }

                // The Quota lens's onboarding card is a second writer of the
                // attribution tables. This page only redrew after its own
                // writes (ApplyAttributionWrite), so an open Settings kept
                // showing rows as unassigned after "Apply suggestions". Rebuild
                // just this page, the way ApplyAttributionWrite does, rather
                // than the whole panel, which would rebuild every other page
                // and drop keyboard focus. Like ApplyAttributionWrite, ShowPage
                // returns the page to the top.
                if (key.StartsWith(UsageAttributionKeyPrefix, StringComparison.Ordinal))
                {
                    _pages["attribution"] = BuildAttributionPage(AppSettings.Store);
                    if (_selectedTag == "attribution")
                    {
                        ShowPage(_selectedTag);
                    }
                }
            });
        };
    }

    private const string UsageAttributionKeyPrefix = "tokenbar.usage.attribution.";

    // The Grok Bot consent switch on the current Dashboard page (Rebuild
    // replaces it), and the guard that keeps a programmatic IsOn from being
    // read as the user's answer.
    private ToggleSwitch? _grokBotSwitch;
    private bool _syncingGrokBotSwitch;

    /// <summary>Show the stored Grok Bot answer without recording a new one.
    /// UI thread only.</summary>
    private void SyncGrokBotSwitch()
    {
        if (_grokBotSwitch is not { } toggle)
        {
            return;
        }

        _syncingGrokBotSwitch = true;
        try
        {
            toggle.IsOn = AppSettings.GrokBotConsent.Stored == true;
        }
        finally
        {
            _syncingGrokBotSwitch = false;
        }
    }

    private void ApplySize()
    {
        var scale = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this)) / 96.0;
        var area = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary).WorkArea;
        // Clamp before resizing: the window is fixed and not resizable, so a
        // display narrower than the requested size has no recovery path. The
        // centering below would compute a negative X and push both edges —
        // including the title-bar controls — off-screen. 640 is clamped for
        // the same reason on short work areas.
        var size = new Windows.Graphics.SizeInt32(
            Math.Min((int)(900 * scale), area.Width),
            Math.Min((int)(640 * scale), area.Height));
        if (AppWindow.Size == size)
        {
            return;
        }

        AppWindow.Resize(size);
        AppWindow.Move(new Windows.Graphics.PointInt32(
            area.X + (area.Width - AppWindow.Size.Width) / 2,
            area.Y + (area.Height - AppWindow.Size.Height) / 3));
    }

    /// <summary>The quota-derived option sets the menu-bar and dashboard pages
    /// were last built from (<see cref="QuotaSourceChoices"/>).</summary>
    private IReadOnlySet<string>? _menuBarQuotaChoices;

    /// <summary>Whether the menu-bar page was built before any quota: an
    /// explicit pick then reads "—", and the first payload must relabel it
    /// even when its choices equal the empty set's (the picked agent
    /// errored).</summary>
    private bool _menuBarBuiltWithoutQuota;

    /// <summary>Whether the menu-bar page lists the unavailable row for the
    /// selection; a different pick must drop it.</summary>
    private bool _menuBarHasUnavailable;
    private string? _dashboardQuotaKey;

    /// <summary>Whether the attribution page was built before any quota
    /// arrived: its suggestions and subscription rows come from the payload,
    /// so it is rebuilt once the first one lands.</summary>
    private bool _attributionBuiltWithoutQuota;

    /// <summary>The subscription targets the attribution page was built
    /// with. macOS recomputes them from the current payload on every render
    /// (SettingsPanel.swift:253), so the page rebuilds when the set changes
    /// either way.</summary>
    private HashSet<string> _attributionClients = [];

    /// <summary>The payload the preview was last drawn from.</summary>
    private AgentUsagePayload? _previewQuota;

    /// <summary>Called by the tray whenever its feed changes. Settings reads
    /// quota through the feed, and an open window used to keep the options it
    /// was built with (only "Auto" when opened before the first fetch) until
    /// it was rebuilt. macOS observes the shared payload directly. Only a page
    /// whose option set changed (or that was built before any quota) is
    /// rebuilt, and it is re-shown only
    /// when it is the page on screen, because a rebuild drops keyboard focus
    /// and re-showing resets the scroll. The preview is redrawn whenever the
    /// payload is a new one, since its percentages can move with the same
    /// options.</summary>
    internal static void OnQuotaMaybeChanged()
    {
        if (_shared is not { } window || !window.AppWindow.IsVisible)
        {
            return;
        }

        var payload = window._quota();
        var store = AppSettings.Store;
        var shownRebuilt = false;
        if (QuotaSourceChoices.ChoicesChanged(window._menuBarQuotaChoices, payload)
            || (window._menuBarBuiltWithoutQuota && payload is not null))
        {
            window._pages["menubar"] = window.BuildMenuBarPage(store);
            shownRebuilt |= window._selectedTag == "menubar";
        }

        if (QuotaSourceChoices.DashboardKey(payload) != window._dashboardQuotaKey)
        {
            window._pages["dashboard"] = window.BuildDashboardPage(store);
            shownRebuilt |= window._selectedTag == "dashboard";
        }

        if ((window._attributionBuiltWithoutQuota && payload is not null)
            || !window._attributionClients.SetEquals(UsageAttributionSettings.SubscriptionClients(payload)))
        {
            window._pages["attribution"] = window.BuildAttributionPage(store);
            shownRebuilt |= window._selectedTag == "attribution";
        }

        if (shownRebuilt)
        {
            window.ShowPage(window._selectedTag);
        }

        if (!ReferenceEquals(payload, window._previewQuota))
        {
            window.RebuildPreview();
        }
    }

    private void Rebuild()
    {
        var store = AppSettings.Store;
        _pages["menubar"] = BuildMenuBarPage(store);
        _pages["dashboard"] = BuildDashboardPage(store);
        _pages["attribution"] = BuildAttributionPage(store);
        _pages["accounts"] = BuildAccountsPage(store);
        // Built once and kept: it holds what the user is typing, and its model
        // a pairing wait (the model is the window's, never reset here).
        _pages["devices"] = BuildDevicesPage();
        _pages["general"] = BuildGeneralPage(store);
        _pages["about"] = BuildAboutPage();
        ShowPage(_selectedTag);
        RebuildPreview();
    }

    /// <summary>Re-attaches whichever page's StackPanel matches
    /// <paramref name="tag"/> to the ScrollViewer. Called both from a fresh
    /// Rebuild() and directly from the NavigationView's SelectionChanged, so
    /// switching pages never waits on a rebuild.</summary>
    private void ShowPage(string tag)
    {
        if (tag == "attribution")
        {
            EnsureAttributionReport();
        }

        if (_pages.TryGetValue(tag, out var page))
        {
            _scroll.Content = page;
            // Every page shares this one ScrollViewer, which keeps its offset
            // when the content swaps if that offset is still valid for the new
            // extent. Scrolling down Dashboard and switching to Menu bar would
            // otherwise open it part-way down with its first section cut off.
            // Offset 0 is always in range, so this needs no layout pass.
            _scroll.ChangeView(null, 0, null, disableAnimation: true);
        }
    }

    // ── Menu bar page: Tray shows, Tray icon, Quota source ──────────────
    private StackPanel BuildMenuBarPage(SettingsStore store)
    {
        var panel = new StackPanel { Spacing = 16, MaxWidth = 380 };

        // ── Menubar title (tray value) ─────────────────────────────────
        panel.Children.Add(Section("Tray title".Localized(), RadioGroup(
            "tray.mode",
            TrayModes.All.Select(m => (m.RawValue(), m.Label())),
            TrayModes.Parse(store.GetString(TrayModes.StorageKey)).RawValue(),
            raw => store.SetString(TrayModes.StorageKey, raw))));

        // ── Font color (colors the value TrayIconRenderer draws into the
        // icon — Windows has no tray title text to color directly) ─────
        var textColorModeRaw = store.GetString(MenuBarTextColor.StorageKey)
            ?? TrayTextColorMode.Automatic.RawValue();
        var textColor = new StackPanel { Spacing = 8 };
        textColor.Children.Add(RadioGroup(
            "tray.textColorMode",
            [
                (TrayTextColorMode.Automatic.RawValue(), TrayTextColorMode.Automatic.Label()),
                (TrayTextColorMode.Custom.RawValue(), TrayTextColorMode.Custom.Label()),
            ],
            textColorModeRaw,
            raw => store.SetString(MenuBarTextColor.StorageKey, raw)));
        if (MenuBarTextColor.ParseMode(textColorModeRaw) == TrayTextColorMode.Custom)
        {
            var swatches = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 14 };
            foreach (var level in new[]
                { QuotaColorLevel.Normal, QuotaColorLevel.Warning, QuotaColorLevel.Critical })
            {
                swatches.Children.Add(TextColorSwatch(level, store));
            }

            var customColorRow = new StackPanel { Spacing = 6 };
            customColorRow.Children.Add(Ui.Text("Custom color".Localized(), 12));
            customColorRow.Children.Add(swatches);
            textColor.Children.Add(customColorRow);
        }

        textColor.Children.Add(Hint(SettingsCopy.TextColorHint.Localized()));
        panel.Children.Add(Section("Font color".Localized(), textColor));

        // ── Tray icon ──────────────────────────────────────────────────
        var styleRaw = store.GetString("tokenbar.tray.animationStyle", "cat") ?? "cat";
        var icon = new StackPanel { Spacing = 8 };
        icon.Children.Add(RadioGroup(
            "tray.style",
            [.. TrayIconStyles.Options],
            styleRaw,
            raw => store.SetString("tokenbar.tray.animationStyle", raw)));
        if (SandShoal.IsAnimated(styleRaw))
        {
            var animate = new ToggleSwitch
            {
                IsOn = store.GetBool("tokenbar.tray.animate", true),
                OnContent = null,
                OffContent = null,
            };
            animate.Toggled += (_, _) =>
                store.SetBool("tokenbar.tray.animate", animate.IsOn);
            icon.Children.Add(ToggleRow("Animate based on token usage".Localized(), animate));
            // The cat and parrot speed up with the rate; the sand plays at a
            // fixed 24 fps and shows usage by how much falls, so this hint
            // would describe the wrong animation for it (macOS shows no such
            // hint for the sand).
            if (styleRaw != SandShoal.Style)
            {
                icon.Children.Add(Hint(
                    ("Idle purrs at 2 fps; a heavy session sprints. Shown only in "
                        + "the icon-only tray mode.").Localized()));
            }
            // macOS SettingsPanel.swift:309-316: the pace applies only while
            // the animation follows the rate, so it is offered only then.
            if (animate.IsOn)
            {
                // The detail follows the pick in place: a full rebuild per
                // pick would drop the radio group's keyboard focus.
                var pace = AnimationPaces.Current(store);
                var detail = Hint(pace.Detail());
                icon.Children.Add(RadioGroup(
                    "tray.animationPace",
                    AnimationPaces.All.Select(p => (p.RawValue(), p.Label())),
                    pace.RawValue(),
                    raw =>
                    {
                        store.SetString(AnimationPaces.StorageKey, raw);
                        detail.Text = AnimationPaces.Parse(raw).Detail();
                    }));
                icon.Children.Add(detail);
                icon.Children.Add(Hint(
                    ("Fastest at: Light 600K tokens/min, Moderate 3M, Heavy 10M.").Localized()));
            }
        }
        else
        {
            icon.Children.Add(RadioGroup(
                "icon.coloring",
                [
                    ("warning", "Color on warning only".Localized()),
                    ("always", "Always colored".Localized()),
                    ("never", "Never colored".Localized()),
                ],
                store.GetString("tokenbar.icon.coloring", "warning") ?? "warning",
                raw => store.SetString("tokenbar.icon.coloring", raw)));
            icon.Children.Add(Hint(SettingsCopy.GaugeColoringHint.Localized()));
        }

        panel.Children.Add(Section("Tray icon".Localized(), icon));

        // ── Quota source ───────────────────────────────────────────────
        var persistedSelection = store.GetString(
            "tokenbar.quota.source", QuotaResolver.Auto) ?? QuotaResolver.Auto;
        var payload = _quota();
        var selection = QuotaSelectionPolicy.EffectiveSelection(
            payload, persistedSelection);
        var choices = QuotaSourceChoices.Of(payload).ToList();
        _menuBarQuotaChoices = QuotaSourceChoices.Selections(payload);
        var unavailable = QuotaSourceChoices.Unavailable(payload, selection);
        _menuBarHasUnavailable = unavailable is not null;
        _menuBarBuiltWithoutQuota = payload is null;
        if (unavailable is { } row)
        {
            choices.Add(row);
        }

        var quotaGroup = new StackPanel { Spacing = 8 };
        quotaGroup.Children.Add(RadioGroup(
            "quota.source", choices, selection,
            raw => store.SetString("tokenbar.quota.source", raw),
            disabledRaw: unavailable?.Selection));
        quotaGroup.Children.Add(Hint(
            ("For the gauge icon and the \"Quota left\" title. Auto follows the window with the "
            + "least left, across all agents.").Localized()));
        panel.Children.Add(Section("Quota source".Localized(), quotaGroup));

        return panel;
    }

    // ── Dashboard page: Agent limits, Client tabs, Live trace, Flyout size ──
    private StackPanel BuildDashboardPage(SettingsStore store)
    {
        var panel = new StackPanel { Spacing = 16, MaxWidth = 380 };

        // ── Agent limits ───────────────────────────────────────────────
        var limits = new StackPanel { Spacing = 8 };
        // Master switch (macOS SettingsPanel.swift:458-467). The sub-options
        // below only exist while it is on, as there.
        var limitsOn = OverviewCards.LimitsEnabled(store);
        var limitsEnabled = new ToggleSwitch
        {
            IsOn = limitsOn,
            OnContent = null,
            OffContent = null,
        };
        limitsEnabled.Toggled += (_, _) =>
            store.SetBool(OverviewCards.LimitsEnabledKey, limitsEnabled.IsOn);
        limits.Children.Add(ToggleRow("Show Agent limits card".Localized(), limitsEnabled));
        limits.Children.Add(Hint(
            "Applies to Overview and every client tab.".Localized()));
        var limitOptions = new StackPanel { Spacing = 8 };
        var asUsed = new ToggleSwitch
        {
            IsOn = store.GetBool("tokenbar.limits.asUsed", false),
            OnContent = null,
            OffContent = null,
        };
        asUsed.Toggled += (_, _) => store.SetBool("tokenbar.limits.asUsed", asUsed.IsOn);
        limitOptions.Children.Add(ToggleRow("Show as used".Localized(), asUsed));
        limitOptions.Children.Add(Hint("Bars count up (used) instead of down (left).".Localized()));
        var layoutRaw = store.GetString("tokenbar.limits.layout", "full") ?? "full";
        limitOptions.Children.Add(RadioGroup(
            "limits.layout",
            SettingsCopy.LayoutOptions.Select(o => (o.Raw, o.Label.Localized())),
            layoutRaw,
            raw => store.SetString("tokenbar.limits.layout", raw)));
        limitOptions.Children.Add(Hint(SettingsCopy.LayoutHint.Localized()));
        if (layoutRaw != "classic")
        {
            limitOptions.Children.Add(RadioGroup(
                "limits.paceMode",
                [
                    ("historical", "Pace: Historical".Localized()),
                    ("linear", "Pace: Linear".Localized()),
                    ("off", "Pace: Off".Localized()),
                ],
                store.GetString("tokenbar.limits.paceMode", "historical") ?? "historical",
                raw => store.SetString("tokenbar.limits.paceMode", raw)));
            limitOptions.Children.Add(Hint(
                ("Pace shows whether you use quota faster or slower than expected. "
                    + "Historical: past windows (Linear until there is enough history). Linear: "
                    + "even use until the reset.")
                .Localized()));
        }
        limitOptions.Children.Add(BuildLimitsClientToggles(store));
        if (limitsOn)
        {
            limits.Children.Add(limitOptions);
        }

        // Grok Bot sign-in consent (Q6-2): the same answer as Allow / Not now
        // on the card. Outside the master switch: hiding the card must not hide
        // the way to stop the read behind it. Off withdraws in the core at
        // once and takes effect from the next refresh; a refresh already under
        // way may finish (the core's re-checks before each decode, the
        // account-scope fingerprint and the send are best-effort hardening,
        // not a guarantee). The Cursor IDE sign-in is used only when Grok Bot
        // is signed out, never because this is off.
        var grokBot = new ToggleSwitch
        {
            IsOn = AppSettings.GrokBotConsent.Stored == true,
            OnContent = null,
            OffContent = null,
        };
        _grokBotSwitch = grokBot;
        grokBot.Toggled += (_, _) =>
        {
            // A programmatic IsOn (SyncGrokBotSwitch) raises Toggled too; it
            // shows an answer already stored and must not record another.
            if (_syncingGrokBotSwitch)
            {
                return;
            }

            try
            {
                if (grokBot.IsOn)
                {
                    AppSettings.GrokBotConsent.Answer(true);
                }
                else
                {
                    AppSettings.GrokBotConsent.Withdraw();
                }
            }
            catch (Exception ex)
            {
                // Nothing was stored; show the state the core is actually in.
                DevLog.Write($"grok-bot consent: settings toggle failed: {ex.GetType().Name}");
                SyncGrokBotSwitch();
            }
        };
        limits.Children.Add(ToggleRow(GrokBotConsent.Copy.SettingsToggle.Localized(), grokBot));
        limits.Children.Add(Hint(GrokBotConsent.Copy.SettingsHint.Localized()));

        panel.Children.Add(Section("Agent limits".Localized(), limits));

        // ── Overview cards ─────────────────────────────────────────────
        panel.Children.Add(Section("Overview cards".Localized(), BuildOverviewCards(store)));

        // ── View tabs ──────────────────────────────────────────────────
        panel.Children.Add(Section("View tabs".Localized(), BuildViewTabs(store)));

        // ── Client tabs ────────────────────────────────────────────────
        panel.Children.Add(Section("Client tabs (top bar)".Localized(), BuildClientTabs(store)));

        // ── Live trace ─────────────────────────────────────────────────
        var detailed = new ToggleSwitch
        {
            IsOn = store.GetBool("tokenbar.trace.detailed", false),
            OnContent = null,
            OffContent = null,
        };
        detailed.Toggled += (_, _) =>
            store.SetBool("tokenbar.trace.detailed", detailed.IsOn);
        var trace = new StackPanel { Spacing = 8 };
        trace.Children.Add(ToggleRow(SettingsCopy.LiveTraceToggle.Localized(), detailed));
        trace.Children.Add(Hint(SettingsCopy.LiveTraceHint.Localized()));
        panel.Children.Add(Section("Live trace".Localized(), trace));

        // ── Flyout size ────────────────────────────────────────────────
        var area = DisplayArea.GetFromWindowId(AppWindow.Id, DisplayAreaFallback.Primary).WorkArea;
        // Stored in DIPs (the flyout multiplies by its own monitor's scale);
        // WorkArea is physical, so divide before offering it as the range.
        var dipScale = GetDpiForWindow(WinRT.Interop.WindowNative.GetWindowHandle(this)) / 96.0;
        var workDips = area.Height / dipScale;
        var height = store.GetDouble("tokenbar.popover.height", 0);
        var sizeRow = new StackPanel { Spacing = 8 };
        var sizeLabel = Ui.Text(
            height <= 0
                ? "Height · Auto".Localized()
                : "Height · {0}px".Localized($"{height:F0}"),
            12);
        var auto = new Button
        {
            Content = "Auto".Localized(),
            FontSize = 11,
            Padding = new Thickness(8, 2, 8, 3),
            HorizontalAlignment = HorizontalAlignment.Right,
            Visibility = height > 0 ? Visibility.Visible : Visibility.Collapsed,
        };
        var slider = new Slider
        {
            Minimum = 480,
            Maximum = Math.Max(600, workDips - 24),
            StepFrequency = 10,
            Value = height <= 0 ? Math.Min(640, workDips * 0.6) : height,
        };
        // The height key skips the panel rebuild (see the Changed filter),
        // so the label and reset button update in place instead.
        slider.ValueChanged += (_, e) =>
        {
            if (e.NewValue > 0)
            {
                store.SetDouble("tokenbar.popover.height", e.NewValue);
                sizeLabel.Text = "Height · {0}px".Localized($"{e.NewValue:F0}");
                auto.Visibility = Visibility.Visible;
            }
        };
        auto.Click += (_, _) =>
        {
            store.SetDouble("tokenbar.popover.height", 0);
            sizeLabel.Text = "Height · Auto".Localized();
            auto.Visibility = Visibility.Collapsed;
        };
        var labelRow = new Grid();
        labelRow.Children.Add(sizeLabel);
        labelRow.Children.Add(auto);
        sizeRow.Children.Add(labelRow);
        sizeRow.Children.Add(slider);
        panel.Children.Add(Section("Flyout size".Localized(), sizeRow));

        return panel;
    }

    // ── Usage attribution page ────────────────────────────────────────────
    //
    // macOS's SettingsPanel is handed the ALL-TIME model report so every
    // observed provider stays classifiable even while the dashboard is scoped
    // to one year (SettingsPanel.swift:37-39). The tray feed carries no report,
    // so this window fetches its own, once, off the UI thread, on first visit
    // to the page. Until it settles the page shows the loading line — "no
    // report yet" and "the request came back without one" are different
    // answers, and PageState needs them apart.
    private ModelReport? _attributionReport;
    private readonly AttributionReportGate _attributionGate = new();

    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _previewTimer;

    /// <summary>Starts the 60 s preview redraw while the window is shown and
    /// stops it when hidden (SettingsPreviewRefresh). The tick checks again,
    /// so a hide that bypassed Closing cannot leave it redrawing a hidden
    /// window.</summary>
    private void SyncPreviewTimer()
    {
        if (!AppWindow.IsVisible)
        {
            _previewTimer?.Stop();
            return;
        }

        if (_previewTimer is null)
        {
            _previewTimer = DispatcherQueue.CreateTimer();
            _previewTimer.Interval = SettingsPreviewRefresh.Interval;
            _previewTimer.IsRepeating = true;
            _previewTimer.Tick += (timer, _) =>
            {
                if (AppWindow.IsVisible)
                {
                    RebuildPreview();
                }
                else
                {
                    timer.Stop();
                }
            };
        }

        _previewTimer.Start();
    }
    private string? _attributionNotice;
    private string? _attributionSignature;

    private void EnsureAttributionReport()
    {
        if (!_attributionGate.ShouldFetch())
        {
            return;
        }

        // Captured now: a hide/show/hide while this fetch is still out calls
        // Reset() and lets a second fetch start before this one lands, and
        // AttributionReportGate.Generation moves on to that one. This
        // completion stays tied to the generation it was actually asked
        // for.
        var generation = _attributionGate.Generation;
        _ = Task.Run(() =>
            {
                try
                {
                    return TbCore.ModelReport();
                }
                catch (Exception ex)
                {
                    DevLog.Write($"settings attribution report: {ex.Message}");
                    return null;
                }
            })
            .ContinueWith(
                completed =>
                {
                    // A superseded completion — an older fetch that finished
                    // after a newer one already landed — must not overwrite
                    // the newer result with stale rows, and must not claim
                    // the settle/rebuild that belongs to the request actually
                    // still current.
                    if (!_attributionGate.IsCurrent(generation))
                    {
                        return;
                    }

                    // Third instance of the retained-data rule on this branch
                    // (7dc44b8: hourly/agents lanes via LazyLaneFold; fdaf728:
                    // the Agent-limits card's display-layer form). This
                    // completion is always for a request this call itself
                    // made (EnsureAttributionReport only reaches here after
                    // AttributionReportGate.ShouldFetch), so `requested` is
                    // unconditionally true and the Attempted/FetchFailed
                    // outputs collapse to facts about THIS completion alone —
                    // previousAttempted/previousFetchFailed are unused inputs
                    // in that case, so its value here is arbitrary (LazyLaneFold's
                    // own FetchFailed output and previousFetchFailed input were
                    // deleted outright — see LazyLaneFold's own doc comment).
                    // Only .Value (fetched ?? previous) is consulted: a transient
                    // null must not erase a previously-good report, or the
                    // rebuilt page below reads as "Unavailable" and hides
                    // every classification row it was already showing.
                    var fetched = completed.Status == TaskStatus.RanToCompletion
                        ? completed.Result
                        : null;
                    _attributionReport = LazyLaneFold.Apply(
                        requested: true,
                        fetched,
                        _attributionReport,
                        previousAttempted: true).Value;
                    _attributionGate.Settle();
                    _pages["attribution"] = BuildAttributionPage(AppSettings.Store);
                    // Never call ShowPage from here while hidden: ShowPage's
                    // own tag check re-enters EnsureAttributionReport, which
                    // would re-arm the just-reset guard on a fetch nobody
                    // asked for (see AttributionReportGate.
                    // ShouldNotifyOnCompletion, round 14). A closed window
                    // gets its refetch from the next Present() -> Rebuild() ->
                    // ShowPage() instead, once Reset() has actually stuck.
                    if (AttributionReportGate.ShouldNotifyOnCompletion(
                        _selectedTag == "attribution", AppWindow.IsVisible))
                    {
                        ShowPage(_selectedTag);
                    }
                },
                CancellationToken.None,
                TaskContinuationOptions.None,
                TaskScheduler.FromCurrentSynchronizationContext());
    }

    /// <summary>Regenerate the stored proposals when the inputs they were
    /// derived from have changed — macOS's <c>.task(id: signature)</c>
    /// (SettingsPanel.swift:220-222, :236-249). The signature carries
    /// <c>targetsKnown</c>, but the guard above it makes that constant here: a
    /// missing payload returns before anything is written, exactly as
    /// <c>refreshAttributionSuggestions</c> does.</summary>
    private void SyncAttributionSuggestions()
    {
        if (_attributionReport is not { } report || _quota() is not { } payload)
        {
            return;
        }

        var signature = UsageAttributionSettings.Signature(
            report.Entries,
            UsageAttributionSettings.SubscriptionClients(payload),
            targetsKnown: true,
            UsageAttributionSettings.RoutedSubscriptionsFrom(payload));
        if (signature == _attributionSignature)
        {
            return;
        }

        _attributionSignature = signature;
        _attributionNotice = UsageAttributionPage.RefreshSuggestions(
            AppSettings.Store, report.Entries, payload) is { } failure
            ? UsageAttributionPage.FailureMessage(failure)
            : null;
    }

    private StackPanel BuildAttributionPage(SettingsStore store)
    {
        _attributionBuiltWithoutQuota = _quota() is null;
        _attributionClients = [.. UsageAttributionSettings.SubscriptionClients(_quota())];
        SyncAttributionSuggestions();
        var view = UsageAttributionPage.Resolve(
            _attributionReport?.Entries,
            _quota(),
            UsageAttribution.Confirmed(store),
            UsageAttribution.Suggestions(store),
            isLoading: _attributionGate.IsLoading);

        var panel = new StackPanel { Spacing = 16, MaxWidth = 380 };
        var body = new StackPanel { Spacing = 8 };
        body.Children.Add(Hint(UsageAttributionPage.Copy.ClassifyHint.Localized()));
        body.Children.Add(Hint(UsageAttributionPage.Copy.CanonicalizationHint.Localized()));
        body.Children.Add(Hint(UsageAttributionPage.Copy.DeclarationHint.Localized()));

        if (_attributionNotice is { } notice)
        {
            var line = Ui.Dim(notice, 11);
            line.Opacity = 1;
            line.Foreground = (Brush)Application.Current.Resources["SystemFillColorCriticalBrush"];
            body.Children.Add(line);
        }

        if (view.SuggestionCount > 0)
        {
            var accept = new Button
            {
                Content = UsageAttributionPage.AcceptAllLabel(view.SuggestionCount),
                Style = (Style)Application.Current.Resources["AccentButtonStyle"],
                FontSize = 12,
                Padding = new Thickness(10, 3, 10, 4),
            };
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetAutomationId(
                accept, "AttributionAcceptAll");
            accept.Click += (_, _) => ApplyAttributionWrite(
                UsageAttributionPage.AcceptAll(store, view.Rows));
            body.Children.Add(accept);
        }

        switch (view.State)
        {
            case UsageAttributionSettings.PageState.Loading:
                body.Children.Add(Ui.Dim(
                    UsageAttributionPage.Copy.LoadingUsage.Localized(), 12));
                break;
            case UsageAttributionSettings.PageState.Unavailable:
                body.Children.Add(Ui.Dim(
                    UsageAttributionPage.Copy.Unavailable.Localized(), 12));
                break;
            case UsageAttributionSettings.PageState.Empty:
                body.Children.Add(Ui.Dim(UsageAttributionPage.Copy.NoRows.Localized(), 12));
                break;
            default:
                var rows = new StackPanel { Spacing = 10 };
                foreach (var row in view.Rows)
                {
                    rows.Children.Add(AttributionRow(store, row, view.TargetClients));
                }

                body.Children.Add(rows);
                break;
        }

        panel.Children.Add(Section(UsageAttributionPage.Copy.Section.Localized(), body));
        return panel;
    }

    private Grid AttributionRow(
        SettingsStore store, UsageAttributionSettings.Row row, IReadOnlyList<string> targetClients)
    {
        var text = new StackPanel { Spacing = 3, VerticalAlignment = VerticalAlignment.Center };
        text.Children.Add(Ui.Text(UsageAttributionPage.SourceTitle(row), 12));
        text.Children.Add(Ui.Dim(UsageAttributionPage.ObservedLine(row), 11));

        // Unassigned, "Not a subscription", then one entry per selectable
        // target — the same order the macOS picker lists.
        var choices = new List<UsageAttribution.State>
        {
            UsageAttribution.State.Unassigned,
            UsageAttribution.State.Excluded,
        };
        choices.AddRange(UsageAttributionPage.PickerTargets(row, targetClients)
            .Select(UsageAttribution.State.Assigned));

        var picker = new ComboBox
        {
            Width = 168,
            FontSize = 12,
            VerticalAlignment = VerticalAlignment.Center,
            ItemsSource = choices.Select(UsageAttributionPage.StateLabel).ToList(),
            // Set BEFORE the handler: assigning a selection is what raises
            // SelectionChanged, and a write on every rebuild would turn painting
            // the page into classifying every source on it.
            SelectedIndex = Math.Max(0, choices.IndexOf(row.State)),
        };
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetAutomationId(
            picker, $"AttributionPicker_{row.Id}");
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(
            picker, UsageAttributionPage.ClassificationForLabel(row));
        HoverTip.Attach(picker, () => UsageAttributionPage.Copy.Classification.Localized());
        picker.SelectionChanged += (_, _) =>
        {
            if (picker.SelectedIndex >= 0 && choices[picker.SelectedIndex] != row.State)
            {
                ApplyAttributionWrite(
                    UsageAttributionPage.Save(store, row, choices[picker.SelectedIndex]));
            }
        };

        var left = new StackPanel { Spacing = 3 };
        left.Children.Add(text);
        if (row.SuggestedState is { } suggested)
        {
            var label = Ui.Text(UsageAttributionPage.SuggestionLabel(suggested), 11);
            label.Foreground = (Brush)Application.Current.Resources["SystemFillColorCautionBrush"];
            left.Children.Add(label);
        }

        return Ui.Row(left, picker);
    }

    /// <summary>A refused write leaves the store untouched and therefore fires
    /// no Changed, so the page has to be rebuilt here or the notice explaining
    /// the refusal would never appear.</summary>
    private void ApplyAttributionWrite(UsageAttributionSettings.WriteFailure? failure)
    {
        _attributionNotice = failure is { } value
            ? UsageAttributionPage.FailureMessage(value)
            : null;
        _pages["attribution"] = BuildAttributionPage(AppSettings.Store);
        ShowPage(_selectedTag);
    }

    // ── Accounts page: Claude, Antigravity, Cursor, Factory ──
    private StackPanel BuildAccountsPage(SettingsStore store)
    {
        var panel = new StackPanel { Spacing = 16, MaxWidth = 380 };
        panel.Children.Add(InfoSection(
            ClaudeAccountsCopy.Header, ClaudeAccountsCopy.Summary, ClaudeAccountsCopy.InfoRows,
            BuildScanFolders(store, _claudeFolders)));
        // App.OnLaunched sets both controllers (StartAntigravityAccounts,
        // StartCursorSync) before any SettingsWindow exists. This is the one
        // check: without its controller a section is not shown at all, no
        // summary or info for a switch that is not there.
        if (AntigravityAutoCapture.Shared is not null)
        {
            panel.Children.Add(InfoSection(
                AntigravityAccountsCopy.Header, AntigravityAccountsCopy.Summary,
                () => AntigravityAccountsCopy.InfoRows(AntigravityAutoCapture.Shared?.IsEnabled),
                BuildAntigravityAccounts(AppSettings.Antigravity)));
        }

        // macOS order: Pi and DSH folders before Cursor.
        panel.Children.Add(InfoSection(
            ScanFoldersCopy.PiHeader, ScanFoldersCopy.PiSummary, ScanFoldersCopy.PiInfoRows,
            BuildScanFolders(store, _piFolders)));
        panel.Children.Add(InfoSection(
            ScanFoldersCopy.DshHeader, ScanFoldersCopy.DshSummary, ScanFoldersCopy.DshInfoRows,
            BuildScanFolders(store, _dshFolders)));

        if (CursorSyncController.Shared is { } cursor)
        {
            panel.Children.Add(InfoSection(
                CursorSync.Copy.Header, SettingsCopy.CursorSummary, CursorSync.Copy.InfoRows,
                BuildCursorSync(store, cursor)));
        }

        panel.Children.Add(InfoSection(
            FactoryKey.Copy.Header, FactoryKey.Copy.Summary, FactoryKey.Copy.InfoRows, BuildFactoryKey()));
        return panel;
    }

    // ── General page: Startup, Data refresh ──────────────────────────────
    private StackPanel BuildGeneralPage(SettingsStore store)
    {
        var panel = new StackPanel { Spacing = 16, MaxWidth = 380 };

        // ── Startup ────────────────────────────────────────────────────
        var autostart = new ToggleSwitch
        {
            IsOn = AutostartService.IsEnabled,
            OnContent = null,
            OffContent = null,
        };
        autostart.Toggled += (_, _) =>
        {
            if (!AutostartService.SetEnabled(autostart.IsOn))
            {
                autostart.IsOn = AutostartService.IsEnabled; // stay honest
            }
        };
        panel.Children.Add(Section("Startup".Localized(), ToggleRow("Start at login".Localized(), autostart)));

        // ── Data refresh ───────────────────────────────────────────────
        var refresh = new StackPanel { Spacing = 8 };
        refresh.Children.Add(RadioGroup(
            "refresh.interval",
            [
                ("1", "Every {0} min".Localized(1)), ("5", "Every {0} min".Localized(5)),
                ("15", "Every {0} min".Localized(15)), ("30", "Every {0} min".Localized(30)),
                ("60", "Every hour".Localized()),
            ],
            Math.Max(1, store.GetInt("tokenbar.refresh.intervalMin", 30)).ToString(),
            raw => store.SetInt("tokenbar.refresh.intervalMin", int.Parse(raw))));
        refresh.Children.Add(Hint(SettingsCopy.RefreshHint.Localized()));
        panel.Children.Add(Section("Data refresh".Localized(), refresh));

        // Claude, Antigravity and Cursor sync live on the Accounts page.

        // ── Discord (macOS SettingsPanel :944-1007) ─────────────────────
        _discordSection = Section(DiscordCopy.Section.Localized(), BuildDiscord(store));
        panel.Children.Add(_discordSection);

        // ── Language ───────────────────────────────────────────────────
        var languageStored = store.GetString(AppLanguage.StorageKey, AppLanguage.System)
            ?? AppLanguage.System;
        var language = new StackPanel { Spacing = 2 };
        var relaunchNotice = Hint("Restart Syrtis to apply the new language.".Localized());
        void SyncRelaunchNotice() =>
            relaunchNotice.Visibility = AppLanguage.NeedsRelaunch(
                store.GetString(AppLanguage.StorageKey, AppLanguage.System)
                    ?? AppLanguage.System,
                Localization.CurrentTag)
                ? Visibility.Visible
                : Visibility.Collapsed;

        SyncRelaunchNotice();
        language.Children.Add(RadioGroup(
            "language",
            AppLanguage.Options.Select(option => (option.Value, option.Label)),
            languageStored,
            picked =>
            {
                store.SetString(AppLanguage.StorageKey, picked);
                SyncRelaunchNotice();
            }));
        language.Children.Add(relaunchNotice);
        panel.Children.Add(Section("Language".Localized().Localized(), language));

        return panel;
    }

    private StackPanel? _discordSection;

    /// <summary>Scroll the General page to the Discord section. Ordered after
    /// the two things that would otherwise undo or pre-empt it: ShowPage's
    /// reset to offset 0 (already issued synchronously by Rebuild, so this
    /// ChangeView is the later request and wins) and layout (the freshly built
    /// section has no position until it is loaded, so this waits for its own
    /// Loaded and then forces a pass). The same path serves a fresh window and
    /// one already open on another page, because Rebuild always builds a new,
    /// not-yet-loaded section. A rebuild that replaces the section before it
    /// loads drops the scroll rather than scrolling a detached element.</summary>
    private void ScrollToDiscord()
    {
        if (_discordSection is not { } section)
        {
            return;
        }

        if (!section.IsLoaded)
        {
            void OnLoaded(object sender, RoutedEventArgs e)
            {
                section.Loaded -= OnLoaded;
                if (ReferenceEquals(section, _discordSection))
                {
                    ScrollToDiscord();
                }
            }

            section.Loaded += OnLoaded;
            return;
        }

        _scroll.UpdateLayout();
        if (_scroll.Content is not UIElement content)
        {
            return;
        }

        var top = section.TransformToVisual(content)
            .TransformPoint(new Windows.Foundation.Point(0, 0)).Y;
        _scroll.ChangeView(null, top, null, disableAnimation: true);
    }

    /// <summary>The opt-in and its four refinements. Every control writes
    /// only its own key; whether anything is published, and what, is decided
    /// by DiscordPresenceController from the store — never by this panel. The
    /// consent copy sits above the switches it governs, verbatim from macOS,
    /// so it is read before opting in.</summary>
    private StackPanel BuildDiscord(SettingsStore store)
    {
        var body = new StackPanel { Spacing = 6 };
        var enabled = new ToggleSwitch
        {
            IsOn = DiscordPresence.Enabled(store),
            OnContent = null,
            OffContent = null,
        };
        enabled.Toggled += (_, _) => store.SetBool(DiscordPresence.EnabledKey, enabled.IsOn);
        body.Children.Add(ToggleRow(DiscordCopy.Toggle.Localized(), enabled));
        body.Children.Add(Hint(DiscordCopy.Consent.Localized()));

        foreach (var (component, label) in new[]
                 {
                     (DiscordPresence.Component.Tokens, DiscordCopy.IncludeTokens),
                     (DiscordPresence.Component.Client, DiscordCopy.IncludeClient),
                     (DiscordPresence.Component.Cost, DiscordCopy.IncludeCost),
                 })
        {
            var toggle = new ToggleSwitch
            {
                IsOn = DiscordPresence.Components(store).Contains(component),
                OnContent = null,
                OffContent = null,
            };
            toggle.Toggled += (_, _) =>
            {
                // Re-read at write time and store the canonical form, so the
                // three switches cannot overwrite each other's ticks.
                var next = new HashSet<DiscordPresence.Component>(DiscordPresence.Components(store));
                if (toggle.IsOn)
                {
                    next.Add(component);
                }
                else
                {
                    next.Remove(component);
                }

                store.SetString(DiscordPresence.ComponentsKey, DiscordPresence.RawComponents(next));
            };
            body.Children.Add(ToggleRow(label.Localized(), toggle));
        }

        body.Children.Add(Hint(DiscordCopy.UntickHint.Localized()));

        // macOS SettingsPanel.swift :1019-1020: always enabled; the strict
        // reader is the answer, as for the switches above.
        var includeDevices = new ToggleSwitch
        {
            IsOn = DiscordPresence.IncludeDevices(store),
            OnContent = null,
            OffContent = null,
        };
        includeDevices.Toggled += (_, _) => store.SetBool(DiscordPresence.IncludeDevicesKey, includeDevices.IsOn);
        body.Children.Add(ToggleRow(DiscordCopy.IncludeDevices.Localized(), includeDevices));
        body.Children.Add(Hint(DiscordCopy.IncludeDevicesHint.Localized()));

        // The ANSWER comes from the strict reader: a malformed stored value
        // ticks nothing, which is honest — nothing is published then.
        var selection = DiscordPresence.ReadSelection(store);
        var current = selection switch
        {
            DiscordPresence.Selection.Only only => only.Id,
            DiscordPresence.Selection.Malformed => DiscordPresence.MalformedSelectionLabel,
            _ => "",
        };
        var seen = new HashSet<string>(StringComparer.Ordinal);
        IReadOnlyList<string>? present = _graph() is { } graph
            ? graph.Summary.Clients.Select(ClientRegistry.CanonicalClient).Where(seen.Add).ToList()
            : null;
        var options = new List<(string Raw, string Label)> { ("", DiscordCopy.MostUsed.Localized()) };
        options.AddRange(DiscordPresence.SelectableClients(
                present,
                store.GetString(ClientRegistry.TabHiddenKey) ?? "",
                store.GetString(ClientRegistry.TabOrderKey) ?? "",
                selection)
            .Select(id => (id, ClientRegistry.Style(id).DisplayName)));
        body.Children.Add(RadioGroup(
            "discord.client", options, current,
            raw => store.SetString(DiscordPresence.SelectionKey, raw)));
        body.Children.Add(Hint(DiscordCopy.NamingHint.Localized()));

        var wholeDollars = new ToggleSwitch
        {
            IsOn = DiscordPresence.ReadCostStyle(store) == DiscordPresence.CostStyle.WholeDollars,
            OnContent = null,
            OffContent = null,
        };
        wholeDollars.Toggled += (_, _) => store.SetBool(DiscordPresence.WholeDollarsKey, wholeDollars.IsOn);
        body.Children.Add(ToggleRow(DiscordCopy.WholeDollars.Localized(), wholeDollars));
        body.Children.Add(Hint(DiscordCopy.WholeDollarsHint.Localized()));
        return body;
    }

    // ── Manual update check ───────────────────────────────────────────────
    //
    // The check outlives the controls that started it. Present() rebuilds every
    // page, and so does any settings change, so a continuation that captured
    // its own TextBlock would write the result into a detached control and the
    // reopened page would show a fresh, enabled button — letting a second check
    // start while the first is still running. The state lives on the window and
    // each rebuilt page binds to it.
    private Task<UpdateCheckResult>? _updateCheck;
    private UpdateCheckResult? _updateCheckResult;
    private TextBlock? _updateStatus;
    private Button? _updateButton;

    private void SyncUpdateCheck()
    {
        if (_updateStatus is not { } status || _updateButton is not { } button)
        {
            return;
        }

        var running = _updateCheck is { IsCompleted: false };
        button.IsEnabled = !running;
        var result = running ? UpdateCheckResult.Checking : _updateCheckResult;
        status.Visibility = result is null ? Visibility.Collapsed : Visibility.Visible;
        status.Text = result?.Text() ?? string.Empty;
    }

    private void StartUpdateCheck()
    {
        if (_updateCheck is { IsCompleted: false }
            || TrayService.CheckForUpdates is not { } run)
        {
            return;
        }

        _updateCheckResult = null;
        var check = run();
        _updateCheck = check;
        SyncUpdateCheck();
        _ = check.ContinueWith(
            completed =>
            {
                // Only the newest check may publish a result: an older one
                // finishing late must not overwrite it.
                if (!ReferenceEquals(_updateCheck, completed))
                {
                    return;
                }

                _updateCheckResult = completed.Status == TaskStatus.RanToCompletion
                    ? completed.Result
                    : UpdateCheckResult.Failed;
                SyncUpdateCheck();
            },
            CancellationToken.None,
            TaskContinuationOptions.None,
            TaskScheduler.FromCurrentSynchronizationContext());
    }

    // ── About page: About ─────────────────────────────────────────────────
    private StackPanel BuildAboutPage()
    {
        var panel = new StackPanel { Spacing = 16, MaxWidth = 380 };

        // ── About ──────────────────────────────────────────────────────
        var about = new StackPanel { Spacing = 4 };
        about.Children.Add(Ui.Row(
            Ui.Text("Version".Localized(), 12),
            Ui.Dim(
                typeof(SettingsWindow).Assembly
                    .GetCustomAttribute<AssemblyInformationalVersionAttribute>()
                    ?.InformationalVersion ?? "dev",
                12)));
        about.Children.Add(Hint(SettingsCopy.About.Localized()));
        panel.Children.Add(Section("About".Localized(), about));

        // ── Check for updates ──────────────────────────────────────────
        // The check reports in place, and an update that is found opens the
        // dialog (App.CheckForUpdatesAndShowAsync).
        // The button disables itself for the duration: the check takes a few
        // seconds and a second press would start a second flow against the
        // same release feed.
        var updates = new StackPanel { Spacing = 4 };
        _updateStatus = Ui.Dim(string.Empty, 12);
        _updateButton = new Button
        {
            Content = "Check Now".Localized(),
            Padding = new Thickness(10, 3, 10, 4),
            FontSize = 12,
        };
        _updateButton.Click += (_, _) => StartUpdateCheck();
        updates.Children.Add(
            Ui.Row(Ui.Text("Check for updates".Localized(), 12), _updateButton));
        updates.Children.Add(_updateStatus);
        // Re-attach to whatever this rebuild produced: a check started before
        // the rebuild is still running and still owns the button.
        SyncUpdateCheck();
        panel.Children.Add(Section("Updates".Localized(), updates));

        return panel;
    }

    /// <summary>NavigationView.PaneFooter: GitHub and Sponsor links (macOS
    /// SettingsWindowView's FooterLink) — plain color (not the system link
    /// blue), a hover chip so two adjacent links read as separate targets.
    /// HyperlinkButton gives the pointing-hand cursor and the click-to-launch
    /// behavior for free via NavigateUri.</summary>
    private static StackPanel BuildFooter()
    {
        var footer = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            Spacing = 4,
            Margin = new Thickness(12, 4, 12, 12),
        };
        footer.Children.Add(FooterLink(
            "GitHub", "https://github.com/Nanako0129/syrtis"));
        footer.Children.Add(FooterLink(
            "Sponsor".Localized(), "https://www.patreon.com/cw/Nanako0129/membership"));
        return footer;
    }

    private static HyperlinkButton FooterLink(string title, string url)
    {
        var transparent = new SolidColorBrush(Windows.UI.Color.FromArgb(0, 0, 0, 0));
        var chip = new SolidColorBrush(Windows.UI.Color.FromArgb(23, 128, 128, 128));
        var secondary = (Brush)Application.Current.Resources["TextFillColorSecondaryBrush"];
        var primary = (Brush)Application.Current.Resources["TextFillColorPrimaryBrush"];
        var link = new HyperlinkButton
        {
            Content = title,
            NavigateUri = new Uri(url),
            FontSize = 11,
            Padding = new Thickness(7, 3, 7, 4),
            Background = transparent,
            Foreground = secondary,
        };
        link.PointerEntered += (_, _) =>
        {
            link.Background = chip;
            link.Foreground = primary;
        };
        link.PointerExited += (_, _) =>
        {
            link.Background = transparent;
            link.Foreground = secondary;
        };
        return link;
    }

    /// <summary>One switch per hideable Overview card (macOS SettingsPanel.swift
    /// :521-547). The chart is absent by construction: it is the fixed anchor.
    /// Writes the hidden set as the sorted, comma-joined ids.</summary>
    private static StackPanel BuildOverviewCards(SettingsStore store)
    {
        var panel = new StackPanel { Spacing = 2 };
        foreach (var card in OverviewCards.Toggleable)
        {
            var id = OverviewCards.Id(card);
            var toggle = new ToggleSwitch
            {
                IsOn = !ClientRegistry.ParseIdSet(
                    store.GetString(OverviewCards.HiddenKey) ?? string.Empty).Contains(id),
                OnContent = null,
                OffContent = null,
            };
            toggle.Toggled += (_, _) =>
            {
                var next = new SortedSet<string>(ClientRegistry.ParseIdSet(
                    store.GetString(OverviewCards.HiddenKey) ?? string.Empty),
                    StringComparer.Ordinal);
                if (toggle.IsOn)
                {
                    next.Remove(id);
                }
                else
                {
                    next.Add(id);
                }

                store.SetString(OverviewCards.HiddenKey, string.Join(',', next));
            };
            panel.Children.Add(ToggleRow(OverviewCards.Label(card).Localized(), toggle));
        }

        panel.Children.Add(Hint(
            "The usage chart always stays.".Localized()));
        return panel;
    }

    /// <summary>One switch per hideable lens (macOS SettingsPanel's
    /// "View tabs"). Overview and Models are absent by construction — Overview
    /// is the fallback every hidden lens returns to, so offering to hide it
    /// would let the user remove the only guaranteed destination.</summary>
    private static StackPanel BuildViewTabs(SettingsStore store)
    {
        var panel = new StackPanel { Spacing = 2 };
        foreach (var view in AppViews.Toggleable)
        {
            var toggle = new ToggleSwitch
            {
                IsOn = AppViews.IsShown(view, ClientRegistry.ParseIdSet(
                    store.GetString(AppViews.HiddenKey) ?? string.Empty)),
                OnContent = null,
                OffContent = null,
            };
            var id = AppViews.Id(view);
            toggle.Toggled += (_, _) =>
            {
                var next = new SortedSet<string>(ClientRegistry.ParseIdSet(
                    store.GetString(AppViews.HiddenKey) ?? string.Empty),
                    StringComparer.Ordinal);
                if (toggle.IsOn == AppViews.IsShown(view, next))
                {
                    return;
                }

                if (!next.Remove(id))
                {
                    next.Add(id);
                }

                store.SetString(AppViews.HiddenKey, string.Join(',', next));
            };
            panel.Children.Add(ToggleRow(AppViews.Label(view), toggle));
        }

        panel.Children.Add(Hint("Projects adds up usage by folder, on this PC only.".Localized()));
        return panel;
    }

    private StackPanel BuildClientTabs(SettingsStore store)
    {
        var panel = new StackPanel { Spacing = 6 };
        var seen = new HashSet<string>(StringComparer.Ordinal);
        var usagePresent = (_graph()?.Summary.Clients ?? [])
            .Select(ClientRegistry.CanonicalClient)
            .Where(seen.Add)
            .ToList();
        // The tab row includes configured quota-only providers (e.g.
        // Copilot) alongside local-usage clients, and folds the Antigravity
        // IDE + CLI pair into one "Antigravity" row — the same TabClients
        // helper the app's tab bar and its selection both use, so this list
        // and the live tab bar can never derive different rows.
        _dashboardQuotaKey = QuotaSourceChoices.DashboardKey(_quota());
        var quotaIds = _quota()?.ConfiguredClientIds ?? [];
        var present = ClientRegistry.TabClients(usagePresent, quotaIds);
        var orderRaw = store.GetString(ClientRegistry.TabOrderKey) ?? "";
        var ordered = ClientRegistry.OrderedClients(present, ClientRegistry.TabOrder(orderRaw));
        if (ordered.Count == 0)
        {
            panel.Children.Add(Hint("No usage clients discovered yet.".Localized()));
            return panel;
        }

        var hidden = ClientRegistry.HiddenTabClients(store);
        for (var i = 0; i < ordered.Count; i++)
        {
            var id = ordered[i];
            var row = new Grid { ColumnSpacing = 4 };
            row.ColumnDefinitions.Add(new ColumnDefinition
            {
                Width = new GridLength(1, GridUnitType.Star),
            });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
            row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });

            var name = new StackPanel
            {
                Orientation = Orientation.Horizontal,
                Spacing = 6,
                VerticalAlignment = VerticalAlignment.Center,
            };
            name.Children.Add(AgentIcon.Create(id, 16));
            name.Children.Add(Ui.Text(ClientRegistry.TabDisplayName(id), 12));
            row.Children.Add(name);

            var up = new Button
            {
                Content = "↑",
                FontSize = 11,
                Padding = new Thickness(7, 2, 7, 3),
                IsEnabled = i > 0,
            };
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetAutomationId(
                up, $"ClientTabUp_{id}");
            if (i > 0)
            {
                var target = ordered[i - 1];
                up.Click += (_, _) => MoveClientTab(store, present, id, target);
            }
            Grid.SetColumn(up, 1);
            row.Children.Add(up);

            var down = new Button
            {
                Content = "↓",
                FontSize = 11,
                Padding = new Thickness(7, 2, 7, 3),
                IsEnabled = i < ordered.Count - 1,
            };
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetAutomationId(
                down, $"ClientTabDown_{id}");
            if (i < ordered.Count - 1)
            {
                var target = ordered[i + 1];
                down.Click += (_, _) => MoveClientTab(store, present, id, target);
            }
            Grid.SetColumn(down, 2);
            row.Children.Add(down);

            var shown = new ToggleSwitch
            {
                IsOn = !hidden.Contains(id),
                OnContent = null,
                OffContent = null,
                MinWidth = 0,
                Margin = new Thickness(2, -4, 0, -4),
            };
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetAutomationId(
                shown, $"ClientTabVisibility_{id}");
            shown.Toggled += (_, _) => SetClientTabVisible(store, id, shown.IsOn);
            Grid.SetColumn(shown, 3);
            row.Children.Add(shown);
            HoverTip.Attach(up, () => "Move {0} up".Localized(ClientRegistry.TabLabel(id)));
            HoverTip.Attach(down, () => "Move {0} down".Localized(ClientRegistry.TabLabel(id)));
            HoverTip.Attach(shown, () => (shown.IsOn
                ? "Shown in client tabs"
                : "Hidden from client tabs").Localized());
            panel.Children.Add(row);
        }

        panel.Children.Add(Hint(
            "Overview includes every shown client. Hidden clients stay available in this list."
            .Localized()));
        return panel;
    }

    private static void MoveClientTab(
        SettingsStore store, IReadOnlyList<string> present, string from, string to)
    {
        // `present` is already TAB ids and Settings lists every one of them,
        // so the visible subset is the whole present set in saved order.
        var orderRaw = store.GetString(ClientRegistry.TabOrderKey) ?? "";
        var visible = ClientRegistry.OrderedClients(present, ClientRegistry.TabOrder(orderRaw));
        store.SetString(
            ClientRegistry.TabOrderKey,
            ClientRegistry.MoveTab(orderRaw, present, visible, from, to));
    }

    /// <summary>One switch per client that can show a quota card (macOS
    /// SettingsPanel Agent limits rows): on = its card shows. A client whose
    /// tab is hidden reads off and disabled, because a hidden tab already
    /// hides its card (LimitsCardFilter); the stored limits flag is left
    /// alone.</summary>
    private StackPanel BuildLimitsClientToggles(SettingsStore store)
    {
        var panel = new StackPanel { Spacing = 4 };
        var seen = new HashSet<string>(StringComparer.Ordinal);
        var present = (_graph()?.Summary.Clients ?? [])
            .Select(ClientRegistry.CanonicalClient)
            .Where(seen.Add)
            .ToList();
        var quotaSeen = new HashSet<string>(StringComparer.Ordinal);
        var quotaIds = (_quota()?.Agents ?? [])
            .Select(agent => agent.ClientId)
            .Where(quotaSeen.Add)
            .ToList();
        var known = ClientRegistry.OrderedClients(
            ClientRegistry.KnownLimitsClients(present, quotaIds, LimitsPlaceholders.Clients), store);
        if (known.Count == 0)
        {
            return panel;
        }

        var tabHidden = ClientRegistry.HiddenTabClients(store);
        var limitsHidden = ClientRegistry.HiddenLimitsClients(store);
        foreach (var id in known)
        {
            var isTabHidden = tabHidden.Contains(id);
            var toggle = new ToggleSwitch
            {
                IsOn = !isTabHidden && !limitsHidden.Contains(id),
                IsEnabled = !isTabHidden,
                OnContent = null,
                OffContent = null,
            };
            var clientId = id;
            toggle.Toggled += (_, _) => ClientRegistry.SetLimitsHidden(store, clientId, !toggle.IsOn);
            var name = new StackPanel
            {
                Orientation = Orientation.Horizontal,
                Spacing = 6,
                VerticalAlignment = VerticalAlignment.Center,
                Opacity = isTabHidden ? 0.5 : 1,
            };
            name.Children.Add(AgentIcon.Create(id, 14));
            name.Children.Add(Ui.Text(ClientRegistry.ShortName(id), 12));
            // ToggleRow's layout with an icon + name in place of its text.
            var row = new Grid();
            row.Children.Add(name);
            toggle.HorizontalAlignment = HorizontalAlignment.Right;
            toggle.MinWidth = 0;
            toggle.Margin = new Thickness(0, -4, 0, -4);
            row.Children.Add(toggle);
            panel.Children.Add(row);
        }

        panel.Children.Add(Hint(
            "Hides the card, keeps the tab. Gray means the tab is hidden, so the card is too."
                .Localized()));
        return panel;
    }

    private static void SetClientTabVisible(SettingsStore store, string id, bool visible)
    {
        // Toggling a grouped tab (e.g. "antigravity") must hide/show every
        // member (its quota-only IDE id and its usage-carrying CLI id)
        // together, and must clear out any legacy member-only entry left
        // from before the fold existed — TabSlice(id) is exactly that
        // member set (the tab id itself for an ungrouped client).
        var group = ClientRegistry.TabSlice(id).ToHashSet(StringComparer.Ordinal);
        var hidden = ClientRegistry.ParseIdList(
                store.GetString(ClientRegistry.TabHiddenKey) ?? "")
            .Select(ClientRegistry.CanonicalClient)
            .ToList();
        hidden.RemoveAll(group.Contains);
        if (!visible)
        {
            hidden.AddRange(group);
        }

        store.SetString(ClientRegistry.TabHiddenKey, string.Join(',', hidden));
    }

    /// <summary>Sample titles for the tray preview — the macOS mock menubar
    /// strips; quota_left uses the live reading when one exists.</summary>
    private static string SampleTitle(TrayMode mode, double? remaining) => mode switch
    {
        TrayMode.TodayTokens => "50M",
        TrayMode.TodayCost => "$5.20",
        TrayMode.TotalTokens => "1.5B",
        TrayMode.TotalCost => "$889.13",
        TrayMode.TokensPerMin => "12.4K/m",
        TrayMode.QuotaLeft => mode.Title(null, null, remaining ?? 57),
        _ => "",
    };

    private void RebuildPreview()
    {
        var store = AppSettings.Store;
        _preview.Children.Clear();
        _preview.Children.Add(Ui.Text("PREVIEW".Localized(), 10, 0.55, bold: true));

        var mode = TrayModes.Parse(store.GetString(TrayModes.StorageKey));
        var styleRaw = store.GetString("tokenbar.tray.animationStyle", "cat") ?? "cat";
        var coloring = TrayIconRenderer.ParseColoring(
            store.GetString("tokenbar.icon.coloring"));
        var persistedSelection = store.GetString(
            "tokenbar.quota.source", QuotaResolver.Auto) ?? QuotaResolver.Auto;
        var payload = _quota();
        _previewQuota = payload;
        var selection = QuotaSelectionPolicy.EffectiveSelection(
            payload, persistedSelection);
        var hidden = ClientRegistry.QuotaExcludedClients(store);
        var lastRemaining = store.GetDouble(
            "tokenbar.quota.lastRemaining", double.NaN);
        var lastSelection = store.GetString("tokenbar.quota.lastSelection");
        // Same Core function the tray writes through (TrayFeed.ResolveRemaining):
        // the preview must show the same value under the same clear/keep rule
        // without duplicating that branching here.
        var reading = QuotaSelectionPolicy.ResolveReading(
            payload, persistedSelection, hidden, lastSelection,
            double.IsFinite(lastRemaining) ? lastRemaining : null);
        double? remaining = reading.Remaining;
        // Stale only applies to a real reading, and the gauge gets the real,
        // possibly-null value too: macOS SettingsWindowView.swift:482-494
        // passes it straight to TrayIcons.image, so a preview with no reading
        // shows the no-reading glyph, as the tray does.
        var stamp = QuotaStaleness.PersistedResolvedAt(store);
        var stale = remaining is not null && QuotaStaleness.ReadingIsStale(
            payload, selection, hidden, stamp, DateTimeOffset.UtcNow);
        var title = SampleTitle(mode, remaining);

        System.Drawing.Color? automaticColor = mode == TrayMode.QuotaLeft
            ? TrayIconRenderer.GaugeColor(remaining ?? 57) : null;
        var resolvedTitleColor = TrayIconRenderer.ResolveInk(
            store, automaticColor, mode == TrayMode.QuotaLeft ? remaining ?? 57 : null);
        var gaugeStyle = TrayIconRenderer.ParseGaugeStyle(styleRaw);
        foreach (var dark in new[] { true, false })
        {
            // Hidden + cat/parrot really shows the animator, so the preview
            // uses the animation's first frame, not a gauge stand-in.
            // Same stale title rule as the tray (macOS
            // SettingsWindowView.swift:426-439, #420).
            var titleColor = TrayGlyph.TitleIsStale(mode, remaining, stale)
                ? TrayIconRenderer.StaleInk(dark)
                : resolvedTitleColor;
            using var bmp = mode != TrayMode.Hidden && title.Length > 0
                ? TrayIconRenderer.RenderTitle(
                    TrayModes.IconTitle(title), titleColor, dark)
                : gaugeStyle is { } style
                    ? TrayIconRenderer.RenderGauge(style, remaining, dark, coloring, stale)
                    : AnimationFrame(styleRaw, dark);
            var strip = new Border
            {
                Background = new SolidColorBrush(dark
                    ? Windows.UI.Color.FromArgb(255, 30, 30, 30)
                    : Windows.UI.Color.FromArgb(255, 240, 240, 240)),
                CornerRadius = new CornerRadius(6),
                Padding = new Thickness(12, 6, 12, 6),
            };
            var row = new StackPanel
            {
                Orientation = Orientation.Horizontal,
                Spacing = 10,
                VerticalAlignment = VerticalAlignment.Center,
            };
            var image = new Image { Width = 32, Height = 32, Source = ToImage(bmp) };
            row.Children.Add(image);
            var clock = Ui.Text(dark ? "下午 9:41" : "上午 9:41", 11, 0.7);
            clock.Foreground = new SolidColorBrush(dark
                ? Windows.UI.Color.FromArgb(255, 235, 235, 235)
                : Windows.UI.Color.FromArgb(255, 30, 30, 30));
            clock.VerticalAlignment = VerticalAlignment.Center;
            row.Children.Add(clock);
            strip.Child = row;
            _preview.Children.Add(strip);
        }

        // Agent limits preview: mock windows through the real bar pipeline,
        // so asUsed/layout/paceMode picks show their effect immediately.
        // The master switch hides this preview too (macOS
        // SettingsWindowView.swift:344), through the same gate every other
        // surface that draws the limits card asks.
        var showLimitsPreview = OverviewCards.ShowsLimitsCard(OverviewCards.LimitsEnabled(store));
        if (showLimitsPreview)
        {
            _preview.Children.Add(Ui.Text("AGENT LIMITS".Localized(), 10, 0.55, bold: true));
        }
        var asUsed = store.GetBool("tokenbar.limits.asUsed", false);
        var classic = store.GetString("tokenbar.limits.layout", "full") == "classic";
        var paceMode = store.GetString("tokenbar.limits.paceMode", "historical") switch
        {
            "linear" => PaceMode.Linear,
            "off" => PaceMode.Off,
            _ => PaceMode.Historical,
        };
        var now = DateTimeOffset.Now;
        var card = new StackPanel { Spacing = 5 };
        // Every label here is app-authored, so every one needs a table entry —
        // unlike a real payload's label, which may legitimately have none and
        // fall back to English. The ResetText values are unreachable: these
        // ResetsAt timestamps parse, so QuotaRow always prefers the countdown
        // derived from them. They stay because they still describe the shape
        // of the field the engine sends.
        UsageWindow[] mocks =
        [
            new(
                Label: "Session", UsedPercent: 62, RemainingPercent: 38,
                ResetsAt: now.AddMinutes(95).UtcDateTime.ToString(
                    "yyyy-MM-dd'T'HH:mm:ss'Z'",
                    System.Globalization.CultureInfo.InvariantCulture),
                ResetText: "Resets in 1h 35m", WindowMinutes: 300,
                CardId: "session.v3",
                PaceStatus: new(
                    State: UsagePaceState.Available,
                    WindowKey: "session.v3",
                    DurationSeconds: 300 * 60,
                    DurationSource: UsagePaceDurationSource.Contract,
                    CompleteCycles: 5),
                HistoricalPace: new(
                    ExpectedUsedPercent: 48, EtaSeconds: 1_800,
                    WillLastToReset: false, RunOutProbability: 0.65)),
            new(
                Label: "Weekly", UsedPercent: 31, RemainingPercent: 69,
                ResetsAt: now.AddDays(4).UtcDateTime.ToString(
                    "yyyy-MM-dd'T'HH:mm:ss'Z'",
                    System.Globalization.CultureInfo.InvariantCulture),
                ResetText: "Resets in 4d", WindowMinutes: 10080,
                CardId: "weekly.v3",
                PaceStatus: new(
                    State: UsagePaceState.LearningHistory,
                    WindowKey: "weekly.v3",
                    DurationSeconds: 10080 * 60,
                    DurationSource: UsagePaceDurationSource.Contract,
                    CompleteCycles: 0)),
            new(
                Label: "Monthly", UsedPercent: 18, RemainingPercent: 82,
                ResetsAt: now.AddDays(20).UtcDateTime.ToString(
                    "yyyy-MM-dd'T'HH:mm:ss'Z'",
                    System.Globalization.CultureInfo.InvariantCulture),
                ResetText: "Resets in 20d",
                CardId: "monthly.v3",
                PaceStatus: new(
                    State: UsagePaceState.LearningDuration,
                    WindowKey: "monthly.v3",
                    DurationSource: UsagePaceDurationSource.Observed,
                    CompleteCycles: 0)),
            new(
                Label: "Project", UsedPercent: 54, RemainingPercent: 46,
                ResetsAt: now.AddDays(2).UtcDateTime.ToString(
                    "yyyy-MM-dd'T'HH:mm:ss'Z'",
                    System.Globalization.CultureInfo.InvariantCulture),
                ResetText: "Resets in 2d",
                CardId: "project.v3",
                PaceStatus: new(
                    State: UsagePaceState.Unavailable,
                    WindowKey: "project.v3",
                    CompleteCycles: 0,
                    Reason: UsagePaceUnavailableReason.History)),
        ];
        foreach (var window in mocks)
        {
            var row = UsagePace.RowPresentation(
                window, paceMode, asUsed, classic, now);
            card.Children.Add(DashboardView.QuotaRow(window, row, classic));
        }

        if (showLimitsPreview)
        {
            _preview.Children.Add(card);
        }

        // Live session (macOS UsageTraceCard, the preview column's third
        // block). Rendered through the same Ui.TraceRows the Overview lens
        // uses, so the preview cannot drift from the real card. TrayFeed
        // already polls the live tail and marshals it back, so this reads a
        // value rather than making an FFI call on the UI thread.
        var seen = new HashSet<string>(StringComparer.Ordinal);
        var present = (_graph()?.Summary.Clients ?? [])
            .Select(ClientRegistry.CanonicalClient)
            .Where(seen.Add)
            .ToList();
        var selected = new HashSet<string>(
            ClientRegistry.DisplayClients(present, store), StringComparer.Ordinal);
        var detailed = store.GetBool("tokenbar.trace.detailed", false);
        // Always shown, like the macOS preview's UsageTraceCard: an idle
        // session reads "No activity in this window" rather than vanishing.
        _preview.Children.Add(Ui.Text("Live session".Localized(), 10, 0.55, bold: true));
        _preview.Children.Add(Ui.TraceRows(_trace(), selected, detailed));
    }

    /// <summary>frame-00 of the cat/parrot set, letterboxed like the
    /// animator does (kept tiny — the animator itself caches HICONs).</summary>
    private static System.Drawing.Bitmap AnimationFrame(string styleRaw, bool dark)
    {
        var canvas = new System.Drawing.Bitmap(32, 32);
        try
        {
            var dir = Path.Combine(
                AppContext.BaseDirectory, "Assets",
                SandShoal.AssetDirectory(styleRaw + "0", dark)
                    ?? $"anim-{(styleRaw == "parrot" ? "parrot" : "cat2")}{(dark ? "" : "-light")}");
            // Sand frames are numbered frame-000; first file either way.
            using var raw = new System.Drawing.Bitmap(
                Directory.GetFiles(dir, "frame-*.png").OrderBy(f => f).First());
            using var g = System.Drawing.Graphics.FromImage(canvas);
            g.InterpolationMode = System.Drawing.Drawing2D.InterpolationMode.HighQualityBicubic;
            var scale = Math.Min(32.0 / raw.Width, 32.0 / raw.Height);
            var w = (float)(raw.Width * scale);
            var h = (float)(raw.Height * scale);
            g.DrawImage(raw, (32 - w) / 2, (32 - h) / 2, w, h);
        }
        catch
        {
            // missing asset: an empty square beats a crash in a preview
        }

        return canvas;
    }

    private static Microsoft.UI.Xaml.Media.Imaging.BitmapImage ToImage(
        System.Drawing.Bitmap bmp)
    {
        var stream = new MemoryStream();
        bmp.Save(stream, System.Drawing.Imaging.ImageFormat.Png);
        stream.Position = 0;
        var image = new Microsoft.UI.Xaml.Media.Imaging.BitmapImage();
        image.SetSource(stream.AsRandomAccessStream());
        return image;
    }

    // ── Control primitives (macOS SettingsPanel's four) ────────────────

    private static StackPanel Section(string title, UIElement content)
    {
        var section = new StackPanel { Spacing = 6 };
        section.Children.Add(SectionHeader(title));
        section.Children.Add(content);
        return section;
    }

    /// <summary>A section's caps header, marked as a Level2 heading for
    /// screen-reader heading navigation (Narrator's use of it is not measured).
    /// Its automation name is the title as written, not the upper-cased
    /// display text.</summary>
    private static TextBlock SectionHeader(string title)
    {
        var header = Ui.Text(title.ToUpperInvariant(), 10, 0.55, bold: true);
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(header, title);
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetHeadingLevel(
            header, Microsoft.UI.Xaml.Automation.Peers.AutomationHeadingLevel.Level2);
        return header;
    }

    /// <summary>A Section whose header carries an info button and whose only
    /// inline explanation is one line; the rest opens from the button. A
    /// Flyout rather than HoverTip: it opens on click, keyboard and touch too,
    /// and the privacy facts inside must be reachable by all of them.</summary>
    private static StackPanel InfoSection(
        string title, string summary, Func<IEnumerable<(string Text, bool Heading)>> rows,
        UIElement content)
    {
        // Filled on each open: the rows can depend on live state (the Antigravity
        // note that applies only while automatic capture is off).
        var details = new StackPanel { Spacing = 8, MaxWidth = 320 };
        var name = SettingsCopy.MoreInfo.Localized(title);
        // A ScrollViewer that takes focus when the flyout opens, so arrow keys
        // and PageDown scroll text that is otherwise unfocusable; the
        // Antigravity rows are taller than the 640 px settings window.
        var scroller = new ScrollViewer
        {
            Content = details,
            MaxHeight = 420,
            IsTabStop = true,
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
        };
        // Named like the button. What Narrator announces on open is not measured.
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(scroller, name);
        var flyout = new Flyout { Content = scroller, Placement = Microsoft.UI.Xaml.Controls.Primitives.FlyoutPlacementMode.Bottom };
        var button = new Button
        {
            Content = new FontIcon { Glyph = "\uE946", FontSize = 12 }, // Info
            Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent),
            BorderThickness = new Thickness(0),
            Padding = new Thickness(4),
            // A 24x24 minimum hit target; the rendered size was not measured.
            // The glyph size is unchanged.
            MinWidth = 24,
            MinHeight = 24,
            VerticalAlignment = VerticalAlignment.Center,
            Flyout = flyout,
        };
        // No ToolTip: it would repeat this name to a screen reader, and the
        // glyph is the usual info mark.
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(button, name);

        // The scroller takes the focus state the button has when the flyout
        // starts opening (Keyboard after Enter/Space, Pointer after a click;
        // Programmatic if the button has none), so the focus rectangle, which
        // WinUI draws only for Keyboard focus, follows the input that opened
        // it. Not observed on screen yet.
        var openedWith = FocusState.Programmatic;
        flyout.Opening += (_, _) =>
        {
            openedWith = button.FocusState == FocusState.Unfocused
                ? FocusState.Programmatic : button.FocusState;
            details.Children.Clear();
            foreach (var (text, heading) in rows())
            {
                var line = Ui.Text(text.Localized(), 12, bold: heading);
                line.TextWrapping = TextWrapping.Wrap;
                line.TextTrimming = TextTrimming.None;
                line.IsTextSelectionEnabled = true;
                if (heading)
                {
                    // Level3: inside a section, whose header is Level2.
                    Microsoft.UI.Xaml.Automation.AutomationProperties.SetHeadingLevel(
                        line, Microsoft.UI.Xaml.Automation.Peers.AutomationHeadingLevel.Level3);
                }

                details.Children.Add(line);
            }
        };
        flyout.Opened += (_, _) => scroller.Focus(openedWith);

        var header = new Grid { ColumnSpacing = 4 };
        header.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        header.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        header.Children.Add(SectionHeader(title));
        Grid.SetColumn(button, 1);
        header.Children.Add(button);

        var section = new StackPanel { Spacing = 6 };
        section.Children.Add(header);
        section.Children.Add(Hint(summary.Localized()));
        section.Children.Add(content);
        return section;
    }

    /// <summary>A confirmation flyout on a switch whose enabling needs a
    /// disclosure seen first (Antigravity automatic capture, Cursor usage sync),
    /// with that switch's own button labels. No ContentDialog: see
    /// UpdateDialog's note on a second open throwing. Light dismiss counts as
    /// Cancel. <paramref name="note"/>, when given, is one more sentence after
    /// the body (the Antigravity Tier 3 resume note).</summary>
    private static Task<bool> ConfirmFlyout(
        FrameworkElement anchor, string title, string body, string ok, string cancel, string? note = null)
    {
        var answer = new TaskCompletionSource<bool>();
        var heading = Ui.Text(title.Localized(), 13, bold: true);
        var text = Ui.Text(body.Localized(), 12);
        var panel = new StackPanel { Spacing = 10, MaxWidth = 320 };
        TextBlock[] lines = note is null ? [heading, text] : [heading, text, Ui.Text(note.Localized(), 12)];
        foreach (var line in lines)
        {
            line.TextWrapping = TextWrapping.Wrap;
            line.TextTrimming = TextTrimming.None;
            panel.Children.Add(line);
        }

        // No automation name or description on the panel: a StackPanel has no
        // automation peer to carry them. The title and body are TextBlocks
        // (which have peers), and the consenting button is DescribedBy the
        // body below. How Narrator reads this flyout is not measured.

        var flyout = new Flyout
        {
            Content = panel,
            Placement = Microsoft.UI.Xaml.Controls.Primitives.FlyoutPlacementMode.Bottom,
        };
        var cancelButton = new Button { Content = cancel.Localized() };
        var okButton = new Button
        {
            Content = ok.Localized(),
            Style = (Style)Application.Current.Resources["AccentButtonStyle"],
        };
        Microsoft.UI.Xaml.Automation.AutomationProperties.GetDescribedBy(okButton).Add(text);
        // #264's key-repeat guard, as on the Cursor Sync buttons: the repeats of a held
        // Enter or Space are swallowed at these buttons.
        SwallowKeyRepeat(cancelButton);
        SwallowKeyRepeat(okButton);
        cancelButton.Click += (_, _) => flyout.Hide();
        okButton.Click += (_, _) =>
        {
            answer.TrySetResult(true);
            flyout.Hide();
        };
        flyout.Closed += (_, _) => answer.TrySetResult(false);
        var buttons = new StackPanel
        {
            Orientation = Orientation.Horizontal,
            Spacing = 8,
            HorizontalAlignment = HorizontalAlignment.Right,
        };
        buttons.Children.Add(cancelButton);
        buttons.Children.Add(okButton);
        panel.Children.Add(buttons);
        flyout.ShowAt(anchor);
        return answer.Task;
    }

    private static StackPanel RadioGroup(
        string group, IEnumerable<(string Raw, string Label)> options,
        string current, Action<string> pick, string? disabledRaw = null)
    {
        var stack = new StackPanel { Spacing = 2 };
        foreach (var (raw, label) in options)
        {
            var radio = new RadioButton
            {
                Content = label,
                GroupName = group,
                IsChecked = raw == current,
                IsEnabled = raw != disabledRaw,
                FontSize = 12,
                MinHeight = 28,
                Padding = new Thickness(6, 0, 0, 0),
            };
            var value = raw;
            radio.Checked += (_, _) => pick(value);
            stack.Children.Add(radio);
        }

        return stack;
    }

    private static Grid ToggleRow(string label, ToggleSwitch toggle)
    {
        var row = new Grid();
        var text = Ui.Text(label, 12);
        text.VerticalAlignment = VerticalAlignment.Center;
        row.Children.Add(text);
        // The label is a sibling TextBlock, so the switch itself had no name:
        // a screen reader announced "toggle switch, off" with nothing to say
        // which one. Named after its label unless the caller already named it.
        if (string.IsNullOrEmpty(Microsoft.UI.Xaml.Automation.AutomationProperties.GetName(toggle)))
        {
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(toggle, label);
        }

        toggle.HorizontalAlignment = HorizontalAlignment.Right;
        toggle.MinWidth = 0; // drop the content-label reserve
        toggle.Margin = new Thickness(0, -4, 0, -4);
        row.Children.Add(toggle);
        return row;
    }

    private static TextBlock Hint(string text)
    {
        var hint = Ui.Dim(text, 11);
        hint.Opacity = 0.55;
        return hint;
    }

    // ── Font color: one swatch per QuotaColorLevel, each opening a flyout
    // with the 16-preset grid plus a HEX box (macOS MenuBarTextColorControl /
    // MenuBarTextColorPopover). ──────────────────────────────────────────
    private static StackPanel TextColorSwatch(QuotaColorLevel level, SettingsStore store)
    {
        var hex = MenuBarTextColor.NormalizeHex(
            store.GetString(level.StorageKeyFor())) ?? level.DefaultHexFor();
        var swatch = new Border
        {
            Width = 42,
            Height = 18,
            CornerRadius = new CornerRadius(9),
            Background = Ui.BrushFromHex(hex),
        };
        var button = new Button
        {
            Content = swatch,
            Padding = new Thickness(3),
            CornerRadius = new CornerRadius(9),
        };
        ToolTipService.SetToolTip(button, level.Hint());
        button.Flyout = TextColorFlyout(level, store, hex, applied => swatch.Background = Ui.BrushFromHex(applied));

        var column = new StackPanel { Spacing = 3, HorizontalAlignment = HorizontalAlignment.Center };
        column.Children.Add(Ui.Dim(level.Label(), 10));
        column.Children.Add(button);
        return column;
    }

    /// <summary>Selection ring width on the preset matching the current colour.</summary>
    private const double PresetRingThickness = 2;

    /// <summary>Preset swatch diameter, and the gap between it and its
    /// selection ring. The ring is its own ellipse outside the swatch in a
    /// fixed-size cell, so selecting a preset never shrinks or covers the
    /// colour. The first build drew the ring as the button border inside a
    /// squeezed cell, and it cut into the circle (user screenshot,
    /// 2026-09-25).</summary>
    private const double PresetSwatchSize = 18;
    private const double PresetRingGap = 2;
    private const double PresetCellSize = PresetSwatchSize + 2 * (PresetRingGap + PresetRingThickness);
    private const double PresetGridSpacing = 4;

    private static Flyout TextColorFlyout(
        QuotaColorLevel level, SettingsStore store, string initialHex, Action<string> onApplied)
    {
        const int columns = 8;
        var panel = new StackPanel
        {
            Spacing = 10,
            Width = columns * PresetCellSize + (columns - 1) * PresetGridSpacing,
        };
        panel.Children.Add(Ui.Dim(level.Label(), 11));

        var grid = new Grid { ColumnSpacing = PresetGridSpacing, RowSpacing = PresetGridSpacing };
        for (var c = 0; c < columns; c++)
        {
            grid.ColumnDefinitions.Add(new ColumnDefinition());
        }

        for (var r = 0; r < (MenuBarTextColor.Presets.Count + columns - 1) / columns; r++)
        {
            grid.RowDefinitions.Add(new RowDefinition());
        }

        TextBox hexBox = null!;
        // The ring on the preset matching the current colour (macOS popover
        // shows the same selection ring; screenshot reference 2026-09-25).
        var presetRings = new List<(string Hex, Microsoft.UI.Xaml.Shapes.Ellipse Ring)>();
        void MarkSelected(string? selected)
        {
            foreach (var (presetHex, ring) in presetRings)
            {
                ring.Visibility = presetHex == selected ? Visibility.Visible : Visibility.Collapsed;
            }
        }

        for (var i = 0; i < MenuBarTextColor.Presets.Count; i++)
        {
            var (name, presetHex) = MenuBarTextColor.Presets[i];
            var ring = new Microsoft.UI.Xaml.Shapes.Ellipse
            {
                Width = PresetCellSize,
                Height = PresetCellSize,
                Stroke = (Brush)Application.Current.Resources["AccentFillColorDefaultBrush"],
                StrokeThickness = PresetRingThickness,
                Visibility = Visibility.Collapsed,
            };
            var cell = new Grid { Width = PresetCellSize, Height = PresetCellSize };
            cell.Children.Add(ring);
            cell.Children.Add(new Microsoft.UI.Xaml.Shapes.Ellipse
            {
                Width = PresetSwatchSize,
                Height = PresetSwatchSize,
                HorizontalAlignment = HorizontalAlignment.Center,
                VerticalAlignment = VerticalAlignment.Center,
                Fill = Ui.BrushFromHex(presetHex),
            });
            var preset = new Button
            {
                Content = cell,
                Padding = new Thickness(0),
                MinWidth = 0,
                MinHeight = 0,
                BorderThickness = new Thickness(0),
                Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent),
                CornerRadius = new CornerRadius(PresetCellSize / 2),
            };
            ToolTipService.SetToolTip(preset, $"{name.Localized()} {presetHex}");
            preset.Click += (_, _) =>
            {
                store.SetString(level.StorageKeyFor(), presetHex);
                hexBox.Text = presetHex;
                onApplied(presetHex);
                MarkSelected(presetHex);
            };
            presetRings.Add((presetHex, ring));
            Grid.SetColumn(preset, i % columns);
            Grid.SetRow(preset, i / columns);
            grid.Children.Add(preset);
        }

        panel.Children.Add(grid);

        var hexRow = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        hexRow.Children.Add(Ui.Text("HEX", 11));
        hexBox = new TextBox
        {
            Text = initialHex,
            PlaceholderText = "#000000",
            FontFamily = new FontFamily("Consolas"),
            Width = 140,
        };
        var error = Hint("Enter a 6-digit hex color, e.g. #000000.".Localized());
        error.Foreground = new SolidColorBrush(Colors.Red);
        error.Visibility = Visibility.Collapsed;
        hexBox.TextChanged += (_, _) =>
        {
            var normalized = MenuBarTextColor.NormalizeHex(hexBox.Text);
            // Ignore invalid input rather than persisting it — the box stays
            // exactly what was typed so the person can keep fixing it.
            error.Visibility = hexBox.Text.Length > 0 && normalized is null
                ? Visibility.Visible : Visibility.Collapsed;
            if (normalized is null)
            {
                return;
            }

            store.SetString(level.StorageKeyFor(), normalized);
            onApplied(normalized);
            MarkSelected(normalized);
        };
        hexRow.Children.Add(hexBox);
        panel.Children.Add(hexRow);
        panel.Children.Add(error);
        MarkSelected(initialHex);

        return new Flyout { Content = panel };
    }

    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(nint hwnd);
}
