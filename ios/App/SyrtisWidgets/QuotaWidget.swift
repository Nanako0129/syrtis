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
            .supportedFamilies([
                .systemSmall, .systemMedium, .systemLarge, .accessoryCircular, .accessoryRectangular, .accessoryInline,
            ])
            // A tap there cannot open the app.
            .disfavoredLocations([.carPlay], for: [.systemSmall])
            // Themes lay out the whole widget, margins included.
            .contentMarginsDisabled()
    }
}

struct QuotaEntry: TimelineEntry {
    var date: Date
    var source: WidgetSource
    var theme: ThemeID
    var isDemo = false
    /// Rises in a stack only while something will not last.
    var relevance: TimelineEntryRelevance? {
        let trouble = source.content(at: date).trouble
        return TimelineEntryRelevance(score: trouble == nil ? 0 : 100)
    }
}

struct QuotaProvider: AppIntentTimelineProvider {
    func placeholder(in context: Context) -> QuotaEntry { sample(.contour) }

    func snapshot(for configuration: QuotaWidgetIntent, in context: Context) async -> QuotaEntry {
        let theme = configuration.theme.id
        return context.isPreview ? sample(theme) : entry(configuration, await PhoneSync.shared?.held())
    }

    func timeline(
        for configuration: QuotaWidgetIntent, in context: Context
    ) async -> Timeline<QuotaEntry> {
        // The app may not have run for days, so the widget asks for itself. It
        // has little time, and falls back on what is held.
        let first = entry(configuration, await PhoneSync.shared?.recent(timeout: 10))
        if !first.isDemo { first.source.remember(PhoneSync.defaults) }
        let dates = first.source.dates(from: first.date)
        return Timeline(
            entries: dates.map { QuotaEntry(date: $0, source: first.source, theme: first.theme, isDemo: first.isDemo) },
            policy: .after(WidgetSource.reload(dates, now: first.date)))
    }

    private func sample(_ theme: ThemeID) -> QuotaEntry {
        let now = Date.now
        return QuotaEntry(date: now, source: WidgetSource(.automatic, shown: DemoData.snapshot(now: now)), theme: theme, isDemo: true)
    }

    /// Until a Mac has ever written, sample data labelled as such. After that
    /// an empty widget says that it is waiting.
    private func entry(_ configuration: QuotaWidgetIntent, _ summary: CacheSummary?) -> QuotaEntry {
        let theme = configuration.theme.id
        if PhoneSync.shared == nil || summary?.state == .nothing && summary?.problems.isEmpty == true {
            return sample(theme)
        }
        // No summary: the phone was not unlocked yet since it started.
        guard let summary, let shown = summary.shown else {
            return QuotaEntry(date: .now, source: WidgetSource(.automatic, shown: .waiting(now: .now)), theme: theme)
        }
        return QuotaEntry(
            date: .now,
            source: WidgetSource(configuration.chosen, shown: shown, snapshots: summary.snapshots, defaults: PhoneSync.defaults),
            theme: theme)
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
        let content = entry.source.content(at: entry.date)
        Group {
            if family == .accessoryInline {
                // One line of the system's own.
                QuotaWidgetBody(content, theme, .inline, context(.zero))
            } else {
                GeometryReader { proxy in
                    let quota = QuotaWidgetBody(content, theme, size, context(proxy.size))
                    quota.frame(width: proxy.size.width, height: proxy.size.height).widgetURL(quota.link)
                }
            }
        }
        .environment(\.colorScheme, scheme)
        .containerBackground(for: .widget) {
            GeometryReader { proxy in
                if content.drawsOwnBackground(size) {
                    theme.widgetBackground(content.home, context(proxy.size))
                } else {
                    theme.palette(scheme).surface
                }
            }
        }
    }

    private var size: WidgetSize { WidgetSize(family) }
    private var tinted: Bool { mode != .fullColor }
    /// Without its own background (tinted, Lock Screen, StandBy) a widget sits
    /// on something dark.
    private var scheme: ColorScheme { tinted || !hasBackground ? .dark : systemScheme }

    private func context(_ size: CGSize) -> ThemeContext {
        ThemeContext(size: size, scheme: scheme, now: entry.date, rendering: tinted ? .tintedWidget : .widget,
            isDemo: entry.isDemo)
    }
}

extension WidgetSize {
    init(_ family: WidgetFamily) {
        self = switch family {
        case .systemMedium: .medium
        case .systemLarge: .large
        case .accessoryCircular: .circular
        case .accessoryRectangular: .rectangular
        case .accessoryInline: .inline
        default: .small
        }
    }
}
