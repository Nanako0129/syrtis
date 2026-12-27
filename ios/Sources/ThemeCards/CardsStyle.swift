import MobileCore
import SwiftUI

extension ThemePalette {
    /// White marks vanish on a white card and black ones on a dark page.
    var iconEdge: Color { ink.opacity(0.12) }

    static func cards(_ scheme: ColorScheme) -> ThemePalette {
        scheme == .dark
            ? ThemePalette(
                background: Color(hex: 0x0C0B0B), ink: Color(hex: 0xF6F2EF),
                secondary: Color(hex: 0xA79E98), accent: Color(hex: 0xFFB272),
                line: Color(hex: 0xEFA96A), dim: Color(hex: 0x3A3431), warn: Color(hex: 0xFFAA66),
                critical: Color(hex: 0xFF8374), hairline: Color(hex: 0x322D2A),
                surface: Color(hex: 0x151312), switchOn: Color(hex: 0xC98A55),
                switchOff: Color(hex: 0x3A3532))
            : ThemePalette(
                background: Color(hex: 0xFAF8F6), ink: Color(hex: 0x231A16),
                secondary: Color(hex: 0x6F6660), accent: Color(hex: 0x9A5200),
                line: Color(hex: 0xE08A45), dim: Color(hex: 0xE6DFD9), warn: Color(hex: 0x9A5200),
                critical: Color(hex: 0xB3261E), hairline: Color(hex: 0xE6DFD9),
                surface: Color(hex: 0xFFFFFF), switchOn: Color(hex: 0xDB9254),
                switchOff: Color(hex: 0xE4DED9))
    }
}

/// What the deck's colour says. Apricot is the everyday colour, so red keeps
/// its meaning for a window that is nearly gone.
enum DeckTone {
    case calm, critical, old

    init(_ state: QuotaState) {
        self =
            switch state {
            case .critical, .likelyEmpty: .critical
            case .stale, .reset, .empty, .hidden, .balanceOnly: .old
            case .normal, .plenty, .runsOutEarly: .calm
            }
    }
    init(_ reading: WindowReading) {
        if reading.isStale || reading.hasReset {
            self = .old
        } else {
            self = reading.isPastRunOut || (reading.shownPercent ?? 100) <= 10 ? .critical : .calm
        }
    }
}

/// The colours of one deck. Fills and lines run from the level card towards
/// the face, so the deck is strongest exactly where the figure is.
struct DeckStyle {
    var emptyFill: Color
    var emptyLine: Color
    var fillNear: Color
    var fillFar: Color
    var lineNear: Color
    var lineFar: Color
    /// The top of the level card.
    var edge: Color
    var face: Color
    var rim: Color

    static func app(_ tone: DeckTone, _ scheme: ColorScheme) -> DeckStyle {
        let dark = scheme == .dark
        let emptyFill = Color(hex: dark ? 0x100E0E : 0xFDFCFB)
        let emptyLine = Color(hex: dark ? 0x413A36 : 0xE6DFD9)
        func style(
            _ fillNear: UInt32, _ fillFar: UInt32, _ lineNear: UInt32, _ lineFar: UInt32,
            _ edge: UInt32, _ face: UInt32, _ rim: UInt32
        ) -> DeckStyle {
            DeckStyle(
                emptyFill: emptyFill, emptyLine: emptyLine, fillNear: Color(hex: fillNear),
                fillFar: Color(hex: fillFar), lineNear: Color(hex: lineNear),
                lineFar: Color(hex: lineFar), edge: Color(hex: edge), face: Color(hex: face),
                rim: Color(hex: rim))
        }
        return switch (tone, dark) {
        case (.calm, false): style(0xFDDABC, 0xFFF5EA, 0xEDAA74, 0xF3D9BE, 0xDD843D, 0xFFFAF5, 0xF1DCC5)
        case (.calm, true): style(0x4B3322, 0x1A1614, 0xD0935F, 0x5A412F, 0xFFC085, 0x171412, 0x4A382B)
        case (.critical, false): style(0xF9A79C, 0xFFEDEA, 0xE98379, 0xF6CFCA, 0xD5443C, 0xFFF8F7, 0xF3CFCB)
        case (.critical, true): style(0x652D26, 0x201513, 0xDB7466, 0x67372F, 0xFF8F80, 0x181211, 0x55332D)
        case (.old, false): style(0xECE7E3, 0xF9F7F5, 0xC6BDB6, 0xE2DBD5, 0x9C928B, 0xFFFFFF, 0xE6DFD9)
        case (.old, true): style(0x322D2A, 0x171514, 0x756C66, 0x3F3835, 0xA79E98, 0x141211, 0x37312E)
        }
    }

    /// For surfaces the system recolours: one white, told apart by opacity,
    /// and no fills, because whatever is behind shows through.
    static let tinted = DeckStyle(
        emptyFill: .clear, emptyLine: .white.opacity(0.3), fillNear: .white.opacity(0.2),
        fillFar: .white.opacity(0.06), lineNear: .white.opacity(0.75), lineFar: .white.opacity(0.55),
        edge: .white, face: .clear, rim: .white.opacity(0.55))
}
