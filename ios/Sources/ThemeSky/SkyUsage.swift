import MobileCore
import SwiftUI

/// The month as lights over the water, one for each day, today's the brightest.
struct SkyUsage: View {
    let model: UsageModel
    let context: ThemeContext
    let mood: SkyMood

    init(_ model: UsageModel, _ context: ThemeContext) {
        self.model = model
        self.context = context
        mood = .mood(.runsOutEarly, dark: context.isDark)
    }

    var body: some View {
        SkyPage(context: context, mood: mood, state: .runsOutEarly, scene: scene) {
            VStack(alignment: .leading, spacing: 0) {
                UsageHeader(model, context, mood.palette, showsTotal: false)
                Text(model.figureText).font(context.font(60, .thin))
                    .tracking(-0.04 * context.scaled(60)).foregroundStyle(mood.ink.color())
                    .rolling(model.figure)
                    .lineLimit(1).minimumScaleFactor(0.5).padding(.leading, -3)
                    .frame(height: context.scaled(60) * 1.02)
                Text(model.figureNote).contentTransition(.numericText()).font(context.font(13))
                    .foregroundStyle(mood.secondary.color()).padding(.top, 5).skySlot(.statement)
                Spacer(minLength: 230)
                    .accessibilityElement(children: .ignore).speaksDays(model, context)
            }
            .padding(.horizontal, ThemeContext.margin).padding(.top, context.insets.top)
            .frame(width: context.size.width, alignment: .topLeading)
            .frame(minHeight: context.size.height * 0.498, alignment: .top)
            .fixedSize(horizontal: false, vertical: true)
            .readsDays(context) { point in
                let (first, step) = columns(context.size.width)
                return Int(((point.x - first) / step).rounded()) + 1
            }
            .skySlot(.horizon)

            Spacer().frame(height: 30 + context.scaled(20))
            UsageBreakdown(model, context, mood.palette).padding(.top, 18).padding(.bottom, 14)
                .padding(.horizontal, 20).skyGlass(context, dark: mood.isDark).padding(.horizontal, 20)
        }
    }

    private var latest: UsageModel.DayPoint? { model.days.last { $0.isLatest } }

    private func scene(_ size: CGSize, _ horizon: CGFloat, _ slots: [SkySlot: CGFloat]) -> some View {
        // Room above the highest day for its figure.
        let ceiling = (slots[.statement] ?? 0) + 28 + context.scaled(15) * 1.3
        return ZStack(alignment: .topLeading) {
            Tween(context.motion.reveal) { reveal in
                Canvas { ctx, size in draw(ctx, size, horizon, ceiling, reveal) }
            }
            if let lit = model.lit, lit.value != nil {
                SkyGlitter(context: context, mood: mood, x: x(size)(lit.day), horizon: horizon, width: 10, count: 6, words: 0)
            }
        }
    }

    /// Where the first day stands, and how far apart the days are.
    private func columns(_ width: CGFloat) -> (first: CGFloat, step: CGFloat) {
        // Late in the month the last days would run under the axis figures.
        let last = model.days.last { $0.value != nil }?.day ?? 1
        let right = width - (last > model.days.count - 5 ? 64 : 27)
        return (27, (right - 27) / CGFloat(max(1, model.days.count - 1)))
    }

    private func x(_ size: CGSize) -> (Int) -> CGFloat {
        let (first, step) = columns(size.width)
        return { first + CGFloat($0 - 1) * step }
    }

    private func draw(
        _ ctx: GraphicsContext, _ size: CGSize, _ horizon: CGFloat, _ ceiling: CGFloat, _ reveal: Double
    ) {
        let dark = mood.isDark
        let x = x(size)
        let peak = max(model.peak?.value ?? 0, 0.01)
        func y(_ amount: Double) -> CGFloat { horizon - amount / peak * (horizon - ceiling) }

        /// Each day after the one before it: its line, then its light.
        func drawn(_ day: Int) -> (line: CGFloat, light: Double) {
            let part = Motion.stagger(reveal, day - 1, of: latest?.day ?? model.days.count, share: 0.4)
            return (SkyPaint.settled(part, 0, 0.8), SkyPaint.settled(part, 0.6, 1))
        }

        // The sun stands on the day being read, or else on the latest.
        let lit = model.lit
        let quiet = model.selectedDay == nil ? 1 : 0.55
        let rest = lit.flatMap { day in day.value.map { CGPoint(x: x(day.day), y: y($0)) } }
        // Today's light rises on its line instead of coming on at the end.
        let sun = rest.map { CGPoint(x: $0.x, y: horizon + ($0.y - horizon) * drawn(lit?.day ?? 1).line) }
        SkyPaint.shine(ctx, size, mood, horizon: horizon, light: sun, reach: dark ? 0.8 : 0.6)
        SkyPaint.edge(ctx, size, mood, horizon: horizon)

        // Pale dots vanish on a light sky, so there they are ink instead.
        let light = dark ? SkyColor(0xFFE9CC) : SkyColor(0x2C5262)
        let accent = dark ? SkyColor(0xFFE3C2) : mood.status

        // What today's figure must not cover.
        var taken: [CGRect] = []
        for value in stride(from: model.axis.step, to: peak, by: model.axis.step) {
            let at = y(value)
            SkyPaint.line(
                ctx, from: CGPoint(x: 24, y: at), to: CGPoint(x: size.width - 24, y: at),
                dark ? .white.opacity(0.13) : mood.ink.color(0.14), 0.5)
            let text = ctx.resolve(
                Text(model.short(value)).font(context.font(11)).monospacedDigit()
                    .foregroundStyle(dark ? Color(hex: 0xD3DCDF) : mood.secondary.color()))
            let extent = text.measure(in: size)
            let rect = CGRect(
                x: size.width - 24 - extent.width, y: at - 3 - extent.height, width: extent.width, height: extent.height)
            ctx.draw(text, in: rect)
            taken.append(rect)
        }

        for day in model.days {
            guard let amount = day.value, amount > 0, day.day != lit?.day else { continue }
            let share = amount / peak
            let top = CGPoint(x: x(day.day), y: y(amount))
            let drawn = drawn(day.day)
            stem(ctx, top, horizon, light, (0.35 + 0.45 * share) * quiet, 1, drawn: drawn.line)
            SkyPaint.dot(ctx, top, 2 + 1.1 * share, fill: light.color((0.7 + 0.3 * share) * quiet * drawn.light))
            taken.append(CGRect(x: top.x - 4, y: top.y - 4, width: 8, height: horizon - top.y + 4))
            // Its reflection.
            SkyPaint.line(
                ctx, from: CGPoint(x: top.x, y: horizon + 3), to: CGPoint(x: top.x, y: horizon + 7 + 14 * share),
                light.color((0.12 + 0.22 * share) * drawn.light), 1)
        }
        if let sun, let rest, let amount = lit?.value {
            stem(ctx, sun, horizon, dark ? light : accent, 1, 1.5)
            SkyPaint.sun(ctx, sun, 8, mood, horizon: horizon + 8)
            if !dark { ctx.stroke(SkyPaint.circle(sun, 8), with: .color(accent.color()), lineWidth: 1.3) }
            // The page's figure already names the day being read.
            if model.selectedDay == nil { todayFigure(ctx, amount, rest, accent, size, horizon, clearOf: taken) }
        }
        if model.selectedDay == nil, let top = model.peak, !top.isLatest, let amount = top.value, abs(x(top.day) - (sun?.x ?? -200)) > 90 {
            figure(ctx, amount, above: CGPoint(x: x(top.day), y: y(amount)), 4, mood.ink.color(), size)
        }
        days(ctx, lit, accent, x, horizon, size)
    }

