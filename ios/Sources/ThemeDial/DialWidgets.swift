import MobileCore
import SwiftUI

/// A small dial with "Left 48%" inside it.
private struct SmallDial: View {
    let model: HomeModel
    let context: ThemeContext
    let side: CGFloat
    var showsHand = true

    var body: some View {
        let palette = ThemePalette.dial(context)
        DialFace(
            plan: plan, ink: DialInk(context, urgent: model.state.isUrgent),
            radius: side / 2 - 4, weight: 2.6, ticks: .sparse, handFrom: 0.72)
            .overlay {
                if let hero = model.hero {
                    VStack(spacing: -1) {
                        Text(Copy.remainingLabel(hero, now: model.clock)).font(.system(size: 11))
                            .foregroundStyle(palette.secondary)
                        Text.dialFigure(hero, size: side * 0.29, weight: .light, sign: palette.secondary)
                            .foregroundStyle(hero.figure(palette))
                    }
                    .lineLimit(1).minimumScaleFactor(0.7).frame(width: side * 0.66).offset(y: -side * 0.035)
                }
            }
            .frame(width: side, height: side)
    }

    private var plan: DialPlan {
        var plan = DialPlan(model.hero, now: model.now)
        if !showsHand { plan.hand = nil }
        return plan
    }
}

/// The main sentence of a widget. The triangle keeps an urgent state readable
/// where the system removes colour.
private struct WidgetHeadline: View {
    let model: HomeModel
    let palette: ThemePalette
    let size: CGFloat
    /// Narrower than the space there is, so two lines break nearer the middle
    /// than one word before the end.
    let wrapWidth: CGFloat
    var alignment = Alignment.leading
    /// Replaces the sentence for the state.
    var text: String?

    var body: some View {
        // A little smaller on one line, then two lines: the time comes last,
        // so it is what a cut-off sentence would lose.
        ViewThatFits(in: .horizontal) {
            line(size)
            line(size * 0.92)
            line(size * 0.85)
            if size > 15 { line(size * 0.78) }
            line(size * 0.92, wraps: true).frame(maxWidth: wrapWidth, alignment: alignment)
        }
        .foregroundStyle(palette.headline(model.state))
    }

    private func line(_ size: CGFloat, wraps: Bool = false) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: size * 0.25) {
            if model.state.isUrgent {
                Image(systemName: "exclamationmark.triangle").font(.system(size: size * 0.8))
                    .accessibilityHidden(true)
            }
            Text(text ?? Copy.headline(model.state, model.hero, source: model.sourceName, now: model.clock))
                .font(.system(size: size)).lineLimit(wraps ? 2 : 1).minimumScaleFactor(wraps ? 0.75 : 1)
        }
    }
}

/// "17:54 reset", or what a stale or reset quota is waiting for.
@MainActor private func secondLine(_ model: HomeModel) -> String? {
    Copy.resetLine(model.hero, now: model.clock) ?? Copy.waitingLine(model.state)
}

struct DialWidgetSmall: View {
    let model: HomeModel
    let context: ThemeContext

