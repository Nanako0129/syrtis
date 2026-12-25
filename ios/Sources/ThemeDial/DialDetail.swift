import MobileCore
import SwiftUI

struct DialDetail: View {
    let model: DetailModel
    let context: ThemeContext
    private var palette: ThemePalette { .dial(context) }
    /// Leaves room beside the ring for "Now" and a date.
    private var radius: CGFloat { min((context.size.width - 110) / 2, 170) }
    private var timeSize: CGFloat { 13 * min(context.typeScale, 1.2) }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 5) {
                StatusLines(
                    state: model.state, hero: model.actual, source: model.sourceName, now: model.clock, context,
                    palette, size: model.state.isUrgent ? 24 : 28, weight: .light)
                pace
            }
            .padding(.horizontal, ThemeContext.margin)
            Spacer(minLength: 8)
            DialFace(
                plan: DialPlan(model.hero, now: model.now),
                ink: DialInk(context, urgent: model.state.isUrgent, stale: model.state == .stale), radius: radius,
                handFrom: model.hero.remaining == nil ? 0.8 : 0.7, scale: model.hero.remaining,
                times: timeSize, timeInk: palette)
                .moving(context.motion)
                .overlay { DialReadout(reading: model.hero, radius: radius * 0.84, context: context) }
                .frame(width: context.size.width, height: 2 * (radius + 13 + timeSize * 1.2))
                .contentShape(Rectangle()).looksAhead(
                    model.present, now: model.clock, context,
                    by: .turn(degrees: DialPlan.turn(model.present, now: model.clock)))
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(DialReadout.spoken(model.hero, now: model.now))
            Spacer(minLength: 8)
            VStack(alignment: .leading, spacing: 6) {
                DetailWindows(model, context, palette, showsMeter: false)
                DetailControls(model, context, palette)
            }
            .padding(.horizontal, ThemeContext.margin)
        }
        .padding(.top, context.insets.top + 8).padding(.bottom, context.insets.bottom)
        .frame(width: context.size.width, alignment: .leading)
        .frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }

    @ViewBuilder private var pace: some View {
        let ahead = (model.actual.paceDelta ?? 0) <= -1
        let words = Group {
            if let gap = Copy.gap(model.actual) { TermText(gap, .gap, size: 15, color: palette.secondary, context) }
            if let pace = Copy.pace(model.actual) {
                TermText(pace, .pace, size: 15, color: ahead ? palette.warn : palette.secondary, context)
            }
        }
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 14) { words }
            VStack(alignment: .leading, spacing: 4) { words }
        }
    }
}
