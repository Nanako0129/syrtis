import MobileCore
import SwiftUI

/// One window's lines standing side by side along a strip of time, with the
/// moments that matter named underneath.
struct HoursStrip: View {
    let reading: WindowReading
    let now: Date
    let state: QuotaState
    let context: ThemeContext
    var span: Span?
    var isQuiet = false
    var showsAxis = true
    var height: CGFloat = 40

    var body: some View {
        let ink = HoursInk(context)
        Canvas { canvas, size in
            let strand = Strand(
                flow: Flow(reading, now: now), span: span ?? Span(from: now, [reading], now: now, tail: 0.22),
                ink: ink, isQuiet: isQuiet, isUrgent: !isQuiet && state.isUrgent, axis: .horizontal, from: 1,
                to: size.width - 1, center: height / 2, full: height - 2, pitch: 4)
            strand.draw(canvas)
            if showsAxis { axis(canvas, size, strand, ink) }
        }
        .frame(height: height + (showsAxis ? 21 : 0))
        .accessibilityHidden(true)
    }

    private func axis(_ canvas: GraphicsContext, _ size: CGSize, _ strand: Strand, _ ink: HoursInk) {
        func resolve(_ text: String, _ color: Color) -> GraphicsContext.ResolvedText {
            canvas.resolve(Text(text).font(context.font(12)).monospacedDigit().foregroundStyle(color))
        }
        let y = height + 6
        // A clock, not "Now": a widget is read long after it was drawn.
        let start = resolve(Copy.clock(now), ink.secondary)
        canvas.draw(start, at: CGPoint(x: 0, y: y), anchor: .topLeading)
        var free = start.measure(in: size).width + 8
        var limit = size.width
        if let line = Copy.resetLine(reading, now: now), let reset = reading.resetsAt {
            let text = resolve(line, ink.ink)
            let width = text.measure(in: size).width
            let x = max(free, min(strand.position(reset), size.width - width))
            canvas.draw(text, at: CGPoint(x: x, y: y), anchor: .topLeading)
            limit = x - 8
        }
        if let gap = strand.gap, let line = strand.gapText {
            let text = resolve(line, state.isUrgent ? ink.secondary : ink.warnText)
            let width = text.measure(in: size).width
            // Under the gap when it fits there, otherwise just before it.
            let x = min((gap.lowerBound + gap.upperBound - width) / 2, limit - width)
            free = max(free, x)
            if free + width <= limit { canvas.draw(text, at: CGPoint(x: free, y: y), anchor: .topLeading) }
        }
    }
}

/// The window's name, its sentence and figure, and the strip: the Live
/// Activity, and the medium widget when there is one window to show.
struct HoursBanner: View {
    let model: HomeModel
    let context: ThemeContext
    var isActivity = false

    var body: some View {
        let ink = HoursInk(context)
        VStack(alignment: .leading, spacing: 0) {
            if let hero = model.hero {
                HStack(spacing: 8) {
                    ProviderIcon(hero.provider, size: 18, edge: ink.hairline)
                        .grayscale(model.state == .stale ? 1 : 0)
                    ViewThatFits(in: .horizontal) {
                        Text(Copy.title(hero))
                        Text("\(Copy.providerShort(hero.provider)) \(Copy.window(hero))")
                    }
                    .font(context.font(13)).foregroundStyle(ink.ink)
                    Spacer(minLength: 8)
                    // "Left at 13:05" already says when an old reading is from.
                    let isOld = hero.isStale && !hero.hasReset
                    Group {
                        if isOld { Text(Copy.remainingLabel(hero, now: model.now)) }
                        if !isOld || context.isDemo { Text(context.readingNote(hero.readAt)) }
                    }
                    .font(context.font(12)).foregroundStyle(ink.secondary).minimumScaleFactor(0.85)
                }
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    if model.state.isUrgent {
                        Image(systemName: "exclamationmark.triangle").font(context.font(15))
                            .foregroundStyle(ink.criticalText)
                    }
                    Text(headline(hero))
                        .font(context.font(25, .light)).tracking(-0.3).foregroundStyle(ink.headline(model.state))
                        .minimumScaleFactor(0.7)
                    Spacer(minLength: 6)
                    if hero.remaining != nil {
                        if !hero.isStale {
                            Text(Copy.remainingLabel(hero, now: model.now)).font(context.font(12)).foregroundStyle(ink.secondary)
                        }
                        Text(Copy.percent(hero)).font(context.font(25, .light)).tracking(-0.6)
                            .foregroundStyle(model.state.isUrgent ? ink.criticalText : ink.ink)
                    }
                }
                .padding(.top, 5)
                Spacer(minLength: 6)
                HoursStrip(reading: hero, now: model.now, state: model.state, context: context, height: 38)
            } else {
                Text(Copy.headline(model.state, nil, source: model.sourceName, now: model.clock))
                    .font(context.font(20, .light)).foregroundStyle(ink.ink)
            }
        }
        .lineLimit(1)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .accessibilityElement(children: .combine)
    }

    /// An activity past its last update only knows that nothing new arrived,
    /// not that the computer is off.
    private func headline(_ hero: WindowReading) -> String {
        isActivity && model.state == .stale
            ? Copy.noNewerReading : Copy.headline(model.state, hero, source: model.sourceName, now: model.clock)
    }
}

