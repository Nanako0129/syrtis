import MobileCore
import SwiftUI

/// The large figure and the sentences around it. The figure is the moment
/// that matters next when there is one, and the share left otherwise.
struct SkyStatement: View {
    struct Line {
        var text: String
        var note: String?
        /// The note is the gap, which not every reader knows.
        var isGap = false
    }
    struct Content {
        var label: String?
        var isAlert = false
        var warns = false
        var big: String?
        /// The number behind `big`, for its digits to roll the right way.
        var value: Double?
        /// `big` is a share, not a time.
        var isShare = false
        /// `big` is a date, which is wider than any clock.
        var isDate = false
        var unit: String?
        var note: String?
        var title: String?
        var lines: [Line] = []
        var caption: String?
    }

    let content: Content
    let size: CGFloat
    let mood: SkyMood
    let context: ThemeContext

    init(
        _ state: QuotaState, _ hero: WindowReading?, shown: WindowReading?, source: String, now: Date,
        size: CGFloat, showsGap: Bool = false, _ mood: SkyMood, _ context: ThemeContext
    ) {
        var content = Self.content(state, hero, source: source, now: now, showsGap: showsGap)
        // A share follows the finger; the sentences stay with the present.
        if content.isShare, let shown, shown.projectedAt != nil {
            content.big = Copy.percent(shown)
            content.value = shown.remaining
            content.label = Copy.remainingLabel(shown, now: now)
            content.unit = nil
        }
        self.content = content
        self.size = size
        self.mood = mood
        self.context = context
    }

    /// The words of `sentence` on either side of `part`.
    static func split(_ sentence: String, around part: String) -> (before: String, after: String) {
        guard let range = sentence.range(of: part) else { return (sentence, "") }
        return (
            sentence[..<range.lowerBound].trimmingCharacters(in: .whitespaces),
            sentence[range.upperBound...].trimmingCharacters(in: .whitespaces)
        )
    }

    static func content(
        _ state: QuotaState, _ hero: WindowReading?, source: String, now: Date, showsGap: Bool
    ) -> Content {
        let headline = Copy.headline(state, hero, source: source, now: now)
        guard let hero, hero.remaining != nil else {
            return Content(title: headline, caption: Copy.waitingLine(state))
        }
        let reset = Copy.resetLine(hero, now: now)
        let untilReset = Copy.countdown(to: hero.resetsAt, now: now)
        var out = Content(isAlert: state.isUrgent, warns: state.warns)

        if state == .likelyEmpty {
            // The one time left to show is the reset's. As the large figure it
            // would read as the moment the quota ran out.
            out.title = headline
            if let reset { out.lines = [Line(text: reset, note: untilReset)] }
            return out
        }
        if state.warns, hero.shownPercent != 0, let end = hero.runsOutAt, end > now {
            // A weekday stays with the words before it, so the figure is as
            // wide on any day. A date beyond a week has no clock.
            let clock = Copy.clock(end)
            let figure = headline.contains(clock) ? clock : Copy.moment(end, now: now)
            let words = split(headline, around: figure)
            out.label = words.before
            out.big = figure
            out.value = end.timeIntervalSince1970
            out.isDate = figure != clock
            out.unit = words.after.isEmpty ? nil : words.after
            if state.isUrgent { out.note = Copy.countdown(to: end, now: now) }
            if let reset {
                let gap = showsGap ? Copy.gap(hero) : nil
                out.lines = [Line(text: reset, note: gap ?? (state.isUrgent ? untilReset : nil), isGap: gap != nil)]
            }
            return out
        }
        out.big = Copy.percent(hero)
        out.value = hero.remaining
        out.isShare = true
        if state.isUrgent {
            out.label = headline
            out.unit = Copy.left
        } else {
            out.label = Copy.remainingLabel(hero, now: now)
            // Without a pace the headline only repeats the figure.
            if state == .stale || hero.paceDelta != nil { out.lines.append(Line(text: headline)) }
        }
        if let reset { out.lines.append(Line(text: reset, note: untilReset)) }
        out.caption = Copy.waitingLine(state)
        return out
    }

