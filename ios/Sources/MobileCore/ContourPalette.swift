import SwiftUI

/// The default theme's colours. In the core because the statistics, devices
/// and setup screens are designed against them.
extension ThemePalette {
    public static func contour(_ scheme: ColorScheme) -> ThemePalette {
        scheme == .dark
            ? ThemePalette(
                background: Color(hex: 0x090A0B), ink: Color(hex: 0xF2F1ED),
                secondary: Color(hex: 0x9A9C9F), accent: Color(hex: 0xE3C795),
                line: Color(hex: 0xD9C092), dim: Color(hex: 0x949BA1), warn: Color(hex: 0xFF9A3C),
                critical: Color(hex: 0xFF6B57), hairline: .white.opacity(0.12),
                surface: Color(hex: 0x131416), switchOn: Color(hex: 0xBD9F5F),
                switchOff: Color(hex: 0x3A3C3F))
            : ThemePalette(
                background: Color(hex: 0xF8FAFB), ink: Color(hex: 0x101416),
                secondary: Color(hex: 0x5E666B), accent: Color(hex: 0x101416),
                line: Color(hex: 0xCFB67F), dim: Color(hex: 0xAEB6BA), warn: Color(hex: 0xB4540A),
                critical: Color(hex: 0xC2321F), hairline: .black.opacity(0.12),
                surface: .white, switchOn: Color(hex: 0xA9853F), switchOff: Color(hex: 0xD8DCDE))
    }
}
