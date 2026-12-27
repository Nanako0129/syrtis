import MobileCore
import SwiftUI

struct HoursDetail: View {
    let model: DetailModel
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        FillPage(minHeight: context.size.height) {
            HoursStatus(
                state: model.state, hero: model.actual, source: model.sourceName, now: model.clock, pace: Copy.pace(model.actual),
                context: context, palette: palette
            )
            .pageRow(top: context.insets.top + 9)
            HoursGlass(model: model, context: context, palette: palette)
                .contentShape(Rectangle()).looksAhead(
                    model.present, now: model.clock, context, by: .down(share: 0.4))
                .padding(.top, 20)
                .fillsPage(300...440)
            DetailWindows(model, context, palette).pageRow(top: 14)
            DetailControls(model, context, palette).pageRow(top: 14)
            VStack {
                if model.actual.runsOutAt != nil, model.present == model.actual {
                    Text(Copy.estimateNote).font(context.font(12)).foregroundStyle(palette.secondary)
                }
            }
            .pageRow(top: 8).padding(.bottom, max(8, context.insets.bottom - 8))
        }
        .background(palette.background)
    }
}

/// The window from its start to just after its reset: what is spent above the
/// reading, what is left below it.
struct HoursGlass: View {
    let model: DetailModel
    let context: ThemeContext
    let palette: ThemePalette

    private static let pitch: CGFloat = 5
    private static let headroom: CGFloat = 10

    var body: some View {
        Tween(context.motion.reveal, model.present.remaining ?? 0) { reveal, left in
            Canvas { canvas, size in draw(canvas, size, reveal: reveal, remaining: left) }
        }
        .accessibilityElement()
        .accessibilityLabel(
            [
                "\(Copy.percent(model.hero)) \(Copy.remainingLabel(model.hero, now: model.clock))",
                Flow(model.present, now: model.clock).gapText(),
            ].compactMap(\.self).joined(separator: ", "))
    }

    private func draw(_ canvas: GraphicsContext, _ size: CGSize, reveal: Double, remaining: Double) {
        let (hero, now) = (model.present, model.clock)
        let flow = Flow(hero, now: now, remaining: remaining)
        let from = hero.hasReset ? hero.resetsAt ?? now : hero.startsAt ?? flow.anchor
        let bottom = size.height - 1
        let span = Span(from: min(from, now), [hero], now: now, tail: 0.13)

        let color = model.state.isUrgent ? palette.critical : model.state == .stale ? palette.secondary : palette.ink
        let figure = canvas.resolve(
            Text(Copy.percent(model.hero)).font(context.font(44, .light)).tracking(-1.6).foregroundStyle(color))
        let caption = canvas.resolve(
            Text(Copy.remainingLabel(model.hero, now: model.clock)).font(context.font(12)).foregroundStyle(palette.secondary))
        let (big, small) = (figure.measure(in: size), caption.measure(in: size))
        let right = size.width - ThemeContext.margin

        let left = ThemeContext.margin + 68 * max(1, context.typeScale)
        var strand = Strand(
            flow: flow, span: span, ink: HoursInk(context), isUrgent: model.state.isUrgent,
            from: Self.headroom, to: bottom, center: 0, full: 0, pitch: Self.pitch, reveal: reveal)

        // The figure stands beside its own line, so the lines are as wide as
        // they can be without the ones above that line reaching it.
        let place = min(max(strand.position(flow.anchor), big.height * 0.4), bottom - big.height / 2 - small.height)
        let top = strand.span.start.addingTimeInterval(
            Double((place - big.height / 2 - strand.from) / (strand.to - strand.from)) * span.length)
        let widest = flow.at(max(top, span.start))?.share ?? 1
        let room = right - max(big.width, small.width) - 12 - left
        // The run-out line and the new period are full width, so neither may start beside the figure.
        let below = (flow.end.map(strand.position) ?? .infinity) < place + big.height / 2 + small.height
        strand.full = min(236, right - left, 2 * room / (1 + (below ? 1 : widest)))
        strand.center = left + strand.full / 2
        strand.draw(canvas)
        if model.hero.projectedAt != nil {
            let words = max(big.width, small.width)
            strand.drawCursor(
                canvas, at: model.now, palette.ink,
                clearOf: CGRect(
                    x: right - words, y: place - big.height / 2, width: words, height: big.height + small.height))
        }

        canvas.draw(figure, at: CGPoint(x: right, y: place), anchor: .trailing)
        canvas.draw(caption, at: CGPoint(x: right, y: place + big.height / 2 - 2), anchor: .topTrailing)

        if let gap = strand.gap, let text = strand.gapText, gap.upperBound - gap.lowerBound >= 16 * context.typeScale {
            canvas.draw(
                Text(text).font(context.font(12))
                    .foregroundStyle(model.state.isUrgent ? palette.secondary : palette.warn),
                at: CGPoint(x: strand.center, y: (gap.lowerBound + gap.upperBound) / 2))
        }
        for item in axis(strand) {
            canvas.draw(
                Text(item.text).font(context.font(12)).monospacedDigit().foregroundStyle(item.color),
                at: CGPoint(x: ThemeContext.margin, y: item.place), anchor: .leading)
        }
    }

    private func axis(_ strand: Strand) -> [AxisLabel] {
        let flow = strand.flow
        func label(_ date: Date?, _ color: Color) -> AxisLabel? {
            date.map { AxisLabel(text: Copy.moment($0, now: model.clock), place: strand.position($0), color: color) }
        }
        var named = [AxisLabel(text: Copy.now, place: strand.position(model.clock), color: palette.ink)]
        if !model.present.hasReset { named += [label(flow.startsAt, palette.secondary)].compactMap(\.self) }
        if flow.isStale { named += [label(flow.anchor, palette.secondary)].compactMap(\.self) }
        let end = flow.runsOutAt == model.clock ? nil : flow.runsOutAt
        named += [label(end, palette.headline(model.state)), label(flow.resetsAt, palette.ink)].compactMap(\.self)
        return AxisLabel.arrange(named, ticks: [], distance: 16 * context.typeScale, limit: strand.to)
    }
}
