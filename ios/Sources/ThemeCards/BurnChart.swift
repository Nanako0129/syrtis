import MobileCore
import SwiftUI

/// One window from its start to its reset, as fractions of that span.
struct Burn: Equatable {
    var level: Double
    /// When the level was true: now, or the reading's own time when nothing
    /// newer can be claimed.
    var at: Double
    var now: Double
    /// Where the level is headed. Nil when nothing predicts it.
    var ahead: (time: Double, level: Double)?
    var start: Date
    var reset: Date
    var atDate: Date
    var runsOutAt: Date?

    /// Nil without a window that is still open, a length for it, or a level.
    init?(_ reading: WindowReading, now date: Date) {
        guard let level = reading.remaining.map(Deck.drawn), let start = reading.startsAt, let reset = reading.resetsAt,
            reset > date, start < date
        else { return nil }
        let span = reset.timeIntervalSince(start)
        func place(_ value: Date) -> Double {
            min(max(value.timeIntervalSince(start) / span, 0), 1)
        }
        atDate = reading.isStale || reading.isPastRunOut ? max(reading.readAt, start) : date
        self.level = level
        self.start = start
        self.reset = reset
        now = place(date)
        at = place(atDate)
        runsOutAt = reading.runsOutAt.flatMap { $0 < reset ? $0 : nil }
        if let runsOutAt {
            ahead = (max(place(runsOutAt), at), 0)
        } else if let expected = reading.expectedAtReset {
            ahead = (1, expected)
        } else if reading.paceDelta != nil, at > 0, level > 0 {
            ahead = (1, max(0, level - (100 - level) / at * (1 - at)))
        }
    }

    static func == (a: Burn, b: Burn) -> Bool {
        a.level == b.level && a.start == b.start && a.reset == b.reset && a.atDate == b.atDate
            && a.runsOutAt == b.runsOutAt && a.ahead?.level == b.ahead?.level
    }
}

/// The deck seen along time: each card ends where its share was used, or is
/// expected to be. The card at the right edge is the full one the reset brings.
struct BurnChart: View {
    let burn: Burn
    let reading: WindowReading
    /// Of the present reading, whatever is being looked ahead to.
    let isUrgent: Bool
    let now: Date
    let height: CGFloat
    let context: ThemeContext
    let palette: ThemePalette
    let style: DeckStyle

    private static let step = 4.0
    /// Width of what shows of the next window.
    private static let next: CGFloat = 40
    private static let radius: CGFloat = 10
    private static let labelRow: CGFloat = 17

    var body: some View {
        GeometryReader { proxy in
            let place = figurePlace(proxy.size.width)
            ZStack(alignment: .topLeading) {
                Tween(burn.level, context.motion.reveal) { level, reveal in
                    Canvas { canvas, size in
                        var plot = canvas
                        plot.translateBy(x: 0, y: headroom(size.width))
                        drawCards(in: plot, size.width, level: level, reveal: reveal)
                        drawAhead(in: plot, size.width)
                        drawLabels(in: plot, size.width)
                    }
                }
                .accessibilityHidden(true)
                figure.position(x: place.midX, y: place.midY)
            }
        }
        .frame(height: height + headroom(context.size.width - CardsHome.cardMargin * 2) + 8 + labelHeight)
        .accessibilityElement(children: .combine)
    }

    // MARK: The figure

    private var block: CGSize { CGSize(width: context.scaled(118), height: context.scaled(66)) }
    private func span(_ width: CGFloat) -> CGFloat { width - Self.next }
    private func y(_ level: Double) -> CGFloat { height * (100 - level) / 100 }

    private func fitsInside(_ width: CGFloat) -> Bool {
        burn.at * span(width) >= block.width + 34 && height - y(burn.level) >= block.height + 24
    }

    /// Inside the level card, or above the falling edge when that is too small.
    private func figurePlace(_ width: CGFloat) -> CGRect {
        if fitsInside(width) {
            return CGRect(
                origin: CGPoint(x: 21, y: headroom(width) + height - block.height - 17), size: block)
        }
        return CGRect(origin: CGPoint(x: span(width) - block.width - 14, y: 0), size: block)
    }

