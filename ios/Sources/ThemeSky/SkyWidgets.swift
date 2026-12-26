import MobileCore
import SwiftUI

/// Colours for a widget: the sky's own, or plain white when the system
/// recolours the widget and only opacity is left.
private struct WidgetInk {
    var ink: Color
    var secondary: Color
    var status: Color
    init(_ mood: SkyMood, _ context: ThemeContext) {
        let tinted = context.rendering == .tintedWidget
        ink = tinted ? .white : mood.ink.color()
        secondary = tinted ? .white.opacity(0.75) : mood.secondary.color()
        status = tinted ? .white : mood.status.color()
    }
}

/// Where things lie in a widget. The content and the background are separate
/// views and must agree.
private enum WidgetLayout {
    static func isWide(_ size: CGSize) -> Bool { size.width > size.height * 1.5 }
    static func horizon(_ size: CGSize) -> CGFloat { size.height * (isWide(size) ? 0.68 : 0.76) }
    static let sunRadius: CGFloat = 9

    /// The small widget's sun. It stays under the time when there is one, and
    /// has the full height beside a figure.
    static func sun(_ model: HomeModel, _ size: CGSize) -> CGPoint? {
        guard let hero = model.hero, let remaining = hero.remaining, model.state != .stale else { return nil }
        let share = model.state == .likelyEmpty ? 0 : remaining / 100
        let showsTime = model.state.warns && hero.runsOutAt != nil && hero.shownPercent != 0
        let bottom = horizon(size)
        return CGPoint(x: size.width - 24, y: bottom - share * (showsTime ? 32 : bottom - 52))
    }
}

struct SkyWidgetBackground: View {
    let model: HomeModel
    let context: ThemeContext

    var body: some View {
        let mood = SkyMood.widget(model.state, dark: context.isDark)
        Canvas { ctx, size in
            let horizon = WidgetLayout.horizon(size)
            let depth = (size.height - horizon) * 3
            if WidgetLayout.isWide(size) {
                // A wide widget's content knows where its sun is, and lights it.
                SkyPaint.scene(
                    ctx, size, mood, horizon: horizon, light: nil, reach: 0.55, seaDepth: depth,
                    isLit: mood.sun == nil)
            } else {
                let sun = WidgetLayout.sun(model, size)
                SkyPaint.scene(ctx, size, mood, horizon: horizon, light: sun, reach: 0.38, seaDepth: depth)
                if let sun { SkyPaint.sun(ctx, sun, WidgetLayout.sunRadius, mood, horizon: horizon) }
            }
        }
        .accessibilityHidden(true)
    }
}

struct SkyWidgetSmall: View {
    let model: HomeModel
    let context: ThemeContext

