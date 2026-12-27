import MobileCore
import SwiftUI

struct DialUsage: View {
    let model: UsageModel
    let context: ThemeContext
    private var palette: ThemePalette { .dial(context) }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            UsageHeader(model, context, palette, showsTotal: false)
                .padding(.horizontal, ThemeContext.margin)
            MonthDial(model: model, context: context)
            // Larger text does not fit inside the ring.
            if context.prefersList {
                Text(model.figureNote).contentTransition(.numericText()).font(context.font(13))
                    .foregroundStyle(palette.secondary).padding(.horizontal, ThemeContext.margin)
                    .padding(.bottom, 8)
            }
            UsageBreakdown(model, context, palette, showsMeter: false)
                .padding(.horizontal, ThemeContext.margin).padding(.top, 8)
        }
        .padding(.top, context.insets.top).padding(.bottom, context.insets.bottom)
        .frame(width: context.size.width, alignment: .leading)
        .frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }
}

/// The month as a dial: day 1 at 12 o'clock, one spoke per day, each bar as
/// long as its cost.
struct MonthDial: View {
    let model: UsageModel
    let context: ThemeContext

    private var side: CGFloat { min(context.size.width - 2 * ThemeContext.margin + 16, 420) }
    private var inner: CGFloat { side * 0.235 }
    private var outer: CGFloat { side * 0.405 }

    var body: some View {
        let palette = ThemePalette.dial(context)
        Canvas { drawScale($0, $1, palette) }
            .multilineTextAlignment(.center)
            .overlay {
                Tween(context.motion.reveal) { reveal in
                    Canvas { drawBars($0, $1, palette, reveal) }
                }
            }
            .overlay {
                VStack(spacing: 3) {
                    Text(model.figureText).font(.system(size: side * 0.095, weight: .thin))
                        .tracking(-0.8).foregroundStyle(palette.ink).rolling(model.figure)
                    if !context.prefersList {
                        Text(model.averageNote).contentTransition(.numericText()).font(context.font(13))
                        if model.unit == .cost, model.selectedDay == nil {
                            Text(Copy.listPrice).font(context.font(11))
                        }
                    }
                }
                .foregroundStyle(palette.secondary).lineLimit(1).minimumScaleFactor(0.6)
                .frame(width: inner * 1.78)
            }
            .frame(width: context.size.width, height: side * 0.92)
            .accessibilityElement(children: .ignore)
            .speaksDays(model, context)
            .readsDays(context) { point in
                // Round the ring; the middle belongs to no day.
                let (x, y) = (point.x - context.size.width / 2, point.y - side * 0.46)
                guard hypot(x, y) > inner * 0.8 else { return model.selectedDay }
                let turn = (atan2(x, -y) / (2 * .pi) + 1).truncatingRemainder(dividingBy: 1)
                return Int((turn * CGFloat(model.days.count)).rounded()) % model.days.count + 1
            }
    }

    private func angle(_ day: Double) -> Double { (day - 1) * 360 / Double(model.days.count) }

    private var perUnit: Double { model.peak?.value.map { $0 > 0 ? Double(outer - inner) / $0 : 0 } ?? 0 }

    /// What stays put while the bars grow.
    private func drawScale(_ context: GraphicsContext, _ size: CGSize, _ palette: ThemePalette) {
        let center = CGPoint(x: size.width / 2, y: size.height / 2)
        let ink = DialInk(self.context, urgent: false)
        let peak = model.peak?.value ?? 0
        func radius(_ amount: Double) -> CGFloat { inner + amount * perUnit }

        context.radial(center, inner, outer, model.days.map { angle(Double($0.day)) }, ink.guide, 1)

        let small = 11 * min(self.context.typeScale, 1.2)
        // One ring, at the round amount nearest half the highest day.
        let step = model.axis.step
        let value = max(1, (peak / 2 / step).rounded()) * step
        if peak > value { drawReference(context, center, radius(value), value, small, ink, palette, reach: radius) }
        drawDays(context, center, size, small + 1, palette)
    }

