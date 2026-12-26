import MobileCore
import SwiftUI

/// One water through a whole widget. Its surface passes every quota at the height
/// of what is left.
extension TideTheme: ScenicTheme {
    public func scene(_ bands: [SceneBand], _ context: ThemeContext) -> AnyView {
        AnyView(
            Canvas { ctx, size in
                if context.rendering != .tintedWidget {
                    ctx.fill(Path(CGRect(origin: .zero, size: size)), with: .color(ThemePalette.tide(context.scheme).surface))
                }
                for band in bands { TidePanorama.draw(ctx, size, band, context, isAlone: bands.count == 1) }
            }
            .accessibilityHidden(true))
    }

    public func usageScene(_ month: MonthBand, _ context: ThemeContext) -> AnyView {
        AnyView(Canvas { ctx, size in TidePanorama.month(ctx, size, month, context) }.accessibilityHidden(true))
    }

    public func words(_ reading: WindowReading, _ context: ThemeContext) -> ThemePalette { plain(context) }

    public func plain(_ context: ThemeContext) -> ThemePalette {
        var palette = ThemePalette.tide(context.scheme)
        // On water, where the lighter one is too faint.
        palette.secondary = palette.ink.opacity(0.78)
        return palette
    }

    /// A swell over its floor.
    public func mark(_ reading: WindowReading, _ colour: Color, size: CGSize) -> AnyView {
        AnyView(
            Canvas { ctx, size in
                let rect = CGRect(x: 0, y: 2, width: size.width, height: size.height - 3)
                ctx.stroke(
                    Path { $0.move(to: CGPoint(x: 0, y: rect.maxY)); $0.addLine(to: CGPoint(x: rect.maxX, y: rect.maxY)) },
                    with: .color(colour.opacity(0.4)), lineWidth: 1)
                guard let left = reading.remaining else { return }
                let swell = Swell(amplitude: max(1.1, size.height * 0.04), length: 0.9, phase: 3.9)
                let water = WaterBody(level: left / 100, swell: swell).path(in: rect)
                ctx.fill(water, with: .color(colour.opacity(0.2)))
                if size.height > 26 {
                    ctx.stroke(DepthLines(level: left / 100, swell: swell, gap: 14, most: 7).path(in: rect), with: .color(colour.opacity(0.35)), lineWidth: 0.75)
                }
                ctx.stroke(
                    WaterSurface(level: left / 100, swell: swell).path(in: rect), with: .color(colour),
                    style: StrokeStyle(lineWidth: 1.25, dash: reading.isStale ? [3, 2.5] : []))
            }
            .frame(width: size.width, height: size.height))
    }
}

@MainActor
private enum TidePanorama {
    /// The bed, which is there without any water too.
    static func bed(_ ctx: GraphicsContext, _ rect: CGRect, _ fill: Color, isDark: Bool, last: Double) {
        ctx.fill(
            Path(rect),
            with: .linearGradient(
                Gradient(colors: [fill.opacity(isDark ? 0.15 : 0.42), fill.opacity(last)]), startPoint: CGPoint(x: 0, y: rect.minY), endPoint: CGPoint(x: 0, y: rect.maxY)))
    }

    /// The water as high as each day's use. It ends today.
    static func month(_ ctx: GraphicsContext, _ size: CGSize, _ month: MonthBand, _ context: ThemeContext) {
        let isTinted = context.rendering == .tintedWidget
        let (palette, tones) = (ThemePalette.tide(context.scheme), WaterTones.of(.normal, context))
        if !isTinted {
            ctx.fill(Path(CGRect(origin: .zero, size: size)), with: .color(palette.surface))
            bed(ctx, CGRect(x: 0, y: month.floor, width: size.width, height: size.height - month.floor), tones.fill, isDark: context.isDark, last: context.isDark ? 0.06 : 0.2)
        }
        ctx.stroke(
            Path { $0.move(to: CGPoint(x: 0, y: month.floor)); $0.addLine(to: CGPoint(x: size.width, y: month.floor)) },
            with: .color(tones.surface.opacity(0.35)), lineWidth: 0.75)
        let points = month.days.enumerated().compactMap { index, day in day.share.map { CGPoint(x: month.x(index), y: month.y($0)) } }
        guard let first = points.first, let last = points.last else { return }
        func line(_ share: CGFloat) -> Path {
            func low(_ point: CGPoint) -> CGPoint { CGPoint(x: point.x, y: month.floor - (month.floor - point.y) * share) }
            return Path { path in
                path.move(to: low(CGPoint(x: min(first.x, month.left - (month.left < 40 ? 40 : 0)), y: first.y)))
                path.addLine(to: low(first))
                for (a, b) in zip(points, points.dropFirst()) {
                    // Level at every day, so that no wave rises above its figure.
                    let (a, b, middle) = (low(a), low(b), (a.x + b.x) / 2)
                    path.addCurve(to: b, control1: CGPoint(x: middle, y: a.y), control2: CGPoint(x: middle, y: b.y))
                }
            }
        }
        var body = line(1)
        body.addLine(to: CGPoint(x: last.x, y: month.floor))
        body.addLine(to: CGPoint(x: min(first.x, month.left - (month.left < 40 ? 40 : 0)), y: month.floor))
        body.closeSubpath()
        let isDark = context.isDark
        ctx.fill(
            body,
            with: .linearGradient(
                Gradient(colors: [tones.fill.opacity(isTinted ? 0.35 : isDark ? 0.55 : 1), tones.fill.opacity(isTinted ? 0.1 : isDark ? 0.24 : 0.6)]),
                startPoint: CGPoint(x: 0, y: month.crest), endPoint: CGPoint(x: 0, y: month.floor)))
        for index in 1..<4 {
            ctx.stroke(line(1 - CGFloat(index) / 4), with: .color(tones.line.opacity(0.42 - 0.08 * Double(index))), lineWidth: 0.6)
        }
        ctx.stroke(line(1), with: .color(tones.surface), style: StrokeStyle(lineWidth: 1.4, lineJoin: .round))
        for (index, day) in month.days.enumerated() where day.share == nil {
            ctx.fill(Path(ellipseIn: CGRect(x: month.x(index) - 0.9, y: month.floor - 5, width: 1.8, height: 1.8)), with: .color(tones.surface.opacity(0.4)))
        }
        ctx.stroke(Path { $0.move(to: last); $0.addLine(to: CGPoint(x: last.x, y: month.floor)) }, with: .color(tones.surface.opacity(0.6)), lineWidth: 1)
        let dot = Path(ellipseIn: CGRect(x: last.x - 3.5, y: last.y - 3.5, width: 7, height: 7))
        ctx.fill(dot, with: .color(tones.surface))
        ctx.stroke(dot, with: .color(isTinted ? .white : palette.surface), lineWidth: 1.5)
    }

