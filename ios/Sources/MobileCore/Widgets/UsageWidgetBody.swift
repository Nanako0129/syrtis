import SwiftUI
import WidgetKit

/// Today's tokens and cost, and the month so far. A widget of its own: money
/// stands on a Home or Lock Screen only when somebody put it there.
public struct UsageWidgetBody: View {
    let snapshot: QuotaSnapshot
    let unit: UsageUnit
    let size: WidgetSize
    let paint: WidgetPaint

    public init(_ snapshot: QuotaSnapshot, unit: UsageUnit, _ theme: any MobileTheme, _ size: WidgetSize, _ context: ThemeContext) {
        self.snapshot = snapshot
        self.unit = unit
        self.size = size
        paint = WidgetPaint(theme, context)
    }

    public var body: some View {
        let model = UsageModel(snapshot, now: paint.context.now, unit: unit)
        let figure = snapshot.usage.figure(now: paint.context.now, freshFor: Freshness.widgetLimit)
        Group {
            switch size {
            case .small: small(model, figure)
            case .medium: medium(model, figure)
            case .large: large(model, figure)
            case .circular: circular(figure)
            case .rectangular: rectangular(model, figure)
            case .inline: Text("\(Copy.today(figure)) \(isCost ? Copy.usd(figure.usd) : Copy.tokens(figure.tokens))")
            }
        }
        .lineLimit(1).minimumScaleFactor(0.7)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .accessibilityElement(children: .combine)
    }

    private var isCost: Bool { unit == .cost }
    /// "at least" when the computer knows that something is missing.
    private func amount(_ value: Double, _ size: CGFloat) -> some View {
        let text = isCost ? (value >= 1000 ? Copy.usdRound(value.rounded()) : Copy.usd(value)) : Copy.count(value)
        return HStack(alignment: .firstTextBaseline, spacing: 4) {
            Text((snapshot.usage.isIncomplete ? "\u{2265}" : "") + text).font(.system(size: size, weight: .light)).monospacedDigit()
                .foregroundStyle(paint.ink).widgetAccentable()
            if !isCost { small("tokens", 12) }
        }
    }
    private func small(_ value: String, _ size: CGFloat = 12) -> some View {
        Text(value).font(.system(size: size)).foregroundStyle(paint.secondary)
    }
    private func other(_ figure: TodayFigure) -> String { isCost ? Copy.tokens(figure.tokens) : Copy.usd(figure.usd) }
    private func main(_ figure: TodayFigure) -> Double { isCost ? figure.usd : Double(figure.tokens) }
    private var stamp: some View { small(paint.context.readingNote(snapshot.usage.readAt), 11) }

