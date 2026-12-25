import MobileCore
import SwiftUI

struct ContourUsage: View {
    let model: UsageModel
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            UsageHeader(model, context, palette)
            CoreChart(model: model, context: context, palette: palette).padding(.top, 18)
            UsageBreakdown(model, context, palette).padding(.top, 22)
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, ThemeContext.margin)
        .padding(.top, context.insets.top - 4).padding(.bottom, context.insets.bottom + 8)
        .frame(width: context.size.width, alignment: .leading)
        .frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }
}

/// Lines of equal cost laid down like sediment, one core for each day.
struct CoreChart: View {
    let model: UsageModel
    let context: ThemeContext
    let palette: ThemePalette

    /// How the amounts become lines. The layer is a whole part of the axis
    /// step, so the axis always lies on a layer.
    struct Scale {
        var layer: Double
        /// Every so many layers is drawn brighter.
        var index: Int
        var spacing: CGFloat
        var step: Double
        var height: CGFloat

        init(peak: Double, step: Double, target: CGFloat) {
            let steps = max(peak / step, 0.1)
            func spacing(_ parts: Int) -> CGFloat { target / CGFloat(steps * Double(parts)) }
            let parts = [10, 20, 40].min { abs(spacing($0) - 3.5) < abs(spacing($1) - 3.5) }!
            self.step = step
            self.layer = step / Double(parts)
            self.index = parts == 10 ? 5 : 10
            // Closer than 3 points the lines close up; past 4 they stop
            // reading as one core. The chart's height gives instead.
            self.spacing = min(4, max(3, spacing(parts)))
            self.height = CGFloat(peak / layer) * self.spacing
        }

        func rise(_ amount: Double) -> CGFloat { CGFloat(amount / layer) * spacing }
    }

    private var small: Font { context.font(11) }

    var body: some View {
        let peak = model.peak
        let scale = Scale(peak: max(peak?.value ?? 0, 0.01), step: model.axis.step, target: 170)
        let line = context.scaled(13) * 1.3
        // A lower latest day needs its own row above the peak's label.
        let head = peak?.isLatest ?? true ? line + 6 : 2 * line + 8
        let foot = context.scaled(11) * 1.3 + 9
        Tween(context.motion.reveal) { reveal in
            Canvas { canvas, size in
                draw(&canvas, size, scale, reveal, base: size.height - foot, head: head, line: line)
            }
        }
        .frame(height: head + scale.height + foot)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(model.summary)
        .readsDays(context) { point in
            Int(point.x / pitch(context.size.width - 2 * ThemeContext.margin)) + 1
        }
    }

    /// Axis amounts stand in the days still to come; late in the month they
    /// get a margin of their own.
    private func pitch(_ width: CGFloat) -> CGFloat {
        let label = CGFloat(model.short(model.axis.top).count) * context.scaled(11) * 0.64
        let days = CGFloat(model.days.count)
        let free = width / days * CGFloat(model.days.count - (model.days.last { $0.value != nil }?.day ?? 0))
        return (free >= label + 6 ? width : width - label - 8) / days
    }

