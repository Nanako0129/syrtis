import MobileCore
import MobileRender
import MobileThemes
import SwiftUI

/// The widgets as they ship, each scope in the sizes it is meant for.
struct Board: View {
    static let size = CGSize(width: 1448, height: 1410)
    enum Look { case light, dark, tinted }
    let theme: any MobileTheme
    let look: Look
    var isOld = false
    typealias S = Sample

    private var scheme: ColorScheme { look == .light ? .light : .dark }

    var body: some View {
        HStack(alignment: .top, spacing: 18) {
            VStack(alignment: .leading, spacing: 18) {
                HStack(spacing: 22) {
                    widget(.automatic, .small)
                    widget(.login("b"), .small)
                }
                widget(.automatic, .medium)
                widget(.login("b2"), .medium)
                widget(.login("a"), .medium)
                overview(.login("a"), .medium)
                HStack(spacing: 14) {
                    widget(.login("c"), .circular)
                    widget(.picked([S.id("b", "w")]), .circular)
                    widget(.picked([S.id("c", "s")]), .rectangular)
                }
                Text(Copy.themeName(theme.id)).font(.system(size: 34, weight: .light)).foregroundStyle(theme.palette(scheme).ink)
            }
            VStack(alignment: .leading, spacing: 18) {
                widget(.automatic, .large)
                widget(.picked([S.id("a", "s"), S.id("d", "s")]), .medium)
                widget(.picked([S.id("a", "s"), S.id("b", "s"), S.id("d", "s"), S.id("g", "w")]), .medium)
                HStack(spacing: 18) {
                    widget(.logins(provider: "claude"), .rectangular)
                    widget(.login("a"), .rectangular)
                }
                overview(.automatic, .medium)
                overview(.automatic, .large)
            }
            VStack(alignment: .leading, spacing: 18) {
                widget(.logins(provider: "claude"), .large)
                widget(.logins(provider: "claude"), .medium)
                widget(.picked([S.id("u", "m")]), .medium)
                widget(.picked([S.id("a", "s"), S.id("d", "w"), S.id("g", "w")]), .rectangular)
                usage(.large, .tokens)
                HStack(spacing: 18) {
                    usage(.rectangular, .tokens)
                    usage(.circular, .tokens)
                    usage(.circular, .cost)
                }
            }
            VStack(alignment: .leading, spacing: 18) {
                widget(.picked([S.id("b", "w")]), .large)
                widget(.login("d"), .large)
                HStack(spacing: 18) {
                    widget(.login("gone"), .small)
                    widget(.login("h"), .small)
                }
                usage(.medium, .tokens)
                HStack(spacing: 18) {
                    usage(.small, .tokens)
                    usage(.small, .cost)
                }
            }
        }
        .padding(24).frame(width: Self.size.width, height: Self.size.height, alignment: .topLeading)
        .background(look == .light ? Color(hex: 0xD5DADD) : Color(hex: look == .tinted ? 0x33424C : 0x24282C))
        .environment(\.colorScheme, scheme)
    }

    @ViewBuilder private func widget(_ scope: WidgetScope, _ size: WidgetSize) -> some View {
        let isLock = [.circular, .rectangular, .inline].contains(size)
        let box = Self.box(size)
        let isTinted = isLock || look == .tinted
        let now = isOld ? S.now.addingTimeInterval(80 * 60) : S.now
        let content = S.source(scope).content(at: now)
        let context = ThemeContext(
            size: box, scheme: isTinted ? .dark : scheme, now: now, rendering: isTinted ? .tintedWidget : .widget, isStatic: true)
        QuotaWidgetBody(content, theme, size, context)
            .frame(width: box.width, height: box.height)
            .background {
                if isLock {
                    Color(hex: 0x3C4A52)
                } else if isTinted {
                    Color(hex: 0x1C2A33)
                } else {
                    QuotaWidgetBackground(content, theme, size, context)
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: isLock ? 10 : 24, style: .continuous))
            .environment(\.colorScheme, isTinted ? .dark : scheme).foregroundStyle(isTinted ? .white : theme.palette(scheme).ink)
    }

