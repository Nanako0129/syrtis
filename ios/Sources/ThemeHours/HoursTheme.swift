import MobileCore
import SwiftUI

/// Time drawn as evenly spaced lines. Each line is one short stretch of time,
/// and its length is the share of the quota left at that moment.
@MainActor
public struct HoursTheme: MobileTheme {
    public nonisolated let id = ThemeID.hours
    public nonisolated var tabSymbol: String { "line.3.horizontal.decrease" }
    public nonisolated init() {}

    public func palette(_ scheme: ColorScheme) -> ThemePalette { .hours(scheme) }

    public func home(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(HoursHome(model: model, context: context, palette: .hours(context.scheme)))
    }
    public func detail(_ model: DetailModel, _ context: ThemeContext) -> AnyView {
        AnyView(HoursDetail(model: model, context: context, palette: .hours(context.scheme)))
    }
    public func usage(_ model: UsageModel, _ context: ThemeContext) -> AnyView {
        AnyView(HoursUsage(model: model, context: context, palette: .hours(context.scheme)))
    }
    public func widgetSmall(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(HoursSmallWidget(model: model, context: context))
    }
    public func widgetMedium(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(HoursMediumWidget(model: model, context: context))
    }
    public func accessoryCircular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(HoursCircularAccessory(reading: reading, context: context))
    }
    public func accessoryRectangular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(HoursRectangularAccessory(reading: reading, context: context))
    }
    public func liveActivity(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(HoursBanner(model: model, context: context, isActivity: true).padding(.horizontal, 20).padding(.vertical, 14))
    }
    public func widgetBackground(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(ThemePalette.hours(context.scheme).surface)
    }
    public func glyph(_ reading: WindowReading, size: CGSize, _ context: ThemeContext) -> AnyView {
        AnyView(
            LevelGlyph(reading: reading, ink: HoursInk(context)).frame(width: size.width, height: size.height))
    }
}

extension ThemePalette {
    static func hours(_ scheme: ColorScheme) -> ThemePalette {
        scheme == .dark
            ? ThemePalette(
                background: Color(hex: 0x0C1210), ink: Color(hex: 0xEEF4F1),
                secondary: Color(hex: 0x93A39C), accent: Color(hex: 0x7FDDBC),
                line: Color(hex: 0x7FDDBC), dim: Color(hex: 0x46554E), warn: Color(hex: 0xFFA65C),
                critical: Color(hex: 0xFF7D6B), hairline: Color(hex: 0x24302B),
                surface: Color(hex: 0x141C19), switchOn: Color(hex: 0x3F9E7E),
                switchOff: Color(hex: 0x2F3B36))
            : ThemePalette(
                background: Color(hex: 0xF7F9F8), ink: Color(hex: 0x10201A),
                secondary: Color(hex: 0x5D6B65), accent: Color(hex: 0x0A6B4E),
                line: Color(hex: 0x3DB48E), dim: Color(hex: 0xBCC8C3), warn: Color(hex: 0xA84C0A),
                critical: Color(hex: 0xC42B1C), hairline: Color(hex: 0xDFE6E3), surface: .white,
                switchOn: Color(hex: 0x2F9A78), switchOff: Color(hex: 0xD5DDD9))
    }
}

/// The colours of the lines, by what a line stands for.
struct HoursInk {
    var ink: Color
    var secondary: Color
    /// Still to be used, for the main window and for one beside it.
    var ahead: Color
    var aheadQuiet: Color
    var past: Color
    /// The last figure known, with no prediction behind it.
    var held: Color
    /// The period after a reset.
    var fresh: Color
    var freshQuiet: Color
    var warnText: Color
    var warnRule: Color
    var criticalText: Color
    var criticalRule: Color
    var hairline: Color

    init(_ context: ThemeContext) {
        if context.rendering == .tintedWidget {
            // Only opacity survives, so depth carries what hue does elsewhere.
            ink = .primary
            secondary = .primary.opacity(0.72)
            ahead = .primary
            aheadQuiet = .primary.opacity(0.7)
            past = .primary.opacity(0.34)
            held = .primary.opacity(0.5)
            fresh = .primary.opacity(0.4)
            freshQuiet = .primary.opacity(0.3)
            warnText = .primary
            warnRule = .primary
            criticalText = .primary
            criticalRule = .primary
            hairline = .primary.opacity(0.2)
            return
        }
        let p = ThemePalette.hours(context.scheme)
        ink = p.ink
        secondary = p.secondary
        ahead = p.line
        aheadQuiet = context.isDark ? Color(hex: 0x4A8672) : Color(hex: 0xA3D8C5)
        past = p.dim
        held = context.isDark ? Color(hex: 0x6E7F78) : Color(hex: 0x9FADA7)
        fresh = context.isDark ? Color(hex: 0x3F7461) : Color(hex: 0xB4E0D0)
        freshQuiet = context.isDark ? Color(hex: 0x2A4D41) : Color(hex: 0xD3ECE3)
        warnText = p.warn
        warnRule = Color(hex: 0xE8914A)
        criticalText = p.critical
        criticalRule = context.isDark ? Color(hex: 0xF0604C) : Color(hex: 0xDC4A38)
        hairline = p.hairline
    }

    func headline(_ state: QuotaState) -> Color {
        if state.isUrgent { return criticalText }
        return state == .runsOutEarly ? warnText : ink
    }
}