    /// One day after another, each growing out from the inner ring.
    private func drawBars(_ context: GraphicsContext, _ size: CGSize, _ palette: ThemePalette, _ reveal: Double) {
        let ink = DialInk(self.context, urgent: false)
        let perUnit = perUnit
        let known = model.days.filter { $0.value != nil }
        for (index, day) in known.enumerated() {
            let grown = Motion.stagger(reveal, index, of: known.count)
            guard let amount = day.value, grown > 0 else { continue }
            let at = angle(Double(day.day))
            let isLit = day.day == model.lit?.day
            let width: CGFloat = isLit ? 4 : 3
            let length = amount * perUnit * grown
            var bar = context
            bar.opacity = isLit || model.selectedDay == nil ? 1 : 0.5
            bar.translateBy(x: size.width / 2, y: size.height / 2)
            bar.rotate(by: .degrees(at))
            // A day that cost nothing still happened.
            let rect = amount > 0
                ? CGRect(x: -width / 2, y: -inner - max(length, 1), width: width, height: max(length, 1))
                : CGRect(x: -1, y: -inner - 1, width: 2, height: 2)
            let color = amount <= 0 ? ink.tick : isLit ? palette.line : Color(hex: self.context.isDark ? 0x5E998D : 0x5A8C83)
            bar.fill(Path(roundedRect: rect, cornerRadius: min(width, length) / 2), with: .color(color))
        }
    }

    /// A ring at a round amount, with its label where it hides no bar.
    private func drawReference(
        _ context: GraphicsContext, _ center: CGPoint, _ radius: CGFloat, _ value: Double, _ size: CGFloat,
        _ ink: DialInk, _ palette: ThemePalette, reach: (Double) -> CGFloat
    ) {
        let days = model.days
        let text = context.resolve(
            Text(model.short(value)).font(.system(size: size)).foregroundStyle(palette.secondary))
        let bounds = text.measure(in: CGSize(width: 100, height: 40))
        func box(_ index: Int) -> CGRect {
            let point = Polar.point(center, radius, angle(Double(index) + 1.5))
            return CGRect(
                x: point.x - bounds.width / 2, y: point.y - bounds.height / 2, width: bounds.width,
                height: bounds.height)
        }
        /// How much bar the label would hide.
        func hidden(_ index: Int) -> Int {
            let area = box(index).insetBy(dx: -4, dy: -1)
            return days.reduce(0) { total, day in
                guard let amount = day.value, amount > 0 else { return total }
                return total + stride(from: inner, through: reach(amount), by: 2).count {
                    area.contains(Polar.point(center, $0, angle(Double(day.day))))
                }
            }
        }
        // Searched back from the end of the month, where the empty days are.
        let box = box(days.indices.dropLast().reversed().min { hidden($0) < hidden($1) } ?? 0)
        context.erase { $0.fill(Path(box.insetBy(dx: -3, dy: 0)), with: .color(.black)) }
        var ring = context
        var outside = Path(CGRect(x: -2000, y: -2000, width: 4000, height: 4000))
        outside.addRect(box.insetBy(dx: -3, dy: 0))
        ring.clip(to: outside, style: FillStyle(eoFill: true))
        ring.stroke(
            Path(ellipseIn: CGRect(x: center.x - radius, y: center.y - radius, width: 2 * radius, height: 2 * radius)),
            with: .color(ink.past), lineWidth: 0.8)
        context.draw(text, in: box)
    }

    /// The latest and the highest day carry their amount; the rest is a scale.
    private func drawDays(
        _ context: GraphicsContext, _ center: CGPoint, _ size: CGSize, _ font: CGFloat,
        _ palette: ThemePalette
    ) {
        var items: [RingLabels.Item] = []
        let latest = model.lit
        let marked = [latest, model.peak == latest || model.selectedDay != nil ? nil : model.peak].compactMap(\.self)
        for day in marked {
            let amount = day.value.map { "\n" + model.short($0.rounded()) } ?? ""
            // The highest day gives way to the latest when they are close.
            let away = latest.map { angle(Double(day.day)) - angle(Double($0.day)) } ?? 0
            let direction = day.day == latest?.day ? nil : away.remainder(dividingBy: 360) < 0 ? -1.0 : 1
            items.append(.init(model.name(day) + amount, angle(Double(day.day)), palette.ink, direction))
        }
        for day in [1, 8, 15, 22, model.days.count] where !marked.contains(where: { $0.day == day }) {
            items.append(.init(String(day), angle(Double(day)), palette.secondary, 0))
        }
        RingLabels.draw(items, context, center, outer + 6, size, font: font)
    }
}