    private func usage(_ size: WidgetSize, _ unit: UsageUnit) -> some View {
        let isLock = [.circular, .rectangular].contains(size)
        let isTinted = isLock || look == .tinted
        let box = Self.box(size)
        let context = ThemeContext(
            size: box, scheme: scheme, now: isOld ? S.now.addingTimeInterval(80 * 60) : S.now,
            rendering: isTinted ? .tintedWidget : .widget, isStatic: true)
        return UsageWidgetBody(S.snapshot, unit: unit, theme, size, context, swap: isLock ? nil : { $0 }).frame(width: box.width, height: box.height)
            .background {
                if isTinted { Color(hex: isLock ? 0x3C4A52 : 0x1C2A33) } else { UsageWidgetBackground(S.snapshot, unit: unit, theme, size, context) }
            }
            .clipShape(RoundedRectangle(cornerRadius: isLock ? 10 : 24, style: .continuous))
    }

    private func overview(_ scope: WidgetScope, _ size: WidgetSize) -> some View {
        let (box, isTinted) = (Self.box(size), look == .tinted)
        let now = isOld ? S.now.addingTimeInterval(80 * 60) : S.now
        let content = S.source(scope).content(at: now)
        let context = ThemeContext(size: box, scheme: scheme, now: now, rendering: isTinted ? .tintedWidget : .widget, isStatic: true)
        return OverviewWidgetBody(content, S.snapshot, unit: .tokens, theme, size, context, swap: { $0 }).frame(width: box.width, height: box.height)
            .background { if isTinted { Color(hex: 0x1C2A33) } else { OverviewWidgetBackground(content, theme, context) } }
            .clipShape(RoundedRectangle(cornerRadius: 24, style: .continuous))
    }

    static func box(_ size: WidgetSize) -> CGSize {
        switch size {
        case .small: .init(width: 158, height: 158)
        case .medium: .init(width: 338, height: 158)
        case .large: .init(width: 338, height: 354)
        case .circular: .init(width: 72, height: 72)
        case .rectangular: .init(width: 160, height: 72)
        case .inline: .init(width: 234, height: 26)
        }
    }
}

extension Sample {
    static func source(_ scope: WidgetScope) -> WidgetSource {
        var value = snapshot
        // A login with two quotas, and one whose every quota is hidden.
        value.cards.append(QuotaCard(id: "b2", provider: "kiro", readAt: read, windows: [
            window("s", .session, 48, resets: 154, of: session, out: 135), window("w", .weekly, 93, resets: 6300, of: week)]))
        value.cards.append(QuotaCard(id: "h", provider: "gemini", readAt: read, windows: [window("s", .session, 48, resets: 154, of: session)]))
        var source = WidgetSource(scope, shown: value)
        source.choice.hidden = ["h"]
        source.names = ["gone": "Claude D"]
        return source
    }
}

@MainActor func main() {
    let options = ThemeRenderer.Options()
    for theme in ThemeRegistry.all where options.only?.contains(theme.id.rawValue) ?? true {
        let id = theme.id.rawValue
        for (name, look) in [("light", Board.Look.light), ("dark", .dark), ("tinted", .tinted)] {
            ThemeRenderer.write(Board(theme: theme, look: look), "widgets-\(id)-\(name)", options)
        }
        ThemeRenderer.write(Board(theme: theme, look: .dark, isOld: true), "widgets-\(id)-old", options)
        ThemeRenderer.write(WatchBoard(theme: theme), "watch-\(id)", options)
        ThemeRenderer.write(LettersBoard(theme: theme), "letters-\(id)", options)
        ThemeRenderer.write(FiguresBoard(theme: theme), "figures-\(id)", options)
        ThemeRenderer.write(CirclesBoard(theme: theme), "circles-\(id)", options)
        ThemeRenderer.write(NamesBoard(theme: theme), "names-\(id)", options)
    }
}
main()
