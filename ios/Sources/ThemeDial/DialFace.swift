import MobileCore
import SwiftUI

enum Polar {
    static func point(_ center: CGPoint, _ radius: CGFloat, _ degrees: Double) -> CGPoint {
        let t = degrees * .pi / 180
        return CGPoint(x: center.x + radius * sin(t), y: center.y - radius * cos(t))
    }
    /// The smaller angle between two directions.
    static func distance(_ a: Double, _ b: Double) -> Double {
        abs((a - b).remainder(dividingBy: 360))
    }
}

extension GraphicsContext {
    func radial(
        _ center: CGPoint, _ from: CGFloat, _ to: CGFloat, _ angles: [Double], _ color: Color,
        _ width: CGFloat, cap: CGLineCap = .butt
    ) {
        var path = Path()
        for angle in angles {
            path.move(to: Polar.point(center, from, angle))
            path.addLine(to: Polar.point(center, to, angle))
        }
        stroke(path, with: .color(color), style: StrokeStyle(lineWidth: width, lineCap: cap))
    }

    /// An arc whose painted ends, round caps included, stop `lead` and `trail`
    /// points short of its angles. One too short for that runs square to its
    /// true end instead, because a sliver left is still something left.
    func arc(
        _ center: CGPoint, _ radius: CGFloat, _ from: Double, _ to: Double, _ color: Color,
        _ width: CGFloat, lead: CGFloat = 0, trail: CGFloat = 0, dash: [CGFloat] = []
    ) {
        let perPoint = 180 / .pi / Double(radius)
        var (a, b) = (from + Double(lead + width / 2) * perPoint, to - Double(trail + width / 2) * perPoint)
        var cap = CGLineCap.round
        if b <= a {
            (a, b, cap) = (from + min(Double(lead) * perPoint, (to - from) / 2), max(to, from + perPoint), .butt)
        }
        var path = Path()
        path.addArc(
            center: center, radius: radius, startAngle: .degrees(a - 90), endAngle: .degrees(b - 90),
            clockwise: false)
        stroke(path, with: .color(color), style: StrokeStyle(lineWidth: width, lineCap: cap, dash: dash))
    }

    /// Erases what was drawn so far, so a gap needs no background colour.
    func erase(_ body: (GraphicsContext) -> Void) {
        var eraser = self
        eraser.blendMode = .destinationOut
        body(eraser)
    }
}

/// The dial: a thin ring, the window along it and the hand at `plan.hand`.
struct DialFace: View {
    enum Ticks { case none, quarters, sparse, all }

    var plan: DialPlan
    let ink: DialInk
    let radius: CGFloat
    /// Width of the arc for what is left; every other line derives from it.
    var weight: CGFloat = 4
    var ticks = Ticks.all
    /// Size of the numerals, or nil for none.
    var numerals: CGFloat?
    /// Where the hand starts, as a share of the radius.
    var handFrom: CGFloat = 0.69
    /// Percent left, drawn as one tick per percent inside the ring.
    var scale: Double?
    /// Size of the times written outside the ring, or nil for none.
    var times: CGFloat?
    var timeInk: ThemePalette?

    var body: some View {
        Canvas { context, size in
            let center = CGPoint(x: size.width / 2, y: size.height / 2)
            drawRing(context, center)
            if let scale { drawScale(context, center, scale) }
            drawWindow(context, center)
            if let times, let timeInk { drawTimes(context, center, size, times, timeInk) }
        }
        .multilineTextAlignment(.center)
        .accessibilityHidden(true)
    }

    /// Draws the window in as the page appears, and lets the hand and the arc
    /// glide to a new reading.
    func moving(_ motion: Motion) -> some View {
        let end = plan.end ?? plan.now
        return Tween(
            AnimatablePair(
                AnimatablePair(plan.now.timeIntervalSinceReferenceDate, end.timeIntervalSinceReferenceDate),
                motion.reveal)
        ) { value in
            var face = self
            face.plan.move(
                now: Date(timeIntervalSinceReferenceDate: value.first.first),
                end: Date(timeIntervalSinceReferenceDate: value.first.second))
            face.plan.reveal(value.second, fromStart: scale != nil)
            return face
        }
    }

    private var isClock: Bool { plan.face == .clock }
    /// Half the clear space on each side of the hand.
    private var clearance: CGFloat { max(1.8, weight * 0.62) }
    /// Drawn short where a long one would strike through the two dates.
    private var handStart: CGFloat {
        if !isClock, numerals != nil, let hand = plan.hand, Polar.distance(0, hand) < 36 { return 0.87 }
        return handFrom
    }
    private var tickEnd: CGFloat { radius - max(4.5, weight * 2) }

