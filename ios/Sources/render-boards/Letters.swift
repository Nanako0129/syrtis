import MobileCore
import MobileWatch
import SwiftUI

/// Several Antigravity logins, whose quotas have the longest names: on the Watch
/// by letter, and on the phone the letter beside the address.
struct LettersBoard: View {
    let theme: any MobileTheme
    private static let labels = ["w": "Gemini Models \u{B7} Weekly Limit Remaining", "s": "Gemini Models \u{B7} Five Hour Limit Remaining"]
    private static func card(_ id: String, _ number: Int, _ account: String, _ left: Int) -> QuotaCard {
        var used = Sample.window("w", .model, Double(left), resets: 5400, of: 10_080)
        used.label = labels["w"]
        var short = Sample.window("s", .model, 30, resets: 151, of: 300)
        short.label = labels["s"]
        return QuotaCard(id: id, provider: "antigravity", account: account, accountNumber: number, readAt: Sample.read, windows: [short, used])
    }
    static let snapshot: QuotaSnapshot = {
        var value = Sample.snapshot
        value.cards = [card("x", 1, "first@example.com", 72), card("y", 2, "second@example.com", 64), card("z", 3, "third@example.com", 0)]
            + value.cards.filter { $0.provider != "antigravity" }.prefix(2)
        return value
    }()

    private func id(_ card: String, _ window: String) -> String {
        Self.snapshot.readings(now: Sample.now).first { $0.cardID == card && $0.windowID == window }!.id
    }

    var body: some View {
        let look = WatchLook(theme, isStatic: true)
        let first = id("x", "s")
        let source = WidgetSource(.picked([first]), shown: Self.snapshot).content(at: Sample.now)
        let used = WidgetSource(.picked([id("z", "w")]), shown: Self.snapshot).content(at: Sample.now).home.hero
        let size = CGSize(width: 402, height: 740)
        let context = ThemeContext(size: size, scheme: .dark, now: Sample.now, rendering: .app, isStatic: true)
        HStack(alignment: .top, spacing: 30) {
            Screen("", theme, inset: 0, isWhole: true) {
                WatchHome(source.home.hero!, next: used, isPinned: true, now: Sample.now, look)
            }
            theme.home(HomeModel(Self.snapshot, now: Sample.now, focus: first).lettered(AccountMarks(Self.snapshot)), context)
                .frame(width: size.width, height: size.height, alignment: .top).background(theme.palette(.dark).background)
                .clipShape(RoundedRectangle(cornerRadius: 40, style: .continuous))
        }
        .padding(26).background(Color(hex: 0x24282C)).environment(\.colorScheme, .dark)
    }
}