    static func draw(_ ctx: GraphicsContext, _ size: CGSize, _ band: SceneBand, _ context: ThemeContext, isAlone: Bool) {
        let spots = band.spots.compactMap { spot in band.height(spot.reading).map { (x: spot.x, y: $0, spot: spot, tones: WaterTones.of(vesselState(spot.reading), context)) } }
        let floor = band.floor
        guard let first = spots.first else { return }

        /// Level around each quota, and one long slope to the next.
        func level(_ x: CGFloat) -> CGFloat {
            guard x > first.x else { return first.y }
            for (a, b) in zip(spots, spots.dropFirst()) where x <= b.x {
                let t = min(max(((x - a.x) / (b.x - a.x) - 0.14) / 0.72, 0), 1)
                return a.y + (b.y - a.y) * t * t * (3 - 2 * t)
            }
            return spots.last!.y
        }
        /// `share` of the way up from the floor to the surface.
        func line(_ share: CGFloat) -> Path {
            Path { path in
                for step in 0...Int(size.width / 2) {
                    let x = CGFloat(step) * 2
                    let depth = (floor - level(x)) * share
                    // Calmer where it is shallow, and still at each quota's own place.
                    let swell = min(1.7, depth * 0.09) * sin(x / size.width * 2 * .pi * 1.35 + 3.9 + share) * share
                    let point = CGPoint(x: x, y: floor - depth + swell)
                    if step == 0 { path.move(to: point) } else { path.addLine(to: point) }
                }
            }
        }
        func across(_ colour: (WaterTones) -> Color) -> GraphicsContext.Shading {
            guard spots.count > 1 else { return .color(colour(first.tones)) }
            return .linearGradient(
                Gradient(stops: spots.map { .init(color: colour($0.tones), location: $0.x / size.width) }), startPoint: .zero,
                endPoint: CGPoint(x: size.width, y: 0))
        }

        let isTinted = context.rendering == .tintedWidget
        let surface = line(1)
        let highest = spots.map(\.y).min()!
        if !isTinted {
            var body = surface
            body.addLine(to: CGPoint(x: size.width, y: floor))
            body.addLine(to: CGPoint(x: 0, y: floor))
            body.closeSubpath()
            let (fill, dark) = (first.tones.fill, context.isDark)
            ctx.fill(
                body,
                with: .linearGradient(
                    Gradient(colors: [fill.opacity(dark ? 0.5 : 0.95), fill.opacity(dark ? 0.24 : 0.6)]), startPoint: CGPoint(x: 0, y: highest),
                    endPoint: CGPoint(x: 0, y: floor)))
            bed(ctx, CGRect(x: 0, y: floor, width: size.width, height: band.bottom - floor), fill, isDark: dark, last: isAlone ? (dark ? 0.06 : 0.2) : 0)
        }
        let count = max(3, Int((floor - band.crest) / 9))
        for index in 1..<count {
            let share = 1 - CGFloat(index) / CGFloat(count)
            var layer = ctx
            layer.opacity = 0.2 + 0.35 * share
            layer.stroke(line(share), with: across(\.line), lineWidth: 0.75)
        }
        var base = ctx
        base.opacity = 0.35
        base.stroke(Path { $0.move(to: CGPoint(x: 0, y: floor)); $0.addLine(to: CGPoint(x: size.width, y: floor)) }, with: across(\.surface), lineWidth: 0.75)
        ctx.stroke(surface, with: across(\.surface), style: StrokeStyle(lineWidth: 1.5, lineJoin: .round))
        for item in spots where !item.spot.isTaken {
            // The place on the surface that is meant.
            let radius = max(2.5, min(5, band.radius * 0.3))
            let dot = Path(ellipseIn: CGRect(x: item.x - radius, y: item.y - radius, width: radius * 2, height: radius * 2))
            ctx.fill(dot, with: .color(item.spot.reading.isStale ? ThemePalette.tide(context.scheme).surface : item.tones.surface))
            ctx.stroke(dot, with: .color(isTinted ? .white : item.spot.reading.isStale ? item.tones.surface : ThemePalette.tide(context.scheme).surface), lineWidth: 1.5)
        }
    }
}
