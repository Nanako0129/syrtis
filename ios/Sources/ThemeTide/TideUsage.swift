import MobileCore
import SwiftUI

struct TideUsage: View {
    let model: UsageModel
    let context: ThemeContext
    private var palette: ThemePalette { .tide(context.scheme) }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            UsageHeader(model, context, palette, showsTotal: false)
            Text(model.figureText).font(context.font(52, .thin)).tracking(-1.8)
                .foregroundStyle(context.isDark ? palette.ink : palette.accent)
                .lineLimit(1).minimumScaleFactor(0.6).padding(.leading, -2).rolling(model.figure)
            Text(model.figureNote).contentTransition(.numericText()).font(context.font(13))
                .foregroundStyle(palette.secondary).padding(.top, 2)
            MonthChart(model: model, context: context, palette: palette)
                .padding(.top, 20).padding(.bottom, 24)
            UsageBreakdown(model, context, palette)
        }
        .padding(.horizontal, ThemeContext.margin)
        .padding(.top, context.insets.top - 6).padding(.bottom, context.insets.bottom + 16)
        .frame(width: context.size.width, alignment: .leading)
        .frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }
}

/// The month as columns of water, one a day, on a scale of round amounts.
struct MonthChart: View {
    let model: UsageModel
    let context: ThemeContext
    let palette: ThemePalette

    private let plotHeight = 168.0
    /// Room for a value above the highest column.
    private var headroom: Double { 22 * context.typeScale }

    var body: some View {
        Tween(context.motion.reveal) { reveal in
            Canvas { canvas, size in draw(in: &canvas, size, reveal) }
        }
        .frame(height: headroom + plotHeight + 10 + 17 * context.typeScale)
        .accessibilityElement(children: .ignore)
        .speaksDays(model, context)
        .readsDays(context) { point in
            Int(point.x / pitch(context.size.width - 2 * ThemeContext.margin)) + 1
        }
    }

    private var latest: Int { model.days.last { $0.value != nil }?.day ?? model.days.count }

    /// Amounts sit over the days still to come. Late in the month the columns
    /// give up some width for them and for the latest day's own cost.
    private func pitch(_ width: Double) -> Double {
        let letters = max(
            model.short(model.axis.top).count, model.days.first(where: \.isLatest)?.value.map { model.text($0).count } ?? 0)
        let gutter = Double(letters) * context.scaled(13) * 0.6 + 6
        let even = (width + 2.6) / Double(model.days.count)
        return Double(model.days.count - latest) * even >= gutter ? even : min(even, (width + 2.6 - gutter) / Double(latest))
    }

    private struct Column {
        let point: UsageModel.DayPoint
        let rect: CGRect
    }

    private func draw(in canvas: inout GraphicsContext, _ size: CGSize, _ reveal: Double) {
        let tones = WaterTones.of(.normal, context)
        let bright = context.isDark ? Color(hex: 0xA9E9DC) : tones.dry
        let axis = model.axis
        let ceiling = max(model.peak?.value ?? 0, axis.step)
        let floor = headroom + plotHeight

        let marks = stride(from: axis.step, to: axis.top + axis.step / 2, by: axis.step)
            .filter { $0 <= ceiling }
            .map { value in
                (value, canvas.resolve(
                    Text(model.short(value)).font(context.font(11)).foregroundStyle(palette.secondary)))
            }
        let latestCost = model.days.first(where: \.isLatest)?.value.map {
            canvas.resolve(
                Text(model.text($0)).font(context.font(13, .medium)).foregroundStyle(bright))
        }
        let pitch = pitch(size.width)
        let width = pitch - 2.6
        func height(_ amount: Double) -> Double { plotHeight * amount / ceiling }

        let columns = model.days.compactMap { point -> Column? in
            guard let amount = point.value else { return nil }
            let tall = height(amount)
            return Column(
                point: point,
                rect: CGRect(x: Double(point.day - 1) * pitch, y: floor - tall, width: width, height: tall))
        }
        // The page's figure already names the day being read.
        let costs = model.selectedDay == nil ? values(columns, latestCost, in: canvas, size) : []
        for (text, box) in costs { canvas.draw(text, in: box) }
        let lastEdge = Double(latest) * pitch
        for (value, text) in marks {
            let label = text.measure(in: size)
            let y = floor - height(value)
            let reach = CGRect(
                x: lastEdge, y: y - label.height / 2, width: size.width - lastEdge, height: label.height)
            guard !costs.contains(where: { $0.1.intersects(reach) }) else { continue }
            var line = Path()
            line.move(to: CGPoint(x: lastEdge + 2, y: y))
            line.addLine(to: CGPoint(x: max(lastEdge + 2, size.width - label.width - 5), y: y))
            canvas.stroke(line, with: .color(tones.tick.opacity(0.2)), lineWidth: 0.75)
            canvas.draw(text, at: CGPoint(x: size.width, y: y), anchor: .trailing)
        }

        let water = GraphicsContext.Shading.linearGradient(
            Gradient(colors: [
                tones.fill.opacity(context.isDark ? 0.5 : 1), tones.fill.opacity(context.isDark ? 0.12 : 0.3),
            ]),
            startPoint: CGPoint(x: 0, y: floor - plotHeight),
            endPoint: CGPoint(x: 0, y: floor))
        for (index, column) in columns.enumerated() {
            // The columns fill one after another; the text keeps to their full height.
            let share = Motion.stagger(reveal, index, of: columns.count)
            guard share > 0 else { continue }
            let brim = floor - column.rect.height * share
            let highlighted = column.point.day == model.lit?.day
            canvas.opacity = highlighted || model.selectedDay == nil ? 1 : 0.55
            canvas.fill(
                Path(CGRect(x: column.rect.minX, y: brim, width: width, height: floor - brim)),
                with: highlighted ? .color(bright) : water)
            var depths = Path()
            for value in stride(from: axis.step / 2, to: column.point.value! * share - axis.step * 0.06, by: axis.step / 2) {
                depths.move(to: CGPoint(x: column.rect.minX, y: floor - height(value)))
                depths.addLine(to: CGPoint(x: column.rect.maxX, y: floor - height(value)))
            }
            canvas.stroke(
                depths, with: .color(highlighted ? palette.background.opacity(0.4) : tones.line.opacity(0.45)),
                lineWidth: 0.75)
            if !highlighted {
                var top = Path()
                top.move(to: CGPoint(x: column.rect.minX, y: brim))
                top.addLine(to: CGPoint(x: column.rect.maxX, y: brim))
                canvas.stroke(top, with: .color(context.isDark ? tones.line : tones.surface), lineWidth: 1.25)
            }
        }
        canvas.opacity = 1
        var ground = Path()
        ground.move(to: CGPoint(x: 0, y: floor + 0.5))
        ground.addLine(to: CGPoint(x: size.width, y: floor + 0.5))
        canvas.stroke(ground, with: .color(palette.hairline), lineWidth: 1)

        days(in: &canvas, size, floor: floor, pitch: pitch, bright)
    }

