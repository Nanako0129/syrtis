import MobileCore
import MobileThemes
import SwiftUI
import WidgetKit

struct QuotaWidget: Widget {
    /// The gallery shows made-up figures. Built here as a String: WidgetKit traps on a literal with interpolation, which it
    /// takes for a localized format.
    private static var about: String { Copy.demoNotice + " · " + Copy.widgetThemeNote }

    var body: some WidgetConfiguration {
        AppIntentConfiguration(
            kind: "quota", intent: QuotaWidgetIntent.self, provider: QuotaProvider()
        ) { QuotaWidgetView(entry: $0) }
            .configurationDisplayName(Copy.quotaTab)
            .description(Self.about)
            .supportedFamilies([.systemSmall, .systemMedium, .accessoryCircular, .accessoryRectangular])
            // Themes lay out the whole widget, margins included.
            .contentMarginsDisabled()
    }
}

struct QuotaEntry: TimelineEntry {
    var date: Date
    var snapshot: QuotaSnapshot
    var theme: ThemeID
    var focus: String?
    /// The reader hid everything, which is not the same as waiting for data.
    var isAllHidden = false
    var isDemo = false
}

struct QuotaProvider: AppIntentTimelineProvider {
    func placeholder(in context: Context) -> QuotaEntry { sample(.contour) }

    func snapshot(for configuration: QuotaWidgetIntent, in context: Context) async -> QuotaEntry {
        let theme = configuration.theme.id
        return context.isPreview ? sample(theme) : entry(theme, await PhoneSync.shared?.held())
    }

    func timeline(
        for configuration: QuotaWidgetIntent, in context: Context
    ) async -> Timeline<QuotaEntry> {
        // The app may not have run for days, so the widget asks for itself. It
        // has little time, and falls back on what is held.
        let first = entry(configuration.theme.id, await PhoneSync.shared?.refresh(timeout: 10))
        let dates = QuotaTimeline.dates(first.snapshot, now: first.date)
        return Timeline(
            entries: dates.map { QuotaEntry(date: $0, snapshot: first.snapshot, theme: first.theme, focus: first.focus, isAllHidden: first.isAllHidden, isDemo: first.isDemo) },
            policy: .after(QuotaTimeline.reload(dates, now: first.date)))
    }

    private func sample(_ theme: ThemeID) -> QuotaEntry {
        let now = Date.now
        return QuotaEntry(date: now, snapshot: DemoData.snapshot(now: now), theme: theme, isDemo: true)
    }

    /// Until a Mac has ever written, sample data labelled as such. After that
    /// an empty widget says that it is waiting.
    private func entry(_ theme: ThemeID, _ summary: CacheSummary?) -> QuotaEntry {
        if PhoneSync.shared == nil || summary?.state == .nothing && summary?.problems.isEmpty == true {
            return sample(theme)
        }
        // No summary: the phone was not unlocked yet since it started.
        guard let everything = summary?.shown else {
            return QuotaEntry(date: .now, snapshot: .waiting(now: .now), theme: theme)
        }
        let choice = QuotaChoice(PhoneSync.defaults, source: everything.source.id)
        let shown = everything.showing(choice).withoutAccountNames
        return QuotaEntry(
            date: .now, snapshot: shown, theme: theme, focus: choice.focus,
            isAllHidden: shown.cards.isEmpty && !everything.cards.isEmpty)
    }
}

struct QuotaWidgetView: View {
    let entry: QuotaEntry
    @Environment(\.widgetFamily) private var family
    @Environment(\.widgetRenderingMode) private var mode
    @Environment(\.showsWidgetContainerBackground) private var hasBackground
    @Environment(\.colorScheme) private var systemScheme

    var body: some View {
        let theme = ThemeRegistry.theme(entry.theme)
        let model = HomeModel(entry.snapshot, now: entry.date, focus: entry.focus)
        GeometryReader { proxy in
            content(theme, model, context(proxy.size))
                .frame(width: proxy.size.width, height: proxy.size.height)
        }
        .environment(\.colorScheme, scheme)
        .containerBackground(for: .widget) {
            GeometryReader { proxy in theme.widgetBackground(model, context(proxy.size)) }
        }
    }

    private var tinted: Bool { mode != .fullColor }
    /// Without its own background (tinted, Lock Screen, StandBy) a widget sits
    /// on something dark.
    private var scheme: ColorScheme { tinted || !hasBackground ? .dark : systemScheme }

    private func context(_ size: CGSize) -> ThemeContext {
        ThemeContext(size: size, scheme: scheme, now: entry.date, rendering: tinted ? .tintedWidget : .widget,
            isDemo: entry.isDemo)
    }

    @ViewBuilder private func content(
        _ theme: any MobileTheme, _ model: HomeModel, _ context: ThemeContext
    ) -> some View {
        if entry.isAllHidden {
            Text(Copy.allHiddenShort).font(.system(size: 13)).multilineTextAlignment(.center)
                .minimumScaleFactor(0.6).frame(maxWidth: .infinity, maxHeight: .infinity)
        } else { switch family {
        case .accessoryCircular:
            if let hero = model.hero { theme.accessoryCircular(hero, context) } else { waiting(model) }
        case .accessoryRectangular:
            if let hero = model.hero { theme.accessoryRectangular(hero, context) } else { waiting(model) }
        case .systemMedium: theme.widgetMedium(model, context)
        default: theme.widgetSmall(model, context)
        } }
    }

    private func waiting(_ model: HomeModel) -> some View {
        Text(Copy.headline(model.state, nil, source: model.sourceName, now: model.now))
            .font(.caption2).multilineTextAlignment(.center)
    }
}
