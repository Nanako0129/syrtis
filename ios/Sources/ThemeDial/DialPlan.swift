import Foundation
import MobileCore

/// Where a window sits on the dial, in degrees clockwise from 12 o'clock.
/// Angles are unwrapped, so an arc across noon or midnight still runs forward.
struct DialPlan: Equatable {
    enum Face: Equatable {
        /// A 12-hour clock.
        case clock
        /// One turn is the whole window, because a clock would lap itself.
        case span(start: Date, end: Date)
    }
    enum Part: Equatable {
        case past
        /// After the last reading of a computer that has gone quiet.
        case unheard
        /// Until the quota ends, or until the reset when it lasts.
        case left
        /// Until the reset, with nothing known about whether it lasts.
        case unpaced
        /// Nothing left, still waiting for the reset.
        case gap
    }
    struct Arc: Equatable {
        var part: Part
        var from: Double
        var to: Double
    }

    static let halfDay: TimeInterval = 12 * 3600

    var face = Face.clock
    private(set) var arcs: [Arc] = []
    /// Nil once a window drawn as one turn is over.
    var hand: Double?
    var start: Date?
    var reset: Date?
    var runsOut: Date?
    /// When the arc for what is left ends: at `runsOut`, or else at the reset.
    private(set) var end: Date?
    private(set) var now: Date
    /// Where the arcs and the scale stop while the page draws itself in.
    private(set) var head: Double?
    /// Kept, because finding midnights is too slow for every frame.
    private(set) var marks = Marks()
    private let reading: WindowReading?
    private let zone: TimeZone
    /// Whole turns between the zone's epoch and `now`, kept out of the angles.
    private var turns = 0.0

    init(_ reading: WindowReading?, now: Date, zone: TimeZone = Copy.zone) {
        self.zone = zone
        self.now = now
        self.reading = reading
        turns = (clockAngle(now) / 360).rounded(.down) * 360
        hand = angle(now)
        defer { marks = findMarks() }
        guard let reading else { return }

        if let from = reading.startsAt, let to = reading.resetsAt, to.timeIntervalSince(from) > Self.halfDay {
            face = .span(start: from, end: to)
            hand = now > to || now < from ? nil : angle(now)
        }
        let ends = [reading.startsAt, reading.resetsAt, reading.runsOutAt, now].compactMap(\.self)
        if face == .clock, ends.max()!.timeIntervalSince(ends.min()!) > Self.halfDay { return }
        start = reading.startsAt
        reset = reading.resetsAt
        runsOut = reading.gapSeconds == nil && reset != nil ? nil : reading.runsOutAt
        end = runsOut ?? reset
        layArcs()
    }

    private mutating func layArcs() {
        arcs = []
        guard let reading else { return }
        func add(_ part: Part, _ from: Date?, _ to: Date?) {
            guard let from, let to, from < to else { return }
            arcs.append(Arc(part: part, from: angle(from), to: angle(to)))
        }
        if reading.hasReset {
            add(.past, start, reset)
        } else if reading.isStale {
            let heard = min(reading.readAt, now)
            add(.past, start, heard)
            add(.unheard, heard, reset)
        } else if reading.remaining == 0 {
            add(.past, start, now)
            add(.gap, now, reset)
        } else {
            add(.past, start, min(now, end ?? now))
            add(reading.paceDelta == nil && runsOut == nil ? .unpaced : .left, now, end)
            add(.gap, end, reset)
        }
    }

    /// "Now", or the moment being looked ahead to.
    var handLabel: String { reading?.projectedAt.map { Copy.moment($0, now: now) } ?? Copy.now }

    /// How far the hand still turns until the reset.
    static func turn(_ reading: WindowReading, now: Date) -> Double {
        guard let reset = reading.resetsAt else { return 0 }
        let plan = DialPlan(reading, now: now)
        return plan.angle(reset) - plan.angle(now)
    }

    // MARK: Motion