    var body: some View {
        let mood = SkyMood.widget(model.state, dark: context.isDark)
        let colour = WidgetInk(mood, context)
        let words = SkyStatement.content(
            model.state, model.hero, source: model.sourceName, now: model.now, showsGap: false)
        let horizon = WidgetLayout.horizon(context.size)
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 7) {
                if let hero = model.hero {
                    ProviderIcon(hero.provider, size: 20, edge: mood.palette.hairline)
                        .grayscale(hero.isStale ? 1 : 0)
                }
                if model.state.isUrgent {
                    Image(systemName: "exclamationmark.triangle.fill").font(context.font(11))
                        .foregroundStyle(colour.status).accessibilityHidden(true)
                }
                heading(words).foregroundStyle(colour.ink)
            }
            .frame(height: 20)
            if let big = words.big {
                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    Text(big).font(context.font(44, .thin)).tracking(-1.8).foregroundStyle(colour.ink)
                        .padding(.leading, -2)
                    if let unit = words.unit {
                        Text(unit).font(context.font(13))
                            .foregroundStyle(words.warns ? colour.status : colour.ink)
                    }
                }
                .lineLimit(1).minimumScaleFactor(0.7).frame(height: 44).padding(.top, 6)
            } else if let title = words.title {
                Text(title).font(context.font(20, .light))
                    .foregroundStyle(words.warns ? colour.status : colour.ink)
                    .lineLimit(2).minimumScaleFactor(0.8).padding(.top, 12)
            }
            if let line = under(words) {
                Text(line).font(context.font(13)).foregroundStyle(colour.ink)
                    .lineLimit(1).minimumScaleFactor(0.75)
                    .padding(.trailing, WidgetLayout.sun(model, context.size) == nil ? 0 : 22)
            }
            Spacer(minLength: 0)
            footer(colour).frame(height: context.size.height - horizon)
        }
        .padding(.horizontal, 16).padding(.top, 14)
        .frame(width: context.size.width, height: context.size.height, alignment: .topLeading)
        .background { if context.rendering == .tintedWidget { tintedScene(horizon) } }
        .accessibilityElement(children: .combine)
    }

    /// The window's name gives way first, then the words before the time wrap.
    @ViewBuilder private func heading(_ words: SkyStatement.Content) -> some View {
        if let hero = model.hero {
            let window = Copy.window(hero)
            if let label = words.label, !hero.isStale {
                // A language that puts every word before the time needs the room.
                let full = words.isShare || words.unit != nil ? "\(window) \(label)" : label
                let sizes: [CGFloat] = [13, 12, 11, 10.5]
                ViewThatFits(in: .horizontal) {
                    // One flat range: `ViewThatFits` traps on repeated ids.
                    ForEach(0..<sizes.count * 2, id: \.self) { index in
                        Text(index < sizes.count ? full : label)
                            .font(context.font(sizes[index % sizes.count])).lineLimit(1)
                    }
                    Text(label).font(context.font(11)).lineLimit(2).fixedSize(horizontal: false, vertical: true)
                }
            } else {
                Text(window).font(context.font(13)).lineLimit(1).minimumScaleFactor(0.8)
            }
        }
    }

    private func under(_ words: SkyStatement.Content) -> String? {
        guard let hero = model.hero else { return nil }
        if model.state != .likelyEmpty, words.big == nil { return words.caption }
        if words.isShare {
            // Without a pace the headline only repeats the figure.
            if words.isAlert || (hero.paceDelta == nil && model.state != .stale) { return nil }
            return Copy.headline(model.state, hero, source: model.sourceName, now: model.clock)
        }
        return "\(Copy.remainingLabel(hero, now: model.now)) \(Copy.percent(hero))"
    }

    @ViewBuilder private func footer(_ colour: WidgetInk) -> some View {
        if let hero = model.hero {
            let reset = Copy.resetLine(hero, now: model.clock)
            let updated = context.readingNote(hero.readAt)
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 6) {
                    if let reset { Text(reset) }
                    Spacer(minLength: 0)
                    Text(updated)
                }
                VStack(alignment: .leading, spacing: 0) {
                    if let reset { Text(reset) }
                    Text(updated)
                }
            }
            .font(context.font(11)).monospacedDigit().foregroundStyle(colour.ink).lineLimit(1)
        }
    }

    /// The system drops the sky, so the horizon and the sun are kept as marks.
    private func tintedScene(_ horizon: CGFloat) -> some View {
        Canvas { ctx, size in
            SkyPaint.line(
                ctx, from: CGPoint(x: 0, y: horizon), to: CGPoint(x: size.width, y: horizon), .white.opacity(0.35),
                0.75)
            guard let sun = WidgetLayout.sun(model, size) else { return }
            var above = ctx
            above.clip(to: Path(CGRect(x: 0, y: 0, width: size.width, height: horizon)))
            SkyPaint.dot(above, sun, WidgetLayout.sunRadius, fill: .white)
        }
        .accessibilityHidden(true)
    }
}

/// The light around the one thing in a wide widget that stands for the sun.
private func shine(_ ctx: GraphicsContext, _ size: CGSize, _ centre: CGPoint, _ mood: SkyMood, horizon: CGFloat) {
    SkyPaint.shine(ctx, size, mood, horizon: horizon, light: centre, reach: mood.glowRadius > 200 ? 0.45 : 0.6)
}

/// Up to five windows, each provider's mark at the height of what is left.
struct SkyWidgetMedium: View {
    let model: HomeModel
    let context: ThemeContext

    var body: some View {
        let mood = SkyMood.widget(model.state, dark: context.isDark)
        let colour = WidgetInk(mood, context)
        let horizon = WidgetLayout.horizon(context.size)
        let readings = Array(([model.hero].compactMap(\.self) + model.others).prefix(5))
        VStack(spacing: 0) {
            HStack(spacing: 4) {
                ForEach(readings) { reading in column(reading, mood, colour, horizon) }
            }
            Spacer(minLength: 0)
            ViewThatFits(in: .horizontal) {
                status(colour, 11, showsReset: true)
                status(colour, 10, showsReset: true)
                status(colour, 11, showsReset: false)
            }
            .padding(.horizontal, 6)
        }
        .padding(.horizontal, 12).padding(.bottom, 11)
        .frame(width: context.size.width, height: context.size.height, alignment: .top)
        .background {
            if context.rendering != .tintedWidget, let hero = model.hero, mood.sun != nil {
                Canvas { ctx, size in
                    // Behind the first mark, the one the sky is about.
                    let share = (hero.remaining ?? 0) / 100
                    let column = (size.width - 24) / CGFloat(readings.count)
                    let mark = CGPoint(x: 12 + column / 2, y: markCentre(share, horizon))
                    shine(ctx, size, mark, mood, horizon: horizon)
                }
                .accessibilityHidden(true)
            }
            if context.rendering == .tintedWidget {
                VStack(spacing: 0) {
                    Color.clear.frame(height: horizon)
                    Color.white.opacity(0.35).frame(height: 0.75)
                    Spacer(minLength: 0)
                }
            }
        }
    }

