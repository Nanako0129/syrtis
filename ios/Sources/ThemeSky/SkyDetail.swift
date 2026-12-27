import MobileCore
import SwiftUI

struct SkyDetail: View {
    let model: DetailModel
    let context: ThemeContext
    let mood: SkyMood

    private static let sunRadius: CGFloat = 14

    init(_ model: DetailModel, _ context: ThemeContext) {
        self.model = model
        mood = .mood(model.state, dark: context.isDark)
        self.context = context
    }

    private var statement: SkyStatement {
        SkyStatement(
            model.state, model.actual, shown: model.hero, source: model.sourceName, now: model.clock, size: 72, showsGap: true, mood,
            context)
    }

    var body: some View {
        SkyPage(context: context, mood: mood, state: model.state, scene: scene) {
            VStack(alignment: .leading, spacing: 0) {
                VStack(alignment: .leading, spacing: 6) {
                    statement.accessibilityElement(children: .contain)
                    if model.state != .likelyEmpty, let pace = Copy.pace(model.actual) {
                        let isAhead = model.state.warns && (model.actual.paceDelta ?? 0) <= -1
                        TermText(pace, .pace, color: (isAhead ? mood.status : mood.secondary).color(), context)
                    }
                }
                .skySlot(.statement)
                Spacer(minLength: 184)
                    .accessibilityElement(children: .ignore).accessibilityLabel(spoken)
            }
            .padding(.horizontal, ThemeContext.margin).padding(.top, context.insets.top + 14)
            .frame(width: context.size.width, alignment: .topLeading)
            .frame(minHeight: context.size.height * 0.533, alignment: .top)
            .fixedSize(horizontal: false, vertical: true)
            .contentShape(Rectangle()).looksAhead(model.present, now: model.clock, context)
            .skySlot(.horizon)

            Spacer().frame(height: 30 + context.scaled(22))
            VStack(spacing: 16) {
                if !model.others.isEmpty {
                    DetailWindows(model, context, mood.palette).padding(.top, 4).padding(.bottom, 12)
                        .padding(.horizontal, 20).skyGlass(context, dark: mood.isDark)
                }
                DetailControls(model, context, mood.palette).padding(.vertical, 8)
                    .padding(.horizontal, 20).skyGlass(context, dark: mood.isDark)
            }
            .padding(.horizontal, 20)
        }
    }

    private var spoken: String {
        ["\(Copy.remainingLabel(model.hero, now: model.clock)) \(Copy.percent(model.hero))", Copy.pace(model.hero)]
            .compactMap(\.self).joined(separator: ", ")
    }

    private func scene(_ size: CGSize, _ horizon: CGFloat, _ slots: [SkySlot: CGFloat]) -> some View {
        let ceiling = slots[.statement] ?? 0
        let chart = SkyChart(
            style: .detail, state: model.state, hero: model.hero, now: model.now, mood: mood, context: context,
            width: size.width, horizon: horizon, scale: horizon - ceiling - Self.sunRadius - 14,
            radius: Self.sunRadius)
        return SkyScene(chart: chart, reach: 0.8) { chart, ctx in
            chart.figure(ctx, ceiling: ceiling, showsPercent: !statement.content.isShare, showsPace: false)
        }
    }
}