    private func small(_ model: UsageModel, _ figure: TodayFigure) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            small(Copy.today(figure))
            amount(main(figure), 29)
            small(other(figure), 13)
            Spacer(minLength: 6)
            MonthBars(model: model, paint: paint, labels: false).frame(height: 40)
            stamp.padding(.top, 5)
        }
        .padding(15)
    }

    /// The month as a picture, and what today's use went to.
    private func large(_ model: UsageModel, _ figure: TodayFigure) -> some View {
        let models = Array(model.models.sorted { $0.value > $1.value }.prefix(4))
        return VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 1) {
                    small(Copy.today(figure), 13)
                    amount(main(figure), 40)
                    small(other(figure), 14)
                }
                Spacer(minLength: 8)
                VStack(alignment: .trailing, spacing: 1) {
                    small(Copy.month(model.month), 13)
                    Text(isCost ? Copy.usd(model.total) : Copy.count(model.total)).font(.system(size: 20, weight: .medium))
                        .monospacedDigit().foregroundStyle(paint.ink).padding(.top, 5)
                    small(Copy.average(isCost ? Copy.usd(model.average) : Copy.count(model.average)))
                }
            }
            MonthBars(model: model, paint: paint, labels: true).frame(minHeight: 70).padding(.vertical, 12)
            ForEach(models) { item in
                paint.rule
                HStack(spacing: 8) {
                    Text(item.name).font(.system(size: 13)).foregroundStyle(paint.ink).truncationMode(.middle)
                    Spacer(minLength: 6)
                    Capsule().fill(paint.hairline).frame(width: 70, height: 4).overlay(alignment: .leading) {
                        Capsule().fill(paint.isTinted ? .white : paint.palette.line).frame(width: max(4, 70 * item.share), height: 4)
                    }
                    Text(isCost ? Copy.usd(item.value) : Copy.count(item.value)).font(.system(size: 13, weight: .medium)).monospacedDigit()
                        .foregroundStyle(paint.ink).frame(width: 62, alignment: .trailing)
                }
                .frame(height: 27)
            }
            HStack {
                if isCost { small(Copy.listPrice, 11) }
                Spacer(minLength: 4)
                stamp
            }
            .padding(.top, 6)
        }
        .padding(16)
    }

    private func circular(_ figure: TodayFigure) -> some View {
        let side = min(paint.context.size.width, paint.context.size.height)
        // Yesterday's must not pass for today's.
        let isPast = if case .day = figure.label { true } else { false }
        return VStack(spacing: 0) {
            Image(systemName: "chart.bar.fill").font(.system(size: side * 0.2)).foregroundStyle(paint.secondary)
            // The unit stands below, so the figure keeps the width.
            Text(isCost ? Copy.usdRound(figure.usd.rounded()) : Copy.compact(figure.tokens))
                .font(.system(size: side * 0.27, weight: .semibold)).monospacedDigit().foregroundStyle(paint.ink).widgetAccentable()
            Text(isCost || isPast ? Copy.todayShort(figure) : "tokens").font(.system(size: max(9, side * 0.145), weight: .medium))
                .foregroundStyle(paint.secondary)
        }
        .frame(width: side * 0.86, height: side).frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func rectangular(_ model: UsageModel, _ figure: TodayFigure) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            HStack(alignment: .firstTextBaseline, spacing: 5) {
                Text(isCost ? Copy.usd(figure.usd) : Copy.tokens(figure.tokens)).font(.system(size: 17, weight: .semibold)).monospacedDigit()
                    .foregroundStyle(paint.ink).widgetAccentable()
                Spacer(minLength: 0)
                small(Copy.todayShort(figure))
            }
            MonthBars(model: model, paint: paint, labels: false)
            stamp
        }
    }

    private func medium(_ model: UsageModel, _ figure: TodayFigure) -> some View {
        HStack(spacing: 16) {
            VStack(alignment: .leading, spacing: 1) {
                small(Copy.today(figure))
                amount(main(figure), 29)
                small(other(figure), 13)
                Spacer(minLength: 4)
                small(Copy.month(model.month))
                Text(isCost ? Copy.usd(model.total) : Copy.count(model.total)).font(.system(size: 17, weight: .medium)).monospacedDigit()
                    .foregroundStyle(paint.ink)
                small(Copy.average(isCost ? Copy.usd(model.average) : Copy.count(model.average)), 11)
            }
            .frame(width: 122, alignment: .leading)
            VStack(alignment: .trailing, spacing: 5) {
                MonthBars(model: model, paint: paint, labels: true)
                HStack {
                    if isCost { small(Copy.listPrice, 11) }
                    Spacer(minLength: 4)
                    stamp
                }
            }
        }
        .padding(16)
    }
}

/// The month's bars on a page that is no widget.
public struct UsageBars: View {
    let model: UsageModel
    let theme: any MobileTheme
    let context: ThemeContext
    public init(_ model: UsageModel, _ theme: any MobileTheme, _ context: ThemeContext) {
        self.model = model
        self.theme = theme
        self.context = context
    }
    public var body: some View { MonthBars(model: model, paint: WidgetPaint(theme, context), labels: false) }
}

/// A bar for every day of the month: the last one bright, days to come a dot.
struct MonthBars: View {
    let model: UsageModel
    let paint: WidgetPaint
    let labels: Bool

    var body: some View {
        let top = max(model.days.compactMap(\.value).max() ?? 0, 1e-9)
        let line = paint.isTinted ? .white : paint.palette.line
        VStack(spacing: 3) {
            GeometryReader { proxy in
                let step = proxy.size.width / CGFloat(model.days.count)
                HStack(alignment: .bottom, spacing: 0) {
                    ForEach(model.days) { day in
                        let share = (day.value ?? 0) / top
                        Capsule().fill(line.opacity(day.isLatest ? 1 : day.value == nil ? 0.2 : 0.5))
                            .frame(width: max(1.5, step * 0.62), height: max(max(1.5, step * 0.62), proxy.size.height * share))
                            .widgetAccentable(day.isLatest)
                            .frame(width: step)
                    }
                }
                .frame(height: proxy.size.height, alignment: .bottom)
            }
            if labels {
                HStack {
                    Text("1")
                    Spacer()
                    Text(String(model.days.count))
                }
                .font(.system(size: 10)).foregroundStyle(paint.secondary)
            }
        }
        .accessibilityHidden(true)
    }
}
