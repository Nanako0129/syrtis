import Foundation
import MobileCore

/// One window's share over time, as far as the snapshot supports it.
struct Flow {
    enum Phase { case past, ahead, held, fresh }

    /// 0...1 at `anchor`; nil once the window has reset.
    let level: Double?
    /// The moment `level` describes.
    let anchor: Date
    let startsAt: Date?
    let runsOutAt: Date?
    let resetsAt: Date?
    let now: Date
    let isStale: Bool
    let isLow: Bool
    /// The share left at the reset when the window lasts that long; nil when
    /// nothing says how it will go.
    private let endLevel: Double?

    /// `remaining` stands in for the reading's own while one figure gives way
    /// to the next.
    init(_ reading: WindowReading, now: Date, remaining: Double? = nil) {
        level = reading.remaining.map { (remaining ?? $0) / 100 }
        // A reading that is no longer current belongs to when it was taken.
        anchor = reading.isStale || reading.isPastRunOut ? min(reading.readAt, now) : now
        startsAt = reading.startsAt
        resetsAt = reading.resetsAt
        let predicted = reading.runsOutAt.flatMap { end in reading.resetsAt.map { end < $0 } ?? true ? end : nil }
        // At 0% there is nothing left to predict: the empty stretch has begun.
        runsOutAt = predicted ?? (reading.shownPercent == 0 && !reading.isStale ? anchor : nil)
        self.now = now
        isStale = reading.isStale
        isLow = (reading.shownPercent ?? 100) <= 10

        if let expected = reading.expectedAtReset {
            endLevel = expected / 100
        } else if let level, reading.paceDelta != nil, runsOutAt == nil, let start = startsAt, let reset = resetsAt,
            anchor > start
        {
            // Only the slope of a line: the computer already says it lasts.
            let burn = (1 - level) / anchor.timeIntervalSince(start)
            endLevel = max(0, level - burn * reset.timeIntervalSince(anchor))
        } else {
            endLevel = nil
        }
    }

    var isPastRunOut: Bool { runsOutAt.map { $0 <= now } ?? false }

    /// A figure with nothing to say how it goes from here.
    var isHeld: Bool { level != nil && runsOutAt == nil && endLevel == nil }

    /// How long the empty stretch is in a drawing that begins at `start`.
    func gapText(from start: Date = .distantPast) -> String? {
        guard let runsOutAt, let resetsAt else { return nil }
        return Copy.gap(from: max(runsOutAt, start), to: resetsAt)
    }

    /// Where the lines of the current period stop.
    var end: Date? { runsOutAt ?? resetsAt }

    func at(_ date: Date) -> (share: Double, phase: Phase)? {
        if let resetsAt, date >= resetsAt { return (1, .fresh) }
        guard let level else { return nil }
        if date < anchor {
            guard let startsAt, date >= startsAt else { return nil }
            let passed = date.timeIntervalSince(startsAt) / anchor.timeIntervalSince(startsAt)
            return (1 - (1 - level) * passed, .past)
        }
        if let runsOutAt {
            guard date < runsOutAt else { return nil }
            let left = runsOutAt.timeIntervalSince(date) / runsOutAt.timeIntervalSince(anchor)
            return (level * left, date < now ? .past : .ahead)
        }
        guard let endLevel, let resetsAt else { return (level, .held) }
        let passed = date.timeIntervalSince(anchor) / resetsAt.timeIntervalSince(anchor)
        return (level + (endLevel - level) * passed, .ahead)
    }

    /// How far ahead to draw when the reading names no reset.
    static func usualLength(_ kind: WindowKind) -> TimeInterval {
        switch kind {
        case .weekly, .model: 7 * 86_400
        case .monthly: 30 * 86_400
        case .session, .other: 5 * 3600
        }
    }
}

/// The stretch of time a drawing covers.
struct Span {
    var start: Date
    var end: Date
    var length: TimeInterval { end.timeIntervalSince(start) }

    /// From `start` to a little after the latest reset, so the new period
    /// shows; `tail` is that little, as a share of the whole.
    init(from start: Date, _ readings: [WindowReading], now: Date, tail: Double) {
        self.start = start
        let resets = readings.compactMap(\.resetsAt).filter { $0 > now }
        if let last = resets.max() {
            end = last.addingTimeInterval(max(60, last.timeIntervalSince(start)) * tail / (1 - tail))
        } else if let last = readings.compactMap(\.runsOutAt).filter({ $0 > now }).max() {
            end = last.addingTimeInterval(last.timeIntervalSince(start) * 0.3)
        } else {
            let first = readings.first
            let length = first?.durationSeconds ?? first.map { Flow.usualLength($0.kind) } ?? 5 * 3600
            end = now.addingTimeInterval(length * 0.6)
        }
    }
}

/// Round moments for the time axis.
enum Ticks {
    private static let hour = 3600.0
    private static let steps: [Double] = [
        0.25, 0.5, 1, 2, 3, 6, 12, 24, 48, 72, 168, 336,
    ].map { $0 * hour }

    /// `minimum` is the shortest time two ticks may be apart to stay legible.
    static func dates(_ span: Span, minimum: TimeInterval) -> [Date] {
        // Several days of bare clock times would not say which day.
        let floor = span.length > 30 * hour ? 24 * hour : 0
        let step = steps.first { $0 >= max(minimum, floor) } ?? steps.last!
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = Copy.zone
        let midnight = calendar.startOfDay(for: span.start)
        var dates: [Date] = []
        var index = 1
        while index < 2000 {
            // By calendar, so a clock change does not move every later tick.
            let date = step >= 24 * hour
                ? calendar.date(byAdding: .day, value: index * Int(step / (24 * hour)), to: midnight)!
                : midnight.addingTimeInterval(Double(index) * step)
            if date > span.end { break }
            if date > span.start { dates.append(date) }
            index += 1
        }
        return dates
    }

    static func label(_ date: Date, _ span: Span) -> String {
        span.length > 30 * hour ? Copy.date_(DayKey(date, in: Copy.zone)) : Copy.clock(date)
    }
}