    private var isLarge: Bool { size > 90 }
    private var figureSize: CGFloat { content.isDate ? size * 0.7 : size }
    private var figureHeight: CGFloat { context.scaled(figureSize) * 0.8 }

    var body: some View {
        let ink = mood.ink.color()
        VStack(alignment: .leading, spacing: isLarge ? 8 : 5) {
            if let title = content.title {
                // One line if a slightly smaller size allows it, then wrapped.
                ViewThatFits(in: .horizontal) {
                    heading(title, size * (content.isAlert ? 0.44 : 0.38)).lineLimit(1)
                    heading(title, size * 0.35).lineLimit(1)
                    heading(title, size * 0.38)
                }
                .foregroundStyle(content.warns ? mood.status.color() : ink)
            }
            if let label = content.label {
                HStack(spacing: 6) {
                    if content.isAlert {
                        Image(systemName: "exclamationmark.triangle.fill").font(context.font(14))
                            .accessibilityHidden(true)
                    }
                    Text(label)
                }
                .font(context.font(isLarge ? 17 : 15)).foregroundStyle(content.warns ? mood.status.color() : ink)
            }
            if let big = content.big {
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .firstTextBaseline, spacing: isLarge ? 11 : 9) {
                        figure(big)
                        unit
                    }
                    .fixedSize(horizontal: true, vertical: false).frame(height: figureHeight)
                    VStack(alignment: .leading, spacing: 6) {
                        figure(big).frame(height: figureHeight)
                        HStack(alignment: .firstTextBaseline, spacing: 8) { unit }
                    }
                }
                .padding(.vertical, isLarge ? 3 : 2)
            }
            VStack(alignment: .leading, spacing: 3) {
                ForEach(content.lines.indices, id: \.self) { index in
                    let line = content.lines[index]
                    ViewThatFits(in: .horizontal) {
                        HStack(alignment: .firstTextBaseline, spacing: 8) { row(line) }
                        VStack(alignment: .leading, spacing: 0) { row(line) }
                    }
                }
                if let caption = content.caption { note(caption) }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func heading(_ title: String, _ size: CGFloat) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            if content.isAlert {
                Image(systemName: "exclamationmark.triangle.fill").font(context.font(size * 0.48))
                    .accessibilityHidden(true)
            }
            Text(title).font(context.font(size, .light)).fixedSize(horizontal: false, vertical: true)
        }
    }

    private func figure(_ text: String) -> some View {
        Text(text).font(context.font(figureSize, .thin)).tracking(-0.045 * context.scaled(figureSize))
            .foregroundStyle(mood.ink.color()).lineLimit(1).minimumScaleFactor(0.6).rolling(content.value)
            // Its line box is taller than the frame around it, which would
            // otherwise count as a reason to shrink.
            .fixedSize(horizontal: false, vertical: true)
            // The side bearing of a figure this large reads as an indent.
            .padding(.leading, -0.05 * context.scaled(figureSize))
    }

    @ViewBuilder private var unit: some View {
        if let unit = content.unit {
            Text(unit).font(context.font(isLarge ? 20 : 17))
                .foregroundStyle(content.warns ? mood.status.color() : mood.ink.color())
        }
        if let text = content.note { note(text) }
    }

    @ViewBuilder private func row(_ line: Line) -> some View {
        Text(line.text).font(context.font(isLarge ? 20 : 16)).foregroundStyle(mood.ink.color())
        if let text = line.note {
            if line.isGap { TermText(text, .gap, color: mood.secondary.color(), context) } else { note(text) }
        }
    }

    private func note(_ text: String) -> some View {
        Text(text).font(context.font(13)).foregroundStyle(mood.secondary.color())
    }
}