    /// Space above 100% when the cards reach up to where the figure stands.
    private func headroom(_ width: CGFloat) -> CGFloat {
        guard !fitsInside(width) else { return 0 }
        let left = (span(width) - block.width - 14) / span(width)
        let level: Double
        if left <= burn.at {
            level = 100 - (100 - burn.level) * left / max(burn.at, 0.001)
        } else if let ahead = burn.ahead, ahead.time > burn.at {
            let t = min((left - burn.at) / (ahead.time - burn.at), 1)
            level = burn.level + (ahead.level - burn.level) * t
        } else {
            return 0
        }
        return max(0, block.height + 12 - y(level + Self.step))
    }

    private var figure: some View {
        let inside = fitsInside(context.size.width - CardsHome.cardMargin * 2)
        return VStack(alignment: inside ? .leading : .trailing, spacing: context.scaled(9)) {
            Text(Copy.remainingLabel(reading, now: now)).font(context.font(12)).foregroundStyle(palette.secondary)
            Figure(
                reading: reading, size: context.scaled(50),
                color: reading.isStale ? palette.secondary : palette.ink)
        }
        .lineLimit(1).minimumScaleFactor(0.8)
        .frame(width: block.width, height: block.height, alignment: inside ? .bottomLeading : .topTrailing)
    }

    // MARK: Drawing

    private func drawCards(in canvas: GraphicsContext, _ width: CGFloat, level current: Double, reveal: Double) {
        let span = span(width)
        // The deck is pulled out to here from behind the level card, and each
        // card stays where its own share ends. The level card carries the
        // figure, so it stands from the start.
        let reach = span * reveal
        func card(_ right: CGFloat, _ level: Double, _ fill: Color, _ line: Color, _ weight: CGFloat = 0.9) {
            let top = y(level) + 0.75
            let r = min(Self.radius, right / 2, height - top)
            var path = Path()
            path.move(to: CGPoint(x: 0.75, y: height))
            path.addLine(to: CGPoint(x: 0.75, y: top))
            path.addLine(to: CGPoint(x: right - r, y: top))
            path.addArc(
                center: CGPoint(x: right - r, y: top + r), radius: r, startAngle: .degrees(270),
                endAngle: .degrees(0), clockwise: false)
            path.addLine(to: CGPoint(x: right, y: height))
            canvas.fill(path, with: .color(fill))
            canvas.stroke(path, with: .color(line), lineWidth: weight)
        }

        let at = burn.at * span
        // The next window, open on the right because it goes on.
        var next = Path()
        next.move(to: CGPoint(x: span, y: height))
        next.addLine(to: CGPoint(x: span, y: 18))
        next.addArc(
            center: CGPoint(x: span + 17.25, y: 18), radius: 17.25, startAngle: .degrees(180),
            endAngle: .degrees(270), clockwise: false)
        next.addLine(to: CGPoint(x: width, y: 0.75))
        let fade = Gradient(colors: [style.emptyLine, style.emptyLine.opacity(0)])
        let across = (CGPoint(x: span + 6, y: 0), CGPoint(x: width, y: 0))
        canvas.stroke(
            next, with: .linearGradient(fade, startPoint: across.0, endPoint: across.1), lineWidth: 0.9)

        for level in stride(from: 100 - Self.step, to: current + Self.step * 0.4, by: -Self.step) {
            let right = min(at * (100 - level) / (100 - current), reach)
            if right > 3 { card(right, level, style.emptyFill, style.emptyLine) }
        }
        if let ahead = burn.ahead, current > ahead.level {
            let levels = Array(
                stride(from: current - Self.step, to: ahead.level + Self.step * 0.3, by: -Self.step))
                + (ahead.level > 0 ? [ahead.level] : [])
            for (index, level) in levels.enumerated().reversed() {
                let part = (current - level) / (current - ahead.level)
                // Paler than the level card's own deck: these are an estimate.
                let t = 0.35 + 0.65 * Double(index) / Double(max(levels.count, 8))
                let right = min(at + (ahead.time * span - at) * part, reach)
                guard right >= at else { continue }
                card(
                    right, level,
                    style.fillNear.mix(with: style.fillFar, by: t),
                    style.lineNear.mix(with: style.lineFar, by: t))
            }
        }
        if at > 1.5, current > 0 { card(at, current, style.face, style.edge, 1.5) }

        var base = Path()
        base.move(to: CGPoint(x: 0, y: height))
        base.addLine(to: CGPoint(x: width, y: height))
        canvas.stroke(base, with: .color(palette.hairline), lineWidth: 0.9)
        if let ahead = burn.ahead, burn.runsOutAt != nil, ahead.time < 1, reach > ahead.time * span {
            var gap = Path()
            gap.move(to: CGPoint(x: ahead.time * span + 1.5, y: height))
            gap.addLine(to: CGPoint(x: reach - 1.5, y: height))
            canvas.stroke(
                gap, with: .color(style.edge), style: StrokeStyle(lineWidth: 2.5, lineCap: .round))
        }
        if abs(burn.now - burn.at) > 0.005 {
            var tick = Path()
            tick.move(to: CGPoint(x: burn.now * span, y: height - 7))
            tick.addLine(to: CGPoint(x: burn.now * span, y: height))
            canvas.stroke(tick, with: .color(palette.ink), lineWidth: 1)
        }
    }

