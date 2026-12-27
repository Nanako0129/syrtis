import MobileCore
import SwiftUI

/// Colours for one widget surface. Where the system recolours a widget only
/// opacity is left, so everything there is white on its own strength.
struct WidgetLook {
    let context: ThemeContext
    let palette: ThemePalette
    let isTinted: Bool

    @MainActor init(_ context: ThemeContext) {
        self.context = context
        palette = .cards(context.scheme)
        isTinted = context.rendering == .tintedWidget
    }

    var ink: Color { isTinted ? .white : palette.ink }
    var secondary: Color { isTinted ? .white.opacity(0.72) : palette.secondary }
    var hairline: Color { isTinted ? .white.opacity(0.28) : palette.hairline }
    func headline(_ state: QuotaState) -> Color { isTinted ? .white : palette.headline(state) }
    func deck(_ tone: DeckTone) -> DeckStyle { isTinted ? .tinted : .app(tone, context.scheme) }
    func font(_ size: CGFloat) -> Font { .system(size: size) }
}

/// "Runs out about 17:35", with a sign when urgent so colour is not the only
/// thing that says so.
private struct Headline: View {
    let model: HomeModel
    let look: WidgetLook
    /// Largest first; the first that fits on one line is used.
    let sizes: [CGFloat]
    /// False where the sign stands elsewhere.
    var hasSign = true
    /// Breaks into two lines where one would cut the time off.
    var wraps = false
    /// A Live Activity past its last update only knows that the reading is old,
    /// not that the computer is off.
    var isActivity = false

    var body: some View {
        ViewThatFits(in: .horizontal) {
            ForEach(sizes, id: \.self) { line($0).lineLimit(1) }
            line(sizes.last ?? 12).lineLimit(wraps ? 2 : 1)
                .fixedSize(horizontal: false, vertical: true)
        }
        .foregroundStyle(look.headline(model.state)).minimumScaleFactor(0.8)
    }

    private func line(_ size: CGFloat) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: size * 0.25) {
            if hasSign, model.state.isUrgent {
                Image(systemName: "exclamationmark.triangle").font(look.font(size * 0.75))
                    .accessibilityHidden(true)
            }
            Text(sentence).font(look.font(size))
        }
    }

    private var sentence: String {
        isActivity && model.state == .stale
            ? Copy.noNewerReading
            : Copy.headline(model.state, model.hero, source: model.sourceName, now: model.clock)
    }
}

/// The deck with its figure on the face, as small as a widget needs.
private struct FigureDeck: View {
    let model: HomeModel
    let look: WidgetLook
    var edges: CGFloat
    var step: Double
    /// Says whose window it is, where no title beside the deck does.
    var namesWindow = false

    var body: some View {
        VStack(spacing: 6) {
            if let hero = model.hero {
                HStack(spacing: 4) {
                    if namesWindow {
                        ProviderIcon(hero.provider, size: 13).grayscale(hero.isStale ? 1 : 0)
                    }
                    WholeName([namesWindow ? Copy.windowOrReset(hero) : Copy.remainingLabel(hero, now: model.clock)], 11) { look.font($0) }
                        .foregroundStyle(look.secondary)
                }
                Figure(reading: hero, size: 30, color: look.ink, signScale: 0.58)
            }
        }
        .padding(.horizontal, 8)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .padding(.top, edges)
        .background {
            Deck(
                level: model.hero?.remaining, edges: edges, step: step, radius: 16, inset: 10,
                style: look.deck(DeckTone(model.state)))
        }
    }
}

struct SmallWidget: View {
    let model: HomeModel
    let look: WidgetLook

