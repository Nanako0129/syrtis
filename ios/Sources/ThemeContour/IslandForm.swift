import SwiftUI

/// The one sandbar this theme draws. It is only ever scaled, so the lit area is
/// comparable wherever it appears.
///
/// A `level` runs from 0 at the peak to 1 at the coast. Levels are spaced by
/// the area they enclose, not by distance: the ring for 48% encloses 48% of
/// the island.
enum IslandForm {
    /// Height of the island for a width of 1.
    static let aspect: CGFloat = outline.height / outline.width

    /// One closed ring for an island 1 wide centred on the origin.
    static func ring(enclosing fraction: Double) -> Ring {
        let level = level(enclosing: fraction)
        return Ring(
            raw(level: level, points: Ring.count).map {
                CGPoint(x: ($0.x - outline.midX) / outline.width, y: ($0.y - outline.midY) / outline.width)
            })
    }

    /// The level whose ring encloses `fraction` of the island's area.
    static func level(enclosing fraction: Double) -> Double {
        guard fraction > 0 else { return 0 }
        guard fraction < 1 else { return 1 }
        // The first entry that encloses at least this much; never the 0 entry.
        var low = 1
        var high = areas.count - 1
        while low < high {
            let middle = (low + high) / 2
            if areas[middle] < fraction { low = middle + 1 } else { high = middle }
        }
        let (before, after) = (areas[low - 1], areas[low])
        // Area grows with the square of the level, so interpolate its root.
        let part = (fraction.squareRoot() - before.squareRoot()) / (after.squareRoot() - before.squareRoot())
        return (Double(low - 1) + part) / Double(areas.count - 1)
    }

    /// Where a figure sits inside the smallest rings.
    static let centre: CGPoint = {
        let points = ring(enclosing: 0.05).points
        let sum = points.reduce(CGPoint.zero) { CGPoint(x: $0.x + $1.x, y: $0.y + $1.y) }
        return CGPoint(x: sum.x / CGFloat(points.count), y: sum.y / CGFloat(points.count))
    }()

    private static let harmonics: [(k: Double, amount: Double, phase: Double, power: Double)] = [
        (2, 0.14, 0.3, 1), (3, 0.08, 1.5, 1.4), (4, 0.045, 0.2, 2.2), (5, 0.03, 2.4, 2.6),
        (7, 0.012, 0.2, 4),
    ]
    private static let bend = -0.44
    private static let turn = -0.62
    private static let outline: CGRect = {
        let coast = raw(level: 1, points: 72)
        let (xs, ys) = (coast.map(\.x), coast.map(\.y))
        return CGRect(
            x: xs.min()!, y: ys.min()!, width: xs.max()! - xs.min()!, height: ys.max()! - ys.min()!)
    }()
    private static let areas: [Double] = {
        let all = (0...256).map { Ring(raw(level: Double($0) / 256, points: Ring.count)).area }
        return all.map { $0 / all.last! }
    }()

    private static func raw(level t: Double, points count: Int) -> [CGPoint] {
        (0..<count).map { index in
            let angle = 2 * Double.pi * Double(index) / Double(count)
            let radius = t * harmonics.reduce(1) {
                $0 + $1.amount * pow(t, $1.power) * cos($1.k * angle + $1.phase)
            }
            let along = radius * cos(angle)
            let across = radius * sin(angle) + bend * along * along * (0.4 + 0.6 * t)
            let x = (along + 0.14 * (1 - t)) * 100
            let y = (across + 0.02 * (1 - t)) * 60.2
            return CGPoint(x: x * cos(turn) - y * sin(turn), y: x * sin(turn) + y * cos(turn))
        }
    }
}

/// A smooth closed curve through a few points of one contour.
struct Ring {
    /// Few enough that the coast keeps the slight unevenness of a drawn line.
    static let count = 16
    var points: [CGPoint]

    init(_ points: [CGPoint]) { self.points = points }

    struct Segment {
        var from, control1, control2, to: CGPoint
    }

    var segments: [Segment] {
        let count = points.count
        func tangent(_ i: Int) -> CGPoint {
            let (next, last) = (points[(i + 1) % count], points[(i + count - 1) % count])
            return CGPoint(x: (next.x - last.x) / 6, y: (next.y - last.y) / 6)
        }
        return (0..<count).map { i in
            let (from, to) = (points[i], points[(i + 1) % count])
            let (out, into) = (tangent(i), tangent((i + 1) % count))
            return Segment(
                from: from, control1: CGPoint(x: from.x + out.x, y: from.y + out.y),
                control2: CGPoint(x: to.x - into.x, y: to.y - into.y), to: to)
        }
    }

    var path: Path {
        Path { path in
            path.move(to: points[0])
            for segment in segments {
                path.addCurve(to: segment.to, control1: segment.control1, control2: segment.control2)
            }
            path.closeSubpath()
        }
    }

    /// Places along the curve, for finding the one nearest to something.
    var samples: [CGPoint] {
        segments.flatMap { s in
            stride(from: 0.0, to: 1, by: 0.125).map { t in
                let u = 1 - t
                let (a, b, c, d) = (u * u * u, 3 * u * u * t, 3 * u * t * t, t * t * t)
                return CGPoint(
                    x: a * s.from.x + b * s.control1.x + c * s.control2.x + d * s.to.x,
                    y: a * s.from.y + b * s.control1.y + c * s.control2.y + d * s.to.y)
            }
        }
    }

    /// The area inside the curve itself, not inside the polygon of its points,
    /// so the shore encloses exactly what is left.
    var area: Double {
        abs(segments.reduce(0.0) { sum, s in
            let (a, b, c, d) = (s.from, s.control1, s.control2, s.to)
            let chord = (d.y - a.y) * (b.x + c.x) - (d.x - a.x) * (b.y + c.y)
            let bulge = b.y * (a.x - c.x) - b.x * (a.y - c.y)
            let ends = d.y * (c.x + a.x / 3) - d.x * (c.y + a.y / 3)
            return sum + Double(chord + bulge + ends) * 3 / 20
        })
    }
}

/// An island of a given width at a given place.
struct IslandPlacement {
    var centre: CGPoint
    var width: CGFloat

    func point(_ unit: CGPoint) -> CGPoint {
        CGPoint(x: centre.x + unit.x * width, y: centre.y + unit.y * width)
    }

    func ring(enclosing fraction: Double) -> Ring {
        Ring(IslandForm.ring(enclosing: fraction).points.map(point))
    }
}
