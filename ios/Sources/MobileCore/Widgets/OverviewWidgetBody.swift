import SwiftUI
import WidgetKit

/// Quotas above, today's use below. Medium and large.
public struct OverviewWidgetBody: View {
    let content: WidgetContent
    let snapshot: QuotaSnapshot
    let unit: UsageUnit
    let theme: any MobileTheme
    let size: WidgetSize
    let context: ThemeContext
    private let swap: ((AnyView) -> AnyView)?

    public init(
        _ content: WidgetContent, _ snapshot: QuotaSnapshot, unit: UsageUnit, _ theme: any MobileTheme, _ size: WidgetSize, _ context: ThemeContext,
        swap: ((AnyView) -> AnyView)? = nil
    ) {
        self.content = content
        self.snapshot = snapshot
        self.unit = unit
        self.theme = theme
        self.size = size
        self.context = context
        self.swap = swap
    }

    private var isTall: Bool { size == .large }
    private var isCost: Bool { unit == .cost }
    private var scenic: (any ScenicTheme)? { theme as? any ScenicTheme }

    private func paint(_ reading: WindowReading) -> WidgetPaint {
        if let scenic { WidgetPaint(theme, context, palette: scenic.words(reading, context)) } else { WidgetPaint(theme, context) }
    }

    public var body: some View {
        if let gap = content.gap {
            let paint = WidgetPaint(theme, context)
            let note = GapNote(gap: gap, size: size, paint: paint)
            // Nothing from a computer yet: then there is no usage either.
            if gap == .waiting {
                note
            } else {
                VStack(spacing: 0) {
                    note.padding(.horizontal, -16)
                    paint.rule.padding(.vertical, isTall ? 13 : 5)
                    usage(paint)
                }
                .lineLimit(1).minimumScaleFactor(0.7).padding(.horizontal, 16).padding(.vertical, isTall ? 14 : 9)
            }
        } else if let scenic, let plan = ScenePlan(overview: content) {
            let band = plan.bands(context.size)[0]
            ZStack(alignment: .topLeading) {
                if isTall { header(paint(band.spots[0].reading)).padding(.horizontal, 16).padding(.top, 14) }
                ForEach(band.spots, id: \.reading.id) { spot in
                    let paint = paint(spot.reading)
                    if spot.isTaken, let y = band.height(spot.reading) {
                        paint.icon(spot.reading, band.radius * 2.6).position(x: spot.x, y: min(y, band.floor - band.radius * 1.3)).accessibilityHidden(true)
                    }
                    words(spot.reading, isTaken: spot.isTaken).frame(width: (context.size.width - 24) / CGFloat(band.spots.count))
                        .position(x: spot.x, y: band.floor + (isTall ? 32 : 24))
                }
                usage(paint(band.spots[0].reading)).padding(.horizontal, 16).padding(.bottom, isTall ? 14 : 11)
                    .frame(width: context.size.width, height: context.size.height - band.floor - (isTall ? 74 : 52)).offset(y: band.floor + (isTall ? 74 : 52))
            }
            .lineLimit(1).minimumScaleFactor(0.7).frame(width: context.size.width, height: context.size.height, alignment: .topLeading)
            .background { if context.rendering == .tintedWidget { scenic.scene([band], context) } }
        } else {
            let paint = WidgetPaint(theme, context)
            let readings = ScenePlan.side(content)
            VStack(spacing: 0) {
                if isTall { header(paint).padding(.bottom, 10) } else { Spacer(minLength: 0) }
                HStack(alignment: .top, spacing: 4) {
                    ForEach(readings) { reading in
                        VStack(spacing: 1) {
                            paint.glyph(reading, isTall ? 66 : 42, isTall ? 58 : 36)
                            words(reading, isTaken: false)
                        }
                        .frame(maxWidth: .infinity)
                    }
                }
                paint.rule.padding(.vertical, isTall ? 13 : 5)
                usage(paint)
            }
            .lineLimit(1).minimumScaleFactor(0.7).padding(.horizontal, 16).padding(.vertical, isTall ? 14 : 9)
        }
    }

    private func header(_ paint: WidgetPaint) -> some View {
        HStack {
            Text(Copy.quotaTab).font(.system(size: 13)).foregroundStyle(paint.ink)
            Spacer(minLength: 4)
            paint.stamp(content)
        }
    }