    var body: some View {
        let edges: CGFloat = 46
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .center, spacing: 3) {
                Figure(reading: model.hero, size: 35, color: look.ink, signScale: 0.55)
                if model.hero?.remaining != nil {
                    // "100%" leaves no room for the word in some languages.
                    ViewThatFits(in: .horizontal) {
                        Text(Copy.left).font(look.font(11)).foregroundStyle(look.secondary)
                            .fixedSize().padding(.top, 12)
                        Color.clear.frame(width: 0, height: 0)
                    }
                }
                Spacer(minLength: 0)
                if model.state.isUrgent {
                    // Beside the sentence it would push the time out.
                    Image(systemName: "exclamationmark.triangle").font(look.font(14))
                        .foregroundStyle(look.headline(model.state)).accessibilityHidden(true)
                }
                if let hero = model.hero {
                    LoginIcon(hero, size: 18, edge: look.hairline, color: look.ink)
                }
            }
            Spacer(minLength: 0).frame(minHeight: 6, maxHeight: 10)
            Headline(model: model, look: look, sizes: [15, 13.5, 12], hasSign: false, wraps: true)
            if let hero = model.hero {
                Text(look.context.readingNote(hero.readAt)).font(look.font(11)).foregroundStyle(look.secondary)
                    .lineLimit(1).padding(.top, 3)
            }
        }
        .padding(.horizontal, 12).padding(.top, 14).padding(.bottom, 8)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .padding(.top, edges)
        .background {
            Deck(
                level: model.hero?.remaining, edges: edges, step: 8, radius: 18, inset: 10,
                style: look.deck(DeckTone(model.state)), bleeds: true)
        }
        .padding(.horizontal, 8).padding(.top, 10)
        .clipped()
        .accessibilityElement(children: .combine)
    }
}

struct MediumWidget: View {
    let model: HomeModel
    let look: WidgetLook

    private static let row: CGFloat = 29
    /// Wide enough for a sentence that names a weekday.
    private static let column: CGFloat = 122

    var body: some View {
        if model.others.count < 2 {
            HStack(spacing: 18) {
                FigureDeck(model: model, look: look, edges: 50, step: 8).frame(width: 118)
                VStack(alignment: .leading, spacing: 4) {
                    if let hero = model.hero { WidgetTitle(reading: hero, look: look) }
                    Spacer(minLength: 0)
                    summary
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .padding(16)
        } else {
            HStack(spacing: 0) {
                VStack(alignment: .leading, spacing: 0) {
                    deck
                    Headline(model: model, look: look, sizes: [13, 12, 11], wraps: true).padding(.top, 9)
                }
                .frame(width: Self.column).padding(.leading, 14).padding(.vertical, 12)
                VStack(spacing: 0) {
                    if let hero = model.hero {
                        Text(look.context.readingNote(hero.readAt)).font(look.font(11)).foregroundStyle(look.secondary)
                            .frame(maxWidth: .infinity, alignment: .trailing).padding(.trailing, 16)
                    }
                    Spacer(minLength: 0)
                    ForEach(model.others.prefix(4)) { reading in
                        row(reading).padding(.leading, 11).padding(.trailing, 16)
                            .background { card(isLast: reading.id == model.others.prefix(4).last?.id) }
                    }
                }
                .padding(.leading, 10).padding(.top, 14)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity).clipped()
        }
    }

    /// Runs off the right and bottom of the widget.
    private func card(isLast: Bool) -> some View {
        UnevenRoundedRectangle(topLeadingRadius: 13, style: .circular)
            .fill(look.isTinted ? .clear : look.palette.surface)
            .stroke(look.hairline, lineWidth: 0.9)
            .padding(.trailing, -4).padding(.bottom, isLast ? -4 : -14)
    }

    private var deck: some View {
        FigureDeck(model: model, look: look, edges: 39, step: 8, namesWindow: true)
    }

    @ViewBuilder private var summary: some View {
        Headline(model: model, look: look, sizes: [20, 17, 15])
        if let line = Copy.resetLine(model.hero, now: model.clock) {
            Text(line).font(look.font(15)).foregroundStyle(look.ink)
        }
        // A summary that is only a time would repeat the line under it.
        if model.othersSummary == .allLast, let line = Copy.others(model.othersSummary, now: model.now) {
            Text(line).font(look.font(12)).foregroundStyle(look.secondary)
        }
        if let hero = model.hero {
            Text(look.context.readingNote(hero.readAt)).font(look.font(11)).foregroundStyle(look.secondary)
                .padding(.top, 4)
        }
    }

    private func row(_ reading: WindowReading) -> some View {
        HStack(spacing: 7) {
            ProviderIcon(reading.provider, size: 16, edge: look.hairline)
                .grayscale(reading.isStale ? 1 : 0)
            // The mark before it says whose it is, so the name goes before the
            // window is cut.
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 7) {
                    Text(Copy.providerShort(reading.provider)).font(look.font(13)).foregroundStyle(look.ink)
                    Text(Copy.windowOrReset(reading)).font(look.font(11)).foregroundStyle(look.secondary)
                }
                Text(Copy.windowOrReset(reading)).font(look.font(13)).foregroundStyle(look.ink)
                Text(Copy.windowOrReset(reading)).font(look.font(11)).foregroundStyle(look.ink)
            }
            Spacer(minLength: 0)
            Text(Copy.percent(reading)).font(look.font(14)).monospacedDigit().foregroundStyle(look.ink)
                .layoutPriority(1)
        }
        .lineLimit(1).frame(height: Self.row)
        .accessibilityElement(children: .combine)
    }
}