    private func draw(
        _ canvas: inout GraphicsContext, _ size: CGSize, _ scale: Scale, _ reveal: Double, base: CGFloat,
        head: CGFloat, line: CGFloat
    ) {
        let days = model.days
        let latest = days.first(where: \.isLatest)
        let ink = IslandInk.fresh(context.scheme)

        let ticks = stride(from: scale.step, through: max(model.peak?.value ?? 0, 0), by: scale.step).map {
            ($0, canvas.resolve(Text(model.short($0)).font(small).foregroundStyle(palette.secondary)))
        }
        let pitch = pitch(size.width)
        let selected = model.selectedDay
        let bar = pitch * 0.64
        func x(_ day: Int) -> CGFloat { (CGFloat(day) - 0.5) * pitch }

        func rule(_ y: CGFloat, from start: CGFloat, to end: CGFloat, _ color: Color, _ width: CGFloat) {
            canvas.fill(
                Path(CGRect(x: start, y: y - width / 2, width: end - start, height: width)), with: .color(color))
        }
        for (amount, text) in ticks {
            let y = base - scale.rise(amount)
            rule(y, from: 0, to: size.width, palette.hairline, 0.7)
            canvas.draw(text, at: CGPoint(x: size.width, y: y - 2), anchor: .bottomTrailing)
        }
        rule(base, from: 0, to: size.width, palette.hairline, 1)

        /// How much of a day's core has been laid down.
        func laid(_ day: Int) -> Double {
            Motion.stagger(reveal, day - 1, of: latest?.day ?? days.count)
        }
        for day in days {
            guard let amount = day.value.map({ $0 * laid(day.day) }), amount > 0 else { continue }
            let (left, right) = (x(day.day) - bar / 2, x(day.day) + bar / 2)
            // The day being read, or else the latest, is the lit one.
            let isLit = selected.map { $0 == day.day } ?? day.isLatest
            canvas.opacity = selected == nil || isLit ? 1 : 0.45
            let color = isLit ? ink.lit : ink.dim
            var layer = 1
            // The top line marks the exact amount; a layer just under it would
            // blur it.
            while Double(layer) < amount / scale.layer - 0.3 {
                let bright = layer % scale.index == 0
                rule(
                    base - CGFloat(layer) * scale.spacing, from: left, to: right,
                    color.opacity(isLit ? (bright ? 1 : 0.8) : (bright ? 0.9 : layerOpacity)),
                    bright ? 0.9 : 0.65)
                layer += 1
            }
            rule(
                base - scale.rise(amount), from: left, to: right,
                isLit ? ink.shore : palette.ink.opacity(0.7), isLit ? 1.8 : 1.1)
        }
        canvas.opacity = 1

        // The page's figure names the day being read; labels would only compete.
        if selected == nil, let latest, let amount = latest.value {
            let text = canvas.resolve(
                Text(model.text(amount)).font(context.font(13)).foregroundStyle(palette.ink))
            let half = text.measure(in: size).width / 2
            let centre = min(max(x(latest.day), half), size.width - half)
            canvas.draw(text, at: CGPoint(x: centre, y: line), anchor: .bottom)
            if let peak = model.peak, !peak.isLatest, let most = peak.value {
                // Comes down from the label to meet the core as it rises.
                let top = line + 3
                dropLine(
                    &canvas, x(latest.day), from: top,
                    to: top + (base - scale.rise(amount) - 4 - top) * laid(latest.day))
                let label = canvas.resolve(Text(model.text(most)).font(small).foregroundStyle(palette.secondary))
                let wide = label.measure(in: size).width
                // Kept clear of the line that joins the latest day to its label.
                let right = min(x(peak.day) + wide / 2, x(latest.day) - 5)
                canvas.draw(label, at: CGPoint(x: max(0, right - wide), y: head - 4), anchor: .bottomLeading)
            }
        }

        let last = days.count
        let named = selected ?? latest?.day
        for day in [1, 8, 15, 22, last].filter({ $0 != named }) + [named].compactMap(\.self) {
            let isNamed = day == named
            if !isNamed, let named, abs(day - named) < 4 { continue }
            let text = canvas.resolve(
                Text(day == latest?.day ? latestTick : "\(day)").font(small)
                    .foregroundStyle(isNamed ? palette.accent : palette.secondary))
            let half = text.measure(in: size).width / 2
            canvas.draw(
                text, at: CGPoint(x: min(max(x(day), half), size.width - half), y: base + 8), anchor: .top)
        }
    }

    private var layerOpacity: Double { context.isDark ? 0.45 : 0.8 }

    private func dropLine(_ canvas: inout GraphicsContext, _ x: CGFloat, from top: CGFloat, to bottom: CGFloat) {
        guard bottom > top else { return }
        canvas.fill(
            Path(CGRect(x: x - 0.35, y: top, width: 0.7, height: bottom - top)),
            with: .color(palette.line.opacity(0.7)))
    }

    /// "Today" when it is, otherwise the day's number.
    private var latestTick: String {
        if case .day(let day) = model.today.label { return "\(day.day)" }
        var figure = model.today
        figure.label = .today
        return Copy.today(figure)
    }
}
