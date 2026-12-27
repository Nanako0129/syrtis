import MobileCore
import SwiftUI

/// Gives a theme's screen the whole display to draw on, and scrolls it.
///
/// `banner` sits between the status bar and the screen's own text, and
/// `footnote` just above the bottom bar. Both widen the insets the screen is
/// told about, so neither can cover what the theme draws. `moves` is whatever
/// makes something on the page move when it changes.
struct Page<Banner: View, Content: View>: View {
    private let palette: ThemePalette
    private let now: Date
    private let actions: ThemeActions
    private let bannerHeight: CGFloat
    private let footnote: String?
    private let revealDelay: Duration
    private let moves: AnyHashable
    private let name: String?
    private let banner: Banner
    private let content: (ThemeContext) -> Content
    @Environment(\.colorScheme) private var scheme
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var phase
    @Environment(\.zoomSpace) private var zoom
    @Environment(\.isCoveredByPush) private var isCovered
    @State private var isRevealed = false
    @State private var isVisible = false
    @State private var savesPower = ProcessInfo.processInfo.isLowPowerModeEnabled
    /// Between the end of a page and the floating tab bar. The bar stays on
    /// pushed pages too: hiding it there made the page under it lay itself out
    /// again when the bar came back.
    private static var tabGap: CGFloat { 10 }

    init(
        _ palette: ThemePalette, now: Date, actions: ThemeActions = .init(),
        bannerHeight: CGFloat = 0, footnote: String? = nil, revealDelay: Duration = .milliseconds(40),
        moves: AnyHashable = 0, name: String? = nil,
        @ViewBuilder banner: () -> Banner,
        @ViewBuilder content: @escaping (ThemeContext) -> Content
    ) {
        self.palette = palette
        self.now = now
        self.actions = actions
        self.bannerHeight = bannerHeight
        self.footnote = footnote
        self.revealDelay = revealDelay
        self.moves = moves
        self.name = name
        self.banner = banner()
        self.content = content
    }

    var body: some View {
        GeometryReader { proxy in
            let safe = proxy.safeAreaInsets
            let scale = typeSize.typeScale
            let footnoteHeight = footnote == nil ? 0 : 24 * scale
            let context = ThemeContext(
                size: CGSize(
                    width: proxy.size.width + safe.leading + safe.trailing,
                    height: proxy.size.height + safe.top + safe.bottom),
                insets: EdgeInsets(
                    top: safe.top + bannerHeight * scale, leading: safe.leading,
                    bottom: safe.bottom + footnoteHeight + Self.tabGap, trailing: safe.trailing),
                scheme: scheme, now: now, typeScale: scale, actions: actions,
                motion: Motion(
                    reveal: isRevealed || reduceMotion ? 1 : 0,
                    // Still as soon as another page starts to cover it.
                    drifts: isVisible && !isCovered && phase == .active && !reduceMotion && !savesPower, zoom: zoom))
            ScrollView {
                content(context)
                    .frame(width: context.size.width)
                    .frame(minHeight: context.size.height, alignment: .top)
                    .overlay(alignment: .top) {
                        banner.font(context.font(12)).foregroundStyle(palette.ink)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .frame(height: bannerHeight * scale)
                            .padding(.horizontal, ThemeContext.margin).padding(.top, safe.top)
                    }
                    .overlay(alignment: .bottom) {
                        if let footnote {
                            Text(footnote).font(context.font(12)).foregroundStyle(palette.ink)
                                .lineLimit(1).minimumScaleFactor(0.7)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .frame(height: footnoteHeight)
                                .padding(.horizontal, ThemeContext.margin).padding(.bottom, safe.bottom + Self.tabGap)
                        }
                    }
                    // Reaches under the bars while the scroll view keeps its safe
                    // area, which places the refresh control, the indicators and
                    // the blur that keeps the status bar readable.
                    .padding(.top, -safe.top).padding(.bottom, -safe.bottom)
            }
            .scrollEdgeEffectStyle(.soft, for: .top)
            // Its blur reaches above the tab bar, onto the last line of a page
            // that fits the screen. The bar's glass is enough for longer ones.
            .scrollEdgeEffectHidden(true, for: .bottom)
        }
        .overlay(alignment: .topLeading) {
            if !reduceMotion, !savesPower {
                FullRate(trigger: isRevealed, seconds: 1.2)
                FullRate(trigger: moves, name: name)
            }
        }
        // Shows when the page is pulled past either end.
        .background { palette.background.ignoresSafeArea() }
        .onAppear { isVisible = true }
        .onDisappear {
            isVisible = false
            // Drawn in again on the next visit, but not on the way back from a
            // page opened on top of this one.
            if !isCovered { isRevealed = false }
        }
        // The page is built only once its size is known, which can be after
        // `onAppear`. Started there, the animation sometimes found nothing on
        // screen to move, and the page appeared finished. A page that zooms in
        // waits longer: drawing itself during the zoom cost both of them frames.
        .task(id: isVisible) {
            guard isVisible, !isRevealed else { return }
            do { try await Task.sleep(for: revealDelay) } catch { return }
            #if DEBUG
                let run = FrameLog.start()
            #endif
            withAnimation(reduceMotion ? nil : .reveal) { isRevealed = true }
            #if DEBUG
                try? await Task.sleep(for: .seconds(1))
                FrameLog.finish("reveal", run)
            #endif
        }
        .onReceive(NotificationCenter.default.publisher(for: .NSProcessInfoPowerStateDidChange).receive(on: RunLoop.main)) { _ in
            savesPower = ProcessInfo.processInfo.isLowPowerModeEnabled
        }
        // Everything a new reading moves goes still at once.
        .transaction { if reduceMotion { $0.animation = nil } }
    }
}

extension Page where Banner == EmptyView {
    init(
        _ palette: ThemePalette, now: Date, actions: ThemeActions = .init(),
        footnote: String? = nil, moves: AnyHashable = 0,
        name: String? = nil, @ViewBuilder content: @escaping (ThemeContext) -> Content
    ) {
        self.init(
            palette, now: now, actions: actions, footnote: footnote, moves: moves, name: name,
            banner: { EmptyView() }, content: content)
    }
}

extension EnvironmentValues {
    /// Where a stack's zoom into a quota's details is matched.
    @Entry var zoomSpace: Namespace.ID?
    /// Whether a stack shows another page on top of its first one.
    @Entry var isCoveredByPush = false
}

/// One quiet line at the top of a tab: that its figures are made up, or why
/// they may not be the whole story.
struct PageLabel: View {
    let text: String?
    static func height(_ text: String?) -> CGFloat { text == nil ? 0 : 18 }
    var body: some View {
        if let text { Text(text).lineLimit(1).minimumScaleFactor(0.7) }
    }
}

extension DynamicTypeSize {
    /// The system body size over its default of 17 points. It stops at 2:
    /// beyond that a line holds only a few words, and the layouts are drawn up
    /// to accessibility1.
    var typeScale: CGFloat {
        switch self {
        case .xSmall: 0.88
        case .small: 0.92
        case .medium: 0.96
        case .large: 1
        case .xLarge: 1.12
        case .xxLarge: 1.24
        case .xxxLarge: 1.35
        case .accessibility1: 1.65
        case .accessibility2: 1.9
        default: 2
        }
    }
}
