import MobileCore
import SwiftUI

/// The sun's place in its window. Height is the share left and the horizon is
/// empty, so where the path meets the horizon is when the quota runs out.
struct SkyChart {
    enum Style { case home, detail, activity }

    let style: Style
    let state: QuotaState
    let hero: WindowReading
    let now: Date
    let mood: SkyMood
    let context: ThemeContext
    let width: CGFloat
    let horizon: CGFloat
    /// Height of a full quota above the horizon.
    let scale: CGFloat
    let radius: CGFloat
    var margin: CGFloat = ThemeContext.margin
    /// How much of the chart has been drawn in, 0...1.
    var reveal = 1.0
    /// Stands in for the reading's own place while the sun moves to a new one.
    var passing: CGPoint?

    /// Nothing is left, whether read or only predicted.
    private var isEmpty: Bool { state == .likelyEmpty || hero.shownPercent == 0 }
    /// The predicted end, while it is still ahead.
    private var runsOut: Date? { state.warns && !isEmpty ? hero.runsOutAt.flatMap { $0 > now ? $0 : nil } : nil }
    private var reset: Date? { hero.resetsAt.flatMap { $0 > now ? $0 : nil } }

    /// Without a predicted end, the home screen's sun has no time to stand
    /// for: it keeps to the right, clear of the figure.
    private var hasTimeAxis: Bool {
        style != .home || runsOut != nil || isEmpty && reset != nil && (state == .likelyEmpty || state.warns && hero.projectedAt != nil)
    }

    private var right: CGFloat { width - margin - (style == .activity ? 4 : 18) }

    func x(_ date: Date) -> CGFloat {
        guard hasTimeAxis else { return width - 68 }
        let nearest = margin + radius + 6
        guard let end = reset else {
            guard let runsOut else { return width / 2 }
            let share = date.timeIntervalSince(now) / runsOut.timeIntervalSince(now)
            return nearest + (right - 32 - nearest) * share
        }
        let left = end.timeIntervalSince(now)
        let perSecond: CGFloat
        if let length = hero.durationSeconds, length > 0 {
            let whole = right - margin
            // The home screen has no past to show, so it widens the time that
            // is left, up to 1.6 of the full window's scale.
            perSecond = style == .home
                ? min(whole * 1.6 / length, (right - nearest) / left) : whole / max(length, left)
        } else {
            perSecond = (right - nearest) / left
        }
        return right - end.timeIntervalSince(date) * perSecond
    }

    private func y(_ percent: Double) -> CGFloat { horizon - percent / 100 * scale }

    /// Past the predicted end the reading no longer says how much is left; the
    /// sun is shown setting, at zero.
    var rest: CGPoint? {
        guard mood.sun != nil, let remaining = hero.remaining else { return nil }
        return passing ?? CGPoint(x: x(now), y: y(state == .likelyEmpty ? 0 : remaining))
    }

    /// The sun, on its way to `rest` while the chart is being drawn in.
    var sun: CGPoint? { rest.map(arriving) }

    /// Down from a full quota: straight along the past where the page shows
    /// it, and otherwise in the arc of a sinking sun.
    private func arriving(at end: CGPoint) -> CGPoint {
        guard reveal < 1 else { return end }
        let t = SkyPaint.settled(reveal, 0, 0.8)
        if style != .home, let from = start {
            return CGPoint(x: from.x + (end.x - from.x) * t, y: from.y + (end.y - from.y) * t)
        }
        // Further right the figure is on the sun's left, where an arc would
        // cross it, and the sun sinks straight down.
        let from = CGPoint(x: style == .home && end.x < width * 0.4 ? -radius : end.x, y: y(100))
        return CGPoint(
            x: from.x + (end.x - from.x) * sin(t * .pi / 2), y: from.y + (end.y - from.y) * (1 - cos(t * .pi / 2)))
    }

    /// The full window at its beginning.
    private var start: CGPoint? {
        reset == nil ? nil : hero.startsAt.map { CGPoint(x: x($0), y: y(100)) }
    }