struct HoursSmallWidget: View {
    let model: HomeModel
    let context: ThemeContext

    var body: some View {
        let ink = HoursInk(context)
        HStack(alignment: .top, spacing: 8) {
            VStack(alignment: .leading, spacing: 0) {
                if let hero = model.hero {
                    ProviderIcon(hero.provider, size: 22, edge: ink.hairline)
                        .grayscale(model.state == .stale ? 1 : 0)
                    Spacer(minLength: 0)
                    Text(Copy.percent(hero)).font(context.font(30, .light)).tracking(-1)
                        .foregroundStyle(model.state.isUrgent ? ink.criticalText : ink.ink).lineLimit(1)
                }
                Text(Copy.headline(model.state, model.hero, source: model.sourceName, now: model.clock)).font(context.font(12))
                    .foregroundStyle(ink.headline(model.state)).lineLimit(3).minimumScaleFactor(0.85)
                    .fixedSize(horizontal: false, vertical: true)
                if let hero = model.hero {
                    Text(context.readingNote(hero.readAt)).font(context.font(11)).foregroundStyle(ink.secondary)
                        .lineLimit(1).minimumScaleFactor(0.8).padding(.top, 3)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if let hero = model.hero { glass(hero, ink).frame(width: 46) }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .accessibilityElement(children: .combine)
    }

    private func glass(_ hero: WindowReading, _ ink: HoursInk) -> some View {
        Canvas { canvas, size in
            let flow = Flow(hero, now: model.now)
            let from = hero.hasReset ? model.now : hero.startsAt ?? flow.anchor
            Strand(
                flow: flow, span: Span(from: min(from, model.now), [hero], now: model.now, tail: 0.1), ink: ink,
                isUrgent: model.state.isUrgent, from: 1, to: size.height - 1, center: size.width / 2,
                full: size.width - 2, pitch: 3.5
            ).draw(canvas)
        }
        .accessibilityHidden(true)
    }
}

struct HoursMediumWidget: View {
    let model: HomeModel
    let context: ThemeContext

    private var companion: WindowReading? {
        guard let hero = model.hero, hero.kind == .session else { return nil }
        return model.others.first { $0.kind == .session && $0.remaining != nil && !$0.isStale }
    }

    var body: some View {
        if let hero = model.hero, let other = companion, model.state != .stale {
            pair(hero, other)
        } else {
            HoursBanner(model: model, context: context).padding(16)
        }
    }

    private func pair(_ hero: WindowReading, _ other: WindowReading) -> some View {
        let ink = HoursInk(context)
        let span = Span(from: model.now, [hero, other], now: model.now, tail: 0.1)
        return VStack(alignment: .leading, spacing: 0) {
            row(hero, span, ink, isQuiet: false)
            Spacer(minLength: 0)
            row(other, span, ink, isQuiet: true)
            Spacer(minLength: 0)
            HStack(spacing: 0) {
                Text(context.readingNote(hero.readAt)).foregroundStyle(ink.secondary)
                    .lineLimit(1).minimumScaleFactor(0.8).frame(width: Self.names, alignment: .leading)
                axis(hero, span, ink)
            }
            .font(context.font(12)).frame(height: 16)
        }
        .padding(.horizontal, 18).padding(.vertical, 16)
        .accessibilityElement(children: .combine)
    }

    private static let names: CGFloat = 100

    private func row(_ reading: WindowReading, _ span: Span, _ ink: HoursInk, isQuiet: Bool) -> some View {
        HStack(spacing: 0) {
            HStack(spacing: 9) {
                ProviderIcon(reading.provider, size: 22, edge: ink.hairline)
                VStack(alignment: .leading, spacing: 0) {
                    HStack(spacing: 4) {
                        Text(Copy.percent(reading)).font(context.font(17))
                            .foregroundStyle(!isQuiet && model.state.isUrgent ? ink.criticalText : ink.ink)
                        if !isQuiet, model.state.isUrgent {
                            Image(systemName: "exclamationmark.triangle").font(context.font(11))
                                .foregroundStyle(ink.criticalText)
                        }
                    }
                    Text(Copy.window(reading)).font(context.font(11)).foregroundStyle(ink.secondary)
                }
                .lineLimit(1)
            }
            .frame(width: Self.names, alignment: .leading)
            HoursStrip(
                reading: reading, now: model.now, state: model.state, context: context, span: span,
                isQuiet: isQuiet, showsAxis: false, height: 34)
        }
    }

    private func axis(_ hero: WindowReading, _ span: Span, _ ink: HoursInk) -> some View {
        let font = context.font(12)
        return Canvas { canvas, size in
            func place(_ date: Date) -> CGFloat {
                1 + (size.width - 2) * date.timeIntervalSince(span.start) / span.length
            }
            // Most important first; one that has no room is left out.
            var taken: [ClosedRange<CGFloat>] = []
            func put(_ string: String, _ x: CGFloat, _ color: Color, _ anchor: CGFloat) {
                let text = canvas.resolve(Text(string).font(font).monospacedDigit().foregroundStyle(color))
                let width = text.measure(in: size).width
                let left = min(max(0, x - width * anchor), size.width - width)
                let range = left...(left + width)
                guard !taken.contains(where: { $0.lowerBound < range.upperBound + 5 && range.lowerBound < $0.upperBound + 5 })
                else { return }
                taken.append(range)
                canvas.draw(text, at: CGPoint(x: left, y: size.height / 2), anchor: .leading)
            }
            if let end = Flow(hero, now: model.now).runsOutAt, end > model.now {
                put(Copy.moment(end, now: model.now), place(end), ink.headline(model.state), 0.5)
            }
            if let reset = hero.resetsAt, reset > model.now {
                put(Copy.moment(reset, now: model.now), place(reset), ink.ink, hero.runsOutAt == nil ? 0.5 : 0.15)
            }
            put(Copy.clock(model.now), 0, ink.secondary, 0)
            for tick in Ticks.dates(span, minimum: 48 * span.length / Double(size.width)).reversed() {
                put(Ticks.label(tick, span), place(tick), ink.secondary, 0.5)
            }
        }
        .accessibilityHidden(true)
    }
}

struct HoursCircularAccessory: View {
    let reading: WindowReading
    let context: ThemeContext

    var body: some View {
        VStack(spacing: 4) {
            LevelGlyph(reading: reading, ink: HoursInk(context)).frame(width: 36, height: 27)
            Text(Copy.percent(reading)).font(.system(size: 15, weight: .medium)).monospacedDigit()
        }
        .padding(.top, 5)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(Copy.title(reading)), \(Copy.percent(reading)) \(Copy.remainingLabel(reading, now: context.now))")
    }
}

struct HoursRectangularAccessory: View {
    let reading: WindowReading
    let context: ThemeContext

    var body: some View {
        HStack(spacing: 11) {
            LevelGlyph(reading: reading, ink: HoursInk(context)).frame(width: 38, height: 44)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 4) {
                    Text(Copy.percent(reading)).font(.system(size: 17, weight: .medium)).monospacedDigit()
                    if reading.hasReset {
                        Text(Copy.remainingLabel(reading, now: context.now)).font(.system(size: 12))
                    }
                    if let left = reading.shownPercent, left <= 10 {
                        Image(systemName: "exclamationmark.triangle").font(.system(size: 12, weight: .medium))
                    }
                }
                Text("\(Copy.providerShort(reading.provider)) \(Copy.window(reading))").font(.system(size: 12))
                Text(context.readingNote(reading.readAt)).font(.system(size: 11)).opacity(0.75)
            }
            .lineLimit(1).minimumScaleFactor(0.8)
            Spacer(minLength: 0)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }
}
