import MobileCore
import SwiftUI

/// The background is the state: the sun stands as high as the quota that is
/// left, and the time of day says whether it will last.
@MainActor
public struct SkyTheme: MobileTheme {
    public nonisolated let id = ThemeID.sky
    public nonisolated var tabSymbol: String { "sun.horizon" }
    public nonisolated init() {}

    /// For screens with no sky of their own, and the bars over every screen.
    public func palette(_ scheme: ColorScheme) -> ThemePalette {
        scheme == .dark
            ? ThemePalette(
                background: Color(hex: 0x0B1722), ink: Color(hex: 0xF1F4F2), secondary: Color(hex: 0xB4C2C8),
                accent: Color(hex: 0xFFD2A6), line: Color(hex: 0xFFD3A2), dim: Color(hex: 0x5B7482),
                warn: Color(hex: 0xFFBE85), critical: Color(hex: 0xFFAA8C), hairline: .white.opacity(0.12),
                surface: Color(hex: 0x142936), switchOn: Color(hex: 0x4E9C95), switchOff: Color(hex: 0x33475A))
            : ThemePalette(
                background: Color(hex: 0xDCE8E8), ink: Color(hex: 0x16303B), secondary: Color(hex: 0x213540),
                accent: Color(hex: 0x17505E), line: Color(hex: 0xC97F4A), dim: Color(hex: 0x93A9B2),
                warn: Color(hex: 0x84360A), critical: Color(hex: 0x9A2411),
                hairline: Color(hex: 0x16303B, opacity: 0.13), surface: Color(hex: 0xEFF5F4),
                switchOn: Color(hex: 0x3B8780), switchOff: Color(hex: 0xB9C9CC))
    }

    public func home(_ model: HomeModel, _ context: ThemeContext) -> AnyView { AnyView(SkyHome(model, context)) }
    public func detail(_ model: DetailModel, _ context: ThemeContext) -> AnyView { AnyView(SkyDetail(model, context)) }
    public func usage(_ model: UsageModel, _ context: ThemeContext) -> AnyView { AnyView(SkyUsage(model, context)) }

    public func widgetSmall(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(SkyWidgetSmall(model: model, context: context))
    }
    public func widgetMedium(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(SkyWidgetMedium(model: model, context: context))
    }
    public func accessoryCircular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(SkyAccessoryCircular(reading: reading, context: context))
    }
    public func accessoryRectangular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(SkyAccessoryRectangular(reading: reading, context: context))
    }
    public func liveActivity(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(SkyLiveActivity(model: model, context: context))
    }
    public func widgetBackground(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(SkyWidgetBackground(model: model, context: context))
    }
    public func glyph(_ reading: WindowReading, size: CGSize, _ context: ThemeContext) -> AnyView {
        AnyView(SkyGlyph(reading: reading, size: size, context: context))
    }
}
