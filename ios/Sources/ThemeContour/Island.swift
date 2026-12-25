import MobileCore
import SwiftUI

/// Colours of one island. Ranges run from the peak outwards.
struct IslandInk {
    /// Rings inside what is left.
    var lit: Color
    var litOpacity: ClosedRange<Double>
    /// Rings already spent.
    var dim: Color
    var dimInner: Double
    var dimOuter: Double
    var coast: Double
    /// The one brightest line: it runs exactly at what is left.
    var shore: Color
    var isDashed = false

    static func fresh(_ scheme: ColorScheme) -> IslandInk {
        let palette = ThemePalette.contour(scheme)
        return scheme == .dark
            ? IslandInk(
                lit: palette.line, litOpacity: 0.5...0.95, dim: palette.dim, dimInner: 0.6,
                dimOuter: 0.24, coast: 0.5, shore: Color(hex: 0xFFF1D6))
            : IslandInk(
                lit: palette.line, litOpacity: 0.8...1, dim: palette.dim, dimInner: 0.75,
                dimOuter: 0.42, coast: 0.85, shore: palette.ink)
    }

    /// An old reading: map makers dash a contour whose position is not certain.
    static func stale(_ scheme: ColorScheme) -> IslandInk {
        let dim = ThemePalette.contour(scheme).dim
        return scheme == .dark
            ? IslandInk(
                lit: Color(hex: 0xB3AA9A), litOpacity: 0.4...0.62, dim: dim, dimInner: 0.4,
                dimOuter: 0.3, coast: 0.4, shore: Color(hex: 0xC9C2B4), isDashed: true)
            : IslandInk(
                lit: Color(hex: 0xA39C8E), litOpacity: 0.62...0.85, dim: dim, dimInner: 0.6,
                dimOuter: 0.5, coast: 0.7, shore: Color(hex: 0x6C6A64), isDashed: true)
    }

    /// For the Lock Screen and tinted widgets, where only opacity survives.
    static let mono = IslandInk(
        lit: .white, litOpacity: 0.6...0.75, dim: .white, dimInner: 0.36, dimOuter: 0.24, coast: 0.36,
        shore: .white)

    static func of(_ reading: WindowReading?, _ context: ThemeContext) -> IslandInk {
        let isStale = reading?.isStale ?? false
        if context.rendering == .tintedWidget {
            var ink = mono
            ink.isDashed = isStale
            return ink
        }
        if isStale { return stale(context.scheme) }
        var ink = fresh(context.scheme)
        if (reading?.shownPercent ?? 100) <= 10 {
            ink.shore = ThemePalette.contour(context.scheme).critical
        }
        return ink
    }

    /// One step back, for moments beside the present one.
    var quiet: IslandInk {
        var ink = self
        ink.litOpacity = litOpacity.lowerBound * 0.7...litOpacity.upperBound * 0.75
        ink.shore = lit
        return ink
    }
}

/// The sandbar with its contours; the lit rings enclose `fraction` of it.
struct Island: View, Animatable {
    var fraction: Double
    /// How much of `fraction` is lit yet; the shore moves out from the peak.
    var reveal: Double
    let ink: IslandInk
    /// Nil fits the frame.
    var placement: IslandPlacement?
    /// Share of the area at the peak kept free of rings, for a figure.
    var hole = 0.06

    /// Nothing is lit for a window whose figure is unknown.
    init(
        _ remaining: Double?, _ ink: IslandInk, placement: IslandPlacement? = nil, hole: Double = 0.06,
        reveal: Double = 1
    ) {
        self.reveal = reveal
        self.fraction = min(1, max(0, (remaining ?? 0) / 100))
        self.ink = ink
        self.placement = placement
        self.hole = hole
    }

    nonisolated var animatableData: AnimatablePair<Double, Double> {
        get { AnimatablePair(fraction, reveal) }
        set { (fraction, reveal) = (newValue.first, newValue.second) }
    }

    var body: some View {
        Canvas { context, size in
            draw(&context, placement ?? Self.fit(size))
        }
        .accessibilityHidden(true)
    }

    static func fit(_ size: CGSize) -> IslandPlacement {
        // The shore's own width must stay inside the frame.
        let room = CGSize(width: size.width - 2, height: size.height - 2)
        return IslandPlacement(
            centre: CGPoint(x: size.width / 2, y: size.height / 2),
            width: min(room.width, room.height / IslandForm.aspect))
    }

    /// Rings a width can hold before they close up, as measured on the designs.
    static func ringCount(width: CGFloat) -> Int {
        let stops: [(CGFloat, CGFloat)] = [(24, 3), (47, 5), (66, 8), (102, 11.5), (146, 17), (452, 33)]
        guard width > stops[0].0 else { return 3 }
        for (a, b) in zip(stops, stops.dropFirst()) where width <= b.0 {
            return Int((a.1 + (b.1 - a.1) * (width - a.0) / (b.0 - a.0)).rounded())
        }
        return 33
    }

    private func draw(_ context: inout GraphicsContext, _ place: IslandPlacement) {
        let isLarge = place.width > 200
        var rings = Self.ringCount(width: place.width)
        // Dashes this close together would shimmer.
        if ink.isDashed { rings = max(3, (rings + 1) / 2) }
        let dash: [CGFloat] = ink.isDashed ? (isLarge ? [5, 4] : [2.5, 2]) : []
        let index: CGFloat = isLarge ? 1.1 : 0.8
        let shoreWidth: CGFloat = (isLarge ? 2 : place.width > 120 ? 1.6 : place.width > 40 ? 1.4 : 1.1) * (ink.isDashed ? 0.75 : 1)

        func stroke(_ fraction: Double, _ color: Color, _ opacity: Double, _ width: CGFloat) {
            context.stroke(
                place.ring(enclosing: fraction).path, with: .color(color.opacity(opacity)),
                style: StrokeStyle(lineWidth: width, lineJoin: .round, dash: dash))
        }

        // A staggered reveal can end a rounding error short of 1, which would
        // drop the ring that lies exactly at the clearance.
        let front = reveal > 0.9999 ? fraction : fraction * reveal
        // A ring closer than this would touch the shore. The rings crowd
        // together towards the coast, so it needs more room there.
        let clearance = (front > 0.9 ? 1 : 0.6) / Double(rings)
        for number in 1..<rings {
            let at = Double(number) / Double(rings)
            if at < hole || (front > 0 && abs(at - front) < clearance) { continue }
            let width = isLarge && number % 4 != 1 ? 0.7 : index
            if at < front {
                let range = ink.litOpacity
                let opacity = range.lowerBound + (range.upperBound - range.lowerBound) * at / fraction
                stroke(at, ink.lit, opacity, width)
            } else {
                let part = max(0, (at - fraction) / (1 - fraction))
                stroke(at, ink.dim, ink.dimInner + (ink.dimOuter - ink.dimInner) * part, width)
            }
        }
        if front < 1 { stroke(1, ink.dim, ink.coast, index) }
        if front > 0 {
            // Faint while it is still behind the figure in the hole.
            stroke(front, ink.shore, min(1, pow(front / min(hole, fraction), 4)), shoreWidth)
        }
    }
}
