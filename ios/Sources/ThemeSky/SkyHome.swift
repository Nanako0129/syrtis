import MobileCore
import SwiftUI

struct SkyHome: View {
    let model: HomeModel
    let context: ThemeContext
    let mood: SkyMood

    /// The horizon's place on a screen, as a share of its height.
    private static let horizon: CGFloat = 0.603
    private static let sunRadius: CGFloat = 25

    init(_ model: HomeModel, _ context: ThemeContext) {
        self.model = model
        mood = .mood(model.state, dark: context.isDark)
        self.context = context
    }

    private var statement: SkyStatement {
        SkyStatement(
            model.state, model.actual, shown: model.hero, source: model.sourceName, now: model.clock, size: 108, mood, context)
    }

    var body: some View {
        SkyPage(context: context, mood: mood, state: model.state, scene: scene) {
            hero.skySlot(.horizon)
            Spacer(minLength: 44)
            panel
        }
    }

    @ViewBuilder private var hero: some View {
        let text = VStack(alignment: .leading, spacing: 0) {
            HomeHeader(model, context, mood.palette).skySlot(.header)
            statement
                // Beside a figure the sun needs the right of the page.
                .padding(.trailing, statement.content.isShare ? 58 : 0)
                .padding(.top, 20).skySlot(.statement)
            Spacer(minLength: statement.content.isShare ? 120 : 200)
        }
        .padding(.horizontal, ThemeContext.margin).padding(.top, context.insets.top + 8)
        .frame(width: context.size.width, alignment: .topLeading)
        .frame(minHeight: context.size.height * Self.horizon, alignment: .top)
        .fixedSize(horizontal: false, vertical: true)
        if let hero = model.actual {
            Button { context.actions.openCard(hero) } label: {
                text.contentShape(Rectangle()).looksAhead(hero, now: model.clock, context)
            }
                .buttonStyle(.plain).zoomSource(hero, context).accessibilityElement(children: .ignore)
                .accessibilityLabel(spoken(hero)).accessibilityAddTraits(.isButton)
        } else {
            text
        }
    }

    private func spoken(_ hero: WindowReading) -> String {
        var parts = [
            Copy.title(hero), model.accountLabel,
            Copy.headline(model.state, hero, source: model.sourceName, now: model.clock),
        ]
        if hero.remaining != nil {
            parts.append("\(Copy.remainingLabel(hero, now: model.clock)) \(Copy.percent(hero))")
        }
        parts += [
            Copy.resetLine(hero, now: model.clock), Copy.waitingLine(model.state),
            Copy.updated(hero.readAt, now: model.clock),
        ]
        return parts.compactMap(\.self).joined(separator: ", ")
    }

    private var panel: some View {
        VStack(alignment: .leading, spacing: 0) {
            if !model.others.isEmpty {
                OtherWindows(model.others, context, mood.palette).padding(.top, 18).padding(.bottom, 13)
                mood.palette.hairline.frame(height: 0.5)
            }
            HomeFooter(model, context, mood.palette).padding(.vertical, context.prefersList ? 10 : 1)
        }
        .padding(.horizontal, 20).frame(maxWidth: .infinity, alignment: .leading)
        .skyGlass(context, dark: mood.isDark).padding(.horizontal, 20)
    }

    @ViewBuilder private func scene(
        _ size: CGSize, _ horizon: CGFloat, _ slots: [SkySlot: CGFloat]
    ) -> some View {
        let ceiling = slots[.statement] ?? 0
        let isShare = statement.content.isShare
        let top = isShare ? (slots[.header] ?? 0) + 14 : ceiling + 8
        if let hero = model.hero {
            let chart = SkyChart(
                style: .home, state: model.state, hero: hero, now: model.now, mood: mood, context: context,
                width: size.width, horizon: horizon, scale: horizon - top - Self.sunRadius, radius: Self.sunRadius)
            SkyScene(chart: chart) { chart, ctx in
                if !isShare { chart.figure(ctx, ceiling: ceiling, showsPercent: true, showsPace: false) }
            }
        } else {
            Canvas { ctx, size in
                SkyPaint.shine(ctx, size, mood, horizon: horizon, light: nil, reach: 1)
                SkyPaint.edge(ctx, size, mood, horizon: horizon)
            }
        }
    }
}
