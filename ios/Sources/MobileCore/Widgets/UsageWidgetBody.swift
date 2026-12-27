import SwiftUI
import WidgetKit

/// Today's tokens and cost, and the month so far. A widget of its own: money
/// stands on a Home or Lock Screen only when somebody put it there.
public struct UsageWidgetBody: View {
    let snapshot: QuotaSnapshot
    let unit: UsageUnit
    let size: WidgetSize
    let paint: WidgetPaint
    private let scenic: (any ScenicTheme)?
    /// Makes a button of the figure that counts in the other unit. Only the
    /// widget itself can.
    private let swap: ((AnyView) -> AnyView)?

    public init(
        _ snapshot: QuotaSnapshot, unit: UsageUnit, _ theme: any MobileTheme, _ size: WidgetSize, _ context: ThemeContext,
        swap: ((AnyView) -> AnyView)? = nil
    ) {
        self.swap = swap
        self.snapshot = snapshot
        self.unit = unit
        self.size = size
        scenic = theme as? any ScenicTheme
        paint = if let scenic { WidgetPaint(theme, context, palette: scenic.plain(context)) } else { WidgetPaint(theme, context) }
    }

    public var body: some View {
        let model = UsageModel(snapshot, now: paint.context.now, unit: unit)
        let figure = snapshot.usage.figure(now: paint.context.now, freshFor: Freshness.widgetLimit)
        Group {
            if let scenic, let month = MonthBand(model, size, paint.context.size) {
                onScene(model, figure, month)
                    .background { if paint.isTinted { scenic.usageScene(month, paint.context) } }
            } else {
            switch size {
            case .small: small(model, figure)
            case .medium: medium(model, figure)
            case .large: large(model, figure)
            case .circular: circular(figure)
            case .rectangular: rectangular(model, figure)
            case .inline: Text("\(Copy.today(figure)) \(atLeast(isCost ? Copy.usd(figure.usd) : Copy.tokens(figure.tokens)))")
            }
            }
        }
        .lineLimit(1).minimumScaleFactor(0.7)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .accessibilityElement(children: .combine)
    }

    private var isCost: Bool { unit == .cost }
    /// When the computer knows that something is missing.
    private func atLeast(_ text: String) -> String { snapshot.usage.atLeast(text) }
    private func amount(_ value: Double, _ size: CGFloat) -> some View {
        let text = isCost ? (value >= 1000 ? Copy.usdRound(value.rounded()) : Copy.usd(value)) : Copy.count(value)
        func row(_ size: CGFloat, isTight: Bool = false) -> some View {
            HStack(alignment: .firstTextBaseline, spacing: isTight ? 3 : 4) {
            Text(atLeast(text)).font(.system(size: size, weight: .light)).monospacedDigit()
                .foregroundStyle(paint.ink).widgetAccentable()
            if !isCost { small("tokens", isTight ? 11 : 12) }
            if swap != nil {
                Image(systemName: "arrow.left.arrow.right").font(.system(size: 10, weight: .semibold)).foregroundStyle(paint.secondary)
                    .padding(.leading, isTight ? 0 : 2).accessibilityHidden(true)
            }
            }
            .fixedSize()
        }
        // Neither the figure nor its unit is ever cut: a wide one is drawn smaller.
        let label = ViewThatFits(in: .horizontal) {
            row(size)
            row(size * 0.85)
            row(size * 0.7, isTight: true)
            row(size * 0.6, isTight: true)
        }
        return Group { if let swap { swap(AnyView(label.contentShape(Rectangle()))) } else { label } }
    }
    private func small(_ value: String, _ size: CGFloat = 12) -> some View {
        Text(value).font(.system(size: size)).foregroundStyle(paint.secondary)
    }
    /// "Today · 192% of a usual day". Of an old reading the time goes first, which
    /// the stamp says as well, and then the comparison: no figure is cut.
    private func day(_ model: UsageModel, _ figure: TodayFigure, _ size: CGFloat = 12) -> some View {
        let usual = Copy.ofUsual(model)
        let names = [Copy.today(figure), Copy.todayShort(figure)].map { [$0, usual].compactMap(\.self).joined(separator: " \u{B7} ") }
        return ViewThatFits(in: .horizontal) {
            ForEach(0..<6, id: \.self) { index in small(names[index / 3], size - CGFloat(index % 3)) }
            small(Copy.today(figure), size)
            small(Copy.todayShort(figure), size)
        }
    }
    private func other(_ figure: TodayFigure) -> String { atLeast(isCost ? Copy.tokens(figure.tokens) : Copy.usd(figure.usd)) }
    private func main(_ figure: TodayFigure) -> Double { isCost ? figure.usd : Double(figure.tokens) }
    private var stamp: some View { small(paint.context.readingNote(snapshot.usage.readAt), 11) }