/// The provider's mark and "Claude Code Session".
private struct WidgetTitle: View {
    let reading: WindowReading
    let look: WidgetLook
    var body: some View {
        HStack(spacing: 8) {
            ProviderIcon(reading.provider, size: 20, edge: look.hairline)
                .grayscale(reading.isStale ? 1 : 0)
            WholeName([Copy.title(reading), Copy.who(reading) + " " + Copy.windowName(reading), Copy.window(reading)], 13) { look.font($0) }
                .foregroundStyle(look.ink)
        }
    }
}

struct ActivityBanner: View {
    let model: HomeModel
    let look: WidgetLook

    var body: some View {
        HStack(spacing: 16) {
            VStack(alignment: .leading, spacing: 0) {
                if let hero = model.hero { WidgetTitle(reading: hero, look: look) }
                Spacer(minLength: 0)
                Headline(model: model, look: look, sizes: [22, 20, 18, 16], isActivity: true)
                if let line = Copy.resetLine(model.hero, now: model.clock) {
                    Text(line).font(look.font(17)).foregroundStyle(look.ink).padding(.top, 2)
                }
                Spacer(minLength: 0)
                if let hero = model.hero {
                    Text(look.context.readingNote(hero.readAt)).font(look.font(11)).foregroundStyle(look.secondary)
                }
            }
            .lineLimit(1).frame(maxWidth: .infinity, alignment: .leading)
            FigureDeck(model: model, look: look, edges: 58, step: 6).frame(width: 120)
        }
        .padding(18)
        .accessibilityElement(children: .combine)
    }
}

// MARK: Lock Screen

struct CircularAccessory: View {
    let reading: WindowReading
    let look: WidgetLook

    var body: some View {
        GeometryReader { proxy in
            // Kept inside the circle the system may clip to.
            let side = min(proxy.size.width, proxy.size.height)
            let edges = side * 0.27
            Text(Copy.percent(reading)).font(.system(size: side * 0.21, weight: .medium)).monospacedDigit()
                .minimumScaleFactor(0.7).lineLimit(1).foregroundStyle(look.ink)
                .frame(width: side * 0.72, height: side * 0.34)
                .padding(.top, edges)
                .background {
                    Deck(
                        level: reading.remaining, edges: edges, step: 14, radius: side * 0.11,
                        inset: side * 0.08, style: look.deck(DeckTone(reading)))
                }
                .frame(width: proxy.size.width, height: proxy.size.height)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(Copy.title(reading)) \(Copy.percent(reading))\(look.context.spokenSample)")
    }
}

struct RectangularAccessory: View {
    let reading: WindowReading
    let look: WidgetLook

    var body: some View {
        HStack(spacing: 10) {
            Deck(
                level: reading.remaining, edges: 36, step: 9, radius: 8, inset: 6,
                style: look.deck(DeckTone(reading))
            )
            .frame(width: 50, height: 54)
            VStack(alignment: .leading, spacing: 1) {
                HStack(alignment: .firstTextBaseline, spacing: 4) {
                    Text(Copy.percent(reading)).font(look.font(20)).monospacedDigit()
                    if DeckTone(reading) == .critical {
                        Image(systemName: "exclamationmark.triangle").font(look.font(13))
                    }
                }
                .foregroundStyle(look.ink)
                Text(Copy.providerShort(reading.provider) + " " + Copy.windowOrReset(reading))
                    .font(look.font(12)).foregroundStyle(look.ink)
                Text(look.context.readingNote(reading.readAt)).font(look.font(11)).foregroundStyle(look.secondary)
            }
            .lineLimit(1).minimumScaleFactor(0.8)
            Spacer(minLength: 0)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(Copy.title(reading)) \(Copy.percent(reading))\(look.context.spokenSample)")
    }
}
