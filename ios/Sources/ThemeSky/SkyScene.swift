import MobileCore
import SwiftUI

/// The light, the chart and the water's glitter over a bare sky. `figure` adds
/// the words that stand beside the sun.
struct SkyScene: View {
    let chart: SkyChart
    var reach: CGFloat = 1
    let figure: (SkyChart, GraphicsContext) -> Void

    /// Everything the words under the horizon depend on.
    private struct Words: Equatable {
        var hero: WindowReading
        var now: Date
        var width: CGFloat
        var horizon: CGFloat
        var scale: CGFloat
    }

    var body: some View {
        let rest = chart.rest ?? .zero
        ZStack(alignment: .topLeading) {
            Tween(AnimatablePair(rest.animatableData, chart.context.motion.reveal)) { step in
                let chart = moved(step.first, step.second)
                ZStack(alignment: .topLeading) {
                    Canvas { ctx, size in
                        SkyPaint.shine(ctx, size, chart.mood, horizon: chart.horizon, light: chart.sun, reach: reach)
                        SkyPaint.edge(ctx, size, chart.mood, horizon: chart.horizon)
                        chart.draw(ctx)
                    }
                    if let sun = chart.sun {
                        SkyGlitter(
                            context: chart.context, mood: chart.mood, x: sun.x, horizon: chart.horizon,
                            width: chart.radius, count: chart.ripples,
                            words: Words(
                                hero: chart.hero, now: chart.now, width: chart.width, horizon: chart.horizon,
                                scale: chart.context.typeScale)
                        ) { chart.times($0, draws: false) }
                    }
                }
            }
            // Apart from what moves: setting type is the dearest part of it.
            Canvas { ctx, _ in
                if chart.style != .activity { chart.times(ctx) }
                figure(chart, ctx)
            }
        }
    }

    private func moved(_ point: CGPoint.AnimatableData, _ reveal: Double) -> SkyChart {
        var chart = chart
        chart.passing = CGPoint(x: point.first, y: point.second)
        chart.reveal = reveal
        return chart
    }
}

/// The broken light under the sun, on a layer of its own: it keeps moving, and
/// the page around it need not be drawn again for that.
struct SkyGlitter<Words: Equatable>: View {
    let context: ThemeContext
    let mood: SkyMood
    let x: CGFloat
    let horizon: CGFloat
    let width: CGFloat
    let count: Int
    /// What the places of the words below depend on.
    let words: Words
    /// Words the light must not run through.
    var clearing: (GraphicsContext) -> [CGRect] = { _ in [] }
    @State private var known = Known()

    /// The places of the words, found once and not for every frame.
    private final class Known {
        var words: Words?
        var places: [CGRect] = []
    }

    private func places(_ ctx: GraphicsContext) -> [CGRect] {
        if known.words != words { (known.words, known.places) = (words, clearing(ctx)) }
        return known.places
    }

    var body: some View {
        let left = (x - width * 1.8).rounded(.down)
        // A layer between two pixels would blur.
        let top = horizon.rounded(.down)
        Drift(context) { seconds in
            Canvas { ctx, _ in
                ctx.translateBy(x: -left, y: -top)
                for words in places(ctx) {
                    ctx.clip(to: Path(words.insetBy(dx: -4, dy: -1)), options: .inverse)
                }
                SkyPaint.glitter(ctx, x: x, horizon: horizon, width: width, count: count, mood, seconds: seconds)
            }
        }
        .frame(width: (width * 3.6).rounded(.up) + 1, height: 64).offset(x: left, y: top)
    }
}

/// The cloud over a sky whose reading is old. It keeps still: nothing new has
/// come in, and a moving page would suggest otherwise.
struct SkyClouds: View {
    let mood: SkyMood
    let sky: CGSize

    var body: some View {
        Canvas { ctx, _ in
            for first in [0, 1] { SkyPaint.clouds(ctx, sky, mood, first: first) }
        }
        .frame(width: sky.width, height: sky.height)
    }
}
