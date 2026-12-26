import MobileCore
import MobileWatch
import SwiftUI

/// The Watch app and its complications as they ship, at the size of a 42 mm case:
/// 187 by 223 points. The frame, the clock and the title are the system's.
struct WatchBoard: View {
    static let size = CGSize(width: 1160, height: 470)
    let theme: any MobileTheme
    typealias S = Sample
    private var look: WatchLook { WatchLook(theme, isStatic: true) }

    var body: some View {
        let home = HomeModel(S.snapshot, now: S.now, focus: S.id("a", "s"))
        let ink = theme.palette(.dark).ink
        let first = S.source(.login("a")).content(at: S.now)
        VStack(alignment: .leading, spacing: 26) {
            HStack(spacing: 22) {
                Screen("", theme, inset: 0, isWhole: true) { WatchHome(first.home.hero!, next: S.source(.login("c")).content(at: S.now).home.hero, now: S.now, look) }
                Screen("", theme, inset: 0, isWhole: true) { WatchUsage(S.snapshot, now: S.now, look) }
                Screen(Copy.quotasShown, theme, inset: 5) {
                    VStack(spacing: 5) {
                        ForEach(S.source(.automatic).content(at: S.now).readings.prefix(4)) { reading in
                            WatchRow(reading, now: S.now, look).padding(.horizontal, 10).frame(height: 44)
                                .background(.white.opacity(0.11), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                        }
                    }
                    .frame(maxHeight: .infinity, alignment: .top).clipped()
                }
                Screen("Claude A", theme, isBack: true, inset: 0) { WatchAhead(home, look, ahead: .constant(nil), top: 62) }
                Screen("Claude A", theme, isBack: true, inset: 0) { WatchAhead(home, look, ahead: .constant(0.52), top: 62) }
            }
            HStack(alignment: .top, spacing: 20) {
                Text(Copy.themeName(theme.id)).font(.system(size: 34, weight: .light)).foregroundStyle(ink).frame(width: 110, alignment: .leading)
                ForEach(["a", "b", "c"], id: \.self) { card in circle(card) }
                VStack(alignment: .leading, spacing: 12) {
                    HStack(spacing: 16) {
                        slab { WatchCard(S.source(.picked([S.id("a", "s")])).content(at: S.now), theme, $0) }
                        slab { WatchCard(S.source(.logins(provider: "claude")).content(at: S.now), theme, $0) }
                        slab { UsageWidgetBody(S.snapshot, unit: .tokens, theme, .rectangular, $0) }
                    }
                }
            }
        }
        .padding(26).frame(width: Self.size.width, height: Self.size.height, alignment: .topLeading)
        .background(Color(hex: 0x24282C)).environment(\.colorScheme, .dark).foregroundStyle(.white)
    }

    private func circle(_ card: String) -> some View {
        let size = CGSize(width: 42, height: 42)
        let context = ThemeContext(size: size, scheme: .dark, now: S.now, rendering: .widget, isStatic: true)
        return WatchCircle(S.source(.login(card)).content(at: S.now), theme, context).frame(width: 42, height: 42)
            .background(Circle().fill(Color(white: 0.12))).scaleEffect(1.4).frame(width: 60, height: 60)
    }
    private func slab(@ViewBuilder _ content: (ThemeContext) -> some View) -> some View {
        let size = CGSize(width: 164, height: 66)
        return content(ThemeContext(size: size, scheme: .dark, now: S.now, rendering: .widget, isStatic: true))
            .frame(width: size.width, height: size.height).frame(width: 176, height: 72.5)
            .background(theme.palette(.dark).surface, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
    }
}

struct Screen<Content: View>: View {
    let title: String
    let theme: any MobileTheme
    var isBack = false
    var inset: CGFloat = 14
    /// The page draws below the clock too.
    var isWhole = false
    let content: Content
    init(_ title: String, _ theme: any MobileTheme, isBack: Bool = false, inset: CGFloat = 14, isWhole: Bool = false, @ViewBuilder content: () -> Content) {
        self.title = title
        self.theme = theme
        self.isBack = isBack
        self.inset = inset
        self.isWhole = isWhole
        self.content = content()
    }
    var body: some View {
        // As the simulator of watchOS 27 shows it: the title under the clock.
        ZStack(alignment: .top) {
            content.padding(.horizontal, inset).padding(.top, isWhole ? 0 : 62).padding(.bottom, isWhole || isBack ? 0 : 20)
            VStack(alignment: isBack ? .center : .trailing, spacing: 1) {
                Text("15:20").font(.system(size: 15, weight: .medium))
                Text(title).font(.system(size: 15)).foregroundStyle(.secondary)
            }
            .padding(.top, 20).padding(.trailing, isBack ? 0 : 15).frame(maxWidth: .infinity, alignment: isBack ? .center : .trailing)
            if isBack {
                HStack {
                    Circle().fill(.white.opacity(0.14)).overlay { Image(systemName: "chevron.left") }.frame(width: 32, height: 32)
                    Spacer()
                    Circle().fill(theme.palette(.dark).accent).overlay { Image(systemName: "forward.end.fill").foregroundStyle(.black) }.frame(width: 32, height: 32)
                }
                .font(.system(size: 14, weight: .semibold)).padding(.horizontal, 15).padding(.top, 14)
            }
        }
        .frame(width: 187, height: 223).background(.black).clipShape(RoundedRectangle(cornerRadius: 42, style: .continuous))
        .padding(7).background(Color(hex: 0x0A0A0B), in: RoundedRectangle(cornerRadius: 49, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 49, style: .continuous).strokeBorder(Color(white: 0.35), lineWidth: 1.5))
    }
}
