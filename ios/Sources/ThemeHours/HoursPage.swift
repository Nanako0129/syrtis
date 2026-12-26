import MobileCore
import SwiftUI

/// Stacks a page and gives whatever height is left to the one view marked
/// `.fillsPage()`. A stack cannot do this for a page that may also be taller
/// than the screen.
struct FillPage: Layout {
    var minHeight: CGFloat

    struct Fill: LayoutValueKey { static let defaultValue: ClosedRange<CGFloat>? = nil }

    private func heights(_ width: CGFloat, _ subviews: Subviews) -> [CGFloat] {
        let fixed = subviews.map { view in
            view[Fill.self] == nil ? view.sizeThatFits(ProposedViewSize(width: width, height: nil)).height : 0
        }
        let left = minHeight - fixed.reduce(0, +)
        return zip(subviews, fixed).map { view, height in view[Fill.self].map { min(max($0.lowerBound, left), $0.upperBound) } ?? height }
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? 390
        return CGSize(width: width, height: max(minHeight, heights(width, subviews).reduce(0, +)))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var y = bounds.minY
        for (view, height) in zip(subviews, heights(bounds.width, subviews)) {
            view.place(
                at: CGPoint(x: bounds.minX, y: y), proposal: ProposedViewSize(width: bounds.width, height: height))
            y += height
        }
    }
}

extension View {
    /// Takes the page's spare height, within `range`.
    func fillsPage(_ range: ClosedRange<CGFloat>) -> some View {
        layoutValue(key: FillPage.Fill.self, value: range)
    }

    func pageRow(top: CGFloat = 0) -> some View {
        frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, ThemeContext.margin).padding(.top, top)
    }
}

/// The two sentences, with their countdowns on the right.
struct HoursStatus: View {
    let state: QuotaState
    let hero: WindowReading?
    let source: String
    let now: Date
    /// On the detail screen, how the window stands against an even burn.
    var pace: String?
    let context: ThemeContext
    let palette: ThemePalette

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            ViewThatFits(in: .horizontal) {
                headline(34, isInline: true).lineLimit(1)
                headline(29, isInline: true).lineLimit(1)
                headline(26, isInline: true).lineLimit(1)
                headline(29, isInline: false)
            }
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    resetTime
                    Spacer(minLength: 4)
                    standing
                }
                .lineLimit(1)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(alignment: .firstTextBaseline, spacing: 8) { resetTime }.lineLimit(1)
                    standing
                }
                VStack(alignment: .leading, spacing: 2) {
                    resetTime
                    standing
                }
            }
            if state == .stale, Copy.resetLine(hero, now: now) != nil { note(Copy.waitingLine(state)) }
        }
        // With a pace there is an explanation, which is a button of its own.
        .accessibilityElement(children: pace == nil ? .combine : .contain)
    }

    @ViewBuilder private func headline(_ size: CGFloat, isInline: Bool) -> some View {
        let text = Text(Copy.headline(state, hero, source: source, now: now))
            .font(context.font(size, .light)).tracking(-0.5).foregroundStyle(palette.headline(state))
        let countdown = Copy.countdown(to: hero?.runsOutAt, now: now)
        if !state.isUrgent {
            text
        } else if isInline {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                text
                Spacer(minLength: 6)
                warning
                if let countdown { Text(countdown).font(context.font(13)).foregroundStyle(palette.critical) }
            }
        } else {
            VStack(alignment: .leading, spacing: 4) {
                text
                HStack(spacing: 6) {
                    warning
                    if let countdown {
                        Text(countdown).font(context.font(13)).foregroundStyle(palette.critical)
                    }
                }
            }
        }
    }

    private var isAhead: Bool { (hero?.paceDelta ?? 0) <= -1 }

    private var warning: some View {
        Image(systemName: "exclamationmark.triangle").font(context.font(13))
            .foregroundStyle(palette.critical).accessibilityHidden(true)
    }

    private var countdown: String? {
        state == .runsOutEarly ? nil : Copy.countdown(to: hero?.resetsAt, now: now)
    }

    @ViewBuilder private var resetTime: some View {
        if let line = Copy.resetLine(hero, now: now) {
            Text(line).font(context.font(17)).foregroundStyle(palette.ink)
            if pace != nil { note(countdown) }
        } else {
            note(Copy.waitingLine(state))
        }
    }

    /// The right of the second line: the pace, or the countdown without one.
    @ViewBuilder private var standing: some View {
        if let pace {
            TermText(
                pace, .pace, color: state.warns && isAhead ? palette.headline(state) : palette.secondary, context)
        } else {
            note(countdown)
        }
    }

    @ViewBuilder private func note(_ text: String?) -> some View {
        if let text { Text(text).font(context.font(13)).foregroundStyle(palette.secondary) }
    }
}
