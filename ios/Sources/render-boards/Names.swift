import MobileCore
import SwiftUI

/// Widgets set to one quota of several logins with the longest names, in every
/// state: which one it is must stay readable. Below, usage that is old, sample
/// data, and a combined widget whose account shows no quota.
struct NamesBoard: View {
    let theme: any MobileTheme
    typealias S = Sample

    private static let snapshot: QuotaSnapshot = {
        var value = FiguresBoard.snapshot
        func window(_ id: String, _ name: String, _ left: Double, _ resets: Double, _ length: Double, _ out: Double? = nil) -> QuotaWindow {
            S.window(id, .model, left, resets: resets, of: length, out: out, label: "Claude and GPT models \u{B7} \(name) Limit Remaining")
        }
        func card(_ id: String, _ number: Int?, age: Double = 1, _ windows: [QuotaWindow]) -> QuotaCard {
            QuotaCard(id: id, provider: "antigravity", accountNumber: number, readAt: S.now.addingTimeInterval(-age * 60), windows: windows)
        }
        value.cards = [
            card("a", nil, [window("w", "Weekly", 82, 6000, S.week), window("s", "Five Hour", 48, 154, S.session, 135)]),
            card("b", 2, [window("w", "Weekly", 9, 6000, S.week, 700), window("s", "Five Hour", 0, 154, S.session)]),
            card("c", 3, age: 90, [window("w", "Weekly", 64, 6000, S.week), window("s", "Five Hour", 77, 154, S.session)]),
        ]
        return value
    }()
    private static func content(_ scope: WidgetScope, _ now: Date = S.now, hidden: String? = nil) -> WidgetContent {
        var source = WidgetSource(scope, shown: snapshot)
        if let hidden { source.choice.hidden = [hidden] }
        return source.content(at: now)
    }
    private static let ids = ["a", "b", "c"].flatMap { card in
        ["w", "s"].map { window in snapshot.readings(now: S.now).first { $0.cardID == card && $0.windowID == window }!.id }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(Copy.themeName(theme.id)).font(.system(size: 22, weight: .light))
            HStack(spacing: 16) { ForEach(Self.ids, id: \.self) { quota(.picked([$0]), .small) } }
            HStack(spacing: 16) { ForEach(Self.ids.prefix(3), id: \.self) { quota(.picked([$0]), .medium) } }
            HStack(spacing: 16) {
                ForEach([1.0, 80], id: \.self) { age in
                    usage(.small, age)
                    usage(.medium, age)
                }
            }
            HStack(spacing: 16) {
                overview(Self.content(.login("a")), .medium)
                overview(Self.content(.login("a"), S.now.addingTimeInterval(80 * 60)), .medium)
                overview(Self.content(.login("a")), .medium, isDemo: true)
            }
            HStack(alignment: .top, spacing: 16) {
                overview(Self.content(.login("a"), hidden: "a"), .medium)
                overview(Self.content(.login("gone")), .medium)
                overview(Self.content(.login("a"), hidden: "a"), .large)
            }
        }
        .padding(20).background(Color(hex: 0x24282C)).environment(\.colorScheme, .dark).foregroundStyle(.white)
    }

    private func quota(_ scope: WidgetScope, _ size: WidgetSize) -> some View {
        let content = Self.content(scope)
        return frame(size) { QuotaWidgetBody(content, theme, size, $0) } background: { QuotaWidgetBackground(content, theme, size, $0) }
    }
    private func usage(_ size: WidgetSize, _ age: Double) -> some View {
        frame(size, now: S.now.addingTimeInterval(age * 60)) {
            UsageWidgetBody(Self.snapshot, unit: .tokens, theme, size, $0, swap: { $0 })
        } background: {
            UsageWidgetBackground(Self.snapshot, unit: .tokens, theme, size, $0)
        }
    }
    private func overview(_ content: WidgetContent, _ size: WidgetSize, isDemo: Bool = false) -> some View {
        frame(size, now: content.now, isDemo: isDemo) {
            OverviewWidgetBody(content, Self.snapshot, unit: .tokens, theme, size, $0, swap: { $0 })
        } background: {
            OverviewWidgetBackground(content, theme, $0)
        }
    }
    private func frame(
        _ size: WidgetSize, now: Date = S.now, isDemo: Bool = false, @ViewBuilder _ body: (ThemeContext) -> some View,
        @ViewBuilder background: (ThemeContext) -> some View
    ) -> some View {
        let box = Board.box(size)
        let context = ThemeContext(size: box, scheme: .dark, now: now, rendering: .widget, isStatic: true, isDemo: isDemo)
        return body(context).frame(width: box.width, height: box.height).background { background(context) }
            .foregroundStyle(theme.palette(.dark).ink).clipShape(RoundedRectangle(cornerRadius: 24, style: .continuous))
    }
}
