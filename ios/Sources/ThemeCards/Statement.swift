import MobileCore
import SwiftUI

/// The two sentences at the first size that keeps each on its line. When none
/// does, the countdowns drop below, or both halves of a line would wrap side
/// by side.
struct Statement: View {
    let state: QuotaState
    let hero: WindowReading?
    let source: String
    let now: Date
    let context: ThemeContext
    let palette: ThemePalette
    /// Largest first.
    let sizes: [CGFloat]
    var weight: Font.Weight = .regular

    var body: some View {
        ViewThatFits(in: .horizontal) {
            ForEach(usable, id: \.self) { size in
                StatusLines(
                    state: state, hero: hero, source: source, now: now, context, palette, size: size,
                    weight: weight)
            }
            stacked
        }
    }

    /// Below 21 points text grows without a limit, so with large type a
    /// smaller step would come out bigger than the one before it.
    private var usable: [CGFloat] { context.prefersList ? sizes.filter { $0 > 20 } : sizes }

    private var stacked: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                if state.isUrgent {
                    Image(systemName: "exclamationmark.triangle").font(context.font(15))
                        .foregroundStyle(palette.critical).accessibilityHidden(true)
                }
                Text(Copy.headline(state, hero, source: source, now: now))
                    .font(context.font(21, weight)).foregroundStyle(palette.headline(state))
            }
            if state.isUrgent { note(Copy.countdown(to: hero?.runsOutAt, now: now)) }
            if let line = Copy.resetLine(hero, now: now) {
                Text(line).font(context.font(17)).foregroundStyle(palette.ink)
                if state != .runsOutEarly { note(Copy.countdown(to: hero?.resetsAt, now: now)) }
            }
            note(Copy.waitingLine(state))
        }
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder private func note(_ text: String?) -> some View {
        if let text { Text(text).font(context.font(13)).foregroundStyle(palette.secondary) }
    }
}
