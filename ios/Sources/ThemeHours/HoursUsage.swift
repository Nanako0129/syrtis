import MobileCore
import SwiftUI

struct HoursUsage: View {
    let model: UsageModel
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            UsageHeader(model, context, palette)
                .overlay(alignment: .bottomTrailing) { if hasLegendBesideTotal { legend } }
            if !hasLegendBesideTotal { legend.padding(.top, 8) }
            HoursCalendar(model: model, unit: unit, context: context, palette: palette).padding(.top, 24)
            palette.hairline.frame(height: 1).padding(.top, 18).padding(.bottom, 16)
            UsageBreakdown(model, context, palette)
        }
        .padding(.horizontal, ThemeContext.margin)
        .padding(.top, context.insets.top + 4).padding(.bottom, context.insets.bottom + 12)
        .frame(width: context.size.width, alignment: .topLeading)
        .frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }

    /// The line it shares holds the average and its note, which leave no room
    /// once the text grows.
    private var hasLegendBesideTotal: Bool { context.typeScale <= 1 }

    /// What one full line is worth, so the highest day needs at most ten. Never
    /// under ten cents, the least the legend can state.
    private var unit: Double {
        let peak = model.peak?.value ?? 0
        guard peak > 0 else { return 1 }
        let magnitude = pow(10, floor(log10(peak / 10)))
        return max(0.1, [1, 2, 5, 10].map { $0 * magnitude }.first { peak / $0 <= 10 } ?? 10 * magnitude)
    }

    private var legend: some View {
        HStack(spacing: 7) {
            Capsule().fill(palette.line).frame(width: HoursCalendar.line, height: 1)
            Text(Copy.perLine(model.short(unit))).font(context.font(12))
                .foregroundStyle(palette.secondary)
        }
    }
}

/// The month as a calendar; a day's cost is a stack of lines, each worth
/// `unit`, the top one cut to the remainder.
struct HoursCalendar: View {
    let model: UsageModel
    let unit: Double
    let context: ThemeContext
    let palette: ThemePalette

    static let line: CGFloat = 34
    private static let pitch: CGFloat = 4

    /// Whole dollars, with cents only where they are most of the amount.
    private func short(_ amount: Double) -> String {
        model.unit == .cost && amount < 10 && amount != amount.rounded()
            ? model.text(amount) : model.short(amount.rounded())
    }

    private struct Week {
        var days: [UsageModel.DayPoint?]
        /// Where the bottom line sits.
        var base: CGFloat = 0
        /// Where the next week begins, stacks and all.
        var end: CGFloat = 0
    }

    /// 0 = Monday, as in `DayKey`.
    private var firstWeekday: Int {
        let locale = Copy.language.map(Locale.init(identifier:)) ?? .current
        return (locale.calendar.firstWeekday + 5) % 7
    }

    private var numberHeight: CGFloat { 15 * context.typeScale }

    private func isLabelled(_ day: UsageModel.DayPoint) -> Bool {
        day.value ?? 0 > 0 && (day.isLatest || day.day == model.peak?.day)
    }

    private var layout: (weeks: [Week], height: CGFloat) {
        let lead = (model.month.weekday - firstWeekday + 7) % 7
        var cells: [UsageModel.DayPoint?] = Array(repeating: nil, count: lead) + model.days
        while cells.count % 7 != 0 { cells.append(nil) }
        var y: CGFloat = 16 * context.typeScale + 12
        var weeks: [Week] = []
        for start in stride(from: 0, to: cells.count, by: 7) {
            var week = Week(days: Array(cells[start..<start + 7]))
            let days = week.days.compactMap(\.self)
            let most = ceil((days.compactMap(\.value).max() ?? 0) / unit)
            week.base = y + max(0, CGFloat(most) - 1) * Self.pitch
            y = week.base + 4 + numberHeight + (days.contains(where: isLabelled) ? numberHeight : 0) + 13
            week.end = y - 6.5
            weeks.append(week)
        }
        return (weeks, y - 13)
    }

    var body: some View {
        let (weeks, height) = layout
        Tween(context.motion.reveal) { reveal in canvas(weeks, reveal: reveal) }
            .frame(height: height)
            .accessibilityElement()
            .speaksDays(model, context)
            .readsDays(context) { point in
                let step = (context.size.width - 2 * ThemeContext.margin - Self.line) / 6
                let column = min(6, max(0, Int((point.x + (step - Self.line) / 2) / step)))
                let week = weeks.first { point.y < $0.end } ?? weeks.last
                return week?.days[column]?.day
            }
    }

    private func canvas(_ weeks: [Week], reveal: Double) -> some View {
        Canvas { canvas, size in
            let step = (size.width - Self.line) / 6
            for column in 0..<7 {
                text(
                    canvas, Copy.weekdayNarrow((firstWeekday + column) % 7), palette.secondary,
                    CGPoint(x: CGFloat(column) * step, y: 0))
            }
            for week in weeks {
                for (column, day) in week.days.enumerated() {
                    guard let day else { continue }
                    let drawn = Motion.stagger(reveal, day.day - 1, of: model.days.count)
                    draw(day, drawn, canvas, x: CGFloat(column) * step, step: step, base: week.base)
                }
            }
        }
    }

    /// `drawn` is how much of the day's stack is there, from the bottom.
    private func draw(
        _ day: UsageModel.DayPoint, _ drawn: Double, _ canvas: GraphicsContext, x: CGFloat, step: CGFloat, base: CGFloat
    ) {
        let isLit = day.day == model.lit?.day
        // Only the lines step back: the words still have to be read.
        var stack = canvas
        stack.opacity = isLit || model.selectedDay == nil ? 1 : 0.4
        let lines = (day.value ?? 0) / unit * drawn
        let color = isLit ? palette.accent : palette.line
        for index in 0..<Int(ceil(lines)) {
            // A remainder too short to read is a speck, unless it is all there is.
            let length = Self.line * min(1, lines - Double(index))
            if index > 0, length < 2 { continue }
            let y = base - CGFloat(index) * Self.pitch
            var path = Path()
            path.move(to: CGPoint(x: x, y: y))
            path.addLine(to: CGPoint(x: x + max(2, length), y: y))
            stack.stroke(path, with: .color(color), lineWidth: isLit ? 1.6 : 1)
        }
        // At large text sizes the word can reach the next day's number.
        let today = Copy.today(model.today)
        // Measured for that one day only: this runs for each day of each frame.
        let isNamed = day.isLatest && model.today.label == .today
            && canvas.resolve(Text(today).font(context.font(11)))
                .measure(in: CGSize(width: 400, height: 100)).width <= step - 5
        text(
            canvas, isNamed ? today : String(day.day),
            isLit ? palette.accent : palette.secondary, CGPoint(x: x, y: base + 4))
        if isLabelled(day), let amount = day.value {
            text(
                canvas, short(amount),
                day.isLatest ? palette.accent : palette.ink, CGPoint(x: x, y: base + 4 + numberHeight))
        }
    }

    private func text(_ canvas: GraphicsContext, _ string: String, _ color: Color, _ point: CGPoint) {
        canvas.draw(
            Text(string).font(context.font(11)).monospacedDigit().foregroundStyle(color), at: point,
            anchor: .topLeading)
    }
}
