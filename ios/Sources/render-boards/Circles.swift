import MobileCore
import SwiftUI

/// Every round widget, cut to its circle as the system does, with the longest
/// names and widest figures: nothing may touch the edge.
struct CirclesBoard: View {
    let theme: any MobileTheme
    typealias S = Sample

    private static let logins: [(id: String, provider: String, left: Double, age: Double)] = [
        ("claude1", "claude", 100, 1), ("claude2", "claude", 48, 1), ("codex1", "codex", 9, 1), ("codex2", "codex", 100, 1),
        ("agy1", "antigravity", 82, 1), ("agy2", "antigravity", 100, 1), ("oc1", "opencode", 100, 1), ("oc2", "opencode", 4, 1),
        ("cop1", "copilot", 100, 1), ("cop2", "copilot", 0, 1), ("grok", "grok", 64, 1), ("cursor", "cursor", 100, 1500),
    ]
    private static let snapshot: QuotaSnapshot = {
        var value = FiguresBoard.snapshot
        value.cards = logins.map { login in
            QuotaCard(
                id: login.id, provider: login.provider, accountNumber: login.id.hasSuffix("2") ? 2 : nil,
                readAt: S.now.addingTimeInterval(-login.age * 60),
                windows: [S.window("w", .weekly, login.left, resets: 4440, of: S.week, out: login.left < 50 && login.left > 0 ? 300 : nil)])
        }
        return value
    }()

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(Copy.themeName(theme.id)).font(.system(size: 22, weight: .light))
            // 42 mm and 46 mm Watch faces, and the iPhone's Lock Screen.
            ForEach([42.0, 47, 72], id: \.self) { side in
                HStack(spacing: 14) {
                    ForEach(Self.logins, id: \.id) { login in quota(.login(login.id), side) }
                    quota(.login("gone"), side)
                    ForEach([UsageUnit.tokens, .cost], id: \.self) { usage($0, side) }
                }
            }
            HStack(spacing: 14) {
                ForEach(Self.logins, id: \.id) { login in
                    cut(72) { theme.accessoryCircular(Self.content(.login(login.id)).pressing!, $0) }
                }
            }
        }
        .padding(20).background(Color(hex: 0x24282C)).environment(\.colorScheme, .dark).foregroundStyle(.white)
    }

    private static func content(_ scope: WidgetScope) -> WidgetContent { WidgetSource(scope, shown: snapshot).content(at: S.now) }
    private func quota(_ scope: WidgetScope, _ side: Double) -> some View {
        cut(side) { WatchCircle(Self.content(scope), theme, $0) }
    }
    private func usage(_ unit: UsageUnit, _ side: Double) -> some View {
        cut(side) { UsageWidgetBody(Self.snapshot, unit: unit, theme, .circular, $0, swap: nil) }
    }
    private func cut(_ side: Double, @ViewBuilder _ content: (ThemeContext) -> some View) -> some View {
        let size = CGSize(width: side, height: side)
        return content(ThemeContext(size: size, scheme: .dark, now: S.now, rendering: .widget, isStatic: true))
            .frame(width: side, height: side).background(Color(white: 0.1)).clipShape(Circle()).frame(width: 72, height: 74)
    }
}
