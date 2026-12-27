import MobileCore
import SwiftUI

struct TideHome: View {
    let model: HomeModel
    let context: ThemeContext
    private var palette: ThemePalette { .tide(context.scheme) }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let hero = model.actual {
                Button { context.actions.openCard(hero) } label: { top.contentShape(Rectangle()) }
                    .buttonStyle(.plain)
                    .zoomSource(hero, context)
            } else {
                top
            }

            VStack(alignment: .leading, spacing: 0) {
                if !model.others.isEmpty {
                    OtherWindows(model.others, context, palette).padding(.bottom, 16)
                }
                HomeFooter(model, context, palette)
            }
            .padding(.horizontal, ThemeContext.margin).padding(.top, 26)
        }
        .padding(.top, context.insets.top + 6).padding(.bottom, context.insets.bottom + 24)
        .frame(width: context.size.width).frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }

    private var top: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 30) {
                HomeHeader(model, context, palette)
                TideStatus(
                    state: model.state, hero: model.actual, source: model.sourceName, now: model.clock,
                    context: context, palette: palette)
            }
            .padding(.horizontal, ThemeContext.margin)
            // Room for the label when the water is full.
            Spacer(minLength: 44 * context.typeScale)
            HomeTank(reading: model.hero, state: model.state, context: context, palette: palette)
                .frame(height: tankHeight)
                .contentShape(Rectangle()).looksAhead(
                    // As far as the water has to fall.
                    model.actual, now: model.clock, context,
                    by: .down(share: max(0.25, (model.actual?.remaining ?? 100) / 100)))
        }
    }

    /// What the header, the sentences and the other windows leave.
    private var tankHeight: Double {
        let row = model.others.isEmpty ? 0.0 : 74
        let free = context.size.height - context.insets.top - context.insets.bottom - 341 - row
        return min(max(free, 190), 380)
    }
}

/// The two sentences, at the largest size that keeps each on one line.
struct TideStatus: View {
    let state: QuotaState
    let hero: WindowReading?
    let source: String
    let now: Date
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        if context.prefersList { stacked } else { oneLine }
    }

    /// In large type a countdown beside the sentence leaves it a narrow column,
    /// so here every countdown goes below its own line.
    private var stacked: some View {
        VStack(alignment: .leading, spacing: 3) {
            ViewThatFits(in: .horizontal) {
                headline(26)
                headline(22)
                // 20 and below would grow with the full text size.
                headline(20.5)
                headline(22)
            }
            if state.isUrgent { note(Copy.countdown(to: hero?.runsOutAt, now: now)) }
            if let line = Copy.resetLine(hero, now: now) {
                Text(line).font(context.font(17)).foregroundStyle(palette.ink).padding(.top, 4)
                if state != .runsOutEarly { note(Copy.countdown(to: hero?.resetsAt, now: now)) }
            }
            note(Copy.waitingLine(state))
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    private func headline(_ size: CGFloat) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            if state.isUrgent {
                Image(systemName: "exclamationmark.triangle").font(.system(size: size * 0.84))
                    .accessibilityHidden(true)
            }
            Text(Copy.headline(state, hero, source: source, now: now)).font(context.font(size))
        }
        .foregroundStyle(palette.headline(state))
    }

    @ViewBuilder private func note(_ text: String?) -> some View {
        if let text { Text(text).font(context.font(13)).foregroundStyle(palette.secondary) }
    }

    private var oneLine: some View {
        ViewThatFits(in: .horizontal) {
            lines(30)
            lines(26)
            lines(22)
            lines(19)
            // Nothing fits: a long computer name wraps at a readable size.
            lines(22)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func lines(_ size: CGFloat) -> StatusLines {
        StatusLines(state: state, hero: hero, source: source, now: now, context, palette, size: size)
    }
}

/// The big figure in water that reaches from edge to edge.
struct HomeTank: View {
    let reading: WindowReading?
    let state: QuotaState
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        Tween(reading?.remaining ?? 0, context.motion.reveal) { left, reveal in
            GeometryReader { proxy in
                tank(proxy.size, left: left, level: left * reveal)
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(reading.map { "\(Copy.percent($0)) \(Copy.remainingLabel($0, now: context.now))" } ?? "")
        .accessibilityHidden(reading == nil)
    }

    /// The water stands at `level` while it rises to `left`, where the label
    /// already waits for it.
    private func tank(_ size: CGSize, left: Double, level: Double) -> some View {
        let tones = WaterTones.of(state, context)
        let hasWater = reading?.remaining != nil
        let figure = figureSize(size)
        return Drift(waters) { seconds in
            Water(
                remaining: hasWater ? level : nil, tones: tones,
                swell: swell(at: level, in: size).travelled(seconds), dashed: state == .stale
            ) {
                if let reading {
                    WaterFigure(
                        text: Copy.percent(reading), size: figure, weight: .ultraLight, raisesSign: true,
                        margin: ThemeContext.margin
                    )
                    .rolling(reading.remaining)
                }
            }
        }
        .overlay(alignment: .topTrailing) {
            TankScale(from: hasWater ? level : -1).stroke(tones.tick.opacity(0.4), lineWidth: 0.75)
                .frame(width: 14)
        }
        .overlay(alignment: .bottom) {
            // With no water to show where the floor is.
            if !hasWater { tones.tick.opacity(0.3).frame(height: 0.75) }
        }
        .overlay(alignment: .bottomLeading) {
            if let reading {
                // The label rests on the figure until the water covers that
                // place, then floats on the surface.
                // A dash is all that stands there after a reset.
                let top = hasWater ? WaterFigure.capHeight : 0.3
                let resting = figure * (top + WaterFigure.lift) + 15
                let floating = size.height * left / 100 + swell(at: left, in: size).amplitude + 7
                Text(Copy.remainingLabel(reading, now: context.now)).font(context.font(15))
                    .foregroundStyle(palette.secondary)
                    .padding(.leading, ThemeContext.margin)
                    .offset(y: -max(resting, floating))
            }
        }
    }

    /// Water nobody has heard from lately stands still.
    private var waters: ThemeContext {
        var copy = context
        if state == .stale || state == .reset { copy.motion = .still }
        return copy
    }

    private func swell(at level: Double, in size: CGSize) -> Swell {
        Swell(amplitude: min(6, 1 + size.height * level / 100 * 0.08))
    }

    private func figureSize(_ size: CGSize) -> Double {
        let full = min(size.height * 0.933, size.width * 0.646)
        guard let shown = reading?.shownPercent else { return full * 0.5 }
        return shown > 99 ? full * 0.76 : full
    }
}

/// A mark every 10%, longer at the floor, the middle and the brim. Marks under
/// water are left out: there the lines tell the depth.
struct TankScale: Shape {
    let from: Double
    func path(in rect: CGRect) -> Path {
        var path = Path()
        for step in 0...10 where Double(step * 10) > from + 1 {
            let y = rect.maxY - rect.height * Double(step) / 10
            path.move(to: CGPoint(x: step % 5 == 0 ? rect.minX : rect.midX, y: y))
            path.addLine(to: CGPoint(x: rect.maxX, y: y))
        }
        return path
    }
}
