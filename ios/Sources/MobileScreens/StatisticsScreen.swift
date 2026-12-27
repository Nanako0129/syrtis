import MobileCore
import SwiftUI

// Each screen fills `context.size` like a theme's own screens do, and never
// scrolls by itself. `theme` supplies the palette and the glyph.

/// Everything the snapshot has: the total, the daily heat map and the months.
public struct StatisticsScreen: View {
    let model: StatsModel?
    let theme: any MobileTheme
    let context: ThemeContext
    @State private var reading = DayReading()
    /// Chosen with a tap.
    @State private var month: DayKey?

    public init(_ model: StatsModel?, _ theme: any MobileTheme, _ context: ThemeContext) {
        self.model = model
        self.theme = theme
        self.context = context
    }

    private var palette: ThemePalette { theme.palette(context.scheme) }
    private var width: CGFloat { context.size.width - ThemeContext.margin * 2 }

    public var body: some View {
        ScreenPage(context: context, palette: palette, top: 20, bottom: 14) {
            if let model {
                StatsTotal(model: model, context: context, palette: palette, month: month, reading: reading)
                figures(model).padding(.top, 34)
                HeatMap(
                    model: model, context: context, palette: palette, width: width, month: month, reading: reading
                )
                    .padding(.top, context.prefersList ? 34 : 24)
                Text(Copy.byMonth(model.unit)).font(context.font(13)).foregroundStyle(palette.secondary)
                    .accessibilityAddTraits(.isHeader).padding(.top, 32).padding(.bottom, 14)
                if context.prefersList {
                    MonthList(model: model, context: context, palette: palette, month: month, choose: choose)
                } else {
                    MonthStacks(
                        model: model, context: context, palette: palette, width: width, month: month, choose: choose
                    )
                        .fillsPage(190...280)
                }
            } else {
                empty
            }
        }
        .sensoryFeedback(.selection, trigger: month)
    }

    /// A second time takes it back. A day still chosen, which only VoiceOver
    /// leaves behind, would keep its figure in the month's place.
    private func choose(_ new: DayKey) {
        reading.read(nil)
        withAnimation(.snappy(duration: 0.25)) { month = month == new ? nil : new }
    }

    @ViewBuilder private func figures(_ model: StatsModel) -> some View {
        let isRecord = model.currentStreak > 0 && model.currentStreak == model.longestStreak
        let note = isRecord
            ? Copy.isLongest
            : model.longestStreak == 0 ? "" : "\(Copy.longestStreak) \(Copy.days(model.longestStreak))"
        if context.prefersList {
            VStack(alignment: .leading, spacing: 10) {
                row(Copy.activeDays, Copy.days(model.activeDays))
                row(Copy.activeAverage, model.text(model.averageActive))
                row(Copy.currentStreak, Copy.days(model.currentStreak))
                if isRecord {
                    Text(note).font(context.font(13)).foregroundStyle(palette.secondary)
                        .frame(maxWidth: .infinity, alignment: .trailing)
                } else {
                    row(Copy.longestStreak, Copy.days(model.longestStreak))
                }
            }
        } else {
            HStack(alignment: .top, spacing: 0) {
                column(Copy.activeDays) { value(Copy.days(model.activeDays)) }
                    .frame(width: width * 0.31, alignment: .leading)
                column(Copy.activeAverage) { value(model.text(model.averageActive)) }
                    .frame(width: HeatMap.streakColumn(width) - width * 0.31, alignment: .leading)
                column(Copy.currentStreak) {
                    ViewThatFits(in: .horizontal) {
                        HStack(alignment: .firstTextBaseline, spacing: 8) {
                            value(Copy.days(model.currentStreak))
                            if !note.isEmpty { small(note) }
                        }
                        VStack(alignment: .leading, spacing: 0) {
                            value(Copy.days(model.currentStreak))
                            small(note)
                        }
                        VStack(alignment: .leading, spacing: 0) {
                            value(Copy.days(model.currentStreak))
                            small(Copy.longestStreak)
                            small(Copy.days(model.longestStreak))
                        }
                    }
                }
            }
        }
    }

