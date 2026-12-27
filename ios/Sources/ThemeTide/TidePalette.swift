import MobileCore
import SwiftUI

extension ThemePalette {
    static func tide(_ scheme: ColorScheme) -> ThemePalette {
        scheme == .dark
            ? ThemePalette(
                background: Color(hex: 0x071B19), ink: Color(hex: 0xEAF6F3),
                secondary: Color(hex: 0x93B3AD), accent: Color(hex: 0xA9E9DC),
                line: Color(hex: 0x5CC9B8), dim: Color(hex: 0x5F7F79), warn: Color(hex: 0xFFB54A),
                critical: Color(hex: 0xFF7F6B), hairline: Color(hex: 0xEAF6F3, opacity: 0.13),
                surface: Color(hex: 0x0D2623), switchOn: Color(hex: 0x2F9B8B),
                switchOff: Color(hex: 0xEAF6F3, opacity: 0.16))
            : ThemePalette(
                background: Color(hex: 0xFBFEFD), ink: Color(hex: 0x0B332E),
                secondary: Color(hex: 0x52706B), accent: Color(hex: 0x0F5A50),
                line: Color(hex: 0x2C9F8F), dim: Color(hex: 0x9DB5B0), warn: Color(hex: 0x9A4700),
                critical: Color(hex: 0xC0341D), hairline: Color(hex: 0x0B332E, opacity: 0.12),
                surface: .white, switchOn: Color(hex: 0x2F9B8B), switchOff: Color(hex: 0xD3DEDB))
    }

    /// A tinted widget keeps only opacity, so every colour becomes white and
    /// the levels carry the difference.
    static let tideTinted = ThemePalette(
        background: .clear, ink: .white, secondary: .white.opacity(0.78), accent: .white, line: .white,
        dim: .white.opacity(0.5), warn: .white, critical: .white, hairline: .white.opacity(0.25),
        surface: .clear, switchOn: .white, switchOff: .white.opacity(0.3))
}

/// The colours of the water and of what stands in it.
struct WaterTones {
    /// A figure above the surface, and the same figure below it.
    var dry: Color
    var wet: Color
    var surface: Color
    /// Hairlines under the surface.
    var line: Color
    var fill: Color
    /// Fill opacity at the surface and at the floor.
    var fillOpacity: (top: Double, bottom: Double)
    var lineOpacity: (top: Double, bottom: Double)
    var tick: Color

    static func of(_ state: QuotaState, _ context: ThemeContext) -> WaterTones {
        if context.rendering == .tintedWidget { return tinted }
        let grey = state == .stale || state == .reset || state == .empty || state == .hidden
        var tones = switch (context.isDark, grey) {
        case (false, false): light
        case (false, true): lightGrey
        case (true, false): dark
        case (true, true): darkGrey
        }
        // Only the surface turns: the water itself is not an alarm.
        if state.isUrgent { tones.surface = ThemePalette.tide(context.scheme).critical }
        return tones
    }

    private static let light = WaterTones(
        dry: Color(hex: 0x0F5A50), wet: Color(hex: 0x2F8E80), surface: Color(hex: 0x0F5A50),
        line: Color(hex: 0x2C9F8F), fill: Color(hex: 0xBFF0E6), fillOpacity: (0.9, 0),
        lineOpacity: (0.55, 0.3), tick: Color(hex: 0x0F5A50))
    private static let dark = WaterTones(
        dry: Color(hex: 0xEAF6F3), wet: Color(hex: 0x79CFC0), surface: Color(hex: 0xC9F5EC),
        line: Color(hex: 0x5CC9B8), fill: Color(hex: 0x4DBFAE), fillOpacity: (0.42, 0),
        lineOpacity: (0.5, 0.24), tick: Color(hex: 0xA9E9DC))
    private static let lightGrey = WaterTones(
        dry: Color(hex: 0x55625F), wet: Color(hex: 0x72807D), surface: Color(hex: 0x55625F),
        line: Color(hex: 0x82908D), fill: Color(hex: 0xDCE3E1), fillOpacity: (0.8, 0),
        lineOpacity: (0.45, 0.25), tick: Color(hex: 0x55625F))
    private static let darkGrey = WaterTones(
        dry: Color(hex: 0xBAC6C3), wet: Color(hex: 0x82918D), surface: Color(hex: 0xBAC6C3),
        line: Color(hex: 0x82918D), fill: Color(hex: 0x82918D), fillOpacity: (0.26, 0),
        lineOpacity: (0.42, 0.2), tick: Color(hex: 0xBAC6C3))
    private static let tinted = WaterTones(
        dry: .white, wet: .white.opacity(0.72), surface: .white, line: .white, fill: .white,
        fillOpacity: (0.2, 0), lineOpacity: (0.5, 0.2), tick: .white)
}
