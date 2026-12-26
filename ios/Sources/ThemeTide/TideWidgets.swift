import MobileCore
import SwiftUI

/// Colours for the place a widget is drawn in.
struct WidgetInk {
    let palette: ThemePalette
    let tones: WaterTones
    init(_ state: QuotaState, _ context: ThemeContext) {
        palette = context.rendering == .tintedWidget ? .tideTinted : .tide(context.scheme)
        tones = .of(state, context)
    }
}

/// The home screen's order in a small space: who, the figure in its water,
/// then the sentence below the floor.
struct TideSmallWidget: View {
    let model: HomeModel
    let context: ThemeContext

    var body: some View {
        let ink = WidgetInk(model.state, context)
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top, spacing: 4) {
                WidgetTitle(model: model, context: context, ink: ink, size: 14)
                Spacer(minLength: 0)
                if let hero = model.hero {
                    ProviderIcon(hero.provider, size: 24, edge: ink.palette.hairline)
                        .grayscale(model.state == .stale ? 1 : 0)
                }
            }
            .padding(.horizontal, 16)
            WidgetTank(model: model, ink: ink, size: 58, edge: .leading, margin: 16)
                .overlay(alignment: .trailing) {
                    // Beside the short figure, so the sentence keeps the width.
                    if model.state.isUrgent {
                        Image(systemName: "exclamationmark.triangle").font(context.font(17))
                            .foregroundStyle(ink.palette.critical).padding(.trailing, 19)
                            .accessibilityHidden(true)
                    }
                }
                .padding(.top, 8).padding(.bottom, 7)
            ViewThatFits(in: .horizontal) {
                sentence(ink, 15)
                sentence(ink, 13)
                sentence(ink, 12)
                sentence(ink, 11)
                sentence(ink, 13, lines: 2)
            }
            .padding(.horizontal, 16)
        }
        .padding(.vertical, 14)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func sentence(_ ink: WidgetInk, _ size: CGFloat, lines: Int = 1) -> some View {
        WidgetHeadline(
            model: model, context: context, ink: ink, size: size, showsSign: false, lines: lines)
    }
}

/// The wide layout for the Live Activity, and for a medium widget with only
/// one window to show.
struct TideWideWidget: View {
    let model: HomeModel
    let context: ThemeContext
    /// An activity goes stale when no update arrives, which does not say that
    /// the computer is offline.
    var isActivity = false

    var body: some View {
        let ink = WidgetInk(model.state, context)
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                if let hero = model.hero {
                    ProviderIcon(hero.provider, size: 28, edge: ink.palette.hairline)
                        .grayscale(model.state == .stale ? 1 : 0)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(Copy.provider(hero.provider)).font(context.font(15, .medium))
                            .foregroundStyle(ink.palette.ink)
                        Text(Copy.window(hero) + " \u{B7} " + context.readingNote(hero.readAt))
                            .font(context.font(12)).foregroundStyle(ink.palette.secondary)
                    }
                    .lineLimit(1)
                }
                Spacer(minLength: 0)
            }
            .padding(.leading, 20)
            WidgetTank(model: model, ink: ink, size: 70, edge: .trailing, margin: 20).padding(.top, 7)
            // A weekday on both moments does not fit at the usual size, and a cut
            // sentence would lose the time itself.
            ViewThatFits(in: .horizontal) {
                sentences(ink, 20, 15)
                sentences(ink, 17, 13)
                sentences(ink, 14, 12)
                sentences(ink, 14, 12, lines: 2)
            }
            .padding(.horizontal, 20).padding(.top, 9)
        }
        .padding(.vertical, 16)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func sentences(
        _ ink: WidgetInk, _ size: CGFloat, _ small: CGFloat, lines: Int = 1
    ) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            WidgetHeadline(
                model: model, context: context, ink: ink, size: size, lines: lines, isActivity: isActivity)
            Text(Copy.resetLine(model.hero, now: model.clock) ?? waiting ?? "")
                .font(context.font(small)).foregroundStyle(ink.palette.ink).lineLimit(1)
                // Otherwise the stack halves the width and cuts the longer side.
                .fixedSize()
        }
    }

    private var waiting: String? {
        isActivity && model.state == .stale ? nil : Copy.waitingLine(model.state)
    }
}