    /// Streaks of light under the sun.
    var ripples: Int { style == .home ? 11 : 5 }

    func draw(_ ctx: GraphicsContext) {
        let ink = mood.ink.color()
        if style != .home { past(ctx) }
        if let sun { SkyPaint.sun(ctx, sun, radius, mood, horizon: horizon) }
        guard hasTimeAxis else { return }

        // What is to come follows once the sun has all but arrived.
        let ahead = SkyPaint.settled(reveal, 0.6, 0.95)
        let goal = runsOut.map { CGPoint(x: x($0), y: horizon) }
            ?? hero.expectedAtReset.flatMap { left in reset.map { CGPoint(x: x($0), y: y(left)) } }
        if let rest, let end = goal, ahead > 0 {
            let length = hypot(end.x - rest.x, end.y - rest.y)
            let (head, tail) = (radius + 9, CGFloat(9))
            if length > head + tail + 6 {
                func along(_ d: CGFloat) -> CGPoint {
                    CGPoint(x: rest.x + (end.x - rest.x) * d / length, y: rest.y + (end.y - rest.y) * d / length)
                }
                SkyPaint.line(
                    ctx, from: along(head), to: along(head + (length - tail - head) * ahead),
                    mood.isDark ? mood.status.color() : mood.ink.color(0.6), 1.5, dotted: true)
            }
        }
        let small: CGFloat = style == .activity ? 3.5 : 4
        let emptyFrom = runsOut.map { x($0) } ?? (isEmpty ? rest?.x : nil)
        if let reset {
            if let emptyFrom {
                let empty = (x(reset) - emptyFrom) * SkyPaint.settled(reveal, 0.8, 1)
                SkyPaint.line(
                    ctx, from: CGPoint(x: emptyFrom, y: horizon), to: CGPoint(x: emptyFrom + empty, y: horizon),
                    mood.status.color(), 1.5)
            }
            SkyPaint.dot(
                ctx, CGPoint(x: x(reset), y: horizon), small,
                fill: mood.isDark ? mood.sky.stops[1].color.color() : Color(hex: 0xFFF8EC), stroke: ink)
        }
        if let runsOut {
            SkyPaint.dot(
                ctx, CGPoint(x: x(runsOut), y: horizon), state.isUrgent ? small + 0.5 : small,
                fill: mood.marker.color(), stroke: state.isUrgent ? ink : nil)
        }
    }

    /// From a full window to the last reading. Straight, because the phone
    /// only knows the two ends.
    private func past(_ ctx: GraphicsContext) {
        guard let from = start, let remaining = hero.remaining else { return }
        let end = rest ?? CGPoint(x: x(hero.readAt), y: y(remaining))
        guard end.x > from.x + 1 else { return }
        let to = arriving(at: end)
        let colour = mood.isDark ? SkyColor(0xFFE3C2) : style == .activity ? SkyColor(0xFFFFFF) : mood.ink
        ctx.stroke(
            Path { $0.move(to: from); $0.addLine(to: to) },
            with: .linearGradient(
                Gradient(colors: [colour.color(0.2), colour.color(mood.isDark ? 1 : 0.75)]), startPoint: from,
                endPoint: to), lineWidth: 1.5)
        if sun == nil {
            SkyPaint.dot(ctx, to, 4, fill: mood.sky.last.color(), stroke: mood.ink.color())
        }
    }

