import MobileCore
import SwiftUI

/// The sun's arc over a horizon in one colour, for the Lock Screen. Its height
/// is the share left; the part of the arc still ahead is dotted.
private func drawArc(_ ctx: GraphicsContext, _ size: CGSize, _ reading: WindowReading, sun: CGFloat, line: CGFloat) {
    let base = size.height - line
    let radius = min(size.width / 2 - sun, base - sun)
    let centre = CGPoint(x: size.width / 2, y: base)
    SkyPaint.line(
        ctx, from: CGPoint(x: 0, y: base), to: CGPoint(x: size.width, y: base), .white.opacity(0.6), line)
    func arc(_ from: Double, _ to: Double) -> Path {
        Path {
            $0.addArc(
                center: centre, radius: radius, startAngle: .radians(-from), endAngle: .radians(-to), clockwise: false)
        }
    }
    guard let remaining = reading.remaining else {
        ctx.stroke(arc(.pi, 0), with: .color(.white.opacity(0.4)), lineWidth: line)
        return
    }
    let angle = asin(min(max(remaining / 100, 0), 1))
    // Keeps both parts of the arc clear of the disc.
    let clear = Double((sun + 2.5) / radius)
    ctx.stroke(arc(.pi, angle + clear), with: .color(.white.opacity(0.75)), lineWidth: line)
    if angle > clear {
        ctx.stroke(
            arc(angle - clear, 0), with: .color(.white.opacity(0.6)),
            style: StrokeStyle(lineWidth: line, lineCap: .round, dash: [0, line * 3]))
    }
    var above = ctx
    above.clip(to: Path(CGRect(x: 0, y: 0, width: size.width, height: base)))
    let at = CGPoint(x: centre.x + radius * cos(angle), y: base - radius * sin(angle))
    if reading.isStale {
        above.stroke(SkyPaint.circle(at, sun), with: .color(.white), lineWidth: line)
    } else {
        SkyPaint.dot(above, at, sun, fill: .white)
    }
}

struct SkyAccessoryCircular: View {
    let reading: WindowReading
    let context: ThemeContext

    var body: some View {
        let side = min(context.size.width, context.size.height)
        VStack(spacing: side * 0.03) {
            Canvas { ctx, size in drawArc(ctx, size, reading, sun: side * 0.07, line: 1.5) }
                .frame(width: side * 0.72, height: side * 0.42)
            Text(Copy.percent(reading)).font(.system(size: side * 0.235, weight: .medium)).monospacedDigit()
                .lineLimit(1).minimumScaleFactor(0.8)
        }
        .frame(width: side, height: side).background(Circle().fill(.white.opacity(0.14)))
        .frame(width: context.size.width, height: context.size.height)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(Copy.title(reading)), \(Copy.percent(reading)) \(Copy.remainingLabel(reading, now: context.now))\(context.spokenSample)")
    }
}

struct SkyAccessoryRectangular: View {
    let reading: WindowReading
    let context: ThemeContext

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .bottom, spacing: 6) {
                VStack(alignment: .leading, spacing: 0) {
                    Text("\(Copy.providerShort(reading.provider)) \(Copy.window(reading))")
                        .font(.system(size: 13, weight: .medium))
                    Text(Copy.percent(reading)).font(.system(size: 27, weight: .light)).tracking(-0.5)
                        .monospacedDigit().frame(height: 30)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                Canvas { ctx, size in drawArc(ctx, size, reading, sun: 4.5, line: 1.5) }
                    .frame(width: 54, height: 34).padding(.bottom, 4).accessibilityHidden(true)
            }
            // Both parts at one size, rather than one shrunk beside the other.
            ViewThatFits(in: .horizontal) {
                line(12)
                line(11)
                line(10)
            }
            .monospacedDigit().opacity(0.85)
        }
        .lineLimit(1).minimumScaleFactor(0.75).fixedSize(horizontal: false, vertical: true)
        .padding(.horizontal, 4)
        .frame(width: context.size.width, height: context.size.height)
        .accessibilityElement(children: .combine)
    }

    private func line(_ size: CGFloat) -> some View {
        HStack(spacing: 6) {
            if let fact { Text(fact) }
            if fact != nil, showsNote { Spacer(minLength: 0) }
            if showsNote { Text(context.readingNote(reading.readAt)) }
        }
        .font(.system(size: size))
    }

    private var fact: String? {
        let state = SkyMood.state(of: reading)
        return switch state {
        case .runsOutEarly, .critical, .likelyEmpty: Copy.headline(state, reading, source: "", now: context.now)
        case .reset: Copy.windowOrReset(reading)
        case .stale: nil
        default: Copy.resetLine(reading, now: context.now)
        }
    }

    private var showsNote: Bool { fact == nil || reading.hasReset || context.isDemo }
}

/// A small window onto the sky: the reading's own state and height.
struct SkyGlyph: View {
    let reading: WindowReading
    let size: CGSize
    let context: ThemeContext

    var body: some View {
        let state = SkyMood.state(of: reading)
        let mood = SkyMood.mood(state, dark: context.isDark)
        let side = min(size.width, size.height)
        // Recoloured by the system, a filled scene is a white square.
        if context.rendering == .tintedWidget {
            Canvas { ctx, size in drawArc(ctx, size, reading, sun: max(2.5, side * 0.09), line: max(1.2, side * 0.03)) }
                .frame(width: size.width, height: min(size.height, size.width * 0.6)).frame(height: size.height)
                .accessibilityHidden(true)
        } else {
        Canvas { ctx, size in
            let horizon = size.height * 0.72
            let radius = max(2, side * 0.1)
            var sun: CGPoint?
            if mood.sun != nil, let left = reading.remaining {
                sun = CGPoint(
                    x: size.width * 0.62,
                    y: horizon - (state == .likelyEmpty ? 0 : left / 100) * (horizon - radius * 1.8))
            }
            SkyPaint.scene(
                ctx, size, mood, horizon: horizon, light: sun, reach: side / 420,
                seaDepth: (size.height - horizon) * 3)
            if let sun { SkyPaint.sun(ctx, sun, radius, mood, horizon: horizon) }
        }
        .frame(width: size.width, height: size.height)
        .clipShape(RoundedRectangle(cornerRadius: side * 0.22, style: .continuous))
        .accessibilityHidden(true)
        }
    }
}
