import SwiftUI

#if os(iOS)
    import UIKit

    /// Press, keep still for a moment, then move. The system's long press does
    /// the telling apart: a tap still opens what is under it, and a finger that
    /// moves at once still scrolls the page.
    private struct HoldGesture: UIGestureRecognizerRepresentable {
        let onChange: (CGPoint?) -> Void

        final class Coordinator: NSObject, UIGestureRecognizerDelegate {
            /// Beside a button's own press, but never beside a scroll.
            func gestureRecognizer(
                _ press: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer
            ) -> Bool { !(other is UIPanGestureRecognizer) }
        }
        func makeCoordinator(converter: CoordinateSpaceConverter) -> Coordinator { Coordinator() }
        func makeUIGestureRecognizer(context: Context) -> UILongPressGestureRecognizer {
            let press = UILongPressGestureRecognizer()
            press.minimumPressDuration = 0.22
            press.delegate = context.coordinator
            return press
        }
        func handleUIGestureRecognizerAction(_ press: UILongPressGestureRecognizer, context: Context) {
            switch press.state {
            case .began, .changed: onChange(context.converter.localLocation)
            case .ended, .cancelled, .failed: onChange(nil)
            default: break
            }
        }
    }
#endif

extension View {
    /// Reports the finger's place in this view while it is held, then nil.
    @ViewBuilder public func onHold(_ onChange: @escaping (CGPoint?) -> Void) -> some View {
        #if os(iOS)
            gesture(HoldGesture(onChange: onChange))
        #else
            self
        #endif
    }

    /// Holding this graphic and moving the way it moves looks ahead, from now
    /// to the reset. It is measured from where the finger went down, so it
    /// always starts at the present figure.
    public func looksAhead(
        _ reading: WindowReading?, now: Date, _ context: ThemeContext, by way: LookAheadWay = .right
    ) -> some View {
        modifier(LookAhead(isOn: reading?.canLookAhead(from: now) ?? false, context: context, way: way))
    }

    /// Holding a month's chart names the day under the finger. `day` maps a
    /// place in this view to a day of the month.
    public func readsDays(_ context: ThemeContext, _ day: @escaping (CGPoint) -> Int?) -> some View {
        modifier(ReadDays(context: context, day: day))
    }
}

private struct ReadDays: ViewModifier {
    let context: ThemeContext
    let day: (CGPoint) -> Int?

    func body(content: Content) -> some View {
        if context.rendering == .app, !context.isStatic {
            content.contentShape(Rectangle()).onHold { context.actions.readDay($0.flatMap(day)) }
                // A view that goes away in mid-hold may never hear the end of it.
                .onDisappear { context.actions.readDay(nil) }
        } else {
            content
        }
    }
}

extension View {
    /// The month in a sentence, and each day in turn for a reader who swipes up
    /// or down on it: the way to a day's figure without holding the chart.
    public func speaksDays(_ model: UsageModel, _ context: ThemeContext) -> some View {
        accessibilityLabel(model.summary)
            .accessibilityValue(
                model.selected.flatMap { day in
                    day.value.map { "\(Copy.date_(model.date(day.day))) \(model.text($0))" }
                } ?? "")
            .accessibilityAdjustableAction { direction in
                let step = direction == .increment ? 1 : -1
                // Past either end is the whole month again.
                context.actions.readDay(model.neighbour(step))
            }
    }
}

/// The way the finger goes for the graphic to follow it.
public enum LookAheadWay {
    /// Along a time axis.
    case right
    /// Something that falls or shrinks as the quota does, over a share of the
    /// graphic's height. To the left counts as less, too.
    case down(share: Double)
    /// A hand that turns clockwise by so many degrees until the reset.
    case turn(degrees: Double)
}

/// How far a held finger has come. Past either end the start moves along, so
/// that turning back shows at once.
struct LookAheadTrack {
    let way: LookAheadWay
    let size: CGSize
    private var start: CGPoint
    private var last: CGPoint
    private var turned = 0.0

