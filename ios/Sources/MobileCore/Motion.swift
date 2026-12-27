import SwiftUI

/// What may move on a screen, and how far along it is. The figures themselves
/// never count up: a number on screen is always the real one, and only the
/// drawing around it moves.
public struct Motion: Sendable {
    /// How much of the page's graphic has been drawn in, 0...1. It runs once,
    /// when a page first appears.
    public var reveal: Double
    /// Whether slow, endless motion such as a drifting waterline may run.
    public var drifts: Bool
    /// The seconds `Drift` reports when nothing drifts.
    public var restingPhase: Double
    /// Where the system's zoom from a quota to its details starts.
    public var zoom: Namespace.ID?

    public static let still = Motion()
    public init(reveal: Double = 1, drifts: Bool = false, restingPhase: Double = 0, zoom: Namespace.ID? = nil) {
        self.reveal = reveal
        self.drifts = drifts
        self.restingPhase = restingPhase
        self.zoom = zoom
    }

    /// The part of `reveal` that item `index` of `count` takes, so that a row
    /// draws in one after another. Each takes `share` of the whole time.
    public func stagger(_ index: Int, of count: Int, share: Double = 0.55) -> Double {
        Self.stagger(reveal, index, of: count, share: share)
    }
    public static func stagger(_ reveal: Double, _ index: Int, of count: Int, share: Double = 0.55) -> Double {
        guard count > 1 else { return reveal }
        let start = (1 - share) * Double(index) / Double(count - 1)
        return min(1, max(0, (reveal - start) / share))
    }
}

extension Animation {
    /// Drawing a page's graphic in.
    public static let reveal = Animation.smooth(duration: 0.9)
    /// A new reading, a theme or an appearance taking over.
    public static let change = Animation.smooth(duration: 0.45)
}

/// Draws `content` at every step between an old and a new value. A Canvas or a
/// computed layout does not animate by itself.
public struct Tween<Value: VectorArithmetic, Content: View>: View, @MainActor Animatable {
    public var animatableData: Value
    private let content: (Value) -> Content

    public init(_ value: Value, @ViewBuilder content: @escaping (Value) -> Content) {
        animatableData = value
        self.content = content
    }
    public var body: some View {
        #if DEBUG
            if FrameTimes.isOn { FrameTimes.all.append(ProcessInfo.processInfo.systemUptime) }
        #endif
        return content(animatableData)
    }
}

#if DEBUG
    /// When drawings were brought up to date, while someone is counting.
    @MainActor public enum FrameTimes {
        public static var isOn = false
        public static var all: [Double] = []
    }
#endif

extension Tween where Value == AnimatablePair<Double, Double> {
    public init(_ a: Double, _ b: Double, @ViewBuilder content: @escaping (Double, Double) -> Content) {
        self.init(AnimatablePair(a, b)) { content($0.first, $0.second) }
    }
}

/// Seconds that keep passing while the page may drift, at a rate low enough
/// for motion that is meant to be barely noticed. It pauses where it is and
/// goes on from there, so nothing jumps when the page is covered for a while.
public struct Drift<Content: View>: View {
    private let motion: Motion
    private let content: (Double) -> Content
    @State private var passed = 0.0
    @State private var since: Date?

    public init(_ context: ThemeContext, @ViewBuilder content: @escaping (Double) -> Content) {
        motion = context.motion
        self.content = content
    }
    public var body: some View {
        TimelineView(.animation(minimumInterval: 1 / 30, paused: !motion.drifts)) { time in
            content(motion.restingPhase + passed + (since.map { max(0, time.date.timeIntervalSince($0)) } ?? 0))
        }
        .onChange(of: motion.drifts, initial: true) {
            if motion.drifts {
                since = .now
            } else if let start = since {
                passed += Date.now.timeIntervalSince(start)
                since = nil
            }
        }
    }
}

extension View {
    /// Marks what a quota's details zoom out of.
    @ViewBuilder public func zoomSource(_ reading: WindowReading, _ context: ThemeContext) -> some View {
        if let zoom = context.motion.zoom {
            matchedTransitionSource(id: reading.id, in: zoom)
        } else {
            self
        }
    }

    /// Rolls the digits of a figure when a new reading replaces it.
    public func rolling(_ value: Double?) -> some View {
        modifier(Rolling(value: value ?? 0))
    }

    /// Notes the time between frames for as long as a finger moves something.
    /// Nothing in a release build.
    @ViewBuilder public func countsFrames(while isHeld: Bool, _ name: String) -> some View {
        #if DEBUG && os(iOS)
            onChange(of: isHeld) { if isHeld { FrameMeter.shared.start() } else { FrameMeter.shared.stop(name) } }
        #else
            self
        #endif
    }
}

/// The system's own rolling digits.
private struct Rolling: ViewModifier {
    let value: Double
    func body(content: Content) -> some View { content.contentTransition(.numericText(value: value)) }
}

#if DEBUG && os(iOS)
    /// Writes one line a hold to `holds.log`: how far apart the main thread's
    /// frames came, and the drawings'.
    @MainActor final class FrameMeter: NSObject {
        static let shared = FrameMeter()
        private var times: [Double] = []
        private var link: CADisplayLink?

        func start() {
            guard link == nil else { return }
            times = []
            FrameTimes.all = []
            FrameTimes.isOn = true
            link = CADisplayLink(target: self, selector: #selector(tick))
            link?.preferredFrameRateRange = .init(minimum: 80, maximum: 120, preferred: 120)
            link?.add(to: .main, forMode: .common)
        }

        func stop(_ name: String) {
            guard link != nil else { return }
            link?.invalidate()
            link = nil
            FrameTimes.isOn = false
            var drawn: [Double] = []
            for time in FrameTimes.all where time - (drawn.last ?? 0) > 0.002 { drawn.append(time) }
            let line = "\(Date.now.ISO8601Format()) \(name) | main \(Self.summary(times)) | drawn \(Self.summary(drawn))\n"
            let file = URL.documentsDirectory.appending(path: "holds.log")
            let old = (try? String(contentsOf: file, encoding: .utf8)) ?? ""
            try? (old.suffix(20_000) + line).write(to: file, atomically: true, encoding: .utf8)
        }

        @objc private func tick() { times.append(CACurrentMediaTime()) }

        private static func summary(_ times: [Double]) -> String {
            let gaps = zip(times.dropFirst(), times).map { ($0 - $1) * 1000 }.sorted()
            guard gaps.count > 10 else { return "-" }
            return String(
                format: "n=%d median=%.1f p95=%.1f over12=%d worst=%.1f", gaps.count, gaps[gaps.count / 2],
                gaps[gaps.count * 95 / 100], gaps.count { $0 > 12 }, gaps.last!)
        }
    }
#endif