    private func status(_ colour: WidgetInk, _ size: CGFloat, showsReset: Bool) -> some View {
        HStack(spacing: 6) {
            if model.state.isUrgent {
                Image(systemName: "exclamationmark.triangle.fill").accessibilityHidden(true)
                    .foregroundStyle(colour.status)
            }
            Text(Copy.headline(model.state, model.hero, source: model.sourceName, now: model.clock))
                .foregroundStyle(colour.status)
            if showsReset, let reset = Copy.resetLine(model.hero, now: model.clock) { Text(reset) }
            Spacer(minLength: 0)
            if let hero = model.hero { Text(context.readingNote(hero.readAt)) }
        }
        .font(context.font(size)).monospacedDigit().foregroundStyle(colour.ink)
        .lineLimit(1).minimumScaleFactor(0.8)
    }

    /// The mark rests on the horizon when nothing is left.
    private func markCentre(_ share: Double, _ horizon: CGFloat) -> CGFloat {
        horizon - 13 - share * (horizon - 13 - 25)
    }

    private func column(
        _ reading: WindowReading, _ mood: SkyMood, _ colour: WidgetInk, _ horizon: CGFloat
    ) -> some View {
        let share = (reading.remaining ?? 0) / 100
        let centre = markCentre(share, horizon)
        let below = centre + 13 + 24 <= horizon
        let old = reading.isStale || reading.hasReset
        return ZStack(alignment: .top) {
            ProviderIcon(reading.provider, size: 24, edge: mood.palette.hairline)
                .grayscale(old ? 1 : 0).offset(y: centre - 12)
            Text(Copy.percent(reading)).font(context.font(15)).monospacedDigit().foregroundStyle(colour.ink)
                .frame(height: 18).offset(y: below ? centre + 14 : centre - 32)
            Text(Copy.windowOrReset(reading)).font(context.font(11)).foregroundStyle(colour.ink)
                .lineLimit(1).truncationMode(.tail).offset(y: horizon + 5)
        }
        .frame(maxWidth: .infinity).frame(height: horizon + 20, alignment: .top)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(Copy.title(reading)), \(Copy.percent(reading)) \(Copy.remainingLabel(reading, now: model.now))")
    }
}

/// The same time chart as the detail screen, on the widget's horizon.
struct SkyLiveActivity: View {
    let model: HomeModel
    let context: ThemeContext

    var body: some View {
        let mood = SkyMood.widget(model.state, dark: context.isDark)
        let colour = WidgetInk(mood, context)
        let horizon = WidgetLayout.horizon(context.size)
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                if let hero = model.hero {
                    ProviderIcon(hero.provider, size: 22, edge: mood.palette.hairline)
                        .grayscale(hero.isStale ? 1 : 0)
                }
                if model.state.isUrgent {
                    Image(systemName: "exclamationmark.triangle.fill").font(context.font(13))
                        .foregroundStyle(colour.status).accessibilityHidden(true)
                }
                // A run-out on another day leaves no room for the reset beside it.
                let main = Text(headline).font(context.font(17)).foregroundStyle(colour.status)
                if let reset = Copy.resetLine(model.hero, now: model.clock) {
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: 0) {
                            main
                            Spacer(minLength: 12)
                            Text(reset).font(context.font(17))
                        }
                        VStack(alignment: .leading, spacing: 0) {
                            main
                            Text(reset).font(context.font(13))
                        }
                    }
                } else {
                    main
                }
            }
            .foregroundStyle(colour.ink)
            Spacer(minLength: 0)
            HStack {
                if let hero = model.hero {
                    Text(reading(hero))
                    Spacer(minLength: 4)
                    // An old reading's own time is already in the words before.
                    if !hero.isStale || context.isDemo { Text(context.readingNote(hero.readAt)).foregroundStyle(colour.secondary) }
                }
            }
            .font(context.font(13)).foregroundStyle(colour.ink)
            .frame(height: context.size.height - horizon)
        }
        .monospacedDigit().lineLimit(1).minimumScaleFactor(0.8)
        .padding(.horizontal, 20).padding(.top, 15)
        .frame(width: context.size.width, height: context.size.height, alignment: .topLeading)
        .background {
            Canvas { ctx, size in
                guard let hero = model.hero else { return }
                let chart = SkyChart(
                    style: .activity, state: model.state, hero: hero, now: model.now, mood: mood, context: context,
                    width: size.width, horizon: horizon, scale: horizon - 58, radius: 9, margin: 20)
                if let sun = chart.sun, context.rendering != .tintedWidget {
                    shine(ctx, size, sun, mood, horizon: horizon)
                }
                chart.draw(ctx)
            }
            .accessibilityHidden(true)
        }
        .accessibilityElement(children: .combine)
    }

    /// An activity past its last update has only not heard from the computer,
    /// which is no proof that it is off.
    private var headline: String {
        model.state == .stale
            ? Copy.noNewerReading
            : Copy.headline(model.state, model.hero, source: model.sourceName, now: model.clock)
    }

    private func reading(_ hero: WindowReading) -> String {
        var parts = [Copy.window(hero), Copy.remainingLabel(hero, now: model.now)]
        if !hero.hasReset { parts.append(Copy.percent(hero)) }
        return parts.joined(separator: " ")
    }
}
