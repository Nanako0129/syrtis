import MobileCore
import SwiftUI

/// One square a day, one column a week. The current streak is outlined and tied
/// to its figure above; the highest day is tied to its amount below.
struct HeatMap: View {
    let model: StatsModel
    let context: ThemeContext
    let palette: ThemePalette
    let width: CGFloat
    /// A month that stands out.
    var month: DayKey?
    let reading: DayReading

    /// Where the streak figure stands above the map, from the left margin.
    static func streakColumn(_ width: CGFloat) -> CGFloat { (width * 0.6877).rounded() }

    /// Weeks narrower than this are not drawn; the oldest are left out instead.
    private static let tightest: CGFloat = 11.6
    private static let widest: CGFloat = 14

    private var gutter: CGFloat { 20.4 * context.typeScale }
    private var fits: Int { max(1, Int((width - gutter) / Self.tightest)) }
    private var isCut: Bool { model.weeks.count > fits }
    /// Short histories keep the full grid and leave the earlier days hollow, so
    /// the map looks the same in the first week as in the thirtieth.
    private var columns: Int {
        min(fits, max(model.weeks.count, Int((width - gutter) / Self.widest)))
    }
    private var weeks: [[DayKey?]] {
        let shown = model.weeks.suffix(columns)
        return Array(repeating: Array(repeating: nil, count: 7), count: columns - shown.count) + shown
    }
    private var pitch: CGFloat { (width - gutter) / CGFloat(columns) }
    private var gap: CGFloat { pitch * 0.2 }
    private var labels: CGFloat { 21 * context.typeScale }
    /// Leaders need the small-type layout, where what they point at is in place.
    private var hasLeaders: Bool { !context.prefersList }
    private var hasStreakLeader: Bool { hasLeaders && !isCut }
    private var above: CGFloat { labels + 7 }
    private var below: CGFloat { hasLeaders ? 16 : 10 }

    var body: some View {
        let weeks = weeks
        VStack(alignment: .leading, spacing: 0) {
            if isCut, let first = weeks.first?.compactMap(\.self).first {
                Text(Copy.since(first, to: model.lastDay)).font(context.font(13)).foregroundStyle(palette.secondary)
                    .padding(.bottom, 4)
            }
            map(weeks).frame(width: width, height: above + pitch * 7 + below)
                .accessibilityElement(children: .ignore).accessibilityIdentifier("heatMap")
                .accessibilityLabel(
                    [Copy.since(model.firstDay, to: model.lastDay), model.top.map {
                        "\(Copy.highestDay) \(Copy.date_($0.day)) \(model.text($0.value))"
                    }].compactMap(\.self).joined(separator: ", "))
                .modifier(SpokenDay(model: model, reading: reading))
                .accessibilityAdjustableAction { direction in
                    let next = reading.day?.adding(days: direction == .increment ? 1 : -1) ?? model.lastDay
                    // Past either end is the whole period again.
                    reading.read(next >= model.firstDay && next <= model.lastDay ? next : nil)
                }
                .contentShape(Rectangle())
                .onHold { point in
                    guard let point else { return reading.read(nil) }
                    let column = min(max(Int((point.x - gutter) / pitch), 0), weeks.count - 1)
                    let row = min(max(Int((point.y - above) / pitch), 0), 6)
                    reading.read(weeks[column][row])
                }
            legend
        }
    }

    private func map(_ weeks: [[DayKey?]]) -> some View {
        ZStack(alignment: .topLeading) {
            // The weeks first, then the streak around them, then what ties the
            // streak and the highest day to their figures.
            Tween(context.motion.reveal) { reveal in
                Canvas { canvas, _ in
                    canvas.translateBy(x: gutter, y: above)
                    drawDays(weeks, reveal.part(0, 0.65), &canvas)
                }
            }
            .modifier(Dimmed(reading: reading))
            Tween(context.motion.reveal) { reveal in
                Canvas { canvas, _ in
                    canvas.translateBy(x: gutter, y: above)
                    drawStreak(weeks, reveal.part(0.62, 0.92), leader: reveal.part(0.85, 1), &canvas)
                    drawHighest(weeks, reveal.part(0.85, 1), &canvas)
                }
            }
            ChosenDay(reading: reading) { day in
                if let (column, row) = position(day, weeks) {
                    let box = cell(column, row)
                    let amount = model.daily[day] ?? 0
                    ZStack {
                        if amount > 0 {
                            Rectangle().fill(Ramp(palette).color(min(amount / model.brightest, 1)))
                                .frame(width: box.width, height: box.height)
                        } else {
                            Circle().fill(palette.secondary.opacity(0.7)).frame(width: 1.8, height: 1.8)
                        }
                        Rectangle().stroke(palette.ink, lineWidth: 1.4).frame(width: pitch, height: pitch)
                    }
                    .position(x: gutter + box.midX, y: above + box.midY)
                }
            }
            ForEach([0, 2, 4, 6], id: \.self) { row in
                label(Copy.weekdayNarrow(row))
                    .frame(height: pitch, alignment: .center)
                    .offset(y: above + CGFloat(row) * pitch - gap / 2)
            }
            ForEach(monthLabels(weeks), id: \.x) { item in
                label(item.text).frame(width: item.width, alignment: .leading)
                    .offset(x: gutter + item.x, y: 7)
            }
        }
    }

