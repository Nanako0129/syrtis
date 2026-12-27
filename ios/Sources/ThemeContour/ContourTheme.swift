import MobileCore
import SwiftUI

/// Contour lines on one sandbar: the rings that are lit enclose what is left.
@MainActor
public struct ContourTheme: MobileTheme {
    public nonisolated let id = ThemeID.contour
    public nonisolated var tabSymbol: String { "circle.circle" }
    public nonisolated init() {}

    public func palette(_ scheme: ColorScheme) -> ThemePalette { .contour(scheme) }

    public func home(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(ContourHome(model: model, context: context, palette: palette(context.scheme)))
    }
    public func detail(_ model: DetailModel, _ context: ThemeContext) -> AnyView {
        AnyView(ContourDetail(model: model, context: context, palette: palette(context.scheme)))
    }
    public func usage(_ model: UsageModel, _ context: ThemeContext) -> AnyView {
        AnyView(ContourUsage(model: model, context: context, palette: palette(context.scheme)))
    }
    public func widgetSmall(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(ContourSmallWidget(model: model, context: context))
    }
    public func widgetMedium(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(ContourMediumWidget(model: model, context: context))
    }
    public func accessoryCircular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(ContourCircularAccessory(reading: reading, context: context))
    }
    public func accessoryRectangular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(ContourRectangularAccessory(reading: reading, context: context))
    }
    public func liveActivity(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(ContourLiveActivity(model: model, context: context))
    }
    public func widgetBackground(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(palette(context.scheme).surface)
    }
    public func glyph(_ reading: WindowReading, size: CGSize, _ context: ThemeContext) -> AnyView {
        AnyView(
            Island(reading.remaining, .of(reading, context)).frame(width: size.width, height: size.height))
    }
}
