import MobileCore
import SwiftUI

/// Widget colours: the palette in full colour, white by opacity when the
/// system tints the widget.
private struct WidgetInk {
    let primary: Color
    let secondary: Color
    let headline: Color

    init(_ context: ThemeContext, _ state: QuotaState = .normal) {
        if context.rendering == .tintedWidget {
            (primary, secondary, headline) = (.white, .white.opacity(0.7), .white)
        } else {
            let palette = ThemePalette.contour(context.scheme)
            (primary, secondary, headline) = (palette.ink, palette.secondary, palette.headline(state))
        }
    }
}

/// The main sentence, with a mark that survives tinting when it is urgent.
private struct WidgetHeadline: View {
    let model: HomeModel
    let context: ThemeContext
    let size: CGFloat
    var weight = Font.Weight.regular
    var lines = 1
    /// A Live Activity goes stale when no update arrives, which does not mean
    /// that the computer is off.
    var isActivity = false

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: size * 0.28) {
            if model.state.isUrgent {
                Image(systemName: "exclamationmark.triangle").font(context.font(size * 0.8))
                    .accessibilityHidden(true)
            }
            Text(sentence)
        }
        .font(context.font(size, weight)).foregroundStyle(WidgetInk(context, model.state).headline)
        .lineLimit(lines).minimumScaleFactor(0.6)
        // "is offline" ends the sentence; a long computer name gives way first.
        .truncationMode(model.state == .stale ? .middle : .tail)
    }

    private var sentence: String {
        if isActivity, model.state == .stale { return Copy.noNewerReading }
        return Copy.headline(model.state, model.hero, source: model.sourceName, now: context.now)
    }
}

struct ContourSmallWidget: View {
    let model: HomeModel
    let context: ThemeContext

    var body: some View {
        let ink = WidgetInk(context, model.state)
        ZStack(alignment: .topLeading) {
            Island(model.hero?.remaining, .of(model.hero, context))
                .frame(width: context.size.width * 0.48, height: context.size.width * 0.48 * IslandForm.aspect)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomTrailing)
                .padding(.trailing, 13).padding(.bottom, 28)
            VStack(alignment: .leading, spacing: 1) {
                HStack(alignment: .top) {
                    if model.hero?.remaining != nil {
                        Text(model.hero.map(Copy.percent) ?? "").font(context.font(32, .light)).tracking(-1)
                            .foregroundStyle(model.state == .stale ? ink.secondary : ink.primary)
                            .padding(.top, -5).padding(.bottom, -2)
                    } else {
                        WidgetHeadline(model: model, context: context, size: 15)
                    }
                    Spacer(minLength: 8)
                    if let hero = model.hero {
                        LoginIcon(hero, size: 18, color: ink.primary)
                    }
                }
                if model.hero?.remaining != nil {
                    WidgetHeadline(model: model, context: context, size: 13)
                }
                if let line = Copy.resetLine(model.hero, now: model.clock) {
                    // Stops short of the island's tip.
                    Text(line).foregroundStyle(ink.primary).padding(.trailing, 24)
                } else if model.hero?.remaining == nil, let line = Copy.waitingLine(model.state) {
                    Text(line).foregroundStyle(ink.secondary)
                }
                Spacer(minLength: 0)
                if let hero = model.hero {
                    Text(context.readingNote(hero.readAt)).font(context.font(11)).foregroundStyle(ink.secondary)
                }
            }
            .font(context.font(13)).lineLimit(1).minimumScaleFactor(0.7)
            .padding(.horizontal, 15).padding(.top, 14).padding(.bottom, 12)
        }
        .accessibilityElement(children: .combine)
    }
}

struct ContourMediumWidget: View {
    let model: HomeModel
    let context: ThemeContext

    /// The main window, then one window from each of the next providers.
    private var readings: [WindowReading] {
        guard let hero = model.hero else { return [] }
        var picked = [hero]
        for reading in model.others where !picked.contains(where: { $0.provider == reading.provider }) {
            picked.append(reading)
        }
        // One provider alone still has other windows worth showing.
        for reading in model.others where !picked.contains(where: { $0.id == reading.id }) {
            picked.append(reading)
        }
        return Array(picked.prefix(3))
    }

    var body: some View {
        if readings.count > 1 { columns } else { ContourLiveActivity(model: model, context: context) }
    }

