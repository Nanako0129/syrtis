import MobileCore
import SwiftUI

/// One quota moved through time, from now to its reset. The sentence speaks of
/// now; the figure and the graphic are of the moment looked at.
public struct WatchAhead: View {
    let model: HomeModel
    let look: WatchLook
    @Binding var ahead: Double?
    /// What the bars above take, where nothing says so itself.
    let top: CGFloat?

    public init(_ model: HomeModel, _ look: WatchLook, ahead: Binding<Double?>, top: CGFloat? = nil) {
        self.top = top
        self.model = model
        self.look = look
        _ahead = ahead
    }

    public var body: some View {
        if let actual = model.actual {
            let shown = model.lookingAhead(ahead)
            let reading = shown.hero ?? actual
            GeometryReader { proxy in
                let (insets, floor) = (proxy.safeAreaInsets, CGFloat(66))
                let above = top ?? insets.top
                VStack(alignment: .leading, spacing: 0) {
                    Figure(
                        reading: reading,
                        label: ahead == nil ? Copy.windowName(actual) : Copy.remainingLabel(reading, now: model.clock),
                        now: shown.now, look: look, width: proxy.size.width - 28, isAhead: ahead != nil)
                        .frame(height: floor)
                    Text(Copy.verdict(actual, now: model.clock)).font(.system(size: 17, weight: .semibold))
                        .foregroundStyle(look.words(actual).tone(actual)).padding(.top, 6)
                    if WatchMoments(actual, now: model.clock) != nil {
                        TimeStrip(reading: actual, now: model.clock, look: look, ahead: $ahead).padding(.vertical, 4)
                    }
                    HStack {
                        Text(Copy.now)
                        Spacer(minLength: 4)
                        Text(Copy.resetLine(actual, now: model.clock) ?? "")
                    }
                    .font(.system(size: 12)).foregroundStyle(look.words(actual).secondary)
                }
                .lineLimit(1).minimumScaleFactor(0.7).padding(.horizontal, 14)
                .background(alignment: .topLeading) {
                    let whole = CGSize(
                        width: proxy.size.width + insets.leading + insets.trailing, height: proxy.size.height + above + insets.bottom)
                    look.scene(reading, floor: above + floor, whole, shown.now).offset(x: -insets.leading, y: -above)
                }
            }
        }
    }
}

/// Where on the way to the reset something happens, and how far one step goes.
public struct WatchMoments: Equatable, Sendable {
    /// 0...1 of the way. Nil when it lasts.
    public let runsOut: Double?
    /// Of the way; a step is a round number of minutes, some 60 in all.
    public let step: Double

    /// Nil when there is nothing to look ahead by.
    public init?(_ reading: WindowReading, now: Date) {
        guard reading.canLookAhead(from: now), let reset = reading.resetsAt else { return nil }
        let span = reset.timeIntervalSince(now)
        runsOut = reading.runsOutAt.map { $0.timeIntervalSince(now) / span }.flatMap { (0..<1).contains($0) ? $0 : nil }
        let minutes = [1.0, 2, 5, 10, 15, 30, 60, 120, 180, 360, 720]
        let wanted = span / 60 / 60
        step = min(1, (minutes.first { $0 >= wanted } ?? 720) * 60 / span)
    }

    /// Now, running out, the reset, and now again.
    public func next(after ahead: Double?) -> Double? {
        let stops = [runsOut, 1].compactMap(\.self)
        // The crown may leave it a hair before the stop it is on. Never as much
        // as the way to the next one, which in a month's window can be short.
        let end = runsOut ?? 1
        let slack = min(0.001, end / 2, runsOut == nil ? 1 : (1 - end) / 2)
        return stops.first { $0 > (ahead ?? 0) + slack }
    }
}

/// From now to the reset. Running out is a filled triangle and the reset an open
/// ring, so that shape tells them apart.
struct TimeStrip: View {
    let reading: WindowReading
    let now: Date
    let look: WatchLook
    @Binding var ahead: Double?

    var body: some View {
        let palette = look.palette
        let end = WatchMoments(reading, now: now)?.runsOut
        GeometryReader { proxy in
            let width = proxy.size.width
            ZStack(alignment: .leading) {
                Capsule().fill(palette.dim).frame(height: 3)
                Capsule().fill(palette.line).frame(width: width * (end ?? 1), height: 3)
                Circle().strokeBorder(palette.ink, lineWidth: 2).background(Circle().fill(.black)).frame(width: 9, height: 9)
                    .offset(x: width - 9)
                if let end {
                    Image(systemName: "triangle.fill").font(.system(size: 8)).foregroundStyle(look.tone(reading))
                        .offset(x: width * end - 5, y: -1)
                }
                Circle().fill(palette.ink).frame(width: 13, height: 13).offset(x: (width - 13) * (ahead ?? 0))
            }
            .frame(height: proxy.size.height)
            .contentShape(Rectangle().inset(by: -10))
            .gesture(
                DragGesture(minimumDistance: 2).onChanged { ahead = min(max($0.location.x / width, 0), 1) })
        }
        .frame(height: 14).accessibilityHidden(true)
    }
}