    private func column(_ title: String, @ViewBuilder _ content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            small(title)
            content()
        }
        .accessibilityElement(children: .combine)
    }

    private func value(_ text: String) -> some View {
        Text(context.figure(text, size: 24)).lineLimit(1).fixedSize()
    }

    private func small(_ text: String) -> some View {
        Text(text).font(context.font(13)).foregroundStyle(palette.secondary).lineLimit(1).fixedSize()
    }

    private func row(_ title: String, _ value: String) -> some View {
        HStack(alignment: .firstTextBaseline) {
            Text(title).font(context.font(13)).foregroundStyle(palette.secondary)
            Spacer(minLength: 12)
            Text(context.figure(value, size: 24)).lineLimit(1).fixedSize()
        }
        .accessibilityElement(children: .combine)
    }

    private var empty: some View {
        VStack(spacing: 20) {
            Canvas { canvas, size in
                // The heat map's own grid with nothing recorded in it.
                let pitch = size.width / 9
                for column in 0..<9 {
                    for row in 0..<7 {
                        let cell = CGRect(
                            x: CGFloat(column) * pitch + 1.5, y: CGFloat(row) * pitch + 1.5,
                            width: pitch - 3, height: pitch - 3)
                        canvas.stroke(Path(cell), with: .color(palette.secondary.opacity(0.4)), lineWidth: 0.8)
                    }
                }
            }
            .frame(width: 126, height: 98).accessibilityHidden(true)
            Text(Copy.headline(.empty, nil, source: "", now: context.now)).font(context.font(17))
                .foregroundStyle(palette.secondary).multilineTextAlignment(.center)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .fillsPage(240...2000)
    }
}

/// The day under the finger. Only the few views that show it read it, so that
/// moving on by a day does not build the page again.
@Observable @MainActor final class DayReading {
    private(set) var day: DayKey?

    func read(_ new: DayKey?) {
        if new != day { withAnimation(.snappy(duration: 0.25)) { day = new } }
    }
}

private struct StatsTotal: View {
    let model: StatsModel
    let context: ThemeContext
    let palette: ThemePalette
    let month: DayKey?
    let reading: DayReading

    /// The control beside the title is the system's, and costly to build: it
    /// stays out of the parts that change with the day.
    var body: some View {
        // Another Mac may have nothing of the month that was chosen.
        let month = model.months.first { $0.key == month }?.key
        VStack(alignment: .leading, spacing: 1) {
            HStack(spacing: 8) {
                StatsTitle(model: model, context: context, month: month, reading: reading)
                Spacer(minLength: 0)
                UnitPicker(context, palette)
            }
            StatsAmount(model: model, context: context, month: month, reading: reading)
            Text(model.unit == .cost ? Copy.listPrice : Copy.unitName(.tokens)).font(context.font(13))
                .foregroundStyle(palette.secondary)
        }
    }
}

private struct StatsTitle: View {
    let model: StatsModel
    let context: ThemeContext
    let month: DayKey?
    let reading: DayReading

    var body: some View {
        let title = reading.day.map(Copy.date_) ?? month.map(Copy.month) ?? Copy.since(model.firstDay, to: model.lastDay)
        Text(title).font(context.font(15, .medium)).lineLimit(1)
            .minimumScaleFactor(reading.day == nil ? 0.8 : 1).contentTransition(.numericText())
    }
}

private struct StatsAmount: View {
    let model: StatsModel
    let context: ThemeContext
    let month: DayKey?
    let reading: DayReading

    var body: some View {
        let day = reading.day
        let chosen = month.flatMap { key in model.months.first { $0.key == key } }
        let amount = day.map { model.daily[$0] ?? 0 } ?? chosen?.value ?? model.total
        let text = model.text(amount)
        Text(text).font(context.font(44, .light)).tracking(-1.2)
            // Shrinking to fit means setting the text several times over, so
            // only where it may be needed.
            .lineLimit(1).minimumScaleFactor(text.count > 9 || context.prefersList ? 0.6 : 1).rolling(amount)
            .countsFrames(while: day != nil, "statistics")
            .sensoryFeedback(.selection, trigger: day) { $1 != nil }
    }
}
