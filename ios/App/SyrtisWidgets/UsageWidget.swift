import AppIntents
import MobileCore
import MobileThemes
import SwiftUI
import WidgetKit

/// As with the quota widget, no name here may ever change.
struct UsageWidgetIntent: WidgetConfigurationIntent {
    static let title: LocalizedStringResource = "Usage"
    static let isDiscoverable = false

    @Parameter(title: "Count in", default: .tokens)
    var unit: WidgetUnit
    @Parameter(title: "Theme", default: .contour)
    var theme: WidgetTheme
}

struct UsageWidget: Widget {
    nonisolated static let kind = "usage"
    /// Built as a String for the reason given in QuotaWidget.
    private static var about: String { Copy.demoNotice + " · " + Copy.widgetThemeNote }

    var body: some WidgetConfiguration {
        AppIntentConfiguration(kind: Self.kind, intent: UsageWidgetIntent.self, provider: UsageProvider()) { UsageWidgetView(entry: $0) }
            .configurationDisplayName(Copy.usageTab)
            .description(Self.about)
            .supportedFamilies([
                .systemSmall, .systemMedium, .systemLarge, .accessoryCircular, .accessoryRectangular, .accessoryInline,
            ])
            .contentMarginsDisabled()
            .disfavoredLocations([.carPlay], for: [.systemSmall])
    }
}

struct UsageEntry: TimelineEntry {
    var date: Date
    /// Nil while there is nothing from any computer.
    var snapshot: QuotaSnapshot?
    /// As it was set, before any tap.
    var unit: UsageUnit
    var shownUnit: UsageUnit
    var theme: ThemeID
    var isDemo = false
}

struct UsageProvider: AppIntentTimelineProvider {
    func placeholder(in context: Context) -> UsageEntry { sample(.tokens, .contour) }

    func snapshot(for configuration: UsageWidgetIntent, in context: Context) async -> UsageEntry {
        context.isPreview
            ? sample(configuration.unit.unit, configuration.theme.id) : entry(configuration, await PhoneSync.shared?.held(), context.family)
    }

    func timeline(for configuration: UsageWidgetIntent, in context: Context) async -> Timeline<UsageEntry> {
        let first = entry(configuration, await PhoneSync.shared?.recent(timeout: 10), context.family)
        // It reads differently when it gets old and when the day is over.
        var alone = first.snapshot
        alone?.cards = []
        let dates = [first.date] + (alone?.transitionDates(after: first.date, freshFor: Freshness.widgetLimit) ?? [])
        return Timeline(
            entries: dates.map {
                UsageEntry(date: $0, snapshot: first.snapshot, unit: first.unit, shownUnit: first.shownUnit, theme: first.theme, isDemo: first.isDemo)
            },
            policy: .after(WidgetSource.reload([], now: first.date)))
    }

    private func sample(_ unit: UsageUnit, _ theme: ThemeID) -> UsageEntry {
        let now = Date.now
        return UsageEntry(date: now, snapshot: DemoData.snapshot(now: now), unit: unit, shownUnit: unit, theme: theme, isDemo: true)
    }

    private func entry(_ configuration: UsageWidgetIntent, _ summary: CacheSummary?, _ family: WidgetFamily) -> UsageEntry {
        let isLockScreen = [.accessoryCircular, .accessoryRectangular, .accessoryInline].contains(family)
        let (unit, theme) = (configuration.unit.unit, configuration.theme.id)
        // The Lock Screen has no room for a button, so it keeps to its setting.
        let shownUnit = isLockScreen ? unit : UnitSwap.shown(unit, kind: UsageWidget.kind, PhoneSync.defaults)
        if PhoneSync.shared == nil || summary?.state == .nothing && summary?.problems.isEmpty == true {
            var entry = sample(unit, theme)
            entry.shownUnit = shownUnit
            return entry
        }
        return UsageEntry(date: .now, snapshot: summary?.shown, unit: unit, shownUnit: shownUnit, theme: theme)
    }
}

struct UsageWidgetView: View {
    let entry: UsageEntry
    @Environment(\.widgetFamily) private var family
    @Environment(\.widgetRenderingMode) private var mode
    @Environment(\.showsWidgetContainerBackground) private var hasBackground
    @Environment(\.colorScheme) private var systemScheme

    var body: some View {
        let theme = ThemeRegistry.theme(entry.theme)
        let isTinted = mode != .fullColor
        let scheme: ColorScheme = isTinted || !hasBackground ? .dark : systemScheme
        Group { if family == .accessoryInline, let snapshot = entry.snapshot {
            UsageWidgetBody(
                snapshot, unit: entry.shownUnit, theme, .inline,
                ThemeContext(size: .zero, scheme: scheme, now: entry.date, rendering: .tintedWidget, isDemo: entry.isDemo))
        } else { GeometryReader { proxy in
            if let snapshot = entry.snapshot {
                UsageWidgetBody(
                    snapshot, unit: entry.shownUnit, theme, WidgetSize(family), context(proxy.size, scheme, isTinted),
                    swap: isLockScreen ? nil : SwapUnitIntent.button(UsageWidget.kind, entry.unit))
            } else {
                Text(Copy.headline(.empty, nil, source: "", now: entry.date)).font(.system(size: 15, weight: .medium)).padding(16)
                    .minimumScaleFactor(0.5).frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        } } }
        // Not on a phone that is locked, where the reader has asked for that.
        .privacySensitive()
        .environment(\.colorScheme, scheme)
        .widgetURL(AppLink.usage.url)
        .containerBackground(for: .widget) {
            GeometryReader { proxy in
                UsageWidgetBackground(entry.snapshot, unit: entry.shownUnit, theme, WidgetSize(family), context(proxy.size, scheme, isTinted))
            }
        }
    }

    private var isLockScreen: Bool { [.accessoryCircular, .accessoryRectangular, .accessoryInline].contains(family) }
    private func context(_ size: CGSize, _ scheme: ColorScheme, _ isTinted: Bool) -> ThemeContext {
        ThemeContext(size: size, scheme: scheme, now: entry.date, rendering: isTinted ? .tintedWidget : .widget, isDemo: entry.isDemo)
    }
}