    private func drawRing(_ context: GraphicsContext, _ center: CGPoint) {
        // The rim fills only the part of the turn the window leaves free.
        let gap = weight / 2 + 1
        if let first = plan.arcs.first, let last = plan.arcs.last {
            if last.to - first.from < 359 {
                context.arc(center, radius, last.to, first.from + 360, ink.rim, 0.8, lead: gap, trail: gap)
            }
        } else {
            context.arc(center, radius, 0, 360, ink.rim, 0.8)
        }
        guard ticks != .none else { return }
        let marks = plan.marks
        let length = radius * 0.03
        if ticks == .all || ticks == .sparse {
            let minor = ticks == .all ? marks.minor : marks.sparse
            context.radial(center, tickEnd - length, tickEnd, minor, ink.tick, 0.8)
        }
        let majors = ticks == .quarters && isClock ? [0, 90, 180, 270] : marks.major
        context.radial(center, tickEnd - length * 1.8, tickEnd, majors, ink.hour, radius > 90 ? 1.2 : 1, cap: .round)
        guard let numerals else { return }
        var taken: [CGRect] = []
        if case .span(let start, let end) = plan.face {
            taken = drawDates(context, center, start, end, numerals)
        }
        for mark in marks.labels {
            // The hand stands in for the number it covers, and the two dates
            // at the top need their corner of the face.
            if let hand = plan.hand, Polar.distance(hand, mark.angle) < 9 { continue }
            if !isClock, Polar.distance(0, mark.angle) < 33 { continue }
            let text = context.resolve(
                Text(mark.text).font(.system(size: isClock ? numerals : numerals * 0.87)).foregroundStyle(ink.number))
            let bounds = text.measure(in: CGSize(width: 200, height: 100))
            let middle = Polar.point(center, tickEnd - 9 - numerals * 1.05, mark.angle)
            let rect = CGRect(
                x: middle.x - bounds.width / 2, y: middle.y - bounds.height / 2, width: bounds.width,
                height: bounds.height)
            guard !taken.contains(where: { $0.insetBy(dx: -6, dy: -2).intersects(rect) }) else { continue }
            context.draw(text, in: rect)
        }
    }

    /// The window starts and ends at 12 o'clock: its first day on the right of
    /// the mark, its reset on the left, the way the ring runs.
    private func drawDates(
        _ context: GraphicsContext, _ center: CGPoint, _ start: Date, _ end: Date, _ size: CGFloat
    ) -> [CGRect] {
        let y = center.y - radius + 43
        context.radial(center, radius - 50, radius + 5, [0], ink.hour, 1, cap: .round)
        var taken: [CGRect] = []
        for (date, side) in [(start, 1.0), (end, -1.0)] {
            let text = context.resolve(
                Text(Copy.date_(DayKey(date, in: Copy.zone))).font(.system(size: size * 0.87))
                    .foregroundStyle(ink.number))
            let bounds = text.measure(in: CGSize(width: 200, height: 100))
            let rect = CGRect(
                x: center.x + side * 9 - (side < 0 ? bounds.width : 0), y: y - bounds.height / 2,
                width: bounds.width, height: bounds.height)
            context.draw(text, in: rect)
            taken.append(rect)
        }
        return taken
    }

    private func drawWindow(_ context: GraphicsContext, _ center: CGPoint) {
        for arc in plan.arcs where arc.part == .past {
            context.arc(center, radius, arc.from, arc.to, ink.past, weight / 2, lead: 0.5)
        }
        for arc in plan.arcs where arc.part == .unheard {
            context.arc(
                center, radius, arc.from, arc.to, ink.past, weight * 0.4, lead: weight, trail: 1,
                dash: [0.01, weight * 1.5])
        }
        if let hand = plan.hand {
            context.erase {
                $0.radial(center, radius * handStart - 2, radius + weight, [hand], .black, clearance * 2)
            }
        }
        for arc in plan.arcs {
            let atHand = plan.hand.map { abs($0 - arc.from) < 0.01 } ?? false
            let lead = atHand ? clearance : 0.5
            switch arc.part {
            case .past, .unheard: break
            case .left: context.arc(center, radius, arc.from, arc.to, ink.left, weight, lead: lead, trail: 1)
            case .unpaced:
                context.arc(center, radius, arc.from, arc.to, ink.left, weight * 0.4, lead: lead, trail: 1)
            case .gap:
                let width = max(1, weight * 0.4)
                if let hand = plan.hand, hand > arc.from + 0.01, hand < arc.to {
                    context.arc(center, radius, arc.from, hand, ink.gap, width, lead: 1.5, trail: clearance)
                    context.arc(center, radius, hand, arc.to, ink.gap, width, lead: clearance, trail: 1)
                } else {
                    context.arc(center, radius, arc.from, arc.to, ink.gap, width, lead: max(lead, 1.5), trail: 1)
                }
            }
        }
        if let hand = plan.hand {
            context.radial(
                center, radius * handStart, radius + max(2, weight * 1.6), [hand], ink.hand,
                max(1.2, weight * 0.35), cap: .round)
        }
    }