struct WidgetTitle: View {
    let model: HomeModel
    let context: ThemeContext
    let ink: WidgetInk
    let size: CGFloat
    var body: some View {
        if let hero = model.hero {
            VStack(alignment: .leading, spacing: 1) {
                Text(Copy.window(hero)).font(context.font(size, .medium)).foregroundStyle(ink.palette.ink)
                Text(context.readingNote(hero.readAt)).font(context.font(11)).foregroundStyle(ink.palette.secondary)
            }
            .lineLimit(1).minimumScaleFactor(0.8)
        }
    }
}

/// The main sentence at one size. The caller picks a size that fits.
struct WidgetHeadline: View {
    let model: HomeModel
    let context: ThemeContext
    let ink: WidgetInk
    let size: CGFloat
    var showsSign = true
    var lines = 1
    var isActivity = false

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 5) {
            if model.state.isUrgent, showsSign {
                Image(systemName: "exclamationmark.triangle").font(context.font(size * 0.8))
                    .accessibilityHidden(true)
            }
            Text(sentence).font(context.font(size)).lineLimit(lines).minimumScaleFactor(0.8)
        }
        .foregroundStyle(ink.palette.headline(model.state))
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var sentence: String {
        if isActivity, model.state == .stale { return Copy.noNewerReading }
        return Copy.headline(model.state, model.hero, source: model.sourceName, now: model.clock)
    }
}

struct WidgetTank: View {
    let model: HomeModel
    let ink: WidgetInk
    let size: Double
    let edge: HorizontalEdge
    let margin: Double