    init(_ way: LookAheadWay, in size: CGSize, from point: CGPoint) {
        self.way = way
        self.size = size
        start = point
        last = point
    }

    mutating func move(to point: CGPoint) -> Double {
        defer { last = point }
        switch way {
        case .right:
            // The whole way is within reach of a thumb from the middle.
            let whole = max(size.width * 0.45, 1)
            start.x = max(min(start.x, point.x), point.x - whole)
            return (point.x - start.x) / whole
        case .down(let share):
            let whole = max(size.height * share, 60)
            start.x = min(max(start.x, point.x), point.x + whole)
            start.y = max(min(start.y, point.y), point.y - whole)
            return max(point.y - start.y, start.x - point.x) / whole
        case .turn(let degrees):
            func angle(_ at: CGPoint) -> Double { atan2(at.x - size.width / 2, size.height / 2 - at.y) * 180 / .pi }
            // At the very middle the least movement would be half a turn, and
            // so would leaving it.
            if [last, point].allSatisfy({ hypot($0.x - size.width / 2, $0.y - size.height / 2) > 24 }) {
                turned += (angle(point) - angle(last)).remainder(dividingBy: 360)
            }
            turned = min(max(turned, 0), max(degrees, 1))
            return turned / max(degrees, 1)
        }
    }
}

private struct LookAhead: ViewModifier {
    let isOn: Bool
    let context: ThemeContext
    let way: LookAheadWay
    @State private var track: LookAheadTrack?
    @State private var began: (point: CGPoint, at: Date)?
    @State private var size = CGSize.zero

    func body(content: Content) -> some View {
        if isOn, context.rendering == .app, !context.isStatic {
            content
                .onGeometryChange(for: CGSize.self) { $0.size } action: { size = $0 }
                .onHold { point in
                    guard let point else { return stop() }
                    let first = began ?? (point, .now)
                    began = first
                    if hypot(point.x - first.point.x, point.y - first.point.y) > 8 { context.actions.holdCounts() }
                    var track = track ?? LookAheadTrack(way, in: size, from: point)
                    context.actions.lookAhead(track.move(to: point))
                    self.track = track
                }
                // Resting on it is reading, a slow tap is not: a finger that
                // keeps still sends nothing more, so the time is kept here.
                .task(id: began?.at) {
                    guard began != nil else { return }
                    try? await Task.sleep(for: .milliseconds(450))
                    if !Task.isCancelled { context.actions.holdCounts() }
                }
                // A view that goes away in mid-hold may never hear the end of it.
                .onDisappear { if began != nil { stop() } }
        } else {
            content
        }
    }

    private func stop() {
        track = nil
        began = nil
        context.actions.lookAhead(nil)
    }
}

/// A word some readers will not know, with an explanation one tap away.
public struct TermText: View {
    public enum Term { case gap, pace }
    let text: String
    let term: Term
    let color: Color
    let size: CGFloat
    let context: ThemeContext
    @State private var isShown = false

    public init(_ text: String, _ term: Term, size: CGFloat = 13, color: Color, _ context: ThemeContext) {
        self.text = text
        self.term = term
        self.size = size
        self.color = color
        self.context = context
    }

    public var body: some View {
        Button { isShown = true } label: {
            HStack(spacing: 3) {
                Text(text)
                Image(systemName: "info.circle").font(context.font(size * 0.85)).opacity(0.7)
                    .accessibilityHidden(true)
            }
            .font(context.font(size)).foregroundStyle(color).lineLimit(1)
            // A larger target without moving the line it sits in.
            .padding(15).contentShape(Rectangle()).padding(-15)
        }
        .buttonStyle(.plain)
        #if !os(watchOS)
        .popover(isPresented: $isShown) {
            Text(Copy.explanation(term)).font(.footnote).padding().frame(idealWidth: 280)
                .fixedSize(horizontal: false, vertical: true)
                .presentationCompactAdaptation(.popover)
        }
        #endif
    }
}
