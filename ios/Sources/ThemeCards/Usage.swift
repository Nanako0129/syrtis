import MobileCore
import SwiftUI

struct CardsUsage: View {
    let model: UsageModel
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Group {
                UsageHeader(model, context, palette)
                DayCards(model: model, context: context, palette: palette, style: style)
                    .padding(.top, 14)
                QuotaLine(model, context, palette).padding(.top, 10)
                if model.isCurrentMonth { today.padding(.top, 10) }
                if !model.models.isEmpty {
                    caption(Copy.models(model.today)).padding(.top, 14)
                    if model.models.contains(where: { $0.share > 0 }) { shares.padding(.top, 8) }
                    VStack(spacing: 0) {
                        ForEach(Array(model.models.enumerated()), id: \.element.id) { index, item in
                            modelRow(item, tone(index))
                        }
                    }
                    .padding(.top, 6)
                }
                if !model.devices.isEmpty { caption(Copy.devices(model.today)).padding(.top, 14) }
            }
            .padding(.horizontal, ThemeContext.margin)
            CardStack(items: model.devices, palette: palette) { deviceRow($0) }
                .padding(.horizontal, CardsHome.cardMargin).padding(.top, 8)
        }
        .padding(.top, context.insets.top).padding(.bottom, context.insets.bottom + 12)
        .frame(width: context.size.width, alignment: .topLeading)
        .frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }

    private var style: DeckStyle { .app(.calm, context.scheme) }

    private func caption(_ text: String) -> some View {
        Text(text).font(context.font(13)).foregroundStyle(palette.secondary)
            .accessibilityAddTraits(.isHeader)
    }

    private var today: some View {
        let layout = context.prefersList
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 8))
        return layout {
            Text(Copy.today(model.today)).font(context.font(15)).foregroundStyle(palette.secondary)
            Text(model.todayText).font(context.font(22)).foregroundStyle(palette.ink)
            if !context.prefersList { Spacer(minLength: 0) }
            Text(model.todayOtherText).font(context.font(13)).foregroundStyle(palette.secondary)
        }
        .monospacedDigit().lineLimit(1)
        .accessibilityElement(children: .combine)
    }

    // MARK: Models

    /// Strongest first, by place in the list, so the swatch and its part of
    /// the strip always match.
    private func tone(_ index: Int) -> Color {
        let last = Double(max(model.models.count - 1, 3))
        return style.lineNear.mix(with: style.fillFar, by: 0.12 + 0.78 * Double(index) / last)
    }

    /// Cards laid over each other along one strip: each one's own edge is
    /// where its share ends.
    private var shares: some View {
        Tween(context.motion.reveal) { reveal in
            Canvas { canvas, size in
                guard reveal > 0 else { return }
                var ends: [(CGFloat, Int)] = []
                var sum = 0.0
                for (index, item) in model.models.enumerated() {
                    sum += item.share
                    if item.share > 0 { ends.append((size.width * min(sum, reveal), index)) }
                }
                for (end, index) in ends.reversed() {
                    let rect = CGRect(x: 0.5, y: 0.5, width: max(end - 1, 3), height: size.height - 1)
                    let path = Path(
                        roundedRect: rect, cornerRadius: min(6, rect.width / 2), style: .continuous)
                    canvas.fill(path, with: .color(tone(index)))
                    canvas.stroke(path, with: .color(style.edge.opacity(0.7)), lineWidth: 0.9)
                }
            }
        }
        .frame(height: 14).accessibilityHidden(true)
    }

    private func modelRow(_ item: UsageModel.Model, _ tone: Color) -> some View {
        let share = Text(verbatim: "\(Int((item.share * 100).rounded()))%").font(context.font(13))
            .foregroundStyle(palette.secondary)
        let name = Text(item.name).foregroundStyle(palette.ink)
        return HStack(alignment: .firstTextBaseline, spacing: 8) {
            RoundedRectangle(cornerRadius: 3, style: .continuous).fill(tone)
                .stroke(style.edge.opacity(0.7), lineWidth: 0.9)
                .frame(width: 9, height: 12).alignmentGuide(.firstTextBaseline) { $0[.bottom] - 0.5 }
                .padding(.trailing, 2)
            if context.prefersList {
                VStack(alignment: .leading, spacing: 1) {
                    name.truncationMode(.middle)
                    share
                }
                Spacer(minLength: 8)
            } else {
                name.truncationMode(.middle)
                Spacer(minLength: 8)
                share.layoutPriority(1)
            }
            Text(model.text(item.value)).foregroundStyle(palette.ink)
                .frame(minWidth: context.scaled(68), alignment: .trailing).layoutPriority(1)
        }
        .font(context.font(15)).monospacedDigit().lineLimit(1).padding(.vertical, 4.5)
        .accessibilityElement(children: .combine)
    }

    // MARK: Devices

    private func deviceRow(_ device: UsageModel.Device) -> some View {
        let layout = context.prefersList
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 1))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 8))
        return HStack(spacing: 8) {
            layout {
                Text(device.name).font(context.font(15)).foregroundStyle(palette.ink)
                Text(Copy.updated(device.updatedAt, now: model.now, device.state)).font(context.font(12))
                    .foregroundStyle(palette.secondary).layoutPriority(1)
            }
            Spacer(minLength: 0)
            Text(device.state == .unread ? "\u{2013}" : model.text(device.value)).font(context.font(15)).foregroundStyle(palette.ink)
                .layoutPriority(1)
        }
        .monospacedDigit().lineLimit(1).padding(.vertical, context.prefersList ? 8 : 0)
        .accessibilityElement(children: .combine)
    }
}

