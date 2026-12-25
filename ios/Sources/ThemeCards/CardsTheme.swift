import MobileCore
import SwiftUI

/// A deck of cards standing behind one another: the edges that show are the
/// whole allowance, and the coloured ones are what is left of it.
@MainActor
public struct CardsTheme: MobileTheme {
    public nonisolated let id = ThemeID.cards
    public nonisolated var tabSymbol: String { "rectangle.stack" }
    public nonisolated init() {}

    public func palette(_ scheme: ColorScheme) -> ThemePalette { .cards(scheme) }

    public func home(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(CardsHome(model: model, context: context, palette: palette(context.scheme)))
    }
    public func detail(_ model: DetailModel, _ context: ThemeContext) -> AnyView {
        AnyView(CardsDetail(model: model, context: context, palette: palette(context.scheme)))
    }
    public func usage(_ model: UsageModel, _ context: ThemeContext) -> AnyView {
        AnyView(CardsUsage(model: model, context: context, palette: palette(context.scheme)))
    }
    public func widgetSmall(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(SmallWidget(model: model, look: WidgetLook(context)))
    }
    public func widgetMedium(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(MediumWidget(model: model, look: WidgetLook(context)))
    }
    public func liveActivity(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(ActivityBanner(model: model, look: WidgetLook(context)))
    }
    public func accessoryCircular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(CircularAccessory(reading: reading, look: WidgetLook(context)))
    }
    public func accessoryRectangular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(RectangularAccessory(reading: reading, look: WidgetLook(context)))
    }
    public func widgetBackground(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(palette(context.scheme).surface)
    }
    public func glyph(_ reading: WindowReading, size: CGSize, _ context: ThemeContext) -> AnyView {
        let look = WidgetLook(context)
        let edges = size.height * 0.62
        return AnyView(
            Deck(
                level: reading.remaining, edges: edges, step: edges > 40 ? 5 : edges > 20 ? 10 : 20,
                radius: min(size.width, size.height) * 0.16, inset: size.width * 0.1,
                style: look.deck(DeckTone(reading)))
                .frame(width: size.width, height: size.height))
    }
}