    var body: some View {
        let palette = ThemePalette.dial(context)
        let side = min(context.size.width, context.size.height)
        let plan = DialPlan(model.hero, now: model.now)
        // A long window's day ticks fall anywhere, so some would touch the text.
        DialFace(
            plan: plan, ink: DialInk(context, urgent: model.state.isUrgent), radius: side / 2 - 12, weight: 3,
            ticks: plan.face == .clock ? .quarters : .none, handFrom: 0.88)
            .overlay {
                VStack(spacing: 1) {
                    if let hero = model.hero {
                        // A stale or reset label already fills the line.
                        WholeName(
                            hero.isStale || hero.hasReset
                                ? [Copy.remainingLabel(hero, now: model.clock)]
                                : [Copy.window(hero) + " · " + Copy.remainingLabel(hero, now: model.clock), Copy.window(hero)], 11)
                            .foregroundStyle(palette.secondary)
                        Text.dialFigure(hero, size: side * 0.24, weight: .light, sign: palette.secondary)
                            .foregroundStyle(hero.figure(palette))
                    }
                    WidgetHeadline(
                        model: model, palette: palette, size: 11, wrapWidth: side * 0.51, alignment: .center)
                        // The hand can stand beside this line.
                        .frame(maxWidth: side * 0.6).multilineTextAlignment(.center)
                    if let hero = model.hero {
                        Text(context.readingNote(hero.readAt)).foregroundStyle(palette.secondary)
                            .frame(maxWidth: side * 0.5)
                    }
                }
                .font(.system(size: 11)).lineLimit(1).minimumScaleFactor(0.75).frame(width: side * 0.66)
            }
            .overlay(alignment: .topLeading) {
                if let hero = model.hero, context.rendering != .tintedWidget {
                    ProviderIcon(hero.provider, size: 18, edge: palette.hairline)
                        .padding(11)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .accessibilityElement(children: .combine)
    }
}

struct DialWidgetMedium: View {
    let model: HomeModel
    let context: ThemeContext

    var body: some View {
        let palette = ThemePalette.dial(context)
        HStack(spacing: 18) {
            SmallDial(model: model, context: context, side: min(context.size.height - 28, 130))
            ViewThatFits(in: .vertical) {
                facts(palette, others: others, inline: false)
                // Beside a two-line sentence. Words are wider than icons.
                facts(palette, others: Array(others.prefix(isTinted ? 2 : 3)), inline: true)
            }
            .lineLimit(1).minimumScaleFactor(0.75)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(.leading, 14).padding(.trailing, 16).padding(.vertical, 15)
        .accessibilityElement(children: .combine)
    }

    private var isTinted: Bool { context.rendering == .tintedWidget }

    private func facts(_ palette: ThemePalette, others: [WindowReading], inline: Bool) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            if let hero = model.hero {
                WholeName([Copy.title(hero), Copy.who(hero) + " " + Copy.windowName(hero), Copy.window(hero)], 13).foregroundStyle(palette.secondary)
            }
            WidgetHeadline(model: model, palette: palette, size: 19, wrapWidth: context.size.width * 0.4)
                .padding(.top, 2)
            if let line = secondLine(model) {
                Text(line).font(.system(size: 13)).foregroundStyle(palette.ink).padding(.top, 1)
            }
            if !others.isEmpty {
                Spacer(minLength: 6)
                row(others, palette, inline: inline)
                Spacer(minLength: inline ? 0 : 6)
            }
            if let hero = model.hero {
                Text(context.readingNote(hero.readAt)).font(.system(size: 11)).foregroundStyle(palette.secondary)
                    .padding(.top, 6)
            }
        }
    }

    /// The tightest other window of each provider: an icon alone cannot tell
    /// two windows of the same one apart.
    private var others: [WindowReading] {
        let known = model.others.filter { $0.remaining != nil }
        return Array(
            known.filter { reading in
                known.filter { $0.provider == reading.provider }.min { $0.remaining! < $1.remaining! }?.id == reading.id
            }.prefix(4))
    }

    private func row(_ readings: [WindowReading], _ palette: ThemePalette, inline: Bool) -> some View {
        let layout = inline
            ? AnyLayout(HStackLayout(spacing: 4)) : AnyLayout(VStackLayout(alignment: .leading, spacing: 3))
        return HStack(spacing: 0) {
            ForEach(readings) { reading in
                layout {
                    if isTinted {
                        // A recoloured icon is a plain disc.
                        Text(Copy.providerShort(reading.provider)).font(.system(size: 11))
                            .foregroundStyle(palette.secondary)
                    } else {
                        ProviderIcon(reading.provider, size: 16, edge: palette.hairline)
                    }
                    Text(Copy.percent(reading)).font(.system(size: 13)).monospacedDigit()
                        .foregroundStyle(palette.ink)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(DialReadout.spoken(reading, now: context.now))
            }
        }
    }
}

struct DialLiveActivity: View {
    let model: HomeModel
    let context: ThemeContext
    /// Without a live reading this is drawn once and then left on screen for
    /// hours, where a hand would soon point at the wrong time.
    private var showsHand: Bool { model.state != .stale && model.state != .reset }

    var body: some View {
        let palette = ThemePalette.dial(context)
        HStack(spacing: 18) {
            SmallDial(
                model: model, context: context, side: min(context.size.height - 28, 118), showsHand: showsHand)
            VStack(alignment: .leading, spacing: 0) {
                if let hero = model.hero {
                    HStack(spacing: 6) {
                        if context.rendering != .tintedWidget {
                            ProviderIcon(hero.provider, size: 18, edge: palette.hairline)
                        }
                        WholeName([Copy.title(hero), Copy.who(hero) + " " + Copy.windowName(hero), Copy.window(hero)], 13).foregroundStyle(palette.secondary)
                    }
                }
                // Silence here does not prove that the computer is off.
                WidgetHeadline(
                    model: model, palette: palette, size: 22, wrapWidth: context.size.width * 0.46,
                    text: model.state == .stale ? Copy.noNewerReading : nil)
                    .padding(.top, 7)
                if let line = secondLine(model) {
                    Text(line).font(.system(size: 15)).foregroundStyle(palette.ink).padding(.top, 2)
                }
                if let hero = model.hero {
                    Text(context.readingNote(hero.readAt)).font(.system(size: 12)).foregroundStyle(palette.secondary)
                        .padding(.top, 5)
                }
            }
            .lineLimit(1).minimumScaleFactor(0.75)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(.horizontal, 16).frame(maxHeight: .infinity)
        .accessibilityElement(children: .combine)
    }
}

struct DialCircular: View {
    let reading: WindowReading
    let context: ThemeContext

    var body: some View {
        let palette = ThemePalette.dial(context)
        let side = min(context.size.width, context.size.height)
        DialFace(
            plan: DialPlan(reading, now: context.now), ink: DialInk(context, urgent: reading.isNearlyGone),
            radius: side / 2 - 5, weight: 2.6, ticks: .none, handFrom: 0.88)
            .overlay {
                VStack(spacing: -1) {
                    Text(Copy.providerShort(reading.provider)).font(.system(size: 11))
                        .foregroundStyle(palette.secondary).frame(width: side * 0.6)
                    HStack(spacing: 1) {
                        if reading.isNearlyGone {
                            Image(systemName: "exclamationmark.triangle").font(.system(size: 10, weight: .medium))
                        }
                        Text(Copy.percent(reading)).font(.system(size: 18, weight: .medium)).monospacedDigit()
                    }
                    .foregroundStyle(palette.ink)
                    // When the figure was read; the hand is at the present.
                    Text(
                        reading.hasReset
                            ? Copy.remainingLabel(reading, now: context.now)
                            : Copy.moment(reading.readAt, now: context.now))
                        .font(.system(size: 11)).foregroundStyle(palette.secondary).frame(width: side * 0.55)
                }
                .lineLimit(1).minimumScaleFactor(0.7).frame(width: side * 0.76)
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(DialReadout.spoken(reading, now: context.now) + ", " + context.readingNote(reading.readAt))
    }
}

struct DialRectangular: View {
    let reading: WindowReading
    let context: ThemeContext

    var body: some View {
        let palette = ThemePalette.dial(context)
        let side = min(context.size.height - 14, 46)
        HStack(spacing: 6) {
            DialGlyph(reading: reading, context: context).frame(width: side, height: side)
            VStack(alignment: .leading, spacing: 1) {
                Text(Copy.providerShort(reading.provider) + " " + Copy.window(reading)).font(.system(size: 13))
                HStack(alignment: .firstTextBaseline, spacing: 5) {
                    if reading.isNearlyGone {
                        Image(systemName: "exclamationmark.triangle").font(.system(size: 12))
                    }
                    Text(Copy.percent(reading)).font(.system(size: 19, weight: .medium)).monospacedDigit()
                        .layoutPriority(1)
                    ViewThatFits(in: .horizontal) {
                        Text(context.readingNote(reading.readAt)).minimumScaleFactor(1)
                        Text(context.readingNote(reading.readAt)).fontWidth(.condensed).minimumScaleFactor(1)
                        // Shrinks beside "100%", but never drops the date or the sample notice.
                        Text(context.isDemo ? Copy.demoNotice : Copy.moment(reading.readAt, now: context.now))
                            .fontWidth(context.isDemo ? .compressed : .standard)
                    }
                    .font(.system(size: 11)).foregroundStyle(palette.secondary)
                }
                if let line = reading.hasReset
                    ? Copy.remainingLabel(reading, now: context.now) : Copy.resetLine(reading, now: context.now)
                {
                    Text(line).font(.system(size: 13))
                }
            }
            .foregroundStyle(palette.ink).lineLimit(1).minimumScaleFactor(0.75)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .padding(.horizontal, 4)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(DialReadout.spoken(reading, now: context.now) + ", " + context.readingNote(reading.readAt))
    }
}
