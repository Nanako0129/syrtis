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
                    // Under a long name the word after the figure says what it is.
                    if let unit = words.unit ?? (namesFirst(words) && words.isShare ? words.label : nil) {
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
                Group {
                    if namesBelow(words) { WholeName([line], 13) { context.font($0) } } else {
                        Text(line).font(context.font(13)).lineLimit(1).minimumScaleFactor(0.75)
                    }
                }
                .foregroundStyle(colour.ink)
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

    /// Whether the name takes the heading for itself. A name that does not fit
    /// beside the label must not be what goes: two widgets would look the same.
    private func namesFirst(_ words: SkyStatement.Content) -> Bool {
        guard let hero = model.hero, let label = words.label, words.isShare || words.unit != nil else { return false }
        // In widths of a Latin letter, as nothing can be measured here.
        let width = (Copy.window(hero) + " " + label).reduce(0) { $0 + ($1.isASCII ? 1 : 1.9) }
        return width > (model.state.isUrgent ? 14 : 18)
    }

    /// The words before the time wrap where they stand alone; the line below the
    /// figure has the name then.
    @ViewBuilder private func heading(_ words: SkyStatement.Content) -> some View {
        if let hero = model.hero {
            let window = Copy.window(hero)
            if let label = words.label, !hero.isStale, !namesFirst(words) {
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
                WholeName([window], 13) { context.font($0) }
            }
        }
    }

    /// No word after the time: the heading is all label, so the name goes below.
    private func namesBelow(_ words: SkyStatement.Content) -> Bool { !words.isShare && words.big != nil && words.unit == nil }

    private func under(_ words: SkyStatement.Content) -> String? {
        guard let hero = model.hero else { return nil }
        if model.state != .likelyEmpty, words.big == nil { return words.caption }
        if words.isShare {
            // Without a pace the headline only repeats the figure.
            if words.isAlert || (hero.paceDelta == nil && model.state != .stale) { return nil }
            return Copy.headline(model.state, hero, source: model.sourceName, now: model.clock)
        }
        return "\(namesBelow(words) ? Copy.window(hero) : Copy.remainingLabel(hero, now: model.clock)) \(Copy.percent(hero))"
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
        var parts = [Copy.window(hero), Copy.remainingLabel(hero, now: model.clock)]
        if !hero.hasReset { parts.append(Copy.percent(hero)) }
        return parts.joined(separator: " ")
    }
}