    /// The words above and below the picture's own line.
    private func onScene(_ model: UsageModel, _ figure: TodayFigure, _ month: MonthBand) -> some View {
        let box = paint.context.size
        let total = isCost ? Copy.usd(model.total) : Copy.count(model.total)
        let average = Copy.average(isCost ? Copy.usd(model.average) : Copy.count(model.average))
        return ZStack(alignment: .topLeading) {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 1) {
                    day(model, figure, size == .large ? 13 : 12)
                    amount(main(figure), size == .large ? 42 : 30)
                    small(other(figure), size == .large ? 14 : 13)
                }
                // Clear of the bars beside it.
                .frame(maxWidth: size == .medium ? month.left - 26 : nil, alignment: .leading)
                Spacer(minLength: 8)
                if size == .large {
                    VStack(alignment: .trailing, spacing: 1) {
                        small(Copy.month(model.month), 13)
                        Text(total).font(.system(size: 20, weight: .medium)).monospacedDigit().foregroundStyle(paint.ink).padding(.top, 6)
                        small(average)
                    }
                }
            }
            .padding(.horizontal, 16).padding(.top, 14).frame(width: box.width)
            Group {
                switch size {
                case .small: stamp.frame(maxHeight: .infinity)
                case .medium:
                    HStack(alignment: .firstTextBaseline, spacing: 7) {
                        small(Copy.month(model.month))
                        Text(total).font(.system(size: 14, weight: .medium)).monospacedDigit().foregroundStyle(paint.ink)
                        small(average, 12)
                        Spacer(minLength: 4)
                        stamp
                    }
                    .frame(maxHeight: .infinity)
                default:
                    VStack(spacing: 0) {
                        ForEach(model.models.sorted { $0.value > $1.value }.prefix(4)) { item in
                            HStack(spacing: 8) {
                                Text(item.name).font(.system(size: 13)).foregroundStyle(paint.ink).truncationMode(.middle)
                                Spacer(minLength: 6)
                                Capsule().fill(paint.ink.opacity(0.16)).frame(width: 70, height: 4).overlay(alignment: .leading) {
                                    Capsule().fill(paint.ink.opacity(0.8)).frame(width: max(4, 70 * item.share), height: 4)
                                }
                                Text(isCost ? Copy.usd(item.value) : Copy.count(item.value)).font(.system(size: 13, weight: .medium)).monospacedDigit()
                                    .foregroundStyle(paint.ink).wholeFigure().frame(width: 68, alignment: .trailing)
                            }
                            .frame(height: 27)
                            paint.rule
                        }
                        Spacer(minLength: 0)
                        HStack {
                            if isCost { small(Copy.listPrice, 11) }
                            Spacer(minLength: 4)
                            stamp
                        }
                    }
                    .padding(.top, 14).padding(.bottom, 13)
                }
            }
            .padding(.horizontal, 16).frame(width: box.width, height: box.height - month.floor, alignment: .leading).offset(y: month.floor)
        }
        .frame(width: box.width, height: box.height, alignment: .topLeading)
    }

    private func small(_ model: UsageModel, _ figure: TodayFigure) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            day(model, figure)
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
                    day(model, figure, 13)
                    amount(main(figure), 36)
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
                        .foregroundStyle(paint.ink).wholeFigure().frame(width: 68, alignment: .trailing)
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
            Text(atLeast(isCost ? Copy.usdRound(figure.usd.rounded()) : Copy.compact(figure.tokens)))
                .font(.system(size: side * 0.27, weight: .semibold)).monospacedDigit().foregroundStyle(paint.ink).widgetAccentable()
            Text(isCost || isPast ? Copy.todayShort(figure) : "tokens").font(.system(size: max(9, side * 0.145), weight: .medium))
                .foregroundStyle(paint.secondary)
        }
        .frame(width: side * 0.86, height: side).frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func rectangular(_ model: UsageModel, _ figure: TodayFigure) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            HStack(alignment: .firstTextBaseline, spacing: 5) {
                Text(atLeast(isCost ? Copy.usd(figure.usd) : Copy.tokens(figure.tokens))).font(.system(size: 17, weight: .semibold)).monospacedDigit()
                    .foregroundStyle(paint.ink).widgetAccentable().wholeFigure()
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
                day(model, figure)
                amount(main(figure), 29)
                small(other(figure), 13)
                Spacer(minLength: 4)
                small(Copy.month(model.month))
                Text(isCost ? Copy.usd(model.total) : Copy.count(model.total)).font(.system(size: 17, weight: .medium)).monospacedDigit()
                    .foregroundStyle(paint.ink)
                small(Copy.average(isCost ? Copy.usd(model.average) : Copy.count(model.average)), 11)
            }
            .frame(width: 130, alignment: .leading)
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

/// What lies behind the words of a usage widget.
public struct UsageWidgetBackground: View {
    let snapshot: QuotaSnapshot?
    let unit: UsageUnit
    let theme: any MobileTheme
    let size: WidgetSize
    let context: ThemeContext

    public init(_ snapshot: QuotaSnapshot?, unit: UsageUnit, _ theme: any MobileTheme, _ size: WidgetSize, _ context: ThemeContext) {
        self.snapshot = snapshot
        self.unit = unit
        self.theme = theme
        self.size = size
        self.context = context
    }
    public var body: some View {
        if let theme = theme as? any ScenicTheme, let snapshot,
            let month = MonthBand(UsageModel(snapshot, now: context.now, unit: unit), size, context.size)
        {
            theme.usageScene(month, context)
        } else {
            theme.palette(context.scheme).surface
        }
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