    /// The moments under the horizon. Returns where they are.
    @discardableResult
    func times(_ ctx: GraphicsContext, draws: Bool = true) -> [CGRect] {
        guard hasTimeAxis else { return [] }
        func text(_ string: String, _ colour: Color) -> Text {
            Text(string).font(context.font(12)).monospacedDigit().foregroundStyle(colour)
        }
        var items: [SkyPaint.Label] = []
        // Nudged right so a short gap between the two leaves room for both.
        if let reset {
            items.append(.init(text: text(Copy.moment(reset, now: now), mood.ink.color()), x: x(reset) + 6))
        }
        if let runsOut {
            let colour = state.isUrgent && mood.isDark ? Color(hex: 0xFFDCCC) : mood.status.color()
            items.append(.init(text: text(Copy.moment(runsOut, now: now), colour), x: x(runsOut), give: 90))
        }
        if style == .detail, reset != nil || runsOut != nil {
            let read = hero.isStale ? hero.readAt : now
            let label = hero.isStale ? Copy.moment(read, now: now) : hero.projectedAt.map { Copy.moment($0, now: now) } ?? Copy.now
            items.append(.init(text: text(label, mood.ink.color()), x: x(read), give: 16))
            if let start = hero.startsAt, reset != nil {
                items.append(.init(text: text(Copy.moment(start, now: now), mood.secondary.color()), x: margin))
            }
        }
        return SkyPaint.labels(ctx, items, top: horizon + 13, from: margin, to: width - margin, draws: draws)
    }

    /// The figure beside the sun, clear of the path on either side of it.
    /// `ceiling` is the bottom of the text above.
    func figure(_ ctx: GraphicsContext, ceiling: CGFloat, showsPercent: Bool, showsPace: Bool) {
        guard let sun = rest else { return }
        let ink = mood.ink.color()
        var lines: [Text] = []
        if showsPercent {
            let label = Text(Copy.remainingLabel(hero, now: context.now) + "\u{2002}").font(context.font(14))
            let share = Text(Copy.percent(hero)).font(context.font(style == .home ? 30 : 26, .light)).tracking(-0.5)
            lines.append(Text("\(label)\(share)").foregroundStyle(ink))
        }
        if showsPace, state != .likelyEmpty, let pace = Copy.pace(hero) {
            // So near the light, a deep sky needs paler colours than the
            // status has elsewhere.
            let warning = !mood.isDark ? mood.status.color() : state.isUrgent ? ink : Color(hex: 0xFFDDBB)
            let isAhead = (hero.paceDelta ?? 0) <= -1
            lines.append(Text(pace).font(context.font(13)).foregroundStyle(isAhead ? warning : ink))
        }
        let resolved = lines.map { ctx.resolve($0) }
        let sizes = resolved.map { $0.measure(in: CGSize(width: width, height: 200)) }
        let block = CGSize(width: sizes.map(\.width).max() ?? 0, height: sizes.map(\.height).reduce(0, +))
        guard block.width > 0 else { return }

        let beside = sun.x + radius + 12
        let edge = width - margin
        var origin: CGPoint
        var trailing = false
        if beside + block.width <= edge {
            origin = CGPoint(x: beside, y: sun.y - block.height - (showsPercent ? 2 : -block.height / 2 + 14))
        } else if style == .home {
            origin = CGPoint(x: sun.x - radius - 14, y: sun.y - radius - block.height + 8)
            trailing = true
            if origin.x - block.width < margin {
                // Too wide for the room on this side: above the light instead.
                origin = CGPoint(x: min(margin + block.width, edge), y: sun.y - radius - block.height - 10)
            }
        } else {
            origin = CGPoint(x: edge, y: sun.y - radius - block.height - 8)
            trailing = true
            if let from = start {
                // Lifted clear of the path that comes down from the left.
                let share = (edge - block.width - from.x) / max(1, sun.x - from.x)
                let path = from.y + (sun.y - from.y) * min(max(share, 0), 1)
                origin.y = min(origin.y, path - block.height - 4)
            }
        }
        // The last light along the horizon is too bright for pale text.
        if state.isUrgent, mood.isDark { origin.y = min(origin.y, horizon * 0.845 - block.height) }
        origin.y = max(min(origin.y, horizon - block.height - 8), ceiling + 4)
        for (text, size) in zip(resolved, sizes) {
            ctx.draw(text, at: origin, anchor: trailing ? .topTrailing : .topLeading)
            origin.y += size.height
        }
    }
}
