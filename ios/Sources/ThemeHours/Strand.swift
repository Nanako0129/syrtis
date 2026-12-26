import MobileCore
import SwiftUI

/// Draws one window's lines, down the page or along a strip.
struct Strand {
    var flow: Flow
    var span: Span
    var ink: HoursInk
    /// Beside the main window: paler, and never louder than it.
    var isQuiet = false
    var isUrgent = false
    var axis: Axis = .vertical
    /// Where `span.start` and `span.end` fall along the axis.
    var from: CGFloat
    var to: CGFloat
    /// The middle of the lines across the axis, and the length of a full one.
    var center: CGFloat
    var full: CGFloat
    /// Distance between lines.
    var pitch: CGFloat
    var weight: CGFloat = 1
    /// How much of the drawing is there, 0...1.
    var reveal: Double = 1

    /// A line across the whole width at the moment being looked ahead to.
    func drawCursor(
        _ canvas: GraphicsContext, at date: Date, _ color: Color, clearOf words: CGRect = .null
    ) {
        let y = position(date)
        var line = Path()
        line.move(to: CGPoint(x: center - full / 2 - 6, y: y))
        let end = center + full / 2 + 6
        let isBeside = (words.minY - 4...words.maxY + 4).contains(y)
        line.addLine(to: CGPoint(x: !words.isNull && isBeside ? min(end, words.minX - 8) : end, y: y))
        canvas.stroke(line, with: .color(color), style: StrokeStyle(lineWidth: 2, lineCap: .round))
    }

    func position(_ date: Date) -> CGFloat {
        from + (to - from) * date.timeIntervalSince(span.start) / span.length
    }
    private func date(_ position: CGFloat) -> Date {
        span.start.addingTimeInterval(Double((position - from) / (to - from)) * span.length)
    }

    /// The empty stretch between running out and the reset.
    var gap: ClosedRange<CGFloat>? {
        guard let end = flow.runsOutAt, let reset = flow.resetsAt else { return nil }
        let (a, b) = (max(from, position(end)), min(to, position(reset)))
        return a < b ? a...b : nil
    }

    var gapText: String? { flow.gapText(from: span.start) }

    func draw(_ context: GraphicsContext) {
        let anchor = position(flow.anchor)
        let end = flow.end.map(position) ?? .infinity
        let last = min(end - pitch * 0.55, to)

        // Lines are counted from the reading outward, so it always sits on one.
        var place = anchor - pitch
        while place >= from - 0.5 {
            guard line(context, place, fadesAtEnd: false) else { break }
            place -= pitch
        }
        // Half as many where nothing is predicted: a stretch, not a burn.
        let step = flow.isHeld ? pitch * 2 : pitch
        place = anchor + step
        while place <= last {
            if place >= from { line(context, place, fadesAtEnd: end > to) }
            place += step
        }

        if let reset = flow.resetsAt {
            place = max(from, position(reset))
            // A hair past the reset, so rounding never lands on the old period.
            while place <= to {
                // The new period comes up whole, once the old one is told.
                let shown = drawn(place, after: flow.level == nil ? 0 : 0.2)
                stroke(
                    context, place, 1, isQuiet ? ink.freshQuiet : ink.fresh, weight, opacity: fade(place) * shown)
                place += pitch
            }
        }
        // At 0% the run-out line is the reading.
        if let level = flow.level, anchor >= from - 0.5, flow.anchor != flow.runsOutAt {
            let color = flow.isStale ? ink.secondary : isUrgent ? ink.criticalRule : isQuiet ? ink.held : ink.ink
            stroke(
                context, anchor, level, color, isQuiet ? weight : weight * 1.5, atLeast: 2.5, drawn: drawn(anchor))
        }
        if let empty = flow.runsOutAt.map({ max(from, position($0)) }), empty <= to {
            stroke(
                context, empty, 1, isUrgent || flow.isLow ? ink.criticalRule : ink.warnRule, weight * 1.25,
                drawn: drawn(empty, after: 0.15))
        }
    }

    /// How far the line at `place` has come: earlier moments are drawn first.
    /// `delay` is at most 0.2, or the last line would never finish.
    private func drawn(_ place: CGFloat, after delay: Double = 0) -> Double {
        let start = 0.5 * Double((place - from) / (to - from)) + delay
        return min(1, max(0, (reveal - start) / 0.3 + 1e-9))
    }

    private func fade(_ place: CGFloat) -> Double {
        // With nothing known about the new period, all of it recedes.
        let length = flow.level == nil ? to - from : pitch * 6
        return min(1, max(0.12, Double((to - place) / length)))
    }

