import MobileCore
import SwiftUI

struct CardsDetail: View {
    let model: DetailModel
    let context: ThemeContext
    let palette: ThemePalette

    private let plotHeight: CGFloat = 190

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            sentence.padding(.horizontal, ThemeContext.margin).padding(.top, 14)
            chart.contentShape(Rectangle()).looksAhead(model.present, now: model.clock, context)
                .padding(.horizontal, CardsHome.cardMargin).padding(.top, 26)
            if !model.others.isEmpty {
                CardStack(items: model.others, palette: palette, minRow: 64, radius: 22) { row($0) }
                    .padding(.horizontal, CardsHome.cardMargin).padding(.top, 20)
            }
            DetailControls(model, context, palette)
                .padding(.horizontal, CardsHome.cardMargin + 21).padding(.top, 14)
            if showsEstimate {
                Text(Copy.estimateNote).font(context.font(12)).foregroundStyle(palette.secondary)
                    .padding(.horizontal, CardsHome.cardMargin + 21).padding(.top, 10)
            }
        }
        .padding(.top, context.insets.top).padding(.bottom, context.insets.bottom + 8)
        .frame(width: context.size.width, alignment: .topLeading)
        .frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }

    private var burn: Burn? { Burn(model.present, now: model.clock) }
    private var showsEstimate: Bool { (burn?.ahead != nil || model.present.runsOutAt != nil) && model.present == model.actual }

    private var sentence: some View {
        VStack(alignment: .leading, spacing: 6) {
            Statement(
                state: model.state, hero: model.actual, source: model.sourceName, now: model.clock,
                context: context, palette: palette, sizes: [32, 27, 22, 18], weight: .light)
            let (gap, pace) = (Copy.gap(model.actual), Copy.pace(model.actual))
            if gap != nil || pace != nil {
                let lines = Group {
                    if let gap { TermText(gap, .gap, color: palette.secondary, context) }
                    if let pace { TermText(pace, .pace, color: palette.secondary, context) }
                }
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 14) { lines }
                    VStack(alignment: .leading, spacing: 2) { lines }
                }
            }
        }
    }

    @ViewBuilder private var chart: some View {
        if let burn {
            BurnChart(
                burn: burn, reading: model.hero, isUrgent: model.state.isUrgent, now: model.clock, height: plotHeight,
                context: context, palette: palette,
                style: .app(DeckTone(model.state), context.scheme))
        } else {
            // No window to draw along: the same deck as the home screen.
            VStack(alignment: .leading, spacing: 10) {
                Text(Copy.remainingLabel(model.hero, now: model.clock)).font(context.font(13))
                    .foregroundStyle(palette.secondary)
                Figure(reading: model.hero, size: context.scaled(56), color: palette.ink)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(22).padding(.top, 104)
            .background {
                Deck(
                    level: model.hero.remaining, edges: 104,
                    style: .app(DeckTone(model.state), context.scheme), reveal: context.motion.reveal,
                    edgeComesLast: DeckTone(model.state) == .critical)
            }
        }
    }

    private func notes(_ reading: WindowReading) -> [String] {
        if reading.hasReset { return [Copy.windowOrReset(reading)] }
        let lines = context.prefersList
            ? [Copy.pace(reading), Copy.resetLine(reading, now: model.clock)]
            : [Copy.paceAndReset(reading, now: model.clock)]
        return lines.compactMap(\.self).filter { !$0.isEmpty }
    }

    private func row(_ reading: WindowReading) -> some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(Copy.window(reading)).font(context.font(17)).foregroundStyle(palette.ink)
                ForEach(notes(reading), id: \.self) {
                    Text($0).font(context.font(13)).foregroundStyle(palette.secondary)
                }
            }
            Spacer(minLength: 0)
            Figure(
                reading: reading, size: context.scaled(24),
                color: reading.isStale || reading.hasReset ? palette.secondary : palette.ink,
                signScale: 0.8)
        }
        .padding(.vertical, 9)
        .accessibilityElement(children: .combine)
    }
}
