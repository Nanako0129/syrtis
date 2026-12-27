import MobileCore
import SwiftUI

struct DialHome: View {
    let model: HomeModel
    let context: ThemeContext
    private var palette: ThemePalette { .dial(context) }
    /// The ring touches the text margins on both sides.
    private var radius: CGFloat { min(context.size.width - 2 * ThemeContext.margin, 420) / 2 }

    /// Height beyond the 390 by 844 screen the page is drawn for, less what a
    /// wider ring already takes.
    private var spare: CGFloat { max(0, context.size.height - 844 - (2 * radius - 342)) }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HomeHeader(model, context, palette).padding(.horizontal, ThemeContext.margin)
            // The dial keeps its place in every state, unless there is so
            // little below it that the page needs balancing.
            if model.others.isEmpty { Spacer(minLength: 14) } else { Spacer().frame(height: 20 + spare * 0.35) }
            dial
            StatusLines(model, context, palette).padding(.top, 24 + spare * 0.15).padding(.horizontal, ThemeContext.margin)
            Spacer(minLength: 22)
            if !model.others.isEmpty {
                OtherWindows(model.others, context, palette).padding(.horizontal, ThemeContext.margin)
                    .padding(.bottom, 14)
            }
            HomeFooter(model, context, palette).padding(.horizontal, ThemeContext.margin)
        }
        .padding(.top, context.insets.top + 4).padding(.bottom, context.insets.bottom)
        .frame(width: context.size.width, alignment: .leading)
        .frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }

    @ViewBuilder private var dial: some View {
        let face = DialFace(
            plan: DialPlan(model.hero, now: model.now), ink: DialInk(context, urgent: model.state.isUrgent),
            radius: radius, numerals: 15
        ).moving(context.motion)
        if let hero = model.hero {
            // Its identity and its words are those of the reading.
            let actual = model.actual ?? hero
            Button { context.actions.openCard(actual) } label: {
                face.overlay { DialReadout(reading: hero, radius: radius, context: context) }
                    .frame(width: context.size.width, height: 2 * radius + 16)
                    .contentShape(Circle()).looksAhead(
                        actual, now: model.clock, context,
                        by: .turn(degrees: DialPlan.turn(actual, now: model.clock)))
            }
            .buttonStyle(.plain)
            .zoomSource(hero, context)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(DialReadout.spoken(hero, now: model.clock))
            .accessibilityAddTraits(.isButton)
        } else {
            face.frame(width: context.size.width, height: 2 * radius + 16)
        }
    }
}

/// "Left 48%" in the middle of a dial, sized to the ring rather than to the
/// reader's text size, which would push it into the hand.
struct DialReadout: View {
    let reading: WindowReading
    let radius: CGFloat
    let context: ThemeContext

    var body: some View {
        let palette = ThemePalette.dial(context)
        let size = radius * 0.63
        Text.dialFigure(reading, size: size, weight: .thin, sign: palette.secondary)
            .foregroundStyle(reading.figure(palette))
            .rolling(reading.remaining)
            .lineLimit(1).fixedSize()
            .overlay(alignment: .top) {
                Text(Copy.remainingLabel(reading, now: context.now)).font(.system(size: 15 * min(context.typeScale, 1.3)))
                    .foregroundStyle(palette.secondary).lineLimit(1).fixedSize()
                    .offset(y: -size * 0.12 - 8 * (min(context.typeScale, 1.3) - 1))
            }
    }

    static func spoken(_ reading: WindowReading, now: Date) -> String {
        [Copy.title(reading), "\(Copy.percent(reading)) \(Copy.remainingLabel(reading, now: now))"].joined(separator: ", ")
    }
}
