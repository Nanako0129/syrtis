import MobileCore
import SwiftUI

struct ContourDetail: View {
    let model: DetailModel
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            DetailHeadline(model: model, context: context, palette: palette)
            IslandSteps(model: model, context: context, palette: palette)
                .contentShape(Rectangle()).looksAhead(model.actual, now: model.clock, context)
                .padding(.top, 54)
            DetailWindows(model, context, palette).padding(.top, 42)
            DetailControls(model, context, palette).padding(.top, 44)
            if model.actual.runsOutAt != nil, model.present == model.actual {
                Text(Copy.estimateNote).font(context.font(13)).foregroundStyle(palette.secondary)
                    .padding(.top, 26)
            }
        }
        // Text that may shrink to its width would otherwise also shrink to the
        // screen's height on a page a little too long.
        .fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, ThemeContext.margin)
        .padding(.top, context.insets.top + 14).padding(.bottom, context.insets.bottom + 8)
        .frame(width: context.size.width, alignment: .leading)
        .frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }
}

/// The two sentences, with the pace and the gap beside the second.
private struct DetailHeadline: View {
    let model: DetailModel
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            let countdown =
                model.state.isUrgent ? Copy.countdown(to: model.actual.runsOutAt, now: model.clock) : nil
            ViewThatFits(in: .horizontal) {
                ForEach([32, 28], id: \.self) { size in
                    HStack(alignment: .firstTextBaseline, spacing: 9) {
                        title(size)
                        note(countdown)
                    }
                    .lineLimit(1)
                }
                VStack(alignment: .leading, spacing: 4) {
                    ViewThatFits(in: .horizontal) {
                        title(32).lineLimit(1)
                        title(28).lineLimit(1)
                        title(32).lineLimit(2).minimumScaleFactor(0.7)
                    }
                    note(countdown)
                }
            }
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline, spacing: 9) {
                    resetText
                    Spacer(minLength: 12)
                    paceText
                }
                VStack(alignment: .leading, spacing: 4) {
                    resetText
                    paceText
                }
            }
            // Without a reset time the line above already says this.
            if model.state == .stale, Copy.resetLine(model.actual, now: model.clock) != nil {
                note(Copy.waitingLine(.stale)).padding(.top, 2)
            }
        }
        // Not combined: the explanations are buttons of their own.
        .accessibilityElement(children: .contain)
    }

    private func title(_ size: CGFloat) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 9) {
            if model.state.isUrgent {
                Image(systemName: "exclamationmark.triangle").font(context.font(21, .light))
                    .accessibilityHidden(true)
            }
            Text(Copy.headline(model.state, model.actual, source: model.sourceName, now: model.clock))
                .font(context.font(size, .light)).tracking(-0.3)
        }
        .foregroundStyle(palette.headline(model.state))
    }

    @ViewBuilder private var resetText: some View {
        if let line = Copy.resetLine(model.actual, now: model.clock) {
            let reset = Text(line).font(context.font(17)).foregroundStyle(palette.ink)
            let after = Group {
                if !model.state.isUrgent, let gap = Copy.gap(model.actual) {
                    TermText(gap, .gap, color: palette.secondary, context)
                } else {
                    note(Copy.countdown(to: model.actual.resetsAt, now: model.clock))
                }
            }
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline, spacing: 9) { reset; after }
                VStack(alignment: .leading, spacing: 4) { reset; after }
            }
            .lineLimit(1)
        } else {
            note(Copy.waitingLine(model.state))
        }
    }

    @ViewBuilder private var paceText: some View {
        if let pace = Copy.pace(model.actual) {
            let isBehind = model.state.warns && (model.actual.paceDelta ?? 0) <= -1
            TermText(
                pace, .pace, size: 15, color: isBehind ? palette.headline(model.state) : palette.secondary, context)
        }
    }

    @ViewBuilder private func note(_ text: String?) -> some View {
        if let text {
            Text(text).font(context.font(13)).foregroundStyle(palette.secondary)
        }
    }
}

/// The window as a row of islands: when it began, the reading, when it runs
/// out and when it resets. Equal steps, not a time scale; a moment that is
/// unknown or will not come is left out and the others spread to fill the row.
private struct IslandSteps: View {
    let model: DetailModel
    let context: ThemeContext
    let palette: ThemePalette

    private struct Step: Identifiable {
        enum Kind { case start, reading, runOut, reset, unknown }
        var id: Kind { kind }
        var kind: Kind
        var remaining: Double?
        var time: String
        /// The line from this step to the next one.
        var line = Line.solid
    }
    private enum Line { case solid, dotted, gap }

    /// Share of the reveal one island takes to light. The line reaches each
    /// island as it begins.
    private static let lighting = 0.45

    private var steps: [Step] {
        let (hero, now) = (model.hero, model.now)
        if hero.hasReset {
            return [Step(kind: .unknown, remaining: nil, time: Copy.remainingLabel(hero, now: now))]
        }
        var steps: [Step] = []
        if let start = hero.startsAt, start < hero.readAt {
            steps.append(Step(kind: .start, remaining: 100, time: Copy.moment(start, now: now)))
        }
        // "Now" would be wrong for an old reading, and for one the predicted
        // end has already overtaken.
        let isNow = !hero.isStale && !hero.isPastRunOut
        steps.append(
            Step(
                kind: .reading, remaining: hero.remaining,
                time: isNow
                    ? hero.projectedAt.map { Copy.moment($0, now: now) } ?? Copy.now
                    : Copy.moment(hero.readAt, now: now),
                line: model.state.isUrgent && hero.shownPercent == 0 ? .gap : .dotted))
        if let end = hero.runsOutAt, hero.resetsAt.map({ end < $0 }) ?? true {
            let step = Step(kind: .runOut, remaining: 0, time: Copy.moment(end, now: now), line: .gap)
            // Looking further ahead than the end puts the end behind.
            if let ahead = hero.projectedAt, ahead > end {
                steps.insert(step, at: steps.count - 1)
                steps[steps.count - 1].line = .gap
            } else {
                steps.append(step)
            }
        }
        if let reset = hero.resetsAt {
            steps.append(Step(kind: .reset, remaining: 100, time: Copy.moment(reset, now: now)))
        }
        return steps
    }

