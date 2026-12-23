namespace TokenBar.App;

/// <summary>Settings copy shared word for word with macOS: each string is the
/// English key of macOS <c>Localizable.strings</c>, so the two apps read the
/// same, except <see cref="MoreInfo"/>, which only Windows has. The test
/// project pins that the shared translations match. A pure file so it can:
/// SettingsWindow.cs compiles under no test project.</summary>
internal static class SettingsCopy
{
    // macOS SettingsPanel.swift, About.
    internal const string About =
        "Forked from tokcat by handlecusion. Log parsing and pricing: tokscale by Junho Yeo. "
        + "Menu bar design draws on CodexBar by Peter Steinberger. Running cat: RunCat by "
        + "Takuto Nakamura. MIT licensed.";

    // macOS SettingsPanel.swift, text color.
    internal const string TextColorHint = "Colors follow the quota left. A stale reading turns gray.";

    // macOS SettingsPanel.swift, gauge coloring.
    internal const string GaugeColoringHint =
        "\"Color on warning only\" stays one color, then amber at 25% left and red at 10%.";

    // macOS SettingsPanel.swift, live session card.
    internal const string LiveTraceToggle = "Split by agent / model";
    internal const string LiveTraceHint = "One row per agent and model instead of one per app.";

    // macOS SettingsPanel.swift, data refresh. True here as well: TrayFeed's 300 s slow
    // timer requests an unforced read between the full ones.
    internal const string RefreshHint =
        "How often all logs are reread in full. New activity still shows within 5 minutes.";

    // It names the three "Layout: X" options, so each translation must quote
    // them as the picker shows them.
    internal const string LayoutHint =
        "Full: bar with a pace marker. Classic: bar only. Chart: quota over time with a pace "
        + "line, or a bar when there is no history.";

    // The Accounts page (macOS SettingsPanel, built in parallel): nav label and
    // the info button's accessible name (the {0} is its section).
    internal const string AccountsPage = "Accounts";
    internal const string MoreInfo = "More details: {0}";
    // macOS AccountsCopy.cursorSummary: the Cursor section's one line. Its
    // zh wording differs from the switch label below it, as on macOS.
    internal const string CursorSummary = "Sync usage from the Cursor app.";

    internal static IReadOnlyList<(string Raw, string Label)> LayoutOptions =>
        [("full", "Layout: Full"), ("classic", "Layout: Classic"), ("chart", "Layout: Chart")];

    internal static IReadOnlyList<string> All =>
        [About, TextColorHint, GaugeColoringHint, LiveTraceToggle, LiveTraceHint, RefreshHint,
            LayoutHint, AccountsPage, MoreInfo, CursorSummary];
}