    @discardableResult
    private func line(_ context: GraphicsContext, _ place: CGFloat, fadesAtEnd: Bool) -> Bool {
        guard let (share, phase) = flow.at(date(place)), phase != .fresh else { return false }
        let color =
            switch phase {
            case .past: ink.past
            case .held: ink.held
            case .ahead, .fresh: isUrgent ? ink.criticalRule : isQuiet ? ink.aheadQuiet : ink.ahead
            }
        stroke(
            context, place, share, color, weight, opacity: fadesAtEnd ? fade(place) : 1,
            atLeast: 0.5, drawn: drawn(place), isDashed: phase == .held)
        return true
    }

    private func stroke(
        _ context: GraphicsContext, _ place: CGFloat, _ share: Double, _ color: Color, _ width: CGFloat,
        opacity: Double = 1, atLeast: CGFloat = 0, drawn: Double = 1, isDashed: Bool = false
    ) {
        // A round cap would leave a dot where a line has yet to start.
        guard drawn > 0.001 else { return }
        let whole = max(full * share, atLeast)
        let length = whole * drawn
        var path = Path()
        if axis == .vertical {
            path.move(to: CGPoint(x: center - length / 2, y: place))
            path.addLine(to: CGPoint(x: center + length / 2, y: place))
        } else {
            path.move(to: CGPoint(x: place, y: center - length / 2))
            path.addLine(to: CGPoint(x: place, y: center + length / 2))
        }
        var style = StrokeStyle(lineWidth: width, lineCap: .round)
        if isDashed {
            // Stretched a little so the line ends on a whole dash, at its true length.
            let dashes = max(1, ((whole + 4) / 7).rounded())
            let scale = whole / (dashes * 7 - 4)
            // The dashes stay where they are while the line grows over them.
            style = StrokeStyle(
                lineWidth: width, lineCap: .butt, dash: [3 * scale, 4 * scale], dashPhase: (whole - length) / 2)
        }
        context.stroke(path, with: .color(color.opacity(opacity)), style: style)
    }
}

/// Text placed along a time axis.
struct AxisLabel {
    var text: String
    var place: CGFloat
    var color: Color
}

extension AxisLabel {
    /// Keeps the named moments at least `distance` apart by moving later ones
    /// on, then adds the round moments that still have room.
    static func arrange(_ named: [AxisLabel], ticks: [AxisLabel], distance: CGFloat, limit: CGFloat) -> [AxisLabel] {
        var placed: [AxisLabel] = []
        for var label in named.sorted(by: { $0.place < $1.place }) {
            if let last = placed.last { label.place = max(label.place, last.place + distance) }
            placed.append(label)
        }
        for tick in ticks where tick.place <= limit {
            // A date already named by the run-out or the reset is not repeated.
            if placed.allSatisfy({ abs($0.place - tick.place) >= distance && $0.text != tick.text }) {
                placed.append(tick)
            }
        }
        return placed
    }
}

/// Whole lines receding: a period nothing is known about yet.
struct FadingLines: View {
    let color: Color
    let width: CGFloat

    var body: some View {
        Canvas { context, size in
            for y in stride(from: 0.5, to: size.height, by: 6) {
                var path = Path()
                path.move(to: CGPoint(x: (size.width - width) / 2, y: y))
                path.addLine(to: CGPoint(x: (size.width + width) / 2, y: y))
                context.stroke(path, with: .color(color.opacity(1 - y / size.height)), lineWidth: 1)
            }
        }
        .accessibilityHidden(true)
    }
}

/// The share left as a funnel of lines: the bottom ones are what remains.
struct LevelGlyph: View {
    let reading: WindowReading
    let ink: HoursInk

    var body: some View {
        Canvas { context, size in
            let count = max(5, Int((size.height / 4.4).rounded()) + 1)
            let step = (size.height - 1.2) / CGFloat(count - 1)
            let level = (reading.remaining ?? 0) / 100
            // At least one line while anything is left.
            let lit = level > 0 ? max(1, Int((level * Double(count)).rounded())) : 0
            for index in 0..<count {
                // Counted from the bottom.
                let y = size.height - 0.6 - CGFloat(index) * step
                let length = max(1.2, (size.width - 1.2) * (CGFloat(index) + 0.35) / (CGFloat(count) - 0.65))
                var path = Path()
                path.move(to: CGPoint(x: (size.width - length) / 2, y: y))
                path.addLine(to: CGPoint(x: (size.width + length) / 2, y: y))
                let isLow = (reading.shownPercent ?? 100) <= 10
                let on = reading.isStale ? ink.held : isLow ? ink.criticalRule : ink.ahead
                context.stroke(
                    path, with: .color(index < lit ? on : ink.past),
                    style: StrokeStyle(lineWidth: 1.2, lineCap: .round))
            }
        }
        .accessibilityHidden(true)
    }
}