/// A card per day, each tucked behind the next, as tall as its cost.
struct DayCards: View {
    let model: UsageModel
    let context: ThemeContext
    let palette: ThemePalette
    let style: DeckStyle

    private static let plot: CGFloat = 132
    /// Kept clear for the axis figures, which bars late in a month would cover.
    private var gutter: CGFloat { context.scaled(34) }
    private var headroom: CGFloat { context.scaled(18) }
    private var footer: CGFloat { context.scaled(22) }

    var body: some View {
        Tween(context.motion.reveal) { reveal in
            Canvas { canvas, size in draw(in: canvas, size, reveal: reveal) }
        }
        .frame(height: headroom + Self.plot + footer)
        .accessibilityElement()
        .speaksDays(model, context)
        .readsDays(context) { point in
            let width = context.size.width - 2 * ThemeContext.margin - gutter
            return Int(point.x / (width / (CGFloat(model.days.count) + 0.36))) + 1
        }
    }

    private func draw(in canvas: GraphicsContext, _ size: CGSize, reveal: Double) {
        var canvas = canvas
        let lit = model.lit
        let isReading = model.selectedDay != nil
        let width = size.width - gutter
        let base = headroom + Self.plot
        let peak = model.peak?.value ?? 0
        let count = CGFloat(model.days.count)
        // Neighbours overlap by a third, which is what makes them a stack.
        let pitch = width / (count + 0.36)
        let bar = pitch * 1.36
        func y(_ amount: Double) -> CGFloat { peak > 0 ? base - Self.plot * amount / peak : base }
        func text(_ value: String, _ color: Color, _ points: CGFloat = 11) -> GraphicsContext.ResolvedText {
            canvas.resolve(Text(value).font(context.font(points)).monospacedDigit().foregroundStyle(color))
        }
        func rule(_ y: CGFloat, _ end: CGFloat, _ color: Color) {
            var line = Path()
            line.move(to: CGPoint(x: 0, y: y))
            line.addLine(to: CGPoint(x: end, y: y))
            canvas.stroke(line, with: .color(color), lineWidth: 0.9)
        }

        if peak > 0 {
            for value in stride(from: model.axis.step, through: peak, by: model.axis.step) {
                rule(y(value), width, palette.hairline)
                canvas.draw(
                    text(model.short(value), palette.secondary),
                    at: CGPoint(x: size.width, y: y(value)), anchor: .trailing)
            }
        }
        // The days still to come take no part in the row's turns.
        let past = (model.days.lastIndex { $0.value != nil } ?? 0) + 1
        for (index, day) in model.days.enumerated() {
            let risen = Motion.stagger(reveal, index, of: past, share: 0.4)
            guard let amount = day.value, amount > 0, risen > 0 else { continue }
            let height = (base - y(amount)) * risen
            let rect = CGRect(
                x: CGFloat(index) * pitch + 0.5, y: base - height, width: bar - 1, height: height)
            let r = min(4.5, rect.height)
            let path = Path(
                roundedRect: rect,
                cornerRadii: RectangleCornerRadii(topLeading: r, topTrailing: r), style: .continuous)
            let isLit = day.day == lit?.day
            canvas.opacity = isLit || !isReading ? 1 : 0.55
            let fill = isLit
                ? style.fillNear.mix(with: style.lineNear, by: 0.5) : style.fillNear.mix(with: style.fillFar, by: 0.72)
            canvas.fill(path, with: .color(fill))
            canvas.stroke(
                path, with: .color(isLit ? style.edge : style.lineFar.mix(with: style.lineNear, by: 0.25)),
                lineWidth: isLit ? 1.2 : 0.9)
        }
        canvas.opacity = 1
        rule(base, width, palette.secondary.opacity(0.5))

        // Figures over the latest day and, when it is another one, the highest.
        func middle(_ day: Int) -> CGFloat { CGFloat(day - 1) * pitch + bar / 2 }
        var above: [ClosedRange<CGFloat>] = []
        // The page's figure already names the day being read.
        let marked = isReading ? [] : [model.peak, model.days.first(where: \.isLatest)].compactMap(\.self)
        for day in marked {
            guard let amount = day.value, amount > 0 else { continue }
            let label = text(
                model.short(amount.rounded()), day.isLatest ? palette.accent : palette.secondary, 12)
            let half = label.measure(in: size).width / 2
            let x = min(max(middle(day.day), half), width - half)
            guard !above.contains(where: { $0.overlaps((x - half - 4)...(x + half + 4)) }) else { continue }
            above.append((x - half)...(x + half))
            canvas.draw(label, at: CGPoint(x: x, y: y(amount) - 3), anchor: .bottom)
        }

        var taken: [ClosedRange<CGFloat>] = []
        func tick(_ value: String, _ day: Int, _ color: Color) {
            let label = text(value, color, 12)
            let half = label.measure(in: size).width / 2
            let x = min(max(middle(day), half), width - half)
            guard !taken.contains(where: { $0.overlaps((x - half - 6)...(x + half + 6)) }) else { return }
            taken.append((x - half)...(x + half))
            canvas.draw(label, at: CGPoint(x: x, y: base + 6), anchor: .top)
        }
        if let lit { tick(model.name(lit), lit.day, palette.accent) }
        for day in [1, model.days.count, 10, 20] { tick(String(day), day, palette.secondary) }
    }
}
