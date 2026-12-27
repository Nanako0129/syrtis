import MobileCore
import SwiftUI

private let mostMonths = 7

/// "December, 25 days, $6,218".
@MainActor private func spoken(_ month: StatsModel.Month, _ unit: UsageUnit) -> String {
    ([Copy.month(month.key)] + (month.covered < month.length ? [Copy.days(month.covered)] : [])
        + [unit.text(month.value)]).joined(separator: ", ")
}

/// Each month as a stack of thin lines, one line for a fixed amount. A month
/// that is not fully recorded is as wide as the days it has.
struct MonthStacks: View {
    let model: StatsModel
    let context: ThemeContext
    let palette: ThemePalette
    let width: CGFloat
    /// The month chosen, and the way to choose one.
    var month: DayKey?
    var choose: (DayKey) -> Void = { _ in }

    /// Wider when there are few months, so a few recorded days stay visible.
    private var bar: CGFloat { model.months.count > 3 ? 32 : model.months.count > 1 ? 64 : 104 }

    private var months: [StatsModel.Month] {
        // The amounts must not touch, so long ones leave room for fewer months.
        let longest = model.months.map { model.short($0.value).count }.max() ?? 0
        let column = CGFloat(longest) * context.scaled(12) * 0.56 + 6
        return model.months.suffix(max(1, min(mostMonths, Int(width / column))))
    }

    var body: some View {
        let months = months
        let most = max(months.map(\.value).max() ?? 0, 0.01)
        let step = months.count > 3 ? (width - bar) / CGFloat(months.count - 1) - bar : 20
        let caption = context.scaled(13) * 1.25 + 4
        VStack(alignment: .leading, spacing: 0) {
            GeometryReader { proxy in
                let scale = max(proxy.size.height - caption, 1) / most
                HStack(alignment: .bottom, spacing: step) {
                    ForEach(Array(months.enumerated()), id: \.element.id) { index, month in
                        let isLast = index == months.count - 1
                        VStack(spacing: 4) {
                            Text(model.short(month.value)).font(context.font(isLast ? 13 : 12))
                                .foregroundStyle(isLast ? palette.ink : palette.secondary)
                                .lineLimit(1).fixedSize()
                                .frame(width: bar, alignment: labelEdge(month, months))
                                .offset(x: months.count > 3 ? 0 : (recorded(month).mid - 0.5) * bar)
                            Tween(context.motion.reveal) { reveal in
                                stack(month, scale, isLast, Motion.stagger(reveal, index, of: months.count))
                            }
                            .frame(width: bar, height: max(month.value * scale, 1))
                            .opacity(self.month == nil || self.month == month.key ? 1 : 0.4)
                        }
                        .frame(width: bar)
                        // The whole column up to its neighbours, however short its stack.
                        .frame(maxHeight: .infinity, alignment: .bottom)
                        .padding(.horizontal, step / 2).contentShape(Rectangle()).padding(.horizontal, -step / 2)
                        .onTapGesture { choose(month.key) }
                        .accessibilityElement(children: .ignore).accessibilityLabel(spoken(month, model.unit))
                        .accessibilityAddTraits(self.month == month.key ? [.isButton, .isSelected] : .isButton)
                    }
                }
                .frame(maxHeight: .infinity, alignment: .bottom)
            }
            palette.hairline.frame(height: 1)
            HStack(alignment: .top, spacing: step) {
                ForEach(months) { month in
                    VStack(spacing: 1) {
                        Text(Copy.monthShort(month.key))
                            .foregroundStyle(month.id == months.last?.id ? palette.accent : palette.secondary)
                        if month.covered < month.length {
                            Text(Copy.days(month.covered)).foregroundStyle(palette.secondary)
                        }
                    }
                    .font(context.font(11)).lineLimit(1).fixedSize().frame(width: bar)
                }
            }
            .padding(.top, 8)
            // Two lines even when no month needs the second.
            .frame(minHeight: context.scaled(11) * 2.6 + 8, alignment: .top)
            .accessibilityHidden(true)
        }
    }

    /// A long amount over an outer month stays inside the margins.
    private func labelEdge(_ month: StatsModel.Month, _ months: [StatsModel.Month]) -> Alignment {
        guard model.short(month.value).count > 5 else { return .center }
        if month.id == months.first?.id { return .leading }
        return month.id == months.last?.id && months.count > 3 ? .trailing : .center
    }

    /// The recorded days' place in the month, 0...1.
    private func recorded(_ month: StatsModel.Month) -> (from: CGFloat, to: CGFloat, mid: CGFloat) {
        let skipped = month.id == model.months.first?.id ? model.firstDay.day - 1 : 0
        let from = CGFloat(skipped) / CGFloat(month.length)
        let to = CGFloat(skipped + month.covered) / CGFloat(month.length)
        return (from, to, (from + to) / 2)
    }