    private func label(_ text: String) -> some View {
        Text(text).font(context.font(11)).foregroundStyle(palette.secondary).lineLimit(1).fixedSize()
    }

    private func cell(_ column: Int, _ row: Int) -> CGRect {
        CGRect(
            x: CGFloat(column) * pitch, y: CGFloat(row) * pitch, width: pitch - gap, height: pitch - gap)
    }

    private func drawDays(_ weeks: [[DayKey?]], _ reveal: Double, _ canvas: inout GraphicsContext) {
        let ramp = Ramp(palette)
        let most = model.brightest
        for (column, week) in weeks.enumerated() {
            let shown = Motion.stagger(reveal, column, of: weeks.count, share: 0.4)
            for (row, day) in week.enumerated() {
                let box = cell(column, row)
                // Before the first record, and until a day is drawn in. Days
                // still to come stay blank.
                let isHollow = day == nil
                    && (column < weeks.count - 1 || week.suffix(from: row).contains { $0 != nil })
                if isHollow || day != nil && shown < 1 {
                    canvas.stroke(
                        Path(box.insetBy(dx: 0.4, dy: 0.4)),
                        with: .color(palette.hairline.opacity(isHollow ? 1 : 1 - shown)), lineWidth: 0.6)
                }
                guard let day, shown > 0 else { continue }
                canvas.opacity = stands(day) ? 1 : 0.28
                defer { canvas.opacity = 1 }
                let amount = model.daily[day] ?? 0
                if amount > 0 {
                    canvas.fill(Path(box), with: .color(ramp.color(min(amount / most, 1)).opacity(shown)))
                } else {
                    let dot = CGRect(x: box.midX - 0.9, y: box.midY - 0.9, width: 1.8, height: 1.8)
                    canvas.fill(Path(ellipseIn: dot), with: .color(palette.secondary.opacity(0.7 * shown)))
                }
            }
        }
    }

    private func stands(_ day: DayKey) -> Bool {
        month.map { $0.year == day.year && $0.month == day.month } ?? true
    }

    private func position(_ day: DayKey, _ weeks: [[DayKey?]]) -> (column: Int, row: Int)? {
        for (column, week) in weeks.enumerated() {
            if let row = week.firstIndex(of: day) { return (column, row) }
        }
        return nil
    }

    /// The first day of the streak on the map, or the map's first when it began
    /// before that.
    private func streakStart(_ weeks: [[DayKey?]]) -> (column: Int, row: Int)? {
        guard model.currentStreak > 0 else { return nil }
        return position(model.lastDay.adding(days: 1 - model.currentStreak), weeks) ?? (0, 0)
    }

    private func drawStreak(
        _ weeks: [[DayKey?]], _ reveal: Double, leader leaderReveal: Double, _ canvas: inout GraphicsContext
    ) {
        guard let (a, r) = streakStart(weeks), let (b, s) = position(model.lastDay, weeks) else { return }
        func x(_ column: Int) -> CGFloat { CGFloat(column) * pitch - gap / 2 }
        func y(_ row: Int) -> CGFloat { CGFloat(row) * pitch - gap / 2 }
        func box(_ column: Int, _ from: Int, _ to: Int) -> CGRect {
            CGRect(x: x(column), y: y(from), width: pitch, height: y(to + 1) - y(from))
        }
        var path = Path()
        if a == b {
            path.addRect(box(a, r, s))
        } else if b == a + 1, s < r {
            // Sunday to Monday with no shared edge: two pieces.
            path.addRect(box(a, r, 6))
            path.addRect(box(b, 0, s))
        } else {
            // From the first day, where the leader takes over.
            path.addLines([
                CGPoint(x: x(a), y: y(r)), CGPoint(x: x(a + 1), y: y(r)),
                CGPoint(x: x(a + 1), y: y(0)), CGPoint(x: x(b + 1), y: y(0)),
                CGPoint(x: x(b + 1), y: y(s + 1)), CGPoint(x: x(b), y: y(s + 1)),
                CGPoint(x: x(b), y: y(7)), CGPoint(x: x(a), y: y(7)),
            ])
            path.closeSubpath()
        }
        canvas.stroke(
            path.drawn(reveal), with: .color(palette.ink), style: StrokeStyle(lineWidth: 1.2, lineJoin: .round))

        guard hasStreakLeader else { return }
        let target = Self.streakColumn(width) - gutter + 0.4
        var leader = Path()
        leader.move(to: CGPoint(x: x(a), y: y(r)))
        if abs(target - x(a)) < 8 {
            leader.addLine(to: CGPoint(x: x(a), y: -above))
        } else {
            leader.addLine(to: CGPoint(x: x(a), y: 5 - above))
            leader.addLine(to: CGPoint(x: target, y: 5 - above))
            leader.addLine(to: CGPoint(x: target, y: -above - 4))
        }
        canvas.stroke(leader.drawn(leaderReveal), with: .color(palette.ink), lineWidth: 0.8)
    }

