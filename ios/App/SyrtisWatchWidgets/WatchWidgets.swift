import AppIntents
import MobileCore
import MobileThemes
import SwiftUI
import WidgetKit

@main
struct SyrtisWatchWidgetsBundle: WidgetBundle {
    init() { Copy.zone = .autoupdatingCurrent }
    var body: some Widget {
        WatchQuotaWidget()
        WatchUsageWidget()
    }
}

// MARK: Settings

/// One list instead of an account and then its quotas: on a wrist two menus that
/// depend on each other are one too many. No name here may ever change.
struct WatchQuotaIntent: WidgetConfigurationIntent {
    static let title: LocalizedStringResource = "Quota"
    static let isDiscoverable = false
    /// Nil is automatic.
    @Parameter(title: "Show") var target: WatchTarget?
    @Parameter(title: "Theme", default: .phone) var theme: WatchTheme

    static var parameterSummary: some ParameterSummary { Summary { \.$target; \.$theme } }
}

struct WatchUsageIntent: WidgetConfigurationIntent {
    static let title: LocalizedStringResource = "Usage"
    static let isDiscoverable = false
    @Parameter(title: "Count in", default: .tokens) var unit: WidgetUnit
    @Parameter(title: "Theme", default: .phone) var theme: WatchTheme
}

enum WatchTheme: String, AppEnum {
    case phone, contour, sky, tide, dial, hours, cards
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Theme"
    static let caseDisplayRepresentations: [WatchTheme: DisplayRepresentation] = [
        .phone: "Same as iPhone", .contour: "Contour", .sky: "Sky", .tide: "Tide", .dial: "Dial", .hours: "Hours", .cards: "Cards",
    ]
    var id: ThemeID { ThemeID(rawValue: rawValue) ?? WatchSettings.theme(PhoneSync.defaults) }
}

struct WatchTarget: AppEntity {
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Show"
    static let defaultQuery = WatchTargetQuery()
    private static let quota = "quota:"

    /// An account as in `AccountEntity`, or "quota:" and a reading.
    var id: String
    var title: String
    var detail: String?
    var displayRepresentation: DisplayRepresentation {
        DisplayRepresentation(title: .init(stringLiteral: title), subtitle: detail.map { .init(stringLiteral: $0) })
    }
    var scope: WidgetScope {
        id.hasPrefix(Self.quota) ? .picked([String(id.dropFirst(Self.quota.count))]) : AccountEntity(id: id, title: "").scope
    }
    static func one(_ quota: WidgetOptions.Quota) -> WatchTarget { .init(id: Self.quota + quota.id, title: quota.name) }
}

struct WatchTargetQuery: EntityQuery {
    func entities(for identifiers: [String]) async -> [WatchTarget] {
        let options = await WidgetOptions.current()
        return identifiers.map { id in
            switch WatchTarget(id: id, title: "").scope {
            case .picked(let ids): options.quota(ids[0]).map(WatchTarget.one) ?? .init(id: id, title: options.formerName(ids[0]))
            case .logins(let provider): .init(id: id, title: Copy.allAccounts(provider))
            default: .init(id: id, title: options.account(id)?.name ?? options.formerName(id), detail: options.account(id)?.detail)
            }
        }
    }

    func suggestedEntities() async -> [WatchTarget] {
        let options = await WidgetOptions.current()
        return options.shared.map { WatchTarget(id: AccountEntity.every($0).id, title: Copy.allAccounts($0)) }
            + options.computers.flatMap(\.accounts).flatMap { account in
                [WatchTarget(id: account.id, title: account.name, detail: account.detail)] + account.quotas.map(WatchTarget.one)
            }
    }
}

// MARK: Quota

struct WatchQuotaWidget: Widget {
    private static var about: String { Copy.demoNotice }
    var body: some WidgetConfiguration {
        AppIntentConfiguration(kind: "watch.quota", intent: WatchQuotaIntent.self, provider: WatchQuotaProvider()) { WatchQuotaView(entry: $0) }
            .configurationDisplayName(Copy.quotaTab)
            .description(Self.about)
            .supportedFamilies([.accessoryRectangular, .accessoryCircular, .accessoryCorner, .accessoryInline])
    }
}

struct WatchQuotaEntry: TimelineEntry {
    var date: Date
    var source: WidgetSource
    var theme: ThemeID
    var isDemo = false
}

struct WatchQuotaProvider: AppIntentTimelineProvider {
    func placeholder(in context: Context) -> WatchQuotaEntry { sample(.contour) }