    /// The moment being looked ahead to, on the edge the cards fall along.
    private func drawAhead(in canvas: GraphicsContext, _ width: CGFloat) {
        guard let date = reading.projectedAt, let left = reading.remaining else { return }
        let share = date.timeIntervalSince(burn.start) / burn.reset.timeIntervalSince(burn.start)
        let point = CGPoint(x: share * span(width), y: y(left))
        var stem = Path()
        stem.move(to: point)
        stem.addLine(to: CGPoint(x: point.x, y: height))
        canvas.stroke(stem, with: .color(palette.ink.opacity(0.7)), lineWidth: 1)
        let dot = Path(ellipseIn: CGRect(x: point.x - 5, y: point.y - 5, width: 10, height: 10))
        canvas.fill(dot, with: .color(palette.background))
        canvas.stroke(dot, with: .color(palette.ink), lineWidth: 1.5)
    }

    // MARK: Times under the axis

    private var rows: Int { context.prefersList ? 3 : 2 }
    private var labelHeight: CGFloat { CGFloat(rows) * context.scaled(Self.labelRow) }

    /// Placed most important first; one that would touch an earlier one drops
    /// a row, and is left out when no row has room.
    private func drawLabels(in canvas: GraphicsContext, _ width: CGFloat) {
        let span = span(width)
        var labels: [(text: String, x: CGFloat, color: Color)] = [
            (Copy.now, burn.now * span, palette.ink),
            (Copy.moment(burn.reset, now: now), span + 2, palette.ink),
        ]
        if let end = burn.runsOutAt, let ahead = burn.ahead {
            labels.append((Copy.moment(end, now: now), ahead.time * span, palette.headline(warning)))
        }
        labels.append((Copy.moment(burn.start, now: now), 0, palette.secondary))
        if abs(burn.now - burn.at) > 0.005 {
            labels.append((Copy.moment(burn.atDate, now: now), burn.at * span, palette.secondary))
        }

        var taken: [[ClosedRange<CGFloat>]] = Array(repeating: [], count: rows)
        for (index, label) in labels.enumerated() {
            let text = canvas.resolve(
                Text(label.text).font(context.font(12)).monospacedDigit().foregroundStyle(label.color))
            let size = text.measure(in: CGSize(width: width, height: 100))
            // Centred on its moment, or ending at it when the reset is close.
            let ideals = index == 1 ? [label.x] : [label.x - size.width / 2, label.x - size.width]
            let spots = (0..<rows).flatMap { row in ideals.map { (row, min(max($0, 8), width - size.width - 4)) } }
            func range(_ x: CGFloat) -> ClosedRange<CGFloat> { (x - 4)...(x + size.width + 4) }
            guard
                let (row, x) = spots.first(where: { row, x in
                    !taken[row].contains { $0.overlaps(range(x)) }
                })
            else { continue }
            taken[row].append(range(x))
            canvas.draw(
                text, at: CGPoint(x: x, y: height + 8 + CGFloat(row) * context.scaled(Self.labelRow)),
                anchor: .topLeading)
        }
    }

    private var warning: QuotaState {
        isUrgent ? .critical : .runsOutEarly
    }
}
