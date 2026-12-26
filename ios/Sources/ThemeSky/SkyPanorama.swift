import MobileCore
import SwiftUI

/// One sky over a whole widget. Every quota is a sun at the height of what it has
/// left, and the time of day changes from one to the next.
extension SkyTheme: ScenicTheme {
    public func scene(_ bands: [SceneBand], _ context: ThemeContext) -> AnyView {
        AnyView(
            Canvas { ctx, size in
                for band in bands { SkyPanorama.draw(ctx, size, band, context, isAlone: bands.count == 1) }
            }
            .accessibilityHidden(true))
    }

    public func usageScene(_ month: MonthBand, _ context: ThemeContext) -> AnyView {
        AnyView(Canvas { ctx, size in SkyPanorama.month(ctx, size, month, context) }.accessibilityHidden(true))
    }

    public func words(_ reading: WindowReading, _ context: ThemeContext) -> ThemePalette {
        SkyMood.widget(SkyMood.state(of: reading), dark: context.isDark).palette
    }

    public func plain(_ context: ThemeContext) -> ThemePalette { SkyMood.widget(.plenty, dark: context.isDark).palette }

    /// A sun over a line.
    public func mark(_ reading: WindowReading, _ colour: Color, size: CGSize) -> AnyView {
        AnyView(
            Canvas { ctx, size in
                let (base, sun) = (size.height - 1, max(3, size.height * 0.15))
                SkyPaint.line(ctx, from: CGPoint(x: 0, y: base), to: CGPoint(x: size.width, y: base), colour.opacity(0.55), 1)
                guard let left = reading.remaining else { return }
                let at = CGPoint(x: size.width / 2, y: base - left / 100 * (base - sun - 0.5))
                var above = ctx
                above.clip(to: Path(CGRect(x: 0, y: 0, width: size.width, height: base)))
                if reading.isStale {
                    above.stroke(SkyPaint.circle(at, sun), with: .color(colour), lineWidth: 1)
                } else {
                    SkyPaint.dot(above, at, sun, fill: colour)
                }
            }
            .frame(width: size.width, height: size.height))
    }
}

@MainActor
private enum SkyPanorama {
    private static let fade: CGFloat = 9

    /// The days stand on the horizon, and the water shows them once more.
    static func month(_ ctx: GraphicsContext, _ size: CGSize, _ month: MonthBand, _ context: ThemeContext) {
        let isTinted = context.rendering == .tintedWidget
        let mood = SkyMood.widget(.plenty, dark: context.isDark)
        if !isTinted {
            SkyPaint.ground(ctx, size, mood, horizon: month.floor, seaDepth: max(size.height - month.floor, 90) * 1.7)
            if let index = month.days.lastIndex(where: \.isLatest), let share = month.days[index].share {
                SkyPaint.shine(ctx, size, mood, horizon: month.floor, light: CGPoint(x: month.x(index), y: month.y(share)), reach: 0.5)
            }
            SkyPaint.edge(ctx, size, mood, horizon: month.floor)
        } else {
            SkyPaint.line(ctx, from: CGPoint(x: 0, y: month.floor), to: CGPoint(x: size.width, y: month.floor), .white.opacity(0.35), 0.75)
        }
        let width = max(1.5, month.step * 0.56)
        let colour = isTinted ? Color.white : context.isDark ? SkyColor(0xE9F6EE).color() : mood.ink.color()
        for (index, day) in month.days.enumerated() {
            let x = month.x(index)
            guard let share = day.share else {
                SkyPaint.dot(ctx, CGPoint(x: x, y: month.floor - 4), 0.9, fill: colour.opacity(0.35))
                continue
            }
            let height = max(1.5, share * (month.floor - month.crest))
            let strength = day.isLatest ? 1 : 0.42
            ctx.fill(
                Path(roundedRect: CGRect(x: x - width / 2, y: month.floor - height, width: width, height: height), cornerRadii: .init(topLeading: width / 2, topTrailing: width / 2)),
                with: .color(colour.opacity(strength)))
            guard !isTinted else { continue }
            let depth = min(height * 0.3, 16)
            ctx.fill(
                Path(CGRect(x: x - width / 2, y: month.floor + 1, width: width, height: depth)),
                with: .linearGradient(
                    Gradient(colors: [colour.opacity(strength * 0.34), colour.opacity(0)]), startPoint: CGPoint(x: 0, y: month.floor),
                    endPoint: CGPoint(x: 0, y: month.floor + depth)))
        }
    }

