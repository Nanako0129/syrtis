import MobileCore
import SwiftUI

struct ContourHome: View {
    let model: HomeModel
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        FillColumn(total: context.size.height - context.insets.top - context.insets.bottom) {
            if let hero = model.actual {
                Button { context.actions.openCard(hero) } label: {
                    top.contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .zoomSource(hero, context)
            } else {
                top
            }
            if !model.others.isEmpty {
                OtherWindows(model.others, context, palette)
                    .padding(.horizontal, ThemeContext.margin).padding(.top, 34)
            }
            HomeFooter(model, context, palette)
                .padding(.horizontal, ThemeContext.margin).padding(.top, 14)
        }
        .padding(.top, context.insets.top).padding(.bottom, context.insets.bottom)
        .frame(width: context.size.width)
        .background(palette.background)
    }

    private var isAhead: Bool { model.hero?.projectedAt != nil }

    private var top: some View {
        VStack(alignment: .leading, spacing: 0) {
            HomeHeader(model, context, palette)
                .padding(.horizontal, ThemeContext.margin).padding(.top, 8)
            HomeIsland(hero: model.hero, context: context, palette: palette)
                .contentShape(Rectangle()).looksAhead(model.actual, now: model.clock, context)
                .frame(minHeight: min(context.size.height * 0.42, 420), maxHeight: .infinity)
            // A weekday beside the time makes the sentence longer than a line.
            ViewThatFits(in: .horizontal) {
                StatusLines(model, context, palette).lineLimit(1)
                StatusLines(model, context, palette, size: 20).lineLimit(1)
                StatusLines(model, context, palette).fixedSize(horizontal: false, vertical: true)
            }
            // An island has no direction of its own, so while it is held the
            // sentences make way for the time it runs along.
            .opacity(isAhead ? 0 : 1)
            .frame(maxWidth: .infinity, alignment: .leading)
            .overlay(alignment: .top) {
                if isAhead, let hero = model.actual {
                    TimeLine(hero: hero, clock: model.clock, at: model.now, context: context, palette: palette)
                        .transition(.opacity)
                }
            }
            .padding(.horizontal, ThemeContext.margin).padding(.top, 16)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// From now to the reset, with the moment being looked ahead to.
private struct TimeLine: View {
    let hero: WindowReading
    let clock: Date
    let at: Date
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        if let reset = hero.resetsAt, reset > clock {
            let whole = reset.timeIntervalSince(clock)
            let end = hero.runsOutAt.flatMap { $0 > clock && $0 < reset ? $0.timeIntervalSince(clock) / whole : nil }
            VStack(spacing: 7) {
                Tween(min(max(at.timeIntervalSince(clock) / whole, 0), 1)) { place in
                    Canvas { canvas, size in draw(canvas, size, place, end: end) }
                }
                .frame(height: 18)
                // The two ends stand under theirs, and the end of the quota
                // under its own where it has room.
                HStack(alignment: .top) {
                    Text(Copy.now).foregroundStyle(palette.ink)
                    Spacer()
                    if let runsOutAt = hero.runsOutAt, end != nil {
                        Text(Copy.headline(.runsOutEarly, hero, source: "", now: clock))
                            .foregroundStyle(palette.warn).id(runsOutAt)
                        Spacer().frame(width: 14)
                    }
                    Text(Copy.resetLine(hero, now: clock) ?? "").foregroundStyle(palette.ink)
                }
                .font(context.font(13)).monospacedDigit().lineLimit(1).minimumScaleFactor(0.7)
            }
            .accessibilityHidden(true)
        }
    }

    private func draw(_ canvas: GraphicsContext, _ size: CGSize, _ place: Double, end: Double?) {
        let (left, right, y) = (CGFloat(7), size.width - 7, size.height / 2)
        func x(_ share: Double) -> CGFloat { left + (right - left) * share }
        func line(_ from: Double, _ to: Double, _ color: Color, _ width: CGFloat) {
            guard to > from else { return }
            var path = Path()
            path.move(to: CGPoint(x: x(from), y: y))
            path.addLine(to: CGPoint(x: x(to), y: y))
            canvas.stroke(path, with: .color(color), lineWidth: width)
        }
        func dot(_ share: Double, _ radius: CGFloat) -> Path {
            Path(ellipseIn: CGRect(x: x(share) - radius, y: y - radius, width: 2 * radius, height: 2 * radius))
        }
        line(0, end ?? 1, palette.line.opacity(0.45), 1)
        if let end {
            line(end, 1, palette.warn, 1.5)
            canvas.fill(dot(end, 3), with: .color(palette.warn))
        }
        line(0, place, palette.line, 2)
        for share in [0.0, 1] {
            canvas.fill(dot(share, 3), with: .color(palette.background))
            canvas.stroke(dot(share, 3), with: .color(palette.ink), lineWidth: 1)
        }
        canvas.fill(dot(place, 7), with: .color(IslandInk.of(hero, context).shore))
    }
}

/// Stacks its views and gives the first one whatever height the rest leave, so
/// a short page fills the screen and a long one scrolls.
private struct FillColumn: Layout {
    let total: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? 390
        return CGSize(width: width, height: heights(width, subviews).reduce(0, +))
    }

    func placeSubviews(
        in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
    ) {
        var y = bounds.minY
        for (view, height) in zip(subviews, heights(bounds.width, subviews)) {
            view.place(
                at: CGPoint(x: bounds.minX, y: y),
                proposal: ProposedViewSize(width: bounds.width, height: height))
            y += height
        }
    }

    private func heights(_ width: CGFloat, _ subviews: Subviews) -> [CGFloat] {
        guard let first = subviews.first else { return [] }
        let rest = subviews.dropFirst().map {
            $0.sizeThatFits(ProposedViewSize(width: width, height: nil)).height
        }
        let left = max(0, total - rest.reduce(0, +))
        let filled = first.sizeThatFits(ProposedViewSize(width: width, height: left)).height
        return [max(left, filled)] + rest
    }
}

/// The island with its figure inside the peak, or beside it when the lit part
/// is too small to hold one.
struct HomeIsland: View {
    let hero: WindowReading?
    let context: ThemeContext
    let palette: ThemePalette