    /// Puts the hand and the end somewhere on their way here from an older
    /// reading. The times to be written keep their real values.
    mutating func move(now moving: Date, end movingEnd: Date) {
        let latest = now
        // After hours in the background the hand is right at once, instead of
        // running through all the times in between.
        now = max(latest.addingTimeInterval(-60), min(moving, latest))
        if hand != nil { hand = angle(now) }
        // An end left over from another window is kept inside this one.
        end = end.map { min(reset ?? .distantFuture, max(movingEnd, min($0, latest))) }
        layArcs()
    }

    /// Cuts the arcs off at a share of the way to their end, counted from the
    /// hand or from the start of the window.
    mutating func reveal(_ share: Double, fromStart: Bool) {
        guard share < 1, let first = arcs.first, let last = arcs.last else { return }
        let from = fromStart ? first.from : min(hand ?? last.to, last.to)
        let head = from + (last.to - from) * share
        arcs = arcs.filter { $0.from < head }.map { Arc(part: $0.part, from: $0.from, to: min($0.to, head)) }
        self.head = head
    }

    func angle(_ date: Date) -> Double {
        switch face {
        case .clock: clockAngle(date) - turns
        case .span(let start, let end):
            date.timeIntervalSince(start) / end.timeIntervalSince(start) * 360
        }
    }

    /// Half a degree a minute on the wall clock of `zone`.
    private func clockAngle(_ date: Date) -> Double {
        (date.timeIntervalSince1970 + Double(zone.secondsFromGMT(for: date))) / 120
    }

    // MARK: Scale

    struct Mark: Equatable {
        var angle: Double
        var text: String
    }
    struct Marks: Equatable {
        var minor: [Double] = []
        var major: [Double] = []
        var labels: [Mark] = []
        /// Every third tick, for a dial too small for all of them.
        var sparse: [Double] { minor.enumerated().filter { $0.offset % 3 == 2 }.map(\.element) }
    }

    /// Five-minute ticks on a clock. On a long window, ticks at real hours and
    /// midnights, which rarely fall on even fractions of the turn.
    private func findMarks() -> Marks {
        guard case .span(let start, let end) = face else {
            return Marks(
                minor: (0..<144).filter { $0 % 12 != 0 }.map { Double($0) * 2.5 },
                major: (0..<12).map { Double($0) * 30 },
                labels: [12, 3, 6, 9].map { Mark(angle: Double($0 % 12) * 30, text: String($0)) })
        }
        let days = end.timeIntervalSince(start) / 86_400
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone
        var marks = Marks()
        func every(_ minutes: Int, in midnight: Date) -> [Date] {
            stride(from: minutes, to: 1440, by: minutes).compactMap {
                calendar.date(bySettingHour: $0 / 60, minute: $0 % 60, second: 0, of: midnight)
            }.filter { $0 > start && $0 < end }
        }
        var midnight = calendar.startOfDay(for: start)
        while midnight < end {
            let key = DayKey(midnight, in: zone)
            let inside = midnight > start
            if days <= 2 {
                let sixes = every(360, in: midnight)
                marks.minor += every(20, in: midnight).filter { !sixes.contains($0) }.map(angle)
                marks.major += (sixes + (inside ? [midnight] : [])).map(angle)
                marks.labels += (sixes + (inside ? [midnight] : [])).map {
                    Mark(angle: angle($0), text: String(calendar.component(.hour, from: $0)))
                }
            } else if days <= 10 {
                marks.minor += every(120, in: midnight).map(angle)
                if inside { marks.major.append(angle(midnight)) }
                // A weekday names the stretch between two midnights.
                let noon = midnight.addingTimeInterval(Self.halfDay)
                if noon > start, noon < end {
                    marks.labels.append(Mark(angle: angle(noon), text: Copy.weekdayShort(key.weekday)))
                }
            } else {
                if days <= 40 { marks.minor += every(360, in: midnight).map(angle) }
                if inside, days <= 40 || key.day == 1 {
                    marks.major.append(angle(midnight))
                    if days <= 40, key.day % 5 == 0 {
                        marks.labels.append(Mark(angle: angle(midnight), text: String(key.day)))
                    }
                }
            }
            midnight = calendar.date(byAdding: .day, value: 1, to: midnight)!
        }
        return marks
    }
}