    static func draw(_ ctx: GraphicsContext, _ size: CGSize, _ band: SceneBand, _ context: ThemeContext, isAlone: Bool) {
        let spots = band.spots.map { spot in
            (x: spot.x, y: band.height(spot.reading), spot: spot, mood: SkyMood.widget(SkyMood.state(of: spot.reading), dark: context.isDark))
        }
        guard let first = spots.first else { return }
        if context.rendering == .tintedWidget {
            SkyPaint.line(ctx, from: CGPoint(x: 0, y: band.floor), to: CGPoint(x: size.width, y: band.floor), .white.opacity(0.35), 0.75)
            for item in spots where !item.spot.isTaken {
                guard let y = item.y else { continue }
                var above = ctx
                above.clip(to: Path(CGRect(x: 0, y: 0, width: size.width, height: band.floor)))
                SkyPaint.dot(above, CGPoint(x: item.x, y: y), band.radius, fill: .white.opacity(item.spot.reading.isStale ? 0.4 : 1))
            }
            return
        }
        var ctx = ctx
        let isLast = band.bottom >= size.height
        ctx.clip(to: Path(CGRect(x: 0, y: band.top, width: size.width, height: band.bottom - band.top + (isLast ? 0 : fade))))
        if band.top > 0 {
            // Out of the sea above it, without an edge.
            ctx.clipToLayer { mask in
                mask.fill(
                    Path(CGRect(x: 0, y: band.top, width: size.width, height: size.height)),
                    with: .linearGradient(
                        Gradient(colors: [.white.opacity(0), .white]), startPoint: CGPoint(x: 0, y: band.top), endPoint: CGPoint(x: 0, y: band.top + fade)))
            }
        }
        ctx.translateBy(x: 0, y: band.top)
        let area = CGSize(width: size.width, height: band.bottom - band.top + (isLast ? 0 : fade))
        let horizon = band.floor - band.top
        // Several skies above each other: each sea ends in the colour that the
        // next sky begins with.
        let depth = isAlone ? max(area.height - horizon, 90) * 1.7 : area.height - horizon

        SkyPaint.ground(ctx, area, first.mood, horizon: horizon, seaDepth: depth)
        if first.mood.isOvercast { SkyPaint.clouds(ctx, CGSize(width: area.width, height: horizon), first.mood) }
        for (before, item) in zip(spots, spots.dropFirst()) {
            ctx.drawLayer { layer in
                layer.clipToLayer { mask in
                    mask.fill(
                        Path(CGRect(origin: .zero, size: area)),
                        with: .linearGradient(
                            Gradient(colors: [.white.opacity(0), .white]), startPoint: CGPoint(x: before.x, y: 0), endPoint: CGPoint(x: item.x, y: 0)))
                }
                SkyPaint.ground(layer, area, item.mood, horizon: horizon, seaDepth: depth)
                if item.mood.isOvercast { SkyPaint.clouds(layer, CGSize(width: area.width, height: horizon), item.mood) }
            }
        }
        let reach = min(0.62, max(0.2, band.radius / 26))
        for item in spots {
            guard let y = item.y, item.mood.sun != nil else { continue }
            SkyPaint.shine(ctx, area, item.mood, horizon: horizon, light: CGPoint(x: item.x, y: y - band.top), reach: reach)
        }
        SkyPaint.edge(ctx, area, first.mood, horizon: horizon)
        for item in spots where !item.spot.isTaken {
            guard let y = item.y.map({ $0 - band.top }) else { continue }
            if item.mood.sun == nil {
                // Too old to trust: where it was.
                var above = ctx
                above.clip(to: Path(CGRect(x: 0, y: 0, width: area.width, height: horizon)))
                above.stroke(SkyPaint.circle(CGPoint(x: item.x, y: y), band.radius), with: .color(item.mood.ink.color(0.6)), lineWidth: 1)
            } else {
                SkyPaint.sun(ctx, CGPoint(x: item.x, y: y), band.radius, item.mood, horizon: horizon)
                // As far as the first words.
                if isAlone, band.radius > 16 {
                    SkyPaint.glitter(ctx, x: item.x, horizon: horizon, width: band.radius * 1.3, count: 4, item.mood)
                }
            }
        }
    }
}
