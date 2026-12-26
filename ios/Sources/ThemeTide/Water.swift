import MobileCore
import SwiftUI

/// One long swell. Its mean over the width is exactly zero, so the average
/// height of a surface drawn with it is the true level.
struct Swell {
    var amplitude: Double
    /// Wavelength as a multiple of the width.
    var length = 1.103
    /// With `length` as above, 3.5 brings the right edge to the mean, where
    /// the scale is read.
    var phase = 3.5

    /// The same swell after travelling right for a while. Twelve seconds bring
    /// the main wave round, and both waves whole into the hour `Drift` wraps at.
    func travelled(_ seconds: Double) -> Swell {
        var copy = self
        copy.phase -= seconds * 2 * .pi / 12
        return copy
    }

    /// Deeper lines move less, as they do in water.
    func calmed(at depth: Double, width: Double) -> Swell {
        var copy = self
        copy.amplitude *= exp(-1.6 * 2 * .pi / (length * width) * depth)
        return copy
    }

    func add(to path: inout Path, level y: Double, in rect: CGRect) {
        let k = 2 * Double.pi / (length * rect.width)
        let (second, share) = (2.1, 0.22)
        func height(_ x: Double) -> Double {
            sin(k * x + phase) + share * sin(second * k * x + phase * 1.6)
        }
        func slope(_ x: Double) -> Double {
            k * (cos(k * x + phase) + share * second * cos(second * k * x + phase * 1.6))
        }
        // The integral of `height`, to centre it.
        func area(_ x: Double) -> Double {
            -cos(k * x + phase) / k - share * cos(second * k * x + phase * 1.6) / (second * k)
        }
        let mean = (area(rect.width) - area(0)) / rect.width
        func point(_ x: Double) -> CGPoint {
            CGPoint(x: rect.minX + x, y: y + amplitude * (height(x) - mean))
        }
        let count = 10
        let step = rect.width / Double(count)
        path.move(to: point(0))
        for index in 0..<count {
            let (a, b) = (Double(index) * step, Double(index + 1) * step)
            path.addCurve(
                to: point(b),
                control1: CGPoint(x: rect.minX + a + step / 3, y: point(a).y + amplitude * slope(a) * step / 3),
                control2: CGPoint(x: rect.minX + b - step / 3, y: point(b).y - amplitude * slope(b) * step / 3))
        }
    }
}

/// The body of water up to `level` (0...1 of the height), closed at the floor.
struct WaterBody: Shape {
    var level: Double
    var swell: Swell
    /// How far below the floor to continue, for figures that overshoot it.
    var overrun = 0.0
    var animatableData: Double {
        get { level }
        set { level = newValue }
    }
    func path(in rect: CGRect) -> Path {
        var path = Path()
        swell.add(to: &path, level: rect.maxY - rect.height * level, in: rect)
        path.addLine(to: CGPoint(x: rect.maxX, y: rect.maxY + overrun))
        path.addLine(to: CGPoint(x: rect.minX, y: rect.maxY + overrun))
        path.closeSubpath()
        return path
    }
}

struct WaterSurface: Shape {
    var level: Double
    var swell: Swell
    var animatableData: Double {
        get { level }
        set { level = newValue }
    }
    func path(in rect: CGRect) -> Path {
        var path = Path()
        swell.add(to: &path, level: rect.maxY - rect.height * level, in: rect)
        return path
    }
}

/// A line every `gap` percent below the surface, down to the floor.
struct DepthLines: Shape {
    var level: Double
    var swell: Swell
    var gap: Double
    var most: Int
    var animatableData: Double {
        get { level }
        set { level = newValue }
    }
    func path(in rect: CGRect) -> Path {
        var path = Path()
        for index in 0..<most {
            let depth = Double(index + 1) * gap / 100
            // A line on the floor itself would read as a container.
            guard level - depth > 0.008 else { break }
            swell.calmed(at: depth * rect.height, width: rect.width)
                .add(to: &path, level: rect.maxY - rect.height * (level - depth), in: rect)
        }
        return path
    }
}

/// Water at the true level, with an optional figure standing in it. The figure
/// is one mask over two colours, so the waterline cannot slip out of place.
struct Water<Figure: View>: View {
    let remaining: Double?
    let tones: WaterTones
    var swell: Swell
    var gap = 4.0
    var most = 25
    var dashed = false
    var surfaceWidth = 1.25
    var lineWidth = 0.75
    @ViewBuilder var figure: Figure

    private var level: Double { (remaining ?? 0) / 100 }

    var body: some View {
        ZStack {
            if remaining != nil {
                WaterBody(level: level, swell: swell).fill(
                    gradient(tones.fill, tones.fillOpacity))
            }
            ZStack {
                Rectangle().inset(by: -overrun).fill(tones.dry)
                if remaining != nil { WaterBody(level: level, swell: swell, overrun: overrun).fill(tones.wet) }
            }
            .mask { figure }
            if remaining != nil {
                DepthLines(level: level, swell: swell, gap: gap, most: most)
                    .stroke(gradient(tones.line, tones.lineOpacity), lineWidth: lineWidth)
                WaterSurface(level: level, swell: swell).stroke(
                    tones.surface,
                    style: StrokeStyle(lineWidth: surfaceWidth, dash: dashed ? [5, 4] : []))
            }
        }
    }

    private var overrun: Double { 14 }

    private func gradient(_ color: Color, _ opacity: (top: Double, bottom: Double)) -> LinearGradient {
        LinearGradient(
            colors: [color.opacity(opacity.top), color.opacity(opacity.bottom)],
            startPoint: UnitPoint(x: 0.5, y: min(1 - level, 0.999)), endPoint: .bottom)
    }
}

/// The percentage as a mask for `Water`, standing just above its floor.
struct WaterFigure: View {
    let text: String
    let size: Double
    let weight: Font.Weight
    /// Draws the sign small, level with the top of the digits.
    var raisesSign = false
    var edge = HorizontalEdge.leading
    var margin: Double

    /// SF's capitals and digits, as a share of the font size.
    nonisolated static let capHeight = 0.705
    /// The baseline's height above the floor, likewise.
    nonisolated static let lift = 0.012

    var body: some View {
        let splits = raisesSign && text.hasSuffix("%")
        let sign = size * 0.24
        Standing(size: size, sign: sign, edge: edge, margin: margin) {
            Text(splits ? String(text.dropLast()) : text)
                .font(.system(size: size, weight: weight)).tracking(-size * 0.034)
            if splits { Text("%").font(.system(size: sign, weight: .thin)) }
        }
        .lineLimit(1)
    }

    private struct Standing: Layout {
        let size: Double
        let sign: Double
        let edge: HorizontalEdge
        let margin: Double

        func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
            proposal.replacingUnspecifiedDimensions()
        }
        func placeSubviews(
            in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
        ) {
            guard let digits = subviews.first else { return }
            let box = digits.dimensions(in: .unspecified)
            // The glyphs start a little inside their box.
            let bearing = size * 0.028
            let x = edge == .leading
                ? bounds.minX + margin - bearing : bounds.maxX - margin - box.width + bearing * 0.6
            let baseline = bounds.maxY - size * WaterFigure.lift
            digits.place(
                at: CGPoint(x: x, y: baseline - box[.firstTextBaseline]), proposal: .unspecified)
            guard subviews.count > 1 else { return }
            let small = subviews[1].dimensions(in: .unspecified)
            subviews[1].place(
                at: CGPoint(
                    x: x + box.width + size * 0.07,
                    y: baseline - (size - sign) * WaterFigure.capHeight - small[.firstTextBaseline]),
                proposal: .unspecified)
        }
    }
}