    /// The least round amount whose lines stay far enough apart to read as
    /// lines; every tenth is stronger.
    private func unit(_ scale: CGFloat) -> Double {
        let least = 2.6 / Double(scale)
        let magnitude = pow(10, floor(log10(least)))
        return [1, 2, 5, 10].map { $0 * magnitude }.first { $0 >= least } ?? 10 * magnitude
    }

    private static func line(_ rect: CGRect) -> Path {
        Path { path in
            path.move(to: rect.origin)
            path.addLine(to: CGPoint(x: rect.maxX, y: rect.minY))
        }
    }

    /// Lines appear from the bottom as the month's top edge rises past them.
    private func stack(
        _ month: StatsModel.Month, _ scale: CGFloat, _ isLast: Bool, _ reveal: Double
    ) -> some View {
        Canvas { canvas, size in
            let top = max(size.height - 1.4, 0) * (1 - reveal)
            let span = recorded(month)
            let (left, right) = (size.width * span.from, size.width * span.to)
            let unit = unit(scale)
            var thin = Path()
            var strong = Path()
            var index = 1
            while CGFloat(Double(index) * unit) * scale < size.height - 1.4 - top {
                let y = size.height - CGFloat(Double(index) * unit) * scale
                let line = CGRect(x: left, y: y, width: right - left, height: 0)
                if index.isMultiple(of: 10) {
                    strong.addPath(Self.line(line))
                } else {
                    thin.addPath(Self.line(line))
                }
                index += 1
            }
            // Not `dim`: some themes make it too faint for lines this thin.
            let tone = isLast ? palette.line : palette.secondary
            canvas.stroke(thin, with: .color(tone.opacity(isLast ? 0.8 : 0.45)), lineWidth: isLast ? 0.7 : 0.6)
            canvas.stroke(strong, with: .color(tone.opacity(isLast ? 1 : 0.8)), lineWidth: 1)
            if month.value > 0, reveal > 0 {
                var edge = Path()
                edge.move(to: CGPoint(x: left, y: top + 0.7))
                edge.addLine(to: CGPoint(x: right, y: top + 0.7))
                canvas.stroke(
                    edge, with: .color(palette.ink.opacity(isLast ? 1 : 0.7)), lineWidth: isLast ? 1.6 : 1.1)
            }
            var missing = Path()
            for (inner, outer) in [(left, CGFloat(0.4)), (right, size.width - 0.4)]
            where abs(inner - outer) > 1.5 && size.height - top > 3 {
                missing.move(to: CGPoint(x: inner, y: top + 0.5))
                missing.addLine(to: CGPoint(x: outer, y: top + 0.5))
                missing.addLine(to: CGPoint(x: outer, y: size.height))
            }
            canvas.stroke(
                missing, with: .color(palette.secondary.opacity(0.8)), style: StrokeStyle(lineWidth: 0.8, dash: [1.5, 2.5]))
        }
    }
}

/// The same months for large text, each amount as a length.
struct MonthList: View {
    let model: StatsModel
    let context: ThemeContext
    let palette: ThemePalette
    var month: DayKey?
    var choose: (DayKey) -> Void = { _ in }

    var body: some View {
        let months = model.months.suffix(mostMonths)
        let most = max(months.map(\.value).max() ?? 0, 0.01)
        VStack(spacing: 0) {
            ForEach(Array(months.enumerated()), id: \.element.id) { index, month in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text(Copy.monthShort(month.key))
                    if month.covered < month.length {
                        Text(Copy.days(month.covered)).font(context.font(13))
                            .foregroundStyle(palette.secondary)
                    }
                    Spacer(minLength: 8)
                    Text(model.short(month.value))
                }
                .font(context.font(15)).lineLimit(1).padding(.vertical, 10)
                .overlay(alignment: .bottom) {
                    ZStack(alignment: .leading) {
                        palette.hairline
                        GeometryReader { proxy in
                            Tween(context.motion.reveal) { reveal in
                                palette.line.frame(
                                    width: proxy.size.width * month.value / most
                                        * Motion.stagger(reveal, index, of: months.count))
                            }
                        }
                    }
                    .frame(height: 1)
                }
                .opacity(self.month == nil || self.month == month.key ? 1 : 0.4)
                .contentShape(Rectangle()).onTapGesture { choose(month.key) }
                .accessibilityElement(children: .ignore).accessibilityLabel(spoken(month, model.unit))
                .accessibilityAddTraits(self.month == month.key ? [.isButton, .isSelected] : .isButton)
            }
        }
    }
}
