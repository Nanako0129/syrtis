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
                    scheme: scheme, now: now, typeScale: options.typeScale, isStatic: true)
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
            draw("statistics", StatisticsScreen(StatsModel(source), theme, context(top: 103, bottom: 34)))
            draw("devices", tab: 2,
                DevicesScreen(DevicesModel(source, now: now), theme, context(top: 59, bottom: 100)) {})
            draw("setup", SetupScreen(theme, context(top: 59, bottom: 34)) {})
            draw("appearance",
                AppearanceScreen(
                    themes: ThemeID.allCases.map { PlainTheme($0) }, sample: HomeModel(source, now: now),
                    context(top: 103, bottom: 34), theme: .constant(.contour),
                    appearance: .constant(.automatic)))
        }
    }
}