    private var columns: some View {
        let ink = WidgetInk(context, model.state)
        return VStack(alignment: .leading, spacing: 0) {
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline, spacing: 0) {
                    headline.padding(.trailing, 8)
                    resetLine(ink)
                    Spacer(minLength: 8)
                    updated(ink)
                }
                VStack(alignment: .leading, spacing: 0) {
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        headline
                        Spacer(minLength: 0)
                        updated(ink).fixedSize()
                    }
                    resetLine(ink)
                }
            }
            .lineLimit(1)
            Spacer(minLength: 0)
            HStack(alignment: .bottom, spacing: 6) {
                ForEach(readings) { reading in
                    column(reading, ink).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            .fixedSize(horizontal: false, vertical: true)
        }
        .padding(.horizontal, 16).padding(.top, 14).padding(.bottom, 12)
    }

    private var headline: some View {
        WidgetHeadline(model: model, context: context, size: 13, weight: .medium)
    }

    @ViewBuilder private func resetLine(_ ink: WidgetInk) -> some View {
        if let line = Copy.resetLine(model.hero, now: model.clock) {
            Text(line).font(context.font(13)).foregroundStyle(ink.primary)
        }
    }

    @ViewBuilder private func updated(_ ink: WidgetInk) -> some View {
        if let hero = model.hero {
            Text(context.readingNote(hero.readAt)).font(context.font(11)).foregroundStyle(ink.secondary)
        }
    }

    private func column(_ reading: WindowReading, _ ink: WidgetInk) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            Island(reading.remaining, .of(reading, context))
                .frame(width: 68, height: 68 * IslandForm.aspect).padding(.bottom, 4)
            HStack(alignment: .firstTextBaseline, spacing: 5) {
                Text(Copy.percent(reading)).font(context.font(17))
                    .foregroundStyle(reading.isStale ? ink.secondary : ink.primary)
                Text(Copy.providerShort(reading.provider)).font(context.font(13)).foregroundStyle(ink.primary)
            }
            Text(Copy.windowOrReset(reading)).font(context.font(12)).foregroundStyle(ink.secondary)
        }
        .lineLimit(1).minimumScaleFactor(0.7)
        .accessibilityElement(children: .combine)
    }
}

struct ContourLiveActivity: View {
    let model: HomeModel
    let context: ThemeContext

    var body: some View {
        let ink = WidgetInk(context, model.state)
        HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 0) {
                if let hero = model.hero {
                    HStack(spacing: 7) {
                        ProviderIcon(hero.provider, size: 18).grayscale(hero.isStale ? 1 : 0)
                        WholeName([Copy.title(hero), Copy.who(hero) + " " + Copy.windowName(hero), Copy.window(hero)], 13) { context.font($0) }.foregroundStyle(ink.primary)
                    }
                }
                Spacer(minLength: 6)
                // Shrinking the first sentence alone would leave it smaller
                // than the second, so both step down together.
                ViewThatFits(in: .horizontal) {
                    sentences(24, 20, lines: 1, ink)
                    sentences(21, 18, lines: 1, ink)
                    sentences(18, 16, lines: 1, ink)
                    sentences(20, 17, lines: 2, ink)
                }
                Spacer(minLength: 6)
                if let hero = model.hero { reading(hero, ink) }
            }
            .lineLimit(1).minimumScaleFactor(0.7)
            .frame(maxWidth: .infinity, alignment: .leading)
            Island(model.hero?.remaining, .of(model.hero, context))
                .frame(width: min(context.size.width * 0.4, (context.size.height - 26) / IslandForm.aspect))
        }
        .padding(.leading, 18).padding(.trailing, 16).padding(.vertical, 14)
        .accessibilityElement(children: .combine)
    }

    private func sentences(_ first: CGFloat, _ second: CGFloat, lines: Int, _ ink: WidgetInk) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            WidgetHeadline(
                model: model, context: context, size: first, lines: lines, isActivity: true)
            if let line = Copy.resetLine(model.hero, now: model.clock) {
                Text(line).font(context.font(second)).foregroundStyle(ink.primary)
            } else if let line = Copy.waitingLine(model.state) {
                Text(line).font(context.font(14)).foregroundStyle(ink.secondary)
            }
        }
    }

    private func reading(_ hero: WindowReading, _ ink: WidgetInk) -> some View {
        let texts = Group {
            if hero.remaining != nil {
                Text("\(Copy.remainingLabel(hero, now: context.now)) \(Copy.percent(hero))").font(context.font(13))
                    .foregroundStyle(ink.primary)
            }
            // "Left at 13:05" already says when, but not that it is sample data.
            if !hero.isStale || context.isDemo {
                Text(context.readingNote(hero.readAt)).font(context.font(11)).foregroundStyle(ink.secondary)
            }
        }
        return ViewThatFits(in: .horizontal) {
            HStack(alignment: .firstTextBaseline, spacing: 8) { texts }
            VStack(alignment: .leading, spacing: 1) { texts }
        }
    }
}

struct ContourCircularAccessory: View {
    let reading: WindowReading
    let context: ThemeContext

    var body: some View {
        VStack(spacing: 1) {
            Island(reading.remaining, .of(reading, context))
                .frame(width: context.size.width * 0.66, height: context.size.width * 0.66 * IslandForm.aspect)
            Text(Copy.percent(reading)).font(context.font(15, .medium)).foregroundStyle(.white)
                .lineLimit(1).minimumScaleFactor(0.7)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(Copy.title(reading)) \(Copy.percent(reading)) \(Copy.remainingLabel(reading, now: context.now))\(context.spokenSample)")
    }
}

struct ContourRectangularAccessory: View {
    let reading: WindowReading
    let context: ThemeContext

    var body: some View {
        let ink = WidgetInk(context)
        HStack(spacing: 8) {
            Island(reading.remaining, .of(reading, context)).frame(width: 47, height: 47 * IslandForm.aspect)
            VStack(alignment: .leading, spacing: 0) {
                Text(Copy.percent(reading)).font(context.font(20)).foregroundStyle(ink.primary)
                Text("\(Copy.providerShort(reading.provider)) \(Copy.windowOrReset(reading))")
                    .font(context.font(13)).foregroundStyle(.white.opacity(0.85))
                Text(context.readingNote(reading.readAt)).font(context.font(11)).foregroundStyle(ink.secondary)
            }
            .lineLimit(1).minimumScaleFactor(0.7)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }
}
