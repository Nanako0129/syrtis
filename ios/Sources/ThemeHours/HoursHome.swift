import MobileCore
import SwiftUI

struct HoursHome: View {
    let model: HomeModel
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        FillPage(minHeight: context.size.height) {
            // Its own row: the header is empty, padding and all, when there are no windows.
            Color.clear.frame(height: context.insets.top + 9)
            HomeHeader(model, context, palette).pageRow()
            HoursStatus(
                state: model.state, hero: model.actual, source: model.sourceName, now: model.clock,
                context: context, palette: palette
            )
            .pageRow(top: model.hero == nil ? 0 : 18)
            HoursTimeline(model: model, context: context, palette: palette)
                .fillsPage(300 * min(context.typeScale, 1.2)...560)
            OtherWindows(model.others, context, palette).pageRow(top: 26)
            HomeFooter(model, context, palette).pageRow(top: context.prefersList ? 12 : 22)
                .padding(.bottom, context.insets.bottom)
        }
        .background(palette.background)
    }
}

/// The main window, and the other session beside it, on one time axis.
struct HoursTimeline: View {
    let model: HomeModel
    let context: ThemeContext
    let palette: ThemePalette

    private static let pitch: CGFloat = 6
    /// Room above the first line for half of the label beside it.
    private static let headroom: CGFloat = 10

    /// A session is the only other window short enough to share the axis.
    private var companion: WindowReading? {
        guard let hero = model.hero, hero.kind == .session, !context.prefersList else { return nil }
        let sessions = model.others.filter { $0.kind == .session }
        return sessions.first { $0.remaining != nil && !$0.isStale }
            ?? sessions.first { $0.remaining != nil } ?? sessions.first
    }

    /// Longer windows are labelled "Wed 00:20", which is wider than "17:54".
    private var gutter: CGFloat {
        (model.hero?.kind == .session ? 62 : 74) * max(1, context.typeScale)
    }

    var body: some View {
        if let hero = model.hero {
            let other = companion
            let left = ThemeContext.margin + gutter
            let inner = context.size.width - ThemeContext.margin - left
            // One column is centred on the page, not in what the labels leave.
            let single = max(150, min(inner, context.size.width - 2 * left))
            let width = other == nil ? single : (inner - 24) / 2
            HStack(spacing: 0) {
                Button { context.actions.openCard(hero) } label: {
                    Color.clear.contentShape(Rectangle())
                        .looksAhead(model.actual, now: model.clock, context, by: .down(share: 0.5))
                }
                .accessibilityLabel(label(hero))
                .frame(width: other == nil ? nil : left + width + 12)
                if let other {
                    Button { context.actions.openCard(other) } label: {
                        Color.clear.contentShape(Rectangle())
                    }
                    // No zoom source: its row further down is already the one for this window.
                    .accessibilityLabel(label(other))
                }
            }
            .buttonStyle(.plain)
            .background(alignment: .top) {
                VStack(spacing: 6) {
                    HStack(alignment: .lastTextBaseline, spacing: 24) {
                        figure(
                            hero, 44, Copy.remainingLabel(hero, now: model.clock),
                            model.state.isUrgent ? palette.critical : model.state == .stale ? palette.secondary : palette.ink
                        )
                        .frame(width: width)
                        // The button is clear; the zoom needs something to show.
                        .zoomSource(hero, context)
                        if let other {
                            figure(other, 24, caption(other, beside: hero), palette.secondary).frame(width: width)
                        }
                    }
                    .padding(.leading, left).frame(maxWidth: .infinity, alignment: .leading)
                    lines(model.actual ?? hero, other, left: left, width: width)
                }
                .padding(.top, 14)
                .accessibilityHidden(true)
            }
        } else {
            FadingLines(color: HoursInk(context).fresh, width: context.size.width - 172).padding(.top, 40)
        }
    }

    private func label(_ reading: WindowReading) -> String {
        "\(Copy.title(reading)), \(Copy.percent(reading)) \(Copy.remainingLabel(reading, now: model.clock))"
    }