    private func words(_ reading: WindowReading, isTaken: Bool) -> some View {
        let paint = paint(reading)
        let isOneLogin = Set(content.readings.map(\.cardID)).count == 1
        return paint.link(reading) {
            VStack(spacing: 0) {
                HStack(spacing: 4) {
                    if !isOneLogin, !isTaken { paint.icon(reading, isTall ? 15 : 13) }
                    Text(Copy.percent(reading)).font(.system(size: isTall ? 20 : 16, weight: .medium)).monospacedDigit()
                        .foregroundStyle(scenic == nil ? paint.tone(reading) : paint.ink).widgetAccentable()
                }
                Text(isOneLogin ? Copy.windowName(reading) : Copy.window(reading)).font(.system(size: 11)).foregroundStyle(paint.ink).truncationMode(.middle)
                    // A long name gets smaller, and the lines around it stay in line.
                    .frame(height: 14)
                Text(reading.needsAttention ? Copy.shortTime(reading, now: content.now) : Copy.resetMoment(reading, now: content.now))
                    .font(.system(size: 11, weight: reading.needsAttention ? .semibold : .regular))
                    .foregroundStyle(reading.needsAttention ? paint.tone(reading) : paint.secondary)
            }
        }
    }

    // MARK: Below

    private func usage(_ paint: WidgetPaint) -> some View {
        let model = UsageModel(snapshot, now: context.now, unit: unit)
        let figure = snapshot.usage.figure(now: context.now, freshFor: Freshness.widgetLimit)
        let main = (snapshot.usage.isIncomplete ? "\u{2265}" : "") + (isCost ? Copy.usd(figure.usd) : Copy.compact(figure.tokens))
        let other = isCost ? Copy.tokens(figure.tokens) : Copy.usd(figure.usd)
        let number = HStack(alignment: .firstTextBaseline, spacing: 4) {
            Text(main).font(.system(size: isTall ? 34 : 20, weight: isTall ? .light : .regular)).monospacedDigit().foregroundStyle(paint.ink).widgetAccentable().wholeFigure()
            if !isCost { Text("tokens").font(.system(size: 11)).foregroundStyle(paint.secondary) }
            if swap != nil {
                Image(systemName: "arrow.left.arrow.right").font(.system(size: 9, weight: .semibold)).foregroundStyle(paint.secondary)
                    .accessibilityHidden(true)
            }
        }
        .contentShape(Rectangle())
        let button = Group { if let swap { swap(AnyView(number)) } else { number } }
        let today = Copy.today(figure)
        // The medium size has no line of its own for sample data or an old reading.
        let isPlain = isTall || !context.isDemo && today == Copy.todayShort(figure)
        let day = isPlain ? [today, Copy.ofUsual(model)].compactMap(\.self).joined(separator: " \u{B7} ") : context.isDemo ? Copy.demoNotice : today
        // Money and use, also in tokens. Not on a phone that is locked, where the
        // reader has asked for that.
        return Group {
            if isTall {
                VStack(alignment: .leading, spacing: 0) {
                    HStack(alignment: .top) {
                        VStack(alignment: .leading, spacing: 0) {
                            Text(day).font(.system(size: 13)).foregroundStyle(paint.ink)
                            button
                            Text(other).font(.system(size: 13)).foregroundStyle(paint.secondary)
                        }
                        Spacer(minLength: 8)
                        VStack(alignment: .trailing, spacing: 2) {
                            Text(Copy.month(model.month)).font(.system(size: 13)).foregroundStyle(paint.ink)
                            Text(isCost ? Copy.usd(model.total) : Copy.count(model.total)).font(.system(size: 17, weight: .medium)).foregroundStyle(paint.ink)
                                .padding(.top, 5)
                        }
                    }
                    MonthBars(model: model, paint: paint, labels: false).padding(.top, 8)
                }
            } else {
                HStack(alignment: .center, spacing: 12) {
                    VStack(alignment: .leading, spacing: 0) {
                        button
                        Text(day).font(.system(size: 11)).foregroundStyle(paint.secondary)
                    }
                    Spacer(minLength: 0)
                    MonthBars(model: model, paint: paint, labels: false).frame(width: context.size.width * 0.34, height: 30)
                }
                .frame(height: 38).frame(maxHeight: scenic == nil || content.gap != nil ? 38 : .infinity)
            }
        }
        .privacySensitive()
    }
}

public struct OverviewWidgetBackground: View {
    let content: WidgetContent
    let theme: any MobileTheme
    let context: ThemeContext
    public init(_ content: WidgetContent, _ theme: any MobileTheme, _ context: ThemeContext) {
        self.content = content
        self.theme = theme
        self.context = context
    }
    public var body: some View {
        if let theme = theme as? any ScenicTheme, let plan = ScenePlan(overview: content) {
            theme.scene(plan.bands(context.size), context)
        } else {
            theme.palette(context.scheme).surface
        }
    }
}
