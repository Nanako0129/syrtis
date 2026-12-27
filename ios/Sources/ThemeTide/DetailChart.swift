import MobileCore
import SwiftUI

/// One window's water over time: full at its start, falling to the reading,
/// then to nothing at the predicted moment, and full again at the reset.
struct FallingTide {
    var start: Date
    var reset: Date
    var now: Date
    var readAt: Date
    var remaining: Double?
    /// Where the fall ends: the predicted moment, or what is left at the reset.
    var end: (date: Date, remaining: Double)?
    var isStale: Bool

    /// Nil when the computer gave no times to lay the water out over.
    init?(_ model: DetailModel) {
        let hero = model.present
        guard let start = hero.startsAt, let reset = hero.resetsAt, start < reset else { return nil }
        self.start = start
        self.reset = reset
        now = model.clock
        // A reading that still counts stands for the present, as it does in the figure.
        let isPresent = !hero.isStale && !hero.isPastRunOut && !hero.hasReset
        readAt = min(max(isPresent ? model.clock : hero.readAt, start), reset)
        remaining = hero.remaining
        isStale = hero.isStale || hero.hasReset
        guard let left = hero.remaining else { return }
        if let empty = hero.runsOutAt, empty > readAt, empty < reset {
            end = (empty, 0)
        } else if let expected = hero.expectedAtReset {
            end = (reset, expected)
        } else if hero.runsOutAt == nil, hero.paceDelta != nil, readAt > start {
            // The computer says it lasts, so the same slope must end above zero.
            let burnt = (100 - left) / readAt.timeIntervalSince(start) * reset.timeIntervalSince(readAt)
            if left - burnt >= 0 { end = (reset, left - burnt) }
        }
    }

    /// 0...1 across the window.
    func position(_ date: Date) -> Double {
        date.timeIntervalSince(start) / reset.timeIntervalSince(start)
    }
}

struct DetailChart: View {
    var tide: FallingTide
    let model: DetailModel
    let context: ThemeContext
    let palette: ThemePalette

    private var plotHeight: Double {
        min(max(context.size.height - context.insets.top - context.insets.bottom - 436, 180), 310)
    }

