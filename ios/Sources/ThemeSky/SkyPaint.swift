import SwiftUI

/// Drawing shared by the full screens, the widgets and the glyphs.
enum SkyPaint {
    /// Sky down to `horizon`, sea below it. `light` is where the brightness
    /// comes from; the sun itself is drawn separately. `isLit` is false when
    /// the caller adds the light.
    static func scene(
        _ ctx: GraphicsContext, _ size: CGSize, _ mood: SkyMood, horizon: CGFloat, light: CGPoint?,
        reach: CGFloat = 1, seaDepth: CGFloat = SkyMood.seaDepth, isLit: Bool = true
    ) {
        ground(ctx, size, mood, horizon: horizon, seaDepth: seaDepth)
        if mood.isOvercast { clouds(ctx, CGSize(width: size.width, height: horizon), mood) }
        if isLit { shine(ctx, size, mood, horizon: horizon, light: light, reach: reach) }
        edge(ctx, size, mood, horizon: horizon)
    }

    /// Bare sky and sea, which cover everything behind them.
    static func ground(
        _ ctx: GraphicsContext, _ size: CGSize, _ mood: SkyMood, horizon: CGFloat,
        seaDepth: CGFloat = SkyMood.seaDepth
    ) {
        let sky = CGRect(x: 0, y: 0, width: size.width, height: horizon)
        let sea = CGRect(x: 0, y: horizon, width: size.width, height: max(0, size.height - horizon))
        ctx.fill(
            Path(sky),
            with: .linearGradient(mood.sky.gradient, startPoint: .zero, endPoint: CGPoint(x: 0, y: horizon)))
        ctx.fill(
            Path(sea),
            with: .linearGradient(
                mood.sea.gradient, startPoint: CGPoint(x: 0, y: horizon),
                endPoint: CGPoint(x: 0, y: horizon + seaDepth)))
    }

    static func edge(_ ctx: GraphicsContext, _ size: CGSize, _ mood: SkyMood, horizon: CGFloat) {
        line(
            ctx, from: CGPoint(x: 0, y: horizon), to: CGPoint(x: size.width, y: horizon),
            mood.isOvercast ? .white.opacity(mood.isDark ? 0.22 : 0.45) : SkyColor(0xFFF3E2).color(0.6), 0.75)
    }

    /// The light in the sky and, fainter, on the water under it.
    static func shine(
        _ ctx: GraphicsContext, _ size: CGSize, _ mood: SkyMood, horizon: CGFloat, light: CGPoint?, reach: CGFloat
    ) {
        var above = ctx
        above.clip(to: Path(CGRect(x: 0, y: 0, width: size.width, height: horizon)))
        var below = ctx
        below.clip(to: Path(CGRect(x: 0, y: horizon, width: size.width, height: max(0, size.height - horizon))))
        let source = light ?? CGPoint(x: size.width * 0.66, y: horizon)
        let radius = mood.glowRadius * reach
        // Light with no visible source spreads along the horizon.
        let spread = light == nil
            ? CGSize(width: radius * 1.7, height: radius * 0.8) : CGSize(width: radius, height: radius)
        halo(above, source, spread, mood.glow, mood.glowOpacity)
        halo(
            below, CGPoint(x: source.x, y: horizon), CGSize(width: 130 * reach, height: 210 * reach),
            mood.glow, mood.glowOpacity * (light == nil ? 0.35 : mood.isDark ? 0.34 : 0.6))
    }

    /// Falls off faster than a straight ramp, so its edge cannot be found.
    private static func halo(
        _ ctx: GraphicsContext, _ centre: CGPoint, _ radii: CGSize, _ colour: SkyColor, _ opacity: Double
    ) {
        let stops = (0...12).map { step -> Gradient.Stop in
            let t = Double(step) / 12
            return .init(color: colour.color(opacity * pow(1 - t, 2.2)), location: t)
        }
        var ctx = ctx
        ctx.translateBy(x: centre.x, y: centre.y)
        ctx.scaleBy(x: 1, y: radii.height / radii.width)
        ctx.fill(
            Path(ellipseIn: CGRect(x: -radii.width, y: -radii.width, width: radii.width * 2, height: radii.width * 2)),
            with: .radialGradient(Gradient(stops: stops), center: .zero, startRadius: 0, endRadius: radii.width))
    }

    /// The bands over `sky`, or only every other one, beginning with `first`.
    static func clouds(_ ctx: GraphicsContext, _ sky: CGSize, _ mood: SkyMood, first: Int? = nil) {
        var ctx = ctx
        ctx.clip(to: Path(CGRect(x: -sky.width, y: 0, width: sky.width * 3, height: sky.height)))
        // Centre x and y as shares of the sky, half-width as a share of its
        // width, then strength. Lower bands are flatter and closer together.
        let bands: [(x: Double, y: Double, w: Double, o: Double)] = [
            (0.85, 0.16, 0.75, 0.5), (0.1, 0.36, 0.8, 0.45), (0.8, 0.56, 0.9, 0.6), (0.2, 0.72, 0.85, 0.6),
            (0.75, 0.84, 0.9, 0.6), (0.35, 0.93, 0.8, 0.5),
        ]
        for (index, band) in bands.enumerated() where first == nil || index % 2 == first {
            let width = band.w * sky.width
            halo(
                ctx, CGPoint(x: band.x * sky.width, y: band.y * sky.height),
                CGSize(width: width, height: width * (0.22 - 0.12 * band.y)),
                SkyColor(mood.isDark ? 0x8FA0A9 : 0xF2F4F3), band.o * (mood.isDark ? 0.3 : 0.75))
        }
    }