    var body: some View {
        GeometryReader { proxy in
            let remaining = model.hero?.remaining
            let height = proxy.size.height * (remaining ?? 0) / 100
            Water(
                remaining: remaining, tones: ink.tones,
                swell: Swell(amplitude: min(2.6, 0.6 + height * 0.08), length: 1.2, phase: 3.9), gap: 12,
                dashed: model.state == .stale
            ) {
                if let hero = model.hero {
                    // Three digits need a smaller size, and a dash needs less than that.
                    let share = hero.shownPercent.map { $0 > 99 ? 0.84 : 1 } ?? 0.6
                    WaterFigure(
                        text: Copy.percent(hero), size: size * share,
                        weight: .thin, edge: edge, margin: margin)
                }
            }
            .overlay(alignment: .topTrailing) {
                if model.hero?.hasReset == true {
                    TankScale(from: -1).stroke(ink.tones.tick.opacity(0.45), lineWidth: 0.75).frame(width: 10)
                }
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(model.hero.map { "\(Copy.percent($0)) \(Copy.remainingLabel($0, now: model.now))" } ?? "")
    }
}

/// Up to four windows as vessels: the main one, then one for each other
/// provider, then whatever is left.
struct TideMediumWidget: View {
    let model: HomeModel
    let context: ThemeContext

    private var readings: [WindowReading] {
        guard let hero = model.hero else { return [] }
        var picked = [hero]
        for reading in model.others where !picked.contains(where: { $0.provider == reading.provider }) {
            picked.append(reading)
        }
        picked += model.others.filter { !picked.contains($0) }
        return Array(picked.prefix(4))
    }

    var body: some View {
        if readings.count < 2 {
            TideWideWidget(model: model, context: context)
        } else {
            let ink = WidgetInk(model.state, context)
            VStack(spacing: 0) {
                HStack(spacing: 0) {
                    // Four fill the width; fewer keep the same places.
                    ForEach(0..<4) { index in
                        if index < readings.count {
                            column(readings[index], ink)
                        } else {
                            Color.clear.frame(width: 72, height: 1)
                        }
                        if index < 3 { Spacer(minLength: 0) }
                    }
                }
                Spacer(minLength: 0)
                HStack(spacing: 8) {
                    WidgetHeadline(model: model, context: context, ink: ink, size: 12)
                    if let hero = model.hero {
                        Text(context.readingNote(hero.readAt)).font(context.font(11))
                            .foregroundStyle(ink.palette.secondary).fixedSize()
                    }
                }
            }
            .padding(.horizontal, 18).padding(.top, 14).padding(.bottom, 12)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func column(_ reading: WindowReading, _ ink: WidgetInk) -> some View {
        VStack(spacing: 0) {
            Vessel(
                reading: reading, tones: .of(vesselState(reading), context), edge: ink.palette.hairline,
                radius: 18, gap: 14)
                .overlay(alignment: .bottom) {
                    ProviderIcon(reading.provider, size: 22, edge: ink.palette.hairline)
                        .grayscale(reading.isStale ? 1 : 0).padding(.bottom, 8)
                }
                .frame(width: 66, height: 62)
            Text(Copy.percent(reading)).font(context.font(17)).foregroundStyle(ink.palette.ink)
                .padding(.top, 5)
            Text(Copy.windowOrReset(reading)).font(context.font(11)).foregroundStyle(ink.palette.secondary)
        }
        .monospacedDigit().lineLimit(1).minimumScaleFactor(0.8).frame(width: 72)
        .accessibilityElement(children: .combine)
    }
}

/// How one window's water is drawn on its own.
func vesselState(_ reading: WindowReading) -> QuotaState {
    if reading.hasReset { return .reset }
    if reading.isStale { return .stale }
    if reading.isPastRunOut { return .likelyEmpty }
    return (reading.shownPercent ?? 100) <= 10 ? .critical : .normal
}

/// A rounded glass with water at the true level.
struct Vessel: View {
    let reading: WindowReading
    let tones: WaterTones
    let edge: Color
    let radius: Double
    var gap = 14.0
    var most = 25

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: radius, style: .continuous)
        GeometryReader { proxy in
            Water(
                remaining: reading.remaining, tones: tones,
                swell: Swell(amplitude: proxy.size.height * 0.022, length: 1.3, phase: 3.9), gap: gap, most: most,
                dashed: reading.isStale, surfaceWidth: 1.25
            ) { EmptyView() }
            .overlay(alignment: .trailing) {
                if reading.hasReset {
                    TankScale(from: -1).stroke(tones.tick.opacity(0.5), lineWidth: 0.75)
                        .frame(width: proxy.size.width * 0.16)
                }
            }
        }
        .clipShape(shape)
        .overlay { shape.strokeBorder(edge, lineWidth: 1) }
        .accessibilityHidden(true)
    }
}

struct TideCircular: View {
    let reading: WindowReading
    let context: ThemeContext
    var body: some View {
        // Text sits across the water here, so only the level is drawn.
        let tones = WaterTones.of(vesselState(reading), context)
        Vessel(reading: reading, tones: tones, edge: tones.tick.opacity(0.45), radius: 100, most: 0)
            .overlay {
                VStack(spacing: -1) {
                    Text(Copy.percent(reading)).font(.system(size: 21, weight: .medium)).monospacedDigit()
                    Text(Copy.providerShort(reading.provider)).font(.system(size: 10, weight: .medium))
                }
                .lineLimit(1).minimumScaleFactor(0.6).padding(.horizontal, 6)
            }
            .aspectRatio(1, contentMode: .fit)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("\(Copy.title(reading)), \(Copy.percent(reading))")
    }
}

struct TideRectangular: View {
    let reading: WindowReading
    let context: ThemeContext
    var body: some View {
        let tones = WaterTones.of(vesselState(reading), context)
        HStack(spacing: 10) {
            Vessel(reading: reading, tones: tones, edge: tones.tick.opacity(0.45), radius: 9, gap: 16)
                .frame(width: 28).frame(maxHeight: 48).padding(.leading, 1)
            VStack(alignment: .leading, spacing: 0) {
                Text(Copy.percent(reading)).font(.system(size: 19)).monospacedDigit()
                Text("\(Copy.providerShort(reading.provider)) \(Copy.windowOrReset(reading))")
                    .font(.system(size: 13))
                Text(context.readingNote(reading.readAt)).font(.system(size: 11)).opacity(0.82)
            }
            .lineLimit(1).minimumScaleFactor(0.8)
            Spacer(minLength: 0)
        }
        .frame(maxHeight: .infinity)
        .accessibilityElement(children: .combine)
    }
}