    private func days(
        _ ctx: GraphicsContext, _ latest: UsageModel.DayPoint?, _ accent: SkyColor, _ x: (Int) -> CGFloat,
        _ horizon: CGFloat, _ size: CGSize
    ) {
        func label(_ text: String, _ day: Int, _ colour: SkyColor) -> SkyPaint.Label {
            .init(
                text: Text(text).font(context.font(12)).monospacedDigit().foregroundStyle(colour.color()), x: x(day))
        }
        var ticks: [SkyPaint.Label] = []
        if let latest {
            ticks.append(label(model.name(latest), latest.day, accent))
        }
        for day in [1, model.days.count, 10, 20] { ticks.append(label("\(day)", day, mood.secondary)) }
        SkyPaint.labels(ctx, ticks, top: horizon + 25, from: 20, to: size.width - 20)
    }

    private func stem(
        _ ctx: GraphicsContext, _ top: CGPoint, _ horizon: CGFloat, _ colour: SkyColor, _ opacity: Double,
        _ width: CGFloat, drawn: CGFloat = 1
    ) {
        ctx.stroke(
            Path {
                $0.move(to: CGPoint(x: top.x, y: horizon + (top.y - horizon) * drawn))
                $0.addLine(to: CGPoint(x: top.x, y: horizon))
            },
            with: .linearGradient(
                Gradient(colors: [colour.color(opacity), colour.color(opacity * 0.45)]), startPoint: top,
                endPoint: CGPoint(x: top.x, y: horizon)), lineWidth: width)
    }

    /// Above the sun, else beside it, else lifted over the days before it with
    /// a line back to the sun: the first place where it covers nothing.
    private func todayFigure(
        _ ctx: GraphicsContext, _ amount: Double, _ sun: CGPoint, _ colour: SkyColor, _ size: CGSize,
        _ horizon: CGFloat, clearOf taken: [CGRect]
    ) {
        let text = ctx.resolve(
            Text(model.text(amount)).font(context.font(15)).monospacedDigit().foregroundStyle(colour.color()))
        let extent = text.measure(in: size)
        let page = 24...(size.width - 24)
        let x = min(max(sun.x - extent.width / 2, page.lowerBound), page.upperBound - extent.width)
        func isClear(_ rect: CGRect) -> Bool {
            rect.maxX <= size.width - 20 && rect.maxY <= horizon - 3 && !taken.contains { $0.intersects(rect) }
        }
        var rect = CGRect(origin: CGPoint(x: x, y: sun.y - 14 - extent.height), size: extent)
        if !isClear(rect) {
            let beside = [0, -10, 10, -18].map { shift in
                CGRect(origin: CGPoint(x: sun.x + 12, y: sun.y - extent.height / 2 + shift), size: extent)
            }
            if let free = beside.first(where: isClear) {
                rect = free
            } else {
                while rect.minY > 0, !isClear(rect) { rect.origin.y -= 2 }
                SkyPaint.line(
                    ctx, from: CGPoint(x: sun.x, y: sun.y - 8), to: CGPoint(x: sun.x, y: rect.maxY + 1),
                    colour.color(0.5), 0.75)
            }
        }
        ctx.draw(text, in: rect)
    }

    private func figure(
        _ ctx: GraphicsContext, _ amount: Double, above point: CGPoint, _ radius: CGFloat, _ colour: Color,
        _ size: CGSize
    ) {
        let text = ctx.resolve(Text(model.text(amount)).font(context.font(15)).monospacedDigit().foregroundStyle(colour))
        let half = text.measure(in: size).width / 2
        ctx.draw(
            text, at: CGPoint(x: min(max(point.x, 24 + half), size.width - 24 - half), y: point.y - radius - 6),
            anchor: .bottom)
    }
}
