import MobileCore
import SwiftUI

extension ThemePalette {
    static func dial(_ scheme: ColorScheme) -> ThemePalette {
        scheme == .dark
            ? ThemePalette(
                background: Color(hex: 0x0A0D0C), ink: Color(hex: 0xF1F4F2),
                secondary: Color(hex: 0x98A4A0), accent: Color(hex: 0x8FE0CF),
                line: Color(hex: 0x8FE0CF), dim: Color(hex: 0x5C726C), warn: Color(hex: 0xFFB84D),
                critical: Color(hex: 0xFF8A73), hairline: .white.opacity(0.10),
                surface: Color(hex: 0x141917), switchOn: Color(hex: 0x2F8576),
                switchOff: Color(hex: 0x343A38))
            : ThemePalette(
                background: Color(hex: 0xFAFBFB), ink: Color(hex: 0x13201D),
                secondary: Color(hex: 0x5F6B67), accent: Color(hex: 0x1B5E56),
                line: Color(hex: 0x14584F), dim: Color(hex: 0x9DB3AD), warn: Color(hex: 0xA65300),
                critical: Color(hex: 0xBF3322), hairline: Color(hex: 0x13201D, opacity: 0.10),
                surface: .white, switchOn: Color(hex: 0x2F8576), switchOff: Color(hex: 0xD3DAD7))
    }

    /// A recoloured widget keeps only opacity, so rank is told by that alone.
    static let dialTinted = ThemePalette(
        background: .clear, ink: .white, secondary: .white.opacity(0.75), accent: .white, line: .white,
        dim: .white.opacity(0.45), warn: .white, critical: .white, hairline: .white.opacity(0.2),
        surface: .clear, switchOn: .white, switchOff: .white.opacity(0.3))

    static func dial(_ context: ThemeContext) -> ThemePalette {
        context.rendering == .tintedWidget ? .dialTinted : .dial(context.scheme)
    }
}

/// The parts of the face that have no name in `ThemePalette`.
struct DialInk {
    var rim: Color
    var tick: Color
    var hour: Color
    var number: Color
    var past: Color
    var left: Color
    var gap: Color
    var hand: Color
    var warn: Color
    /// The unfilled length of a day on the month dial.
    var guide: Color

    init(_ context: ThemeContext, urgent: Bool, stale: Bool = false) {
        let palette = ThemePalette.dial(context)
        if context.rendering == .tintedWidget {
            rim = .white.opacity(0.35)
            tick = .white.opacity(0.4)
            hour = .white.opacity(0.8)
            gap = .white.opacity(0.85)
            guide = .white.opacity(0.2)
        } else if context.isDark {
            rim = Color(hex: 0x33433F)
            tick = Color(hex: 0x51625D)
            hour = Color(hex: 0xC6D2CE)
            gap = palette.warn
            guide = Color(hex: 0x26302D)
        } else {
            rim = Color(hex: 0xB9C7C3)
            tick = Color(hex: 0xA3B3AE)
            hour = Color(hex: 0x2B4A44)
            gap = Color(hex: 0xBC640C)
            guide = Color(hex: 0xD3DDDA)
        }
        number = palette.secondary
        past = palette.dim
        left = stale ? palette.secondary : urgent ? palette.critical : palette.line
        hand = palette.ink
        warn = palette.warn
    }
}

extension WindowReading {
    /// The figure's own colour: quieter once it is history.
    func figure(_ palette: ThemePalette) -> Color { isStale || hasReset ? palette.secondary : palette.ink }
    /// For views that are given a reading and no `QuotaState`.
    var isNearlyGone: Bool { !isStale && !hasReset && (isPastRunOut || (shownPercent ?? 100) <= 10) }
}

extension Text {
    /// A percentage whose sign is smaller and quieter than its digits.
    static func dialFigure(_ reading: WindowReading, size: CGFloat, weight: Font.Weight, sign: Color) -> Text {
        guard let value = reading.shownPercent else {
            return Text(Copy.percent(reading)).font(.system(size: size * 0.7, weight: weight))
        }
        let digits = Text(String(value)).font(.system(size: size, weight: weight)).tracking(-size * 0.045)
        let percent = Text("\u{2009}%").font(.system(size: size * 0.38, weight: size > 60 ? weight : .regular))
            .foregroundStyle(sign)
        return Text("\(digits)\(percent)")
    }
}