    /// None, so that the wearer sets it up in the face's own editor.
    func recommendations() -> [AppIntentRecommendation<WatchQuotaIntent>] { [] }

    func snapshot(for configuration: WatchQuotaIntent, in context: Context) async -> WatchQuotaEntry {
        context.isPreview ? sample(configuration.theme.id) : entry(configuration, await PhoneSync.shared?.held())
    }

    func timeline(for configuration: WatchQuotaIntent, in context: Context) async -> Timeline<WatchQuotaEntry> {
        #if DEBUG
            CloudLog.add("face \(context.family) asked")
        #endif
        let answer = await PhoneSync.shared?.answer("watch.quota", timeout: 10)
        let first = entry(configuration, answer?.summary)
        #if DEBUG
            let age = first.source.content(at: .now).readAt.map { Int(Date.now.timeIntervalSince($0) / 60) } ?? -1
            CloudLog.add("face \(context.family) held=\(answer?.again != nil) demo=\(first.isDemo) age=\(age) size=\(Int(context.displaySize.width))x\(Int(context.displaySize.height))")
        #endif
        if !first.isDemo { first.source.remember(PhoneSync.defaults) }
        let dates = first.source.dates(from: first.date)
        return Timeline(
            entries: dates.map { WatchQuotaEntry(date: $0, source: first.source, theme: first.theme, isDemo: first.isDemo) },
            policy: .after(WidgetSource.reload(dates, now: first.date, every: answer?.again ?? WidgetSource.watchRefresh)))
    }

    /// Up while something will not last, so that the card comes up by itself then
    /// and at no other time.
    func relevance() async -> WidgetRelevance<WatchQuotaIntent> {
        guard let shown = await PhoneSync.shared?.held()?.shown else { return WidgetRelevance([]) }
        let content = WidgetSource(.automatic, shown: shown, defaults: PhoneSync.defaults).pinnedOnWatch(PhoneSync.defaults).content(at: .now)
        guard let trouble = content.trouble, let end = trouble.runsOutAt ?? trouble.resetsAt, end > .now else { return WidgetRelevance([]) }
        return WidgetRelevance([
            WidgetRelevanceAttribute(
                configuration: WatchQuotaIntent(), context: .date(interval: DateInterval(start: .now, end: end), kind: .scheduled))
        ])
    }

    private func sample(_ theme: ThemeID) -> WatchQuotaEntry {
        let now = Date.now
        return WatchQuotaEntry(date: now, source: WidgetSource(.automatic, shown: DemoData.snapshot(now: now)), theme: theme, isDemo: true)
    }

    private func entry(_ configuration: WatchQuotaIntent, _ summary: CacheSummary?) -> WatchQuotaEntry {
        let theme = configuration.theme.id
        if PhoneSync.shared == nil || summary?.isUntouched == true { return sample(theme) }
        guard let summary, let shown = summary.shown else {
            return WatchQuotaEntry(date: .now, source: WidgetSource(.automatic, shown: .waiting(now: .now)), theme: theme)
        }
        return WatchQuotaEntry(
            date: .now,
            source: WidgetSource(
                configuration.target?.scope ?? .automatic, shown: shown, snapshots: summary.snapshots, defaults: PhoneSync.defaults
            ).pinnedOnWatch(PhoneSync.defaults),
            theme: theme)
    }
}

struct WatchQuotaView: View {
    let entry: WatchQuotaEntry
    @Environment(\.widgetFamily) private var family
    @Environment(\.widgetRenderingMode) private var mode
    @Environment(\.showsWidgetLabel) private var hasLabel

    var body: some View {
        let theme = ThemeRegistry.theme(entry.theme)
        let content = entry.source.content(at: entry.date)
        Group {
            switch family {
            case .accessoryInline: Text(line(content))
            case .accessoryCorner:
                GeometryReader { WatchCircle(content, theme, context($0.size), hasLabel: true).frame(width: $0.size.width, height: $0.size.height) }
                    .widgetLabel { Text(line(content)) }
            case .accessoryCircular:
                let circle = GeometryReader {
                    WatchCircle(content, theme, context($0.size), hasLabel: hasLabel).frame(width: $0.size.width, height: $0.size.height)
                }
                if hasLabel { circle.widgetLabel { Text(line(content)) } } else { circle }
            default:
                GeometryReader { WatchCard(content, theme, context($0.size)).frame(width: $0.size.width, height: $0.size.height) }
            }
        }
        .widgetURL(content.gap == nil && !entry.isDemo ? content.pressing.map { AppLink.quota($0).url } : nil)
        .containerBackground(theme.palette(.dark).surface, for: .widget)
    }

