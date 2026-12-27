import MobileCore
import SwiftUI

/// One time of day, standing for one quota state: the whole background and
/// every colour that has to be read on it.
struct SkyMood: Sendable {
    /// Light text on a deep sky.
    var isDark: Bool
    var sky: SkyRamp
    /// Runs over `seaDepth` points below the horizon.
    var sea: SkyRamp
    /// Nil when there is nothing in the sky.
    var sun: (core: SkyColor, edge: SkyColor)?
    var glow: SkyColor
    var glowOpacity: Double
    var glowRadius: Double
    var ink: SkyColor
    var secondary: SkyColor
    var status: SkyColor
    /// The dot at the moment the quota runs out.
    var marker: SkyColor
    /// Bands of cloud, for a reading too old to trust.
    var isOvercast = false

    static let seaDepth: CGFloat = 352

    static func mood(_ state: QuotaState, dark: Bool) -> SkyMood {
        switch state {
        case .plenty: dark ? plentyDark : plentyLight
        case .normal: dark ? normalDark : normalLight
        case .runsOutEarly: dark ? earlyDark : earlyLight
        case .critical, .likelyEmpty: dark ? lowDark : lowLight
        case .stale: dark ? overcastDark : overcastLight
        case .reset, .empty, .hidden, .balanceOnly: dark ? dawnDark : dawnLight
        }
    }

    /// What a single window says about itself, for glyphs and accessories.
    static func state(of reading: WindowReading) -> QuotaState {
        if reading.hasReset { return .reset }
        if reading.isStale { return .stale }
        if reading.isPastRunOut { return .likelyEmpty }
        if (reading.shownPercent ?? 100) <= 10 { return .critical }
        if let end = reading.runsOutAt, reading.resetsAt.map({ end < $0 }) ?? true { return .runsOutEarly }
        return (reading.remaining ?? 0) > 50 ? .plenty : .normal
    }

    /// The shared components' colours on this sky.
    var palette: ThemePalette {
        ThemePalette(
            background: sky.first.color(), ink: ink.color(), secondary: secondary.color(),
            accent: isDark ? Color(hex: 0xFFE3C2) : ink.color(),
            line: isDark ? Color(hex: 0xFFE3C2, opacity: 0.75) : ink.color(0.55),
            dim: ink.color(0.35), warn: status.color(), critical: status.color(),
            hairline: isDark ? .white.opacity(0.13) : ink.color(0.13),
            surface: isDark ? Color(hex: 0x14222E) : Color(hex: 0xE6EFEE),
            switchOn: Color(hex: isDark ? 0x4E9C95 : 0x3B8780),
            switchOff: isDark ? .white.opacity(0.18) : ink.color(0.2))
    }

    /// For the widgets, whose words lie on the horizon itself and in the sun's
    /// light, where the pages keep theirs clear of both.
    static func widget(_ state: QuotaState, dark: Bool) -> SkyMood {
        var out = mood(state, dark: dark)
        guard dark else {
            out.status = out.status.mixed(SkyColor(0x000000), 0.16)
            return out
        }
        for low in out.sky.stops.indices.suffix(2).reversed() {
            out.sky.stops[low].color = out.sky.stops[low].color.mixed(out.sky.stops[low - 1].color, 0.5)
        }
        out.sea.stops[0].color = out.sea.stops[0].color.mixed(out.sea.stops[1].color, 0.5)
        out.glowOpacity *= 0.5
        return out
    }

    // MARK: Light appearance

    private static let plentyLight = SkyMood(
        isDark: false,
        sky: SkyRamp([(0x7DBCC6, 0), (0x9CCFD3, 170), (0xC2E2DC, 370), (0xDCEFE4, 492)], of: 492),
        sea: SkyRamp([(0xA9D6D2, 0), (0x86C0C4, 90), (0x6BACB4, 352)], of: 352),
        sun: (SkyColor(0xFFFFFB), SkyColor(0xFFFBE6)), glow: SkyColor(0xFFFFF8), glowOpacity: 0.9,
        glowRadius: 320, ink: SkyColor(0x102F38), secondary: SkyColor(0x1C414A),
        status: SkyColor(0x102F38), marker: SkyColor(0x102F38))