    private func caption(_ other: WindowReading, beside hero: WindowReading) -> String {
        // Of the same login, the account says nothing that tells the two apart.
        other.provider == hero.provider && other.cardID != hero.cardID ? other.account ?? Copy.title(other) : Copy.title(other)
    }

    private func figure(_ reading: WindowReading, _ size: CGFloat, _ caption: String, _ color: Color) -> some View {
        VStack(spacing: 0) {
            Text(Copy.percent(reading)).font(context.font(size, .light)).tracking(size > 30 ? -1.6 : -0.5)
                .rolling(reading.remaining).foregroundStyle(color)
            Text(caption).font(context.font(12)).foregroundStyle(palette.secondary)
        }
        .lineLimit(1).minimumScaleFactor(0.8)
    }

    private func lines(_ hero: WindowReading, _ other: WindowReading?, left: CGFloat, width: CGFloat) -> some View {
        Tween(
            AnimatablePair(context.motion.reveal, AnimatablePair(hero.remaining ?? 0, other?.remaining ?? 0))
        ) { shown in
            canvas(
                hero, other, left: left, width: width, reveal: shown.first, heroLeft: shown.second.first,
                otherLeft: shown.second.second)
        }
    }

    private func canvas(
        _ hero: WindowReading, _ other: WindowReading?, left: CGFloat, width: CGFloat, reveal: Double,
        heroLeft: Double, otherLeft: Double
    ) -> some View {
        Canvas { canvas, size in
            let ink = HoursInk(context)
            let bottom = size.height - 1
            let span = Span(
                from: model.clock, [hero] + [other].compactMap(\.self), now: model.clock,
                tail: Double(Self.pitch * 5 / (bottom - Self.headroom)))
            var main = Strand(
                flow: Flow(hero, now: model.clock, remaining: heroLeft), span: span, ink: ink,
                isUrgent: model.state.isUrgent, from: Self.headroom, to: bottom, center: left + width / 2,
                full: width, pitch: Self.pitch, reveal: reveal)
            main.draw(canvas)
            // The line at the moment looked ahead to would run through it.
            if model.hero?.projectedAt == nil, let gap = main.gap, let text = main.gapText, gap.upperBound - gap.lowerBound >= 19 * context.typeScale {
                canvas.draw(
                    Text(text).font(context.font(12))
                        .foregroundStyle(model.state.isUrgent ? palette.secondary : palette.warn),
                    at: CGPoint(x: main.center, y: (gap.lowerBound + gap.upperBound) / 2))
            }
            let mainStrand = main
            if model.hero?.projectedAt != nil { main.drawCursor(canvas, at: model.now, palette.ink) }
            if let other {
                main.flow = Flow(other, now: model.clock, remaining: otherLeft)
                main.isQuiet = true
                main.isUrgent = false
                main.center += width + 24
                main.draw(canvas)
            }
            for item in axis(mainStrand, limit: bottom) {
                canvas.draw(
                    Text(item.text).font(context.font(12)).monospacedDigit().foregroundStyle(item.color),
                    at: CGPoint(x: ThemeContext.margin, y: item.place), anchor: .leading)
            }
        }
    }

    private func axis(_ strand: Strand, limit: CGFloat) -> [AxisLabel] {
        let flow = strand.flow
        var named = [AxisLabel(text: Copy.now, place: strand.from, color: palette.ink)]
        if let end = flow.runsOutAt, end > model.clock {
            named.append(
                AxisLabel(
                    text: Copy.moment(end, now: model.clock), place: strand.position(end),
                    color: palette.headline(model.state)))
        }
        if let reset = flow.resetsAt, reset > model.clock {
            named.append(
                AxisLabel(
                    text: Copy.moment(reset, now: model.clock), place: strand.position(reset), color: palette.ink))
        }
        let perPoint = strand.span.length / Double(strand.to - strand.from)
        let ticks = Ticks.dates(strand.span, minimum: perPoint * 54 * context.typeScale).map {
            AxisLabel(text: Ticks.label($0, strand.span), place: strand.position($0), color: palette.secondary)
        }
        return AxisLabel.arrange(named, ticks: ticks, distance: 16 * context.typeScale, limit: limit)
    }
}
