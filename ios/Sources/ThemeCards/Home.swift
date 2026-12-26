import MobileCore
import SwiftUI

struct CardsHome: View {
    let model: HomeModel
    let context: ThemeContext
    let palette: ThemePalette

    /// Cards sit wider than the text margin so the text inside them lines up
    /// near it.
    static let cardMargin: CGFloat = 16
    private let gap: CGFloat = 12
    private let rowHeight: CGFloat = 44
    /// The strip of card edges: its limits, and what everything on a page
    /// with one line in the status row takes besides it.
    private let edgeRange: ClosedRange<CGFloat> = 96...290

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HomeHeader(model, context, palette).frame(minHeight: 36).padding(.horizontal, ThemeContext.margin)
            zoomingHero.padding(.top, gap).padding(.horizontal, Self.cardMargin)
            if !model.others.isEmpty {
                OtherCards(readings: model.others, context: context, palette: palette)
                    .padding(.top, gap).padding(.horizontal, Self.cardMargin)
            }
            HomeFooter(model, context, palette).padding(.horizontal, ThemeContext.margin)
                .padding(.top, context.prefersList ? 14 : 0)
        }
        .padding(.top, context.insets.top).padding(.bottom, context.insets.bottom)
        .frame(width: context.size.width, alignment: .topLeading)
        .frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }

    private var figureSize: CGFloat {
        let isRoomy = model.others.count <= 2 && model.hero?.remaining != nil
        return context.scaled(isRoomy ? 120 : 96)
    }

    private var extraLines: CGFloat {
        model.state == .stale && (model.hero?.resetsAt).map({ $0 > model.clock }) == true ? 19 : 0
    }

    /// The deck takes the height the page has left, so few windows make a tall
    /// deck and not an empty page.
    private var edges: CGFloat {
        guard !context.prefersList else { return edgeRange.lowerBound }
        let face = 128 + figureSize * Figure.height(model.actual) + extraLines
        let taken = context.insets.top + context.insets.bottom + 36 + face + gap * 2 + 44
            + CGFloat(model.others.count) * rowHeight
        return min(max(context.size.height - taken, edgeRange.lowerBound), edgeRange.upperBound)
    }

    @ViewBuilder private var zoomingHero: some View {
        if let reading = model.actual { hero.zoomSource(reading, context) } else { hero }
    }

    private var hero: some View {
        Button { if let hero = model.actual { context.actions.openCard(hero) } } label: {
            VStack(alignment: .leading, spacing: 0) {
                if let reading = model.hero {
                    Text(Copy.remainingLabel(reading, now: model.now)).font(context.font(13))
                        .foregroundStyle(palette.secondary)
                    Figure(reading: reading, size: figureSize, color: figureColor)
                        .padding(.leading, -figureSize * 0.03).padding(.top, 10)
                }
                Statement(
                    state: model.state, hero: model.actual, source: model.sourceName, now: model.clock,
                    context: context, palette: palette, sizes: [21, 19, 17]
                )
                .padding(.top, 18)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 22).padding(.top, 20).padding(.bottom, 20)
            .padding(.top, edges)
            .background {
                Deck(
                    level: model.hero?.remaining, edges: edges,
                    style: .app(DeckTone(model.state), context.scheme), reveal: context.motion.reveal,
                    edgeComesLast: DeckTone(model.state) == .critical)
            }
            .contentShape(Rectangle()).looksAhead(model.actual, now: model.clock, context)
        }
        .buttonStyle(.plain)
        // Not `disabled`, which would also fade the words.
        .allowsHitTesting(model.hero != nil)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(model.hero == nil ? [] : .isButton)
    }

    private var figureColor: Color {
        model.state == .stale || model.state == .reset ? palette.secondary : palette.ink
    }
}

/// Every other window, one card each.
struct OtherCards: View {
    let readings: [WindowReading]
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        CardStack(items: readings, palette: palette) { reading in
            Button { context.actions.openCard(reading) } label: {
                row(reading).frame(maxWidth: .infinity, minHeight: 44).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .zoomSource(reading, context)
            .windowMenu(reading, context)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(
                ([Copy.title(reading), reading.account].compactMap(\.self) + [
                    "\(Copy.percent(reading)) \(Copy.remainingLabel(reading, now: context.now))"
                ]).joined(separator: ", "))
            .accessibilityAddTraits(.isButton)
        }
    }

    private func row(_ reading: WindowReading) -> some View {
        HStack(spacing: 10) {
            ProviderIcon(reading.provider, size: 20, edge: palette.iconEdge)
                .grayscale(reading.isStale ? 1 : 0)
            name(reading)
            Spacer(minLength: 8)
            Text(Copy.percent(reading)).font(context.font(17)).monospacedDigit()
                .foregroundStyle(reading.isStale || reading.hasReset ? palette.secondary : palette.ink)
        }
        .padding(.vertical, context.prefersList ? 8 : 0)
    }

    private func name(_ reading: WindowReading) -> some View {
        let layout = context.prefersList
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 1))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 7))
        return layout {
            Text(Copy.providerShort(reading.provider)).font(context.font(15))
                .foregroundStyle(palette.ink).layoutPriority(1)
            Text(
                ([Copy.windowOrReset(reading)] + [reading.account].compactMap(\.self))
                    .joined(separator: " · ")
            )
            .font(context.font(13)).foregroundStyle(palette.secondary)
        }
        .lineLimit(1)
    }
}
