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

    /// Tells the figures in a page that a finger is moving them.
    public func followsFinger(_ isHeld: Bool) -> some View { modifier(FollowsFinger(isHeld: isHeld)) }
}

extension EnvironmentValues {
    @Entry var followsFinger = false
}

/// The system blurs each digit it rolls, on the main thread. Under a finger
/// that is a new blur for every step: more than half of all the work while a
/// quota was dragged. There the digits just change.
private struct Rolling: ViewModifier {
    let value: Double
    @Environment(\.followsFinger) private var followsFinger
    func body(content: Content) -> some View {
        content.contentTransition(followsFinger ? .identity : .numericText(value: value))
    }
}

private struct FollowsFinger: ViewModifier {
    let isHeld: Bool
    /// Lasts a little longer than the hold, for the way back.
    @State private var lingers = false
    func body(content: Content) -> some View {
        content.environment(\.followsFinger, isHeld || lingers)
            .task(id: isHeld) {
                if isHeld {
                    lingers = true
                } else if lingers {
                    try? await Task.sleep(for: .milliseconds(600))
                    if !Task.isCancelled { lingers = false }
                }
            }
    }
}
