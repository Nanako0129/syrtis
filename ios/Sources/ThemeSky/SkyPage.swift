import MobileCore
import SwiftUI

/// Heights the scene needs from the text laid over it.
enum SkySlot: Hashable { case header, statement, horizon }

struct SkySlots: PreferenceKey {
    static var defaultValue: [SkySlot: Anchor<CGPoint>] { [:] }
    static func reduce(value: inout [SkySlot: Anchor<CGPoint>], nextValue: () -> [SkySlot: Anchor<CGPoint>]) {
        value.merge(nextValue()) { $1 }
    }
}

extension View {
    /// Reports this view's bottom edge to the scene behind the page.
    func skySlot(_ slot: SkySlot) -> some View {
        // A plain preference would replace the ones set further inside.
        transformAnchorPreference(key: SkySlots.self, value: .bottomLeading) { $0[slot] = $1 }
    }

    /// Clear glass in the app, and its look in still images, where the system
    /// draws none.
    func skyGlass(_ context: ThemeContext, dark: Bool) -> some View {
        modifier(SkyGlass(isStatic: context.isStatic, dark: dark))
    }
}

private struct SkyGlass: ViewModifier {
    let isStatic: Bool
    let dark: Bool

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: 28, style: .continuous)
        if !isStatic, #available(iOS 26, macOS 26, *) {
            content.glassEffect(.regular, in: shape).environment(\.colorScheme, dark ? .dark : .light)
        } else {
            content
                .background(shape.fill(dark ? Color(hex: 0x14222E, opacity: 0.34) : .white.opacity(0.28)))
                .overlay(
                    shape.strokeBorder(
                        LinearGradient(
                            colors: dark
                                ? [.white.opacity(0.2), .white.opacity(0.09), .white.opacity(0.09)]
                                : [.white.opacity(0.7), .white.opacity(0.34), .white.opacity(0.34)],
                            startPoint: .top, endPoint: .bottom), lineWidth: 0.5)
                )
                .environment(\.colorScheme, dark ? .dark : .light)
        }
    }
}

/// A full page: the scene behind, and flat colour past both ends for when the
/// reader pulls the page beyond them. `scene` draws all but the bare sky.
struct SkyPage<Content: View, Backdrop: View>: View {
    let context: ThemeContext
    let mood: SkyMood
    /// What the sky stands for. A new one fades in over the last.
    let state: QuotaState
    @ViewBuilder let scene: (CGSize, _ horizon: CGFloat, [SkySlot: CGFloat]) -> Backdrop
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: 0, content: content)
            .padding(.bottom, context.insets.bottom)
            .frame(width: context.size.width, alignment: .topLeading)
            .frame(minHeight: context.size.height, alignment: .top)
            .backgroundPreferenceValue(SkySlots.self) { slots in
                GeometryReader { proxy in
                    let heights = slots.mapValues { proxy[$0].y }
                    if let horizon = heights[.horizon] {
                        let ground = Canvas { ctx, size in SkyPaint.ground(ctx, size, mood, horizon: horizon) }
                        ZStack(alignment: .topLeading) {
                            // Two half-faded skies would let the page show through.
                            ground
                            ZStack(alignment: .topLeading) {
                                ground
                                if mood.isOvercast {
                                    SkyClouds(
                                        mood: mood, sky: CGSize(width: proxy.size.width, height: horizon))
                                }
                                scene(proxy.size, horizon, heights)
                            }
                            .id([state.rawValue, mood.isDark ? "dark" : "light"]).transition(.opacity)
                            // The outgoing sky would otherwise drop behind the ground.
                            .zIndex(1)
                        }
                    }
                }
                .background(alignment: .top) { mood.sky.first.color().frame(height: 700).offset(y: -700) }
                .background(alignment: .bottom) { mood.sea.last.color().frame(height: 700).offset(y: 700) }
                .allowsHitTesting(false).accessibilityHidden(true)
            }
    }
}
