import MobileCore
import MobileRender
import MobileScreens
import SwiftUI

ScreenRenderer.run()

@MainActor
enum ScreenRenderer {
    static func run() {
        let options = ThemeRenderer.Options()
        let theme = PlainTheme(.contour)
        let now = ThemeRenderer.now
        let source = DemoData.snapshot(now: now, zone: ThemeRenderer.zone)
        for scheme in options.schemes {
            let suffix = scheme == .dark ? "dark" : "light"
            let palette = theme.palette(scheme)
            func context(top: CGFloat, bottom: CGFloat) -> ThemeContext {
                ThemeContext(
                    size: ThemeRenderer.screen,
                    insets: EdgeInsets(top: top, leading: 0, bottom: bottom, trailing: 0),
                    scheme: scheme, now: now, typeScale: options.typeScale, isStatic: true,
                    actions: ThemeActions(unit: .constant(options.unit)))
            }
            func draw(_ name: String, tab: Int? = nil, _ view: some View) {
                guard options.wants(name) else { return }
                let page = Color.clear
                    .overlay(alignment: .top) { view.fixedSize(horizontal: false, vertical: true) }
                    .clipped().background(palette.background)
                    .overlay(alignment: .bottom) {
                        if let tab { TabBarMock(selected: tab, theme: theme, palette: palette) }
                    }
                    .frame(width: 390, height: 844).environment(\.colorScheme, scheme)
                ThemeRenderer.write(page, "\(name)-\(suffix)", options)
            }
            draw("statistics", StatisticsScreen(StatsModel(source, unit: options.unit), theme, context(top: 103, bottom: 34)))
            var spiky = source
            for index in spiky.usage.days.indices.suffix(60) { spiky.usage.days[index].usd *= 1.8 }
            spiky.usage.days[spiky.usage.days.count - 1].usd = 4100
            draw("statistics-spike", StatisticsScreen(StatsModel(spiky, unit: options.unit), theme, context(top: 103, bottom: 34)))
            draw("devices", tab: 2,
                DevicesScreen(DevicesModel(source, now: now), theme, context(top: 59, bottom: 100)) {})
            var linked = source
            linked.usage.isIncomplete = true
            linked.usage.devices[1].state = .stale
            linked.usage.devices[2].state = .unread
            linked.usage.devices[2].updatedAt = nil
            linked.usage.devices[2].name = ""
            var several = DevicesModel(linked, now: now)
            several.sources = [
                KnownMac(id: linked.source.id, name: linked.source.name, writtenAt: now),
                KnownMac(id: "studio", name: "Mac Studio", writtenAt: now),
            ]
            draw("devices-several", tab: 2, DevicesScreen(several, theme, context(top: 59, bottom: 100), openAppearance: {}, deleteAll: {}))
            for reason in SetupReason.allCases {
                draw(
                    reason == .notStarted ? "setup" : "setup-\(reason.rawValue)",
                    SetupScreen(theme, context(top: 59, bottom: 34), reason: reason) {})
            }
            // Home as the app stacks it: the notice takes the sample label's line.
            var missing = linked
            missing.cards[1].problem = .signedOut
            let notice = PageNotice(CacheSummary(state: .showing, macs: [], shown: missing, problems: [], notices: []))
            draw("notice-usage", tab: 0,
                theme.usage(UsageModel(missing, now: now), context(top: 121, bottom: 100))
                    .overlay(alignment: .top) {
                        Text(notice?.text ?? "").font(.system(size: 12)).foregroundStyle(palette.secondary)
                            .padding(.top, 103)
                    })
            let crowded = DemoData.snapshot(.crowded, now: now, zone: ThemeRenderer.zone)
            var choice = QuotaChoice()
            draw("quotas", QuotasScreen(crowded, palette, context(top: 103, bottom: 34), choice: .constant(choice), marks: .constant(["c5": "工"])))
            var balance = crowded
            balance.cards.removeAll { !["c1", "c8"].contains($0.id) }
            balance.cards.append(QuotaCard(id: "p", provider: "perplexity", plan: "Pro", accountNumber: 2, readAt: now, windows: [], credits: 250))
            draw("quotas-balance", QuotasScreen(balance, palette, context(top: 103, bottom: 34), choice: .constant(choice)))
            choice.focus = crowded.readings(now: now).first { $0.cardID == "c5" }?.id
            choice.hidden = ["c3", "c1\u{1F}fable"]
            choice.focus = "c61\u{1F}d"
            draw("quotas-long", QuotasScreen(crowded, palette, context(top: 103, bottom: 34), choice: .constant(choice))
                .frame(height: 2100, alignment: .bottom).offset(y: -1256))
            choice.focus = "c5\u{1F}session"
            draw("quotas-chosen", QuotasScreen(crowded, palette, context(top: 103, bottom: 34), choice: .constant(choice)))
            draw("appearance",
                AppearanceScreen(
                    themes: ThemeID.allCases.map { PlainTheme($0) }, sample: HomeModel(source, now: now),
                    context(top: 103, bottom: 34), theme: .constant(.contour),
                    appearance: .constant(.automatic)))
        }
    }
}