    var body: some View {
        let plot = CGRect(
            x: ThemeContext.margin, y: 1, width: context.size.width - ThemeContext.margin - 44,
            height: plotHeight)
        let moments = moments(plot)
        VStack(spacing: 4) {
            Tween(tide.remaining ?? 0, context.motion.reveal) { left, reveal in
                Canvas { canvas, size in
                    var chart = self
                    if tide.remaining != nil { chart.tide.remaining = left }
                    let tones = WaterTones.of(model.state, context)
                    chart.draw(in: &canvas, plot, edge: size.width, tones, reveal)
                    for moment in moments {
                        var mark = Path()
                        mark.move(to: CGPoint(x: x(moment.date, plot), y: plot.maxY))
                        mark.addLine(to: CGPoint(x: x(moment.date, plot), y: plot.maxY + 4))
                        canvas.stroke(mark, with: .color(moment.colour.opacity(0.7)), lineWidth: 0.75)
                    }
                    chart.ahead(in: canvas, plot, tones)
                    chart.figure(in: &canvas, plot, tones)
                }
            }
            .frame(height: plotHeight + 6)
            AxisLabels {
                ForEach(moments.indices, id: \.self) { index in
                    let moment = moments[index]
                    Text(moment.text).font(context.font(13)).monospacedDigit()
                        .foregroundStyle(moment.colour).fixedSize()
                        .layoutValue(key: AxisLabels.Tick.self, value: x(moment.date, plot))
                }
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(Copy.percent(model.hero)) \(Copy.remainingLabel(model.hero, now: model.now))")
    }

    private func x(_ date: Date, _ plot: CGRect) -> Double {
        plot.minX + plot.width * min(max(tide.position(date), 0), 1)
    }
    private func y(_ remaining: Double, _ plot: CGRect) -> Double {
        plot.maxY - plot.height * remaining / 100
    }

    // MARK: Water

    /// Drawn from the left as time passed: the fall to the reading, on to the
    /// prediction, and last the refill, which rises.
    private func draw(
        in canvas: inout GraphicsContext, _ plot: CGRect, edge: Double, _ tones: WaterTones, _ reveal: Double
    ) {
        let fill = GraphicsContext.Shading.linearGradient(
            Gradient(colors: [tones.fill.opacity(tones.fillOpacity.top), tones.fill.opacity(0.12)]),
            startPoint: CGPoint(x: 0, y: plot.minY), endPoint: CGPoint(x: 0, y: plot.maxY))
        var floor = Path()
        floor.move(to: CGPoint(x: plot.minX, y: plot.maxY))
        floor.addLine(to: CGPoint(x: edge, y: plot.maxY))
        canvas.stroke(floor, with: .color(palette.hairline), lineWidth: 1)

        guard let left = tide.remaining else {
            // Nothing is known about now, so only the container is drawn.
            let scale = CGRect(x: edge - 14, y: plot.minY, width: 14, height: plot.height)
            canvas.stroke(
                TankScale(from: -1).path(in: scale), with: .color(tones.tick.opacity(0.45)), lineWidth: 0.75)
            return
        }
        let top = CGPoint(x: plot.minX, y: plot.minY)
        let reading = CGPoint(x: x(tide.readAt, plot), y: y(left, plot))
        let refill = x(tide.reset, plot)
        let rise = Motion.stagger(reveal, 1, of: 2, share: 0.35)
        let brim = plot.maxY - plot.height * rise
        // How far along the time axis the drawing has come, and what it shows.
        let pen = plot.minX + (refill - plot.minX) * Motion.stagger(reveal, 0, of: 2, share: 0.75)
        var drawn = canvas
        if pen < refill { drawn.clip(to: Path(CGRect(x: 0, y: 0, width: pen, height: plot.maxY + 2))) }

        func pour(_ points: [CGPoint], _ strength: Double, in canvas: GraphicsContext) {
            var body = Path()
            body.addLines([CGPoint(x: points[0].x, y: plot.maxY)] + points + [CGPoint(x: points.last!.x, y: plot.maxY)])
            body.closeSubpath()
            canvas.drawLayer { layer in
                layer.clip(to: body)
                layer.opacity = strength
                layer.fill(Path(plot.union(body.boundingRect)), with: fill)
                var lines = Path()
                for step in 1...9 {
                    let height = y(Double(step * 10), plot)
                    lines.move(to: CGPoint(x: plot.minX, y: height))
                    lines.addLine(to: CGPoint(x: edge, y: height))
                }
                layer.stroke(lines, with: .color(tones.line.opacity(0.5)), lineWidth: 0.75)
            }
        }
        if reading.x > top.x { pour([top, reading], 1, in: drawn) }
        if rise > 0 { pour([CGPoint(x: refill, y: brim), CGPoint(x: edge, y: brim)], 0.4, in: canvas) }

        if let end = tide.end {
            let last = CGPoint(x: x(end.date, plot), y: y(end.remaining, plot))
            pour([reading, last], 0.4, in: drawn)
            var ahead = Path()
            ahead.move(to: reading)
            ahead.addLine(to: last)
            drawn.stroke(
                ahead, with: .color(tones.line),
                style: StrokeStyle(lineWidth: 1.5, lineCap: .round, dash: [0.1, 5]))
            if end.remaining == 0 {
                var dry = Path()
                dry.move(to: CGPoint(x: last.x, y: plot.maxY))
                dry.addLine(to: CGPoint(x: refill, y: plot.maxY))
                drawn.stroke(dry, with: .color(palette.headline(model.state)), lineWidth: 2.5)
            }
        }

        let dash: [CGFloat] = tide.isStale ? [5, 4] : []
        var fall = Path()
        fall.move(to: top)
        fall.addLine(to: reading)
        // An alarm colours the predicted gap, not the past.
        let past = WaterTones.of(tide.isStale ? .stale : .normal, context).surface
        drawn.stroke(fall, with: .color(past), style: StrokeStyle(lineWidth: 1.5, dash: dash))
        if rise > 0 {
            var tank = Path()
            tank.addLines([
                CGPoint(x: refill, y: plot.maxY), CGPoint(x: refill, y: brim), CGPoint(x: edge, y: brim),
            ])
            canvas.stroke(
                tank, with: .color(tones.line.opacity(0.75)), style: StrokeStyle(lineWidth: 1.25, dash: dash))
        }
        // The dot leads the line down to the reading.
        let share = reading.x > top.x ? min(1, (pen - top.x) / (reading.x - top.x)) : 1
        let tip = CGPoint(x: top.x + (reading.x - top.x) * share, y: top.y + (reading.y - top.y) * share)
        canvas.fill(
            Path(ellipseIn: CGRect(x: tip.x - 4.5, y: tip.y - 4.5, width: 9, height: 9)),
            with: .color(past))
    }

    /// The moment being looked ahead to: a dot on the falling water.
    private func ahead(in canvas: GraphicsContext, _ plot: CGRect, _ tones: WaterTones) {
        guard let date = model.hero.projectedAt, let left = model.hero.remaining else { return }
        let point = CGPoint(x: x(date, plot), y: y(left, plot))
        var stem = Path()
        stem.move(to: point)
        stem.addLine(to: CGPoint(x: point.x, y: plot.maxY))
        canvas.stroke(stem, with: .color(palette.ink.opacity(0.7)), lineWidth: 1)
        let dot = Path(ellipseIn: CGRect(x: point.x - 5, y: point.y - 5, width: 10, height: 10))
        canvas.fill(dot, with: .color(palette.background))
        canvas.stroke(dot, with: .color(palette.ink), lineWidth: 1.5)
    }

    // MARK: Text

    private struct Moment {
        var date: Date
        var text: String
        var colour: Color
    }

    /// The times under the axis, latest first. The start tells the least, so it
    /// goes when another time stands close to it.
    private func moments(_ plot: CGRect) -> [Moment] {
        func moment(_ date: Date, _ colour: Color) -> Moment {
            Moment(date: date, text: Copy.moment(date, now: tide.now), colour: colour)
        }
        var items: [Moment] = []
        if tide.isStale, tide.remaining != nil { items.append(moment(tide.readAt, palette.secondary)) }
        if let empty = model.present.runsOutAt, empty < tide.reset {
            items.append(moment(empty, palette.headline(model.state)))
        }
        if tide.now < tide.reset { items.append(Moment(date: tide.now, text: Copy.now, colour: palette.ink)) }
        items.append(moment(tide.reset, palette.ink))
        if items.allSatisfy({ x($0.date, plot) - plot.minX > 44 * context.typeScale }) {
            items.append(moment(tide.start, palette.secondary))
        }
        return items.sorted { $0.date > $1.date }
    }

    /// The figure sits in the air beside the reading; `line` says how low the
    /// water allows it to go there.
    private func figure(in canvas: inout GraphicsContext, _ plot: CGRect, _ tones: WaterTones) {
        let caption = canvas.resolve(
            Text(Copy.remainingLabel(model.hero, now: model.now)).font(context.font(13))
                .foregroundStyle(palette.secondary))
        let number = canvas.resolve(
            Text(Copy.percent(model.hero)).font(context.font(52, .thin)).tracking(-1.5)
                .foregroundStyle(tide.isStale ? tones.dry : palette.ink))
        let room = CGSize(width: 300, height: 200)
        let (small, large) = (caption.measure(in: room), number.measure(in: room))
        let size = CGSize(width: max(small.width, large.width), height: small.height + large.height - 6)
        let right = x(tide.reset, plot) - 14 - size.width

        var origin = CGPoint(x: plot.minX, y: plot.maxY - size.height)
        if let left = tide.remaining {
            let reading = CGPoint(x: x(tide.readAt, plot), y: y(left, plot))
            /// Height of the water line at `x`.
            func line(_ x: Double) -> Double {
                if x < reading.x {
                    return plot.minY + (reading.y - plot.minY) * (x - plot.minX) / (reading.x - plot.minX)
                }
                guard let end = tide.end else { return plot.maxY }
                let last = CGPoint(x: self.x(end.date, plot), y: y(end.remaining, plot))
                guard last.x > reading.x else { return last.y }
                return min(plot.maxY, reading.y + (last.y - reading.y) * (x - reading.x) / (last.x - reading.x))
            }
            origin.x = min(reading.x + 14, right)
            while origin.x < right, line(origin.x) - 6 - size.height < plot.minY { origin.x += 2 }
            let bottom = min(line(origin.x) - 6, max(reading.y + 6, plot.minY + size.height))
            // A window that has hardly been used leaves no air; the figure then
            // goes into the pale water ahead.
            origin.y = bottom - size.height < plot.minY - 12
                ? line(origin.x) + 22 : bottom - size.height
        }
        canvas.draw(caption, at: origin, anchor: .topLeading)
        canvas.draw(
            number, at: CGPoint(x: origin.x - 2, y: origin.y + small.height - 6), anchor: .topLeading)
    }
}

/// Centres each label under its own tick. One that would touch an earlier one
/// drops a row, because a label moved sideways reads as another tick's.
private struct AxisLabels: Layout {
    struct Tick: LayoutValueKey { static let defaultValue = 0.0 }

    /// Least space between two labels in a row, and to the screen's edge.
    private static let gap = 8.0

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.replacingUnspecifiedDimensions().width
        return CGSize(width: width, height: frames(subviews, width).map(\.maxY).max() ?? 0)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        for (label, frame) in zip(subviews, frames(subviews, bounds.width)) {
            label.place(
                at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY), proposal: .unspecified)
        }
    }

    private func frames(_ labels: Subviews, _ width: Double) -> [CGRect] {
        var placed: [CGRect] = []
        for label in labels {
            let size = label.sizeThatFits(.unspecified)
            let x = max(Self.gap, min(label[Tick.self] - size.width / 2, width - Self.gap - size.width))
            var frame = CGRect(origin: CGPoint(x: x, y: 0), size: size)
            while placed.contains(where: { $0.insetBy(dx: -Self.gap, dy: 0).intersects(frame) }) {
                frame.origin.y += size.height
            }
            placed.append(frame)
        }
        return placed
    }
}