    private func line(_ content: WidgetContent) -> String {
        content.gap == nil ? content.pressing.map { Copy.inline($0, now: content.now) } ?? "" : Copy.gapText(content.gap!).title
    }
    private func context(_ size: CGSize) -> ThemeContext {
        ThemeContext(size: size, scheme: .dark, now: entry.date, rendering: mode == .fullColor ? .widget : .tintedWidget, isDemo: entry.isDemo)
    }
}

// MARK: Usage

struct WatchUsageWidget: Widget {
    var body: some WidgetConfiguration {
        AppIntentConfiguration(kind: "watch.usage", intent: WatchUsageIntent.self, provider: WatchUsageProvider()) { WatchUsageView(entry: $0) }
            .configurationDisplayName(Copy.usageTab)
            .description(Copy.demoNotice)
            .supportedFamilies([.accessoryRectangular, .accessoryCircular, .accessoryInline])
    }
}

struct WatchUsageEntry: TimelineEntry {
    var date: Date
    var snapshot: QuotaSnapshot?
    var unit: UsageUnit
    var theme: ThemeID
    var isDemo = false
}

struct WatchUsageProvider: AppIntentTimelineProvider {
    func placeholder(in context: Context) -> WatchUsageEntry { sample(.tokens, .contour) }
    func recommendations() -> [AppIntentRecommendation<WatchUsageIntent>] { [] }

    func snapshot(for configuration: WatchUsageIntent, in context: Context) async -> WatchUsageEntry {
        context.isPreview
            ? sample(configuration.unit.unit, configuration.theme.id) : entry(configuration, await PhoneSync.shared?.held())
    }

    func timeline(for configuration: WatchUsageIntent, in context: Context) async -> Timeline<WatchUsageEntry> {
        let answer = await PhoneSync.shared?.answer("watch.usage", timeout: 10)
        let first = entry(configuration, answer?.summary)
        var alone = first.snapshot
        alone?.cards = []
        let dates = [first.date] + (alone?.transitionDates(after: first.date, freshFor: Freshness.widgetLimit) ?? [])
        return Timeline(
            entries: dates.map {
                WatchUsageEntry(date: $0, snapshot: first.snapshot, unit: first.unit, theme: first.theme, isDemo: first.isDemo)
            },
            policy: .after(WidgetSource.reload([], now: first.date, every: answer?.again ?? WidgetSource.watchRefresh)))
    }

    private func sample(_ unit: UsageUnit, _ theme: ThemeID) -> WatchUsageEntry {
        let now = Date.now
        return WatchUsageEntry(date: now, snapshot: DemoData.snapshot(now: now), unit: unit, theme: theme, isDemo: true)
    }
    private func entry(_ configuration: WatchUsageIntent, _ summary: CacheSummary?) -> WatchUsageEntry {
        let (unit, theme) = (configuration.unit.unit, configuration.theme.id)
        if PhoneSync.shared == nil || summary?.isUntouched == true { return sample(unit, theme) }
        return WatchUsageEntry(date: .now, snapshot: summary?.shown, unit: unit, theme: theme)
    }
}

struct WatchUsageView: View {
    let entry: WatchUsageEntry
    @Environment(\.widgetFamily) private var family
    @Environment(\.widgetRenderingMode) private var mode

    var body: some View {
        let theme = ThemeRegistry.theme(entry.theme)
        Group {
            if let snapshot = entry.snapshot {
                if family == .accessoryInline { content(snapshot, theme, .inline, .zero) } else {
                    GeometryReader { proxy in
                        content(snapshot, theme, family == .accessoryCircular ? .circular : .rectangular, proxy.size)
                            .frame(width: proxy.size.width, height: proxy.size.height)
                    }
                }
            } else {
                Text(family == .accessoryCircular ? "\u{2014}" : Copy.gapText(.waiting).title).minimumScaleFactor(0.6)
            }
        }
        .privacySensitive(entry.unit == .cost)
        .widgetURL(AppLink.usage.url)
        .containerBackground(theme.palette(.dark).surface, for: .widget)
    }

    private func content(_ snapshot: QuotaSnapshot, _ theme: any MobileTheme, _ size: WidgetSize, _ box: CGSize) -> UsageWidgetBody {
        UsageWidgetBody(
            snapshot, unit: entry.unit, theme, size,
            ThemeContext(
                size: box, scheme: .dark, now: entry.date, rendering: mode == .fullColor ? .widget : .tintedWidget, isDemo: entry.isDemo))
    }
}