    private func drawHighest(_ weeks: [[DayKey?]], _ reveal: Double, _ canvas: inout GraphicsContext) {
        guard hasLeaders, let top = model.top, let (column, row) = position(top.day, weeks) else { return }
        let box = cell(column, row)
        // Down the middle when nothing is below, otherwise between two weeks.
        let isClear = weeks[column].dropFirst(row + 1).allSatisfy { $0 == nil }
        let x = isClear ? box.midX : box.maxX + gap / 2
        let end = pitch * 7 + below - 2
        // The amount is set flush right; this lands on it from either side.
        let target = max(x, width - gutter - 60)
        var leader = Path()
        leader.move(to: CGPoint(x: x, y: isClear ? box.maxY : box.midY))
        if target > x {
            leader.addLine(to: CGPoint(x: x, y: end - 6))
            leader.addLine(to: CGPoint(x: target, y: end - 6))
        }
        leader.addLine(to: CGPoint(x: target, y: end))
        canvas.stroke(leader.drawn(reveal), with: .color(palette.ink), lineWidth: 0.8)
    }

    private struct MonthLabel {
        var text: String
        var x: CGFloat
        var width: CGFloat
    }

    /// Over the week that holds the 1st, moved aside when the streak's leader
    /// would run through it.
    private func monthLabels(_ weeks: [[DayKey?]]) -> [MonthLabel] {
        let size = context.scaled(11)
        let line = hasStreakLeader ? streakStart(weeks).map { CGFloat($0.column) * pitch - gap / 2 } : nil
        // The first month has no 1st on the map; it is named if there is room
        // before the next.
        let recorded = weeks.firstIndex { $0.contains { $0 != nil } } ?? 0
        let next = weeks.firstIndex { $0.contains { $0?.day == 1 } } ?? weeks.count
        let opening = CGFloat(next - recorded) * pitch > size * 3 || next == weeks.count ? recorded : nil
        var result: [MonthLabel] = []
        for (column, week) in weeks.enumerated() {
            guard let day = week.compactMap(\.self).first(where: { $0.day == 1 })
                ?? (column == opening ? week.compactMap(\.self).first : nil)
            else { continue }
            let text = Copy.monthShort(day)
            let wide = text.reduce(0) { $0 + size * ($1.isASCII ? 0.62 : 1) } + 2
            var x = min(CGFloat(column) * pitch, width - gutter - wide)
            if let line, x - 3 < line, line < x + wide {
                let before = line - wide - 3
                x = line - x < 4 || before < 0 ? line + 5 : before
            }
            result.append(MonthLabel(text: text, x: x, width: wide))
        }
        return result
    }

    private var legend: some View {
        let layout = context.prefersList
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 8)) : AnyLayout(HStackLayout(spacing: 12))
        return layout {
            HStack(spacing: 6) {
                Text(model.short(0))
                HStack(spacing: gap) {
                    ForEach(0..<5) { step in
                        Rectangle().fill(Ramp(palette).color(Double(step) / 4))
                            .frame(width: pitch - gap, height: pitch - gap)
                    }
                }
                Text(model.short(model.top == nil ? 0 : model.brightest) + (model.isCapped ? "+" : ""))
            }
            .font(context.font(11)).foregroundStyle(palette.secondary)
            .padding(.leading, context.prefersList ? 0 : gutter)
            .accessibilityHidden(true)
            if !context.prefersList { Spacer(minLength: 0) }
            if let top = model.top {
                Text(
                    AttributedString("\(Copy.highestDay) \(Copy.date_(top.day)) ").colored(palette.secondary)
                        + AttributedString(model.text(top.value)).colored(palette.ink)
                )
                .font(context.font(13)).minimumScaleFactor(0.75)
            }
        }
        .lineLimit(context.prefersList ? 2 : 1).frame(maxWidth: .infinity, alignment: .leading)
        .opacity(model.top == nil ? 0 : 1)
    }
}

private struct ChosenDay<Content: View>: View {
    let reading: DayReading
    @ViewBuilder let content: (DayKey) -> Content
    var body: some View {
        // It is there at once: a square that fades from place to place blurs.
        if let day = reading.day { content(day).transaction { $0.animation = nil } }
    }
}

private struct Dimmed: ViewModifier {
    let reading: DayReading
    func body(content: Content) -> some View { content.opacity(reading.day == nil ? 1 : 0.28) }
}

private struct SpokenDay: ViewModifier {
    let model: StatsModel
    let reading: DayReading
    func body(content: Content) -> some View {
        content.accessibilityValue(
            reading.day.map { "\(Copy.date_($0)) \(model.text(model.daily[$0] ?? 0))" } ?? "")
    }
}