    private static let normalLight = SkyMood(
        isDark: false,
        sky: SkyRamp([(0x8FB6C6, 0), (0xB0CBD0, 150), (0xD5DDD3, 330), (0xEDE6CF, 492)], of: 492),
        sea: SkyRamp([(0xD3D8CB, 0), (0xAEC6C8, 80), (0x8DB0BA, 352)], of: 352),
        sun: (SkyColor(0xFFFEF7), SkyColor(0xFFF6D8)), glow: SkyColor(0xFFFCEA), glowOpacity: 0.9,
        glowRadius: 320, ink: SkyColor(0x16303B), secondary: SkyColor(0x2B444E),
        status: SkyColor(0x16303B), marker: SkyColor(0x16303B))

    private static let earlyLight = SkyMood(
        isDark: false,
        sky: SkyRamp(
            [(0x94B2C1, 0), (0xB3C7CC, 125), (0xD6D6CB, 245), (0xEFD9BD, 355), (0xF4CDA8, 445), (0xF1C09A, 492)],
            of: 492),
        sea: SkyRamp([(0xE8C8AC, 0), (0xCFC8BE, 34), (0xAEC2C8, 118), (0x8AAAB7, 352)], of: 352),
        sun: (SkyColor(0xFFFDF6), SkyColor(0xFFEFCF)), glow: SkyColor(0xFFF6DE), glowOpacity: 0.95,
        glowRadius: 320, ink: SkyColor(0x1A2B37), secondary: SkyColor(0x33454F),
        status: SkyColor(0x84360A), marker: SkyColor(0x84360A))

    private static let lowLight = SkyMood(
        isDark: false,
        sky: SkyRamp(
            [
                (0x93A9B8, 0), (0xB3BCC4, 120), (0xD0C2C0, 230), (0xE8BCA4, 340), (0xF2A67C, 430),
                (0xF28F58, 492),
            ], of: 492),
        sea: SkyRamp([(0xE09A74, 0), (0xC39C90, 30), (0x9FA3AF, 100), (0x8397A6, 352)], of: 352),
        sun: (SkyColor(0xFFF6E2), SkyColor(0xFFCB8A)), glow: SkyColor(0xFFE2B4), glowOpacity: 0.85,
        glowRadius: 150, ink: SkyColor(0x1A2733), secondary: SkyColor(0x2E3A46),
        status: SkyColor(0x86190A), marker: SkyColor(0x86190A))

    private static let overcastLight = SkyMood(
        isDark: false,
        sky: SkyRamp([(0x9DACB6, 0), (0xAEBBC2, 160), (0xC0C9CC, 340), (0xCDD2D1, 492)], of: 492),
        sea: SkyRamp([(0xAFBABD, 0), (0x99A8AE, 80), (0x84959E, 352)], of: 352),
        sun: nil, glow: SkyColor(0xE9ECEA), glowOpacity: 0.5, glowRadius: 240,
        ink: SkyColor(0x1B2932), secondary: SkyColor(0x303F48), status: SkyColor(0x1B2932),
        marker: SkyColor(0x1B2932), isOvercast: true)

    private static let dawnLight = SkyMood(
        isDark: false,
        sky: SkyRamp(
            [(0x8FA4BD, 0), (0xA9B7CC, 150), (0xC6C7D6, 300), (0xDFD1D4, 410), (0xF0DACB, 492)], of: 492),
        sea: SkyRamp([(0xCFC6CC, 0), (0xAAB2C6, 80), (0x8598B2, 352)], of: 352),
        sun: nil, glow: SkyColor(0xFFF0E0), glowOpacity: 0.8, glowRadius: 230,
        ink: SkyColor(0x1A2740), secondary: SkyColor(0x303D56), status: SkyColor(0x1A2740),
        marker: SkyColor(0x1A2740))

    // MARK: Dark appearance

    private static let night = (ink: SkyColor(0xF1F4F2), secondary: SkyColor(0xB4C2C8))