    /// One tick per percent, spread over the window like an even burn: spent
    /// ticks past the hand are how far ahead of pace the quota is.
    private func drawScale(_ context: GraphicsContext, _ center: CGPoint, _ left: Double) {
        guard let start = plan.start, let reset = plan.reset else { return }
        let from = plan.angle(start)
        let sweep = plan.angle(reset) - from
        let (inner, outer) = (radius * 0.74, radius * 0.82)
        let room = Double(inner) * sweep * .pi / 180
        guard let count = [100, 50, 20, 10].first(where: { room / Double($0) >= 2.2 }) else { return }
        let used = 100 - left
        var (unlit, spent, ahead, kept): ([Double], [Double], [Double], [Double]) = ([], [], [], [])
        for index in 0..<count {
            let share = (Double(index) + 0.5) / Double(count)
            let angle = from + sweep * share
            if let head = plan.head, angle > head {
                unlit.append(angle)
            } else if share * 100 > used {
                kept.append(angle)
            } else if let hand = plan.hand, angle > hand {
                ahead.append(angle)
            } else {
                spent.append(angle)
            }
        }
        context.radial(center, inner, outer, unlit, ink.guide, 0.8)
        context.radial(center, inner, outer, spent, ink.tick, 0.8)
        context.radial(center, inner, outer, ahead, ink.warn, 1.3)
        context.radial(center, inner, outer, kept, ink.left, 0.9)
        guard sweep < 330 else { return }
        for (text, angle) in [("100", from - 8), ("0", from + sweep + 5)] {
            context.draw(
                Text(text).font(.system(size: 11)).foregroundStyle(ink.number),
                at: Polar.point(center, (inner + outer) / 2, angle))
        }
    }

    private func drawTimes(
        _ context: GraphicsContext, _ center: CGPoint, _ size: CGSize, _ font: CGFloat,
        _ palette: ThemePalette
    ) {
        func text(_ date: Date) -> String {
            isClock ? Copy.clock(date) : Copy.date_(DayKey(date, in: Copy.zone))
        }
        var items: [RingLabels.Item] = []
        // In order of claim to the spot nearest its angle.
        if let hand = plan.hand { items.append(.init(plan.handLabel, hand, palette.ink, nil)) }
        // Start and reset share 12 o'clock on a long window; each takes a side.
        let aside = isClock ? 0 : Double(font) * 0.95
        // Near the end "Now" is up there too, and the reset still has to read
        // as coming after it.
        let ending = !isClock && (plan.hand ?? 0) > 325
        if !isClock, let end = plan.reset {
            items.append(.init(text(end), plan.angle(end) - aside, palette.ink, ending ? 1 : -1))
        }
        if let date = plan.runsOut, let end = plan.end {
            var label = text(date)
            if !isClock, date.timeIntervalSince(plan.now) < 6 * 86_400 {
                label = Copy.weekdayShort(DayKey(date, in: Copy.zone).weekday) + "\n" + Copy.clock(date)
            }
            // Clockwise is later: just ahead of the hand it may not slide back past it.
            let isNext = plan.hand.map { (0..<24).contains(plan.angle(end) - $0) } ?? false
            items.append(.init(label, plan.angle(end), ink.warn, ending ? 0 : isNext ? 1 : -1))
        }
        if isClock, let end = plan.reset { items.append(.init(text(end), plan.angle(end), palette.ink, end < plan.now ? -1 : 1)) }
        if let from = plan.start {
            items.append(.init(text(from), plan.angle(from) + aside, palette.secondary, isClock ? -1 : 1))
        }
        RingLabels.draw(items, context, center, radius + 11, size, font: font)
    }
}

/// Labels around a ring that slide along it until none overlap.
enum RingLabels {
    struct Item {
        var text: String
        var angle: Double
        var color: Color
        /// Which way to slide: 1 clockwise, -1 back. 0 gives way to the labels
        /// before it; nil is always drawn, where it belongs.
        var direction: Double?
        init(_ text: String, _ angle: Double, _ color: Color, _ direction: Double?) {
            (self.text, self.angle, self.color, self.direction) = (text, angle, color, direction)
        }
    }

    static func draw(
        _ items: [Item], _ context: GraphicsContext, _ center: CGPoint, _ radius: CGFloat,
        _ size: CGSize, font: CGFloat
    ) {
        var placed: [CGRect] = []
        let room = CGRect(origin: .zero, size: size).insetBy(dx: 3, dy: -40)
        for item in items {
            let text = context.resolve(Text(item.text).font(.system(size: font)).foregroundStyle(item.color))
            let bounds = text.measure(in: size)
            for step in 0...((item.direction ?? 0) == 0 ? 0 : 45) {
                let angle = item.angle + Double(step) * (item.direction ?? 0)
                let t = angle * .pi / 180
                // Anchored on its near side, so every label clears the ring.
                let anchor = UnitPoint(x: 0.5 - 0.5 * sin(t), y: 0.5 + 0.5 * cos(t))
                let point = Polar.point(center, radius, angle)
                let rect = CGRect(
                    x: point.x - anchor.x * bounds.width, y: point.y - anchor.y * bounds.height,
                    width: bounds.width, height: bounds.height)
                if item.direction != nil {
                    guard room.contains(rect),
                        !placed.contains(where: { $0.insetBy(dx: -8, dy: 0).intersects(rect) })
                    else { continue }
                }
                context.draw(text, in: rect)
                placed.append(rect)
                break
            }
        }
    }
}
