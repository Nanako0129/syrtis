import AppIntents
import MobileCore
import MobileThemes
import SwiftUI
import WidgetKit

/// Quotas and today's use in one. As with the others, no name here may ever
/// change.
struct OverviewWidgetIntent: WidgetConfigurationIntent {
    static let title: LocalizedStringResource = "Quota and usage"
    static let isDiscoverable = false

    @Parameter(title: "Show", default: .automatic)
    var scope: WidgetShows
    @Parameter(title: "Account")
    var account: AccountEntity?
    @Parameter(title: "Quotas", description: "In the order you tick them. Up to 4 are shown.")
    var quotas: [QuotaEntity]?
    @Parameter(title: "Count in", default: .tokens)
    var unit: WidgetUnit
    @Parameter(title: "Theme", default: .contour)
    var theme: WidgetTheme

    static var parameterSummary: some ParameterSummary {
        Switch(\.$scope) {
            Case(.account) { Summary { \.$scope; \.$account; \.$unit; \.$theme } }
            Case(.quotas) { Summary { \.$scope; \.$quotas; \.$unit; \.$theme } }
            DefaultCase { Summary { \.$scope; \.$unit; \.$theme } }
        }
    }

    var chosen: WidgetScope { WidgetShows.scope(scope, account, quotas) }
}

struct OverviewWidget: Widget {
    nonisolated static let kind = "overview"
    /// Built as a String for the reason given in QuotaWidget.
    private static var about: String { Copy.demoNotice + " · " + Copy.widgetThemeNote }

    var body: some WidgetConfiguration {
        AppIntentConfiguration(kind: Self.kind, intent: OverviewWidgetIntent.self, provider: OverviewProvider()) { OverviewWidgetView(entry: $0) }
            .configurationDisplayName(Copy.quotaAndUsage)
            .description(Self.about)
            .supportedFamilies([.systemMedium, .systemLarge])
            .contentMarginsDisabled()
    }
}

struct OverviewEntry: TimelineEntry {
    var quota: QuotaEntry
    /// As it was set, before any tap.
    var unit: UsageUnit
    var shownUnit: UsageUnit
    /// Of the computer the app shows, as in the usage widget. The quotas may be
    /// of another one.
    var usage: QuotaSnapshot?
    var date: Date { quota.date }
    var relevance: TimelineEntryRelevance? { quota.relevance }
}

struct OverviewProvider: AppIntentTimelineProvider {
    func placeholder(in context: Context) -> OverviewEntry { .init(quota: .sample(.contour), unit: .tokens, shownUnit: .tokens) }

    func snapshot(for configuration: OverviewWidgetIntent, in context: Context) async -> OverviewEntry {
        context.isPreview
            ? .init(quota: .sample(configuration.theme.id), unit: configuration.unit.unit, shownUnit: configuration.unit.unit)
            : entry(configuration, await PhoneSync.shared?.held())
    }

    func timeline(for configuration: OverviewWidgetIntent, in context: Context) async -> Timeline<OverviewEntry> {
        let first = entry(configuration, await PhoneSync.shared?.recent(timeout: 10))
        if !first.quota.isDemo { first.quota.source.remember(PhoneSync.defaults) }
        var alone = first.usage
        alone?.cards = []
        let ofUsage = alone?.transitionDates(after: first.date, freshFor: Freshness.widgetLimit) ?? []
        let dates = Set(first.quota.source.dates(from: first.date) + ofUsage).sorted()
        return Timeline(
            entries: dates.map { date in
                var entry = first
                entry.quota.date = date
                return entry
            },
            policy: .after(WidgetSource.reload(dates, now: first.date)))
    }

    private func entry(_ configuration: OverviewWidgetIntent, _ summary: CacheSummary?) -> OverviewEntry {
        let unit = configuration.unit.unit
        return OverviewEntry(
            quota: .current(configuration.chosen, configuration.theme.id, summary), unit: unit,
            shownUnit: UnitSwap.shown(unit, kind: OverviewWidget.kind, PhoneSync.defaults),
            usage: summary?.shown)
    }
}

struct OverviewWidgetView: View {
    let entry: OverviewEntry
    @Environment(\.widgetFamily) private var family
    @Environment(\.widgetRenderingMode) private var mode
    @Environment(\.showsWidgetContainerBackground) private var hasBackground
    @Environment(\.colorScheme) private var systemScheme

    var body: some View {
        let theme = ThemeRegistry.theme(entry.quota.theme)
        let content = entry.quota.source.content(at: entry.date)
        GeometryReader { proxy in
            OverviewWidgetBody(
                content, entry.usage ?? entry.quota.source.everything, unit: entry.shownUnit, theme, WidgetSize(family), context(proxy.size),
                swap: SwapUnitIntent.button(OverviewWidget.kind, entry.unit))
        }
        .environment(\.colorScheme, scheme)
        .widgetURL(entry.quota.isDemo ? nil : AppLink.usage.url)
        .containerBackground(for: .widget) {
            GeometryReader { proxy in OverviewWidgetBackground(content, theme, context(proxy.size)) }
        }
    }

    private var scheme: ColorScheme { mode != .fullColor || !hasBackground ? .dark : systemScheme }
    private func context(_ size: CGSize) -> ThemeContext {
        ThemeContext(
            size: size, scheme: scheme, now: entry.date, rendering: mode != .fullColor ? .tintedWidget : .widget, isDemo: entry.quota.isDemo)
    }
}