    static func sun(
        _ ctx: GraphicsContext, _ centre: CGPoint, _ radius: CGFloat, _ mood: SkyMood, horizon: CGFloat
    ) {
        guard let sun = mood.sun else { return }
        var ctx = ctx
        ctx.clip(to: Path(CGRect(x: centre.x - radius, y: 0, width: radius * 2, height: horizon)))
        ctx.fill(
            circle(centre, radius),
            with: .radialGradient(
                Gradient(stops: [
                    .init(color: sun.core.color(), location: 0), .init(color: sun.core.color(), location: 0.72),
                    .init(color: sun.edge.color(), location: 1),
                ]), center: centre, startRadius: 0, endRadius: radius))
    }

    /// Broken light on the water under the sun. Each streak swells and pales at
    /// its own pace as the seconds pass.
    static func glitter(
        _ ctx: GraphicsContext, x: CGFloat, horizon: CGFloat, width: CGFloat, count: Int, _ mood: SkyMood,
        seconds: Double = 0
    ) {
        guard let sun = mood.sun, count > 1 else { return }
        // A fixed sequence: the water must not change when the page redraws.
        var seed: UInt64 = 4
        func next() -> CGFloat {
            seed = seed &* 6_364_136_223_846_793_005 &+ 1_442_695_040_888_963_407
            return CGFloat(seed >> 40) / CGFloat(1 << 24)
        }
        var y = horizon + 5
        for index in 0..<count {
            let t = CGFloat(index) / CGFloat(count - 1)
            let sway = 1 + 0.2 * sin(seconds * (0.7 + 0.13 * Double(index * 3 % 5)))
            let half = width * (0.35 + 0.4 * next()) * (1 + 0.35 * t) * sway
            let shift = (next() - 0.5) * width * 0.55 * (0.4 + t)
            let thick = 0.55 + 0.35 * t
            ctx.fill(
                Path(ellipseIn: CGRect(x: x + shift - half, y: y - thick, width: half * 2, height: thick * 2)),
                with: .color((mood.isDark ? sun.edge : sun.core).color((0.8 * pow(1 - t, 0.8) + 0.03) * sway)))
            y += 2.7 + CGFloat(index) * 0.42
        }
    }

    /// The part of `reveal` between two moments, slowing to a stop at the end.
    static func settled(_ reveal: Double, _ from: Double, _ to: Double) -> Double {
        let left = 1 - min(max((reveal - from) / (to - from), 0), 1)
        return 1 - left * left
    }

    static func line(
        _ ctx: GraphicsContext, from: CGPoint, to: CGPoint, _ colour: Color, _ width: CGFloat,
        dotted: Bool = false
    ) {
        let path = Path { $0.move(to: from); $0.addLine(to: to) }
        ctx.stroke(
            path, with: .color(colour),
            style: StrokeStyle(lineWidth: width, lineCap: dotted ? .round : .butt, dash: dotted ? [0, 6.5] : []))
    }

    static func circle(_ centre: CGPoint, _ radius: CGFloat) -> Path {
        Path(ellipseIn: CGRect(x: centre.x - radius, y: centre.y - radius, width: radius * 2, height: radius * 2))
    }

    static func dot(
        _ ctx: GraphicsContext, _ centre: CGPoint, _ radius: CGFloat, fill: Color, stroke: Color? = nil
    ) {
        ctx.fill(circle(centre, radius), with: .color(fill))
        if let stroke { ctx.stroke(circle(centre, radius), with: .color(stroke), lineWidth: 1.3) }
    }

    /// One label under an axis, wanting its middle at `x`.
    struct Label {
        var text: Text
        var x: CGFloat
        /// How far left it may move to make room.
        var give: CGFloat = 0
    }

    /// Places the labels most important first. A later one moves left within
    /// its `give` to clear an earlier one, or is left out.
    ///
    /// Returns where they are, so that nothing is drawn through them.
    @discardableResult
    static func labels(
        _ ctx: GraphicsContext, _ items: [Label], top: CGFloat, from left: CGFloat, to right: CGFloat,
        gap: CGFloat = 8, draws: Bool = true
    ) -> [CGRect] {
        var rects: [CGRect] = []
        var taken: [ClosedRange<CGFloat>] = []
        for item in items {
            let text = ctx.resolve(item.text)
            let size = text.measure(in: CGSize(width: 400, height: 100))
            let width = size.width
            guard width <= right - left else { continue }
            let wanted = min(max(item.x - width / 2, left), right - width)
            var start = wanted
            for range in taken.sorted(by: { $0.lowerBound > $1.lowerBound })
            where start < range.upperBound + gap && start + width > range.lowerBound - gap {
                start = range.lowerBound - gap - width
            }
            guard start >= left, wanted - start <= item.give else { continue }
            taken.append(start...(start + width))
            if draws { ctx.draw(text, at: CGPoint(x: start, y: top), anchor: .topLeading) }
            rects.append(CGRect(x: start, y: top, width: width, height: size.height))
        }
        return rects
    }
}