    /// Where the latest day's cost goes, and the highest day's when that is
    /// another one. A cost never sits over a column taller than its own.
    private func values(
        _ columns: [Column], _ latestCost: GraphicsContext.ResolvedText?, in canvas: GraphicsContext,
        _ size: CGSize
    ) -> [(GraphicsContext.ResolvedText, CGRect)] {
        var placed: [(GraphicsContext.ResolvedText, CGRect)] = []
        func box(_ column: Column, _ text: GraphicsContext.ResolvedText, leading: Bool) -> CGRect {
            let label = text.measure(in: size)
            let x = leading ? column.rect.minX : column.rect.maxX - label.width
            return CGRect(
                x: min(max(x, 0), size.width - label.width), y: max(0, column.rect.minY - 5 - label.height),
                width: label.width, height: label.height)
        }
        if let latest = columns.first(where: { $0.point.isLatest }), let latestCost {
            var spot = box(latest, latestCost, leading: false)
            if columns.contains(where: { $0.rect.maxX > spot.minX && $0.rect.minY < spot.maxY && $0.point.day < latest.point.day }) {
                spot = box(latest, latestCost, leading: true)
            }
            placed.append((latestCost, spot))
        }
        if let peak = model.peak, !peak.isLatest, let amount = peak.value, amount > 0,
            let column = columns.first(where: { $0.point.day == peak.day })
        {
            let text = canvas.resolve(
                Text(model.text(amount)).font(context.font(13)).foregroundStyle(palette.secondary))
            var spot = box(column, text, leading: false)
            if let taken = placed.first?.1, taken.insetBy(dx: -8, dy: 0).intersects(spot) {
                spot.origin.x = max(0, taken.minX - 8 - spot.width)
            }
            placed.append((text, spot))
        }
        return placed
    }

    private func days(
        in canvas: inout GraphicsContext, _ size: CGSize, floor: Double, pitch: Double, _ bright: Color
    ) {
        func label(_ text: String, _ colour: Color, _ weight: Font.Weight) -> GraphicsContext.ResolvedText {
            canvas.resolve(Text(text).font(context.font(12, weight)).foregroundStyle(colour))
        }
        let y = floor + 8
        // A month that is over has no day of its own to name.
        let middle = model.lit.map { label(model.name($0), bright, .medium) }
        let wide = middle?.measure(in: size).width ?? 0
        let minX = model.lit.map {
            min(max((Double($0.day) - 0.5) * pitch - 1.3 - wide / 2, 0), size.width - wide)
        } ?? size.width / 2
        if let middle { canvas.draw(middle, at: CGPoint(x: minX, y: y), anchor: .topLeading) }
        let first = label("1", palette.secondary, .regular)
        if first.measure(in: size).width + 8 < minX {
            canvas.draw(first, at: CGPoint(x: 0, y: y), anchor: .topLeading)
        }
        let last = label(String(model.days.count), palette.secondary, .regular)
        let lastWidth = last.measure(in: size).width
        // The end of the last day's column, which is the margin unless the
        // amounts took a gutter.
        let end = min(size.width, Double(model.days.count) * pitch)
        if end - lastWidth - 8 > minX + wide {
            canvas.draw(last, at: CGPoint(x: end - lastWidth, y: y), anchor: .topLeading)
        }
    }
}