    private static let plentyDark = SkyMood(
        isDark: true,
        sky: SkyRamp(
            [(0x0A1A22, 0), (0x0E2C36, 160), (0x174750, 300), (0x2C6869, 410), (0x7FB3A6, 492)], of: 492),
        sea: SkyRamp([(0x3A6865, 0), (0x1F4A4F, 60), (0x102F38, 180), (0x0A1A22, 352)], of: 352),
        sun: (SkyColor(0xFBFFF6), SkyColor(0xD8F0E2)), glow: SkyColor(0xE2FAF0), glowOpacity: 0.42,
        glowRadius: 220, ink: night.ink, secondary: night.secondary, status: night.ink,
        marker: night.ink)

    private static let normalDark = SkyMood(
        isDark: true,
        sky: SkyRamp(
            [(0x0B1824, 0), (0x11293A, 160), (0x1D4152, 300), (0x3C5F68, 410), (0xA3A892, 492)], of: 492),
        sea: SkyRamp([(0x4E6464, 0), (0x27454F, 58), (0x13303D, 180), (0x0B1824, 352)], of: 352),
        sun: (SkyColor(0xFFFBEC), SkyColor(0xF6E8C2)), glow: SkyColor(0xFFF4D6), glowOpacity: 0.4,
        glowRadius: 220, ink: night.ink, secondary: night.secondary, status: night.ink,
        marker: night.ink)

    private static let earlyDark = SkyMood(
        isDark: true,
        sky: SkyRamp(
            [(0x0B1722, 0), (0x102431, 34), (0x183645, 60), (0x2C4C59, 78), (0x5F6A6C, 91), (0xB98C6C, 100)],
            of: 100),
        sea: SkyRamp([(0x4D5455, 0), (0x243B47, 56), (0x132733, 180), (0x0B1722, 352)], of: 352),
        sun: (SkyColor(0xFFF3E0), SkyColor(0xFFD9AC)), glow: SkyColor(0xFFD6AA), glowOpacity: 0.4,
        glowRadius: 170, ink: night.ink, secondary: night.secondary, status: SkyColor(0xFFBE85),
        marker: SkyColor(0xFFBE85))

    private static let lowDark = SkyMood(
        isDark: true,
        sky: SkyRamp(
            [
                (0x0A1220, 0), (0x131F31, 150), (0x232C40, 270), (0x3C3446, 360), (0x643E43, 424),
                (0xA4583D, 468), (0xD98549, 492),
            ], of: 492),
        sea: SkyRamp([(0x6E4038, 0), (0x3F333E, 22), (0x232A3A, 76), (0x121C2B, 176), (0x0A1220, 352)], of: 352),
        sun: (SkyColor(0xFFEFD0), SkyColor(0xFFC27E)), glow: SkyColor(0xFFA860), glowOpacity: 0.6,
        glowRadius: 150, ink: SkyColor(0xF6F1EC), secondary: SkyColor(0xC3C6CC),
        status: SkyColor(0xFFAA8C), marker: SkyColor(0xD8432B))

    private static let overcastDark = SkyMood(
        isDark: true,
        sky: SkyRamp(
            [(0x10181E, 0), (0x18232B, 170), (0x24313A, 320), (0x35434B, 430), (0x4B585D, 492)], of: 492),
        sea: SkyRamp([(0x37444A, 0), (0x222E35, 60), (0x172127, 180), (0x10181E, 352)], of: 352),
        sun: nil, glow: SkyColor(0xB9C6CC), glowOpacity: 0.12, glowRadius: 240,
        ink: SkyColor(0xE8ECED), secondary: SkyColor(0xB2BDC3), status: SkyColor(0xE8ECED),
        marker: SkyColor(0xE8ECED), isOvercast: true)

    private static let dawnDark = SkyMood(
        isDark: true,
        sky: SkyRamp(
            [(0x0A1022, 0), (0x111B34, 160), (0x1E2D4B, 300), (0x3B4764, 410), (0x716E80, 465), (0xB0918A, 492)],
            of: 492),
        sea: SkyRamp([(0x4B4E61, 0), (0x27324C, 56), (0x121C33, 180), (0x0A1022, 352)], of: 352),
        sun: nil, glow: SkyColor(0xF2C6B4), glowOpacity: 0.3, glowRadius: 200,
        ink: SkyColor(0xF0F2F6), secondary: SkyColor(0xB3BDCD), status: SkyColor(0xF0F2F6),
        marker: SkyColor(0xF0F2F6))
}
