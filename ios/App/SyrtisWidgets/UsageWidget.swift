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

enum WidgetUnit: String, AppEnum {
    case tokens, cost
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Count in"
    static let caseDisplayRepresentations: [WidgetUnit: DisplayRepresentation] = [.tokens: "Tokens", .cost: "Cost"]
}

struct UsageWidget: Widget {
    /// Built as a String for the reason given in QuotaWidget.
    private static var about: String { Copy.demoNotice + " · " + Copy.widgetThemeNote }

    var body: some WidgetConfiguration {
        AppIntentConfiguration(kind: "usage", intent: UsageWidgetIntent.self, provider: UsageProvider()) { UsageWidgetView(entry: $0) }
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
    var unit: UsageUnit
    var theme: ThemeID
    var isDemo = false
}

struct UsageProvider: AppIntentTimelineProvider {
    func placeholder(in context: Context) -> UsageEntry { sample(.tokens, .contour) }

    func snapshot(for configuration: UsageWidgetIntent, in context: Context) async -> UsageEntry {
        context.isPreview
            ? sample(configuration.unit.unit, configuration.theme.id) : entry(configuration, await PhoneSync.shared?.held())
    }

    func timeline(for configuration: UsageWidgetIntent, in context: Context) async -> Timeline<UsageEntry> {
        let first = entry(configuration, await PhoneSync.shared?.recent(timeout: 10))
        // It reads differently when it gets old and when the day is over.
        var alone = first.snapshot
        alone?.cards = []
        let dates = [first.date] + (alone?.transitionDates(after: first.date, freshFor: Freshness.widgetLimit) ?? [])
        return Timeline(
            entries: dates.map {
                UsageEntry(date: $0, snapshot: first.snapshot, unit: first.unit, theme: first.theme, isDemo: first.isDemo)
            },
            policy: .after(WidgetSource.reload([], now: first.date)))
    }

    private func sample(_ unit: UsageUnit, _ theme: ThemeID) -> UsageEntry {
        let now = Date.now
        return UsageEntry(date: now, snapshot: DemoData.snapshot(now: now), unit: unit, theme: theme, isDemo: true)
    }

    private func entry(_ configuration: UsageWidgetIntent, _ summary: CacheSummary?) -> UsageEntry {
        let (unit, theme) = (configuration.unit.unit, configuration.theme.id)
        if PhoneSync.shared == nil || summary?.state == .nothing && summary?.problems.isEmpty == true { return sample(unit, theme) }
        return UsageEntry(date: .now, snapshot: summary?.shown, unit: unit, theme: theme)
    }
}

extension WidgetUnit {
    fileprivate var unit: UsageUnit { self == .cost ? .cost : .tokens }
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
                snapshot, unit: entry.unit, theme, .inline,
                ThemeContext(size: .zero, scheme: scheme, now: entry.date, rendering: .tintedWidget, isDemo: entry.isDemo))
        } else { GeometryReader { proxy in
            if let snapshot = entry.snapshot {
                UsageWidgetBody(
                    snapshot, unit: entry.unit, theme, WidgetSize(family),
                    ThemeContext(
                        size: proxy.size, scheme: scheme, now: entry.date, rendering: isTinted ? .tintedWidget : .widget,
                        isDemo: entry.isDemo))
            } else {
                Text(Copy.headline(.empty, nil, source: "", now: entry.date)).font(.system(size: 15, weight: .medium)).padding(16)
                    .minimumScaleFactor(0.5).frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        } } }
        // Not on a phone that is locked, where the reader has asked for that.
        .privacySensitive()
        .environment(\.colorScheme, scheme)
        .widgetURL(AppLink.usage.url)
        .containerBackground(for: .widget) { theme.palette(scheme).surface }
    }
}
