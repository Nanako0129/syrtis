import MobileCore
import SwiftUI

struct TideDetail: View {
    let model: DetailModel
    let context: ThemeContext
    private var palette: ThemePalette {
        var palette = ThemePalette.tide(context.scheme)
        // Every graphic loses its colour with the reading.
        if model.state == .stale { palette.line = WaterTones.of(.stale, context).line }
        return palette
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            sentences.padding(.horizontal, ThemeContext.margin)
            graphic.contentShape(Rectangle()).looksAhead(model.present, now: model.clock, context)
                .padding(.top, 38)
            VStack(alignment: .leading, spacing: 14) {
                DetailWindows(model, context, palette)
                DetailControls(model, context, palette)
            }
            .padding(.horizontal, ThemeContext.margin).padding(.top, 20)
        }
        .padding(.top, context.insets.top + 14).padding(.bottom, context.insets.bottom)
        .frame(width: context.size.width).frame(minHeight: context.size.height, alignment: .top)
        .background(palette.background)
    }

    private var sentences: some View {
        let (gap, pace) = (Copy.gap(model.actual), Copy.pace(model.actual))
        return VStack(alignment: .leading, spacing: 5) {
            TideStatus(
                state: model.state, hero: model.actual, source: model.sourceName, now: model.clock,
                context: context, palette: palette)
            if gap != nil || pace != nil {
                HStack(spacing: 14) {
                    if let gap { TermText(gap, .gap, color: palette.secondary, context) }
                    if let pace { TermText(pace, .pace, color: palette.secondary, context) }
                }
                .minimumScaleFactor(0.7)
            }
        }
    }

    @ViewBuilder private var graphic: some View {
        if let chart = FallingTide(model) {
            DetailChart(tide: chart, model: model, context: context, palette: palette)
        } else {
            // No times to lay the water out over.
            HomeTank(reading: model.hero, state: model.state, context: context, palette: palette)
                .frame(height: 230)
        }
    }
}
