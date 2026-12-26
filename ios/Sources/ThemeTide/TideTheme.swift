import MobileCore
import SwiftUI

/// What is left is a depth of water.
@MainActor
public struct TideTheme: MobileTheme {
    public nonisolated let id = ThemeID.tide
    public nonisolated var tabSymbol: String { "drop.halffull" }
    public nonisolated init() {}

    public func palette(_ scheme: ColorScheme) -> ThemePalette { .tide(scheme) }

    public func home(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(TideHome(model: model, context: context))
    }
    public func detail(_ model: DetailModel, _ context: ThemeContext) -> AnyView {
        AnyView(TideDetail(model: model, context: context))
    }
    public func usage(_ model: UsageModel, _ context: ThemeContext) -> AnyView {
        AnyView(TideUsage(model: model, context: context))
    }

    public func widgetSmall(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(TideSmallWidget(model: model, context: context))
    }
    public func widgetMedium(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(TideMediumWidget(model: model, context: context))
    }
    public func liveActivity(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(TideWideWidget(model: model, context: context, isActivity: true))
    }
    public func accessoryCircular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(TideCircular(reading: reading, context: context))
    }
    public func accessoryRectangular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(TideRectangular(reading: reading, context: context))
    }
    public func widgetBackground(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(palette(context.scheme).surface)
    }

    public func glyph(_ reading: WindowReading, size: CGSize, _ context: ThemeContext) -> AnyView {
        AnyView(
            Vessel(
                reading: reading, tones: .of(vesselState(reading), context),
                edge: palette(context.scheme).hairline, radius: min(size.width, size.height) * 0.28,
                gap: size.height < 40 ? 20 : 12)
                .frame(width: size.width, height: size.height))
    }
}