    var body: some View {
        let steps = steps
        let room = context.size.width - 2 * ThemeContext.margin
        let width = min(room * [1: 0.62, 2: 0.38, 3: 0.29][steps.count, default: 0.24], 230)
        let pitch = steps.count > 1 ? (room - width) / CGFloat(steps.count - 1) : 0
        let gap = pitch - width
        VStack(spacing: 14) {
            Tween(context.motion.reveal) { reveal in
                VStack(spacing: 14) {
                    HStack(spacing: gap) {
                        ForEach(Array(steps.enumerated()), id: \.element.id) { index, step in
                            Island(
                                step.remaining, ink(step), hole: steps.count == 1 ? 0.13 : 0.04,
                                reveal: Motion.stagger(reveal, index, of: steps.count, share: Self.lighting))
                                .frame(width: width, height: width * IslandForm.aspect)
                        }
                    }
                    .frame(maxWidth: .infinity)
                    if steps.count > 1 {
                        let reached = reveal / (1 - Self.lighting) * Double(steps.count - 1)
                        Canvas { context, size in
                            draw(&context, steps, reached, x: width / 2, pitch: pitch, y: size.height / 2)
                        }
                        .frame(height: 10)
                    }
                }
            }
            // After a reset there is no figure, and the sentence above says why.
            if steps.count > 1 {
                labels(steps, column: pitch).padding(.horizontal, (width - pitch) / 2)
            } else if !model.hero.hasReset {
                labels(steps, column: room)
            }
        }
    }

    /// Columns are a pitch wide, so each text centres on its island.
    private func labels(_ steps: [Step], column: CGFloat) -> some View {
        HStack(alignment: .top, spacing: 0) {
            ForEach(steps) { step in
                VStack(spacing: 1) {
                    Text(step.remaining.map { "\(Int($0.rounded()))%" } ?? "—")
                        .rolling(step.remaining)
                        .font(.system(size: min(context.scaled(20), 26)))
                        .foregroundStyle(step.kind == .reading && !model.hero.isStale ? palette.ink : palette.secondary)
                    // Large type puts "Sun" over "16:17"; a date without a
                    // space would break inside a word, so it shrinks.
                    Text(context.prefersList ? step.time.replacingOccurrences(of: "\u{A0}", with: " ") : step.time).font(context.font(13)).foregroundStyle(timeColor(step))
                        .lineLimit(context.prefersList && step.time.contains("\u{A0}") ? 2 : 1)
                        .multilineTextAlignment(.center)
                }
                .lineLimit(1).minimumScaleFactor(0.7)
                .padding(.horizontal, 3).frame(width: column)
                .accessibilityElement(children: .combine)
            }
        }
        .padding(.top, -4)
    }

    private func ink(_ step: Step) -> IslandInk {
        let ink = IslandInk.of(model.hero, context)
        return step.kind == .reading ? ink : (ink.isDashed ? ink : .fresh(context.scheme)).quiet
    }

    private func timeColor(_ step: Step) -> Color {
        switch step.kind {
        case .start, .unknown: palette.secondary
        case .reading, .reset: palette.ink
        case .runOut: palette.headline(model.state)
        }
    }

    /// `reached` counts the steps the line has passed so far.
    private func draw(
        _ context: inout GraphicsContext, _ steps: [Step], _ reached: Double, x first: CGFloat,
        pitch: CGFloat, y: CGFloat
    ) {
        let shore = IslandInk.of(model.hero, self.context).shore
        let calm = model.hero.isStale ? IslandInk.stale(self.context.scheme).lit : palette.line
        for (index, step) in steps.enumerated() {
            let x = first + CGFloat(index) * pitch
            let radius: CGFloat = step.kind == .reading ? 4 : 2.5
            let dot = Path(ellipseIn: CGRect(x: x - radius, y: y - radius, width: 2 * radius, height: 2 * radius))
            switch step.kind {
            case .reading: context.fill(dot, with: .color(shore))
            case .runOut: context.stroke(dot, with: .color(palette.headline(model.state)), lineWidth: 1)
            case .reset: context.stroke(dot, with: .color(palette.ink), lineWidth: 1)
            case .start, .unknown: context.stroke(dot, with: .color(calm), lineWidth: 1)
            }
            let drawn = min(1, reached - Double(index))
            guard index + 1 < steps.count, drawn > 0 else { continue }
            let line = Path { path in
                path.move(to: CGPoint(x: x + 11, y: y))
                path.addLine(to: CGPoint(x: x + 11 + (pitch - 22) * drawn, y: y))
            }
            switch step.line {
            case .solid: context.stroke(line, with: .color(calm), lineWidth: 1)
            case .dotted:
                context.stroke(
                    line, with: .color(calm),
                    style: StrokeStyle(lineWidth: 1.3, lineCap: .round, dash: [0.1, 5]))
            case .gap: context.stroke(line, with: .color(palette.headline(model.state)), lineWidth: 1.5)
            }
        }
    }
}