    private nonisolated static let labelSize: CGFloat = 13

    /// How the figure and its label sit in an island of some width.
    private struct Fit {
        let figureSize: CGFloat
        /// Below this share the lit part cannot hold the figure.
        let smallest: Double
        /// Room the figure needs relative to the design's, as an area.
        let crowding: Double

        init(width: CGFloat, isStale: Bool, isAhead: Bool, context: ThemeContext) {
            let scale = width / 452
            figureSize = min(context.scaled(60), 72 * scale)
            let height = figureSize * 0.84 + context.scaled(HomeIsland.labelSize) * 1.2
            crowding = max(1, pow(Double(height / (66 * scale)), 2))
            // "Left at 12:56" outgrows the figure below it in large type.
            smallest = (isAhead ? 27 : 15) * crowding * (isStale ? max(1, pow(context.typeScale, 2)) : 1)
        }
    }

    private func figure(_ size: CGFloat) -> Text {
        Text(hero.map(Copy.percent) ?? "—").font(.system(size: size, weight: .light))
            .tracking(-0.035 * size)
    }

    private func hole(_ fit: Fit, isLow: Bool) -> Double {
        if isLow { return 0.02 }
        // After a day the label names a date, which is wider than a clock.
        let isDated = hero.map { context.now.timeIntervalSince($0.readAt) >= 86_400 } ?? false
        let base = isDated ? 0.27 : hero?.shownPercent == 100 || hero?.projectedAt != nil ? 0.2 : hero?.isStale == true ? 0.16 : 0.13
        return base * fit.crowding
    }

    var body: some View {
        GeometryReader { proxy in
            let place = placement(proxy.size)
            let ink = IslandInk.of(hero, context)
            let fit = Fit(
                width: place.width, isStale: hero?.isStale == true, isAhead: hero?.projectedAt != nil, context: context)
            let isLow = hero?.shownPercent.map { Double($0) < fit.smallest } ?? false
            ZStack(alignment: .topLeading) {
                Island(
                    hero?.remaining, ink, placement: place, hole: hole(fit, isLow: isLow),
                    reveal: context.motion.reveal)
                if isLow, let hero, let left = hero.remaining {
                    Tween(left, context.motion.reveal) { left, reveal in
                        Leader(
                            fraction: left / 100, drawn: Motion.stagger(reveal, 1, of: 2, share: 0.4),
                            place: place, color: ink.shore, figure: figure(fit.figureSize),
                            top: 30 + context.scaled(Self.labelSize) * 1.2 + fit.figureSize * 0.62)
                    }
                    label(hero, fit, alignment: .leading)
                        .padding(.leading, ThemeContext.margin).padding(.top, 30)
                } else if let hero {
                    let at = place.point(IslandForm.centre)
                    let nudge = place.width / 452
                    label(hero, fit, alignment: .center).position(x: at.x - 6 * nudge, y: at.y - 9 * nudge)
                }
            }
        }
    }

    private func label(_ hero: WindowReading, _ fit: Fit, alignment: HorizontalAlignment) -> some View {
        VStack(alignment: alignment, spacing: 0) {
            Text(Copy.remainingLabel(hero, now: context.now)).font(context.font(Self.labelSize))
                .foregroundStyle(palette.secondary)
            figure(fit.figureSize).rolling(hero.remaining)
                .foregroundStyle(hero.isStale || hero.hasReset ? palette.secondary : palette.ink)
                .padding(.vertical, -0.08 * fit.figureSize)
        }
        .lineLimit(1).fixedSize()
    }

    /// The island bleeds off both sides, a little further left than right.
    private func placement(_ size: CGSize) -> IslandPlacement {
        let full = size.width * 452 / 390
        let width = min(full * 1.12, (size.height - 20) / IslandForm.aspect)
        return IslandPlacement(
            centre: CGPoint(x: size.width * 187 / 390, y: size.height / 2), width: width)
    }
}

/// A surveyor's line from the figure to the shore.
private struct Leader: View {
    let fraction: Double
    /// How much of the line is there, 0...1, starting at the figure.
    let drawn: Double
    let place: IslandPlacement
    let color: Color
    let figure: Text
    let top: CGFloat

    var body: some View {
        Canvas { context, size in
            let start = ThemeContext.margin + context.resolve(figure).measure(in: size).width + 18
            // The part of the shore that faces the figure.
            let end = place.ring(enclosing: fraction).samples
                .min { $0.x * 0.5 + $0.y * 0.87 < $1.x * 0.5 + $1.y * 0.87 }!
            let bend = max(start + 12, end.x - (end.y - top) * 0.62)
            context.stroke(
                Path { path in
                    path.move(to: CGPoint(x: start, y: top))
                    path.addLine(to: CGPoint(x: bend, y: top))
                    path.addLine(to: end)
                }.trimmedPath(from: 0, to: drawn), with: .color(color), lineWidth: 0.8)
            guard drawn > 0.9999 else { return }
            context.fill(
                Path(ellipseIn: CGRect(x: end.x - 2.6, y: end.y - 2.6, width: 5.2, height: 5.2)),
                with: .color(color))
        }
        .accessibilityHidden(true)
    }
}
