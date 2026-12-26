import SwiftUI

/// A colour that can be mixed in Oklab, so a gradient from blue to orange
/// passes through sand and not through grey.
struct SkyColor: Sendable {
    var r, g, b: Double

    init(_ hex: UInt32) {
        r = Double(hex >> 16 & 0xFF) / 255
        g = Double(hex >> 8 & 0xFF) / 255
        b = Double(hex & 0xFF) / 255
    }

    func color(_ opacity: Double = 1) -> Color {
        Color(.sRGB, red: r, green: g, blue: b, opacity: opacity)
    }

    private var lab: SIMD3<Double> {
        func linear(_ v: Double) -> Double { v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
        let (r, g, b) = (linear(r), linear(g), linear(b))
        let l = cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b)
        let m = cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b)
        let s = cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b)
        return SIMD3(
            0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
            1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
            0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s)
    }

    private init(lab: SIMD3<Double>) {
        func cube(_ v: Double) -> Double { v * v * v }
        let l = cube(lab.x + 0.3963377774 * lab.y + 0.2158037573 * lab.z)
        let m = cube(lab.x - 0.1055613458 * lab.y - 0.0638541728 * lab.z)
        let s = cube(lab.x - 0.0894841775 * lab.y - 1.2914855480 * lab.z)
        func encode(_ v: Double) -> Double {
            let v = min(max(v, 0), 1)
            return v <= 0.0031308 ? v * 12.92 : 1.055 * pow(v, 1 / 2.4) - 0.055
        }
        r = encode(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s)
        g = encode(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s)
        b = encode(-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s)
    }

    func mixed(_ other: SkyColor, _ t: Double) -> SkyColor {
        SkyColor(lab: lab + (other.lab - lab) * t)
    }
}

/// Colour stops with locations in 0...1.
struct SkyRamp: Sendable {
    var stops: [(color: SkyColor, at: Double)]

    /// `points` are in the design's own units and `length` is their full span.
    init(_ points: [(UInt32, Double)], of length: Double) {
        stops = points.map { (SkyColor($0.0), $0.1 / length) }
    }

    var first: SkyColor { stops[0].color }
    var last: SkyColor { stops[stops.count - 1].color }

    /// SwiftUI mixes in sRGB, so each span is sampled finely enough that the
    /// difference cannot be seen.
    var gradient: Gradient {
        var out: [Gradient.Stop] = []
        for (a, b) in zip(stops, stops.dropFirst()) {
            for step in 0..<8 {
                let t = Double(step) / 8
                out.append(.init(color: a.color.mixed(b.color, t).color(), location: a.at + (b.at - a.at) * t))
            }
        }
        out.append(.init(color: last.color(), location: 1))
        return Gradient(stops: out)
    }
}
