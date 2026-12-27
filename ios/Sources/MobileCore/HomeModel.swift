import Foundation

/// How the window on the home screen stands. Exactly one applies.
public enum QuotaState: String, CaseIterable, Sendable {
    /// Half or less left, and it lasts to the reset.
    case normal
    /// More than half left, and it lasts to the reset.
    case plenty
    /// Predicted to run out before the reset.
    case runsOutEarly
    /// 10% or less left.
    case critical
    /// The predicted moment has passed and no newer reading says otherwise.
    case likelyEmpty
    /// The computer has not been heard from; only the last reading is known.
    case stale
    /// Everything has reset since the last reading, so nothing is known.
    case reset
    /// No windows at all.
    case empty
    /// There are some, and the reader hid every one.
    case hidden
    /// Accounts were read, and all they have is a balance without a percentage.
    case balanceOnly

    public var isUrgent: Bool { self == .critical || self == .likelyEmpty }
    public var warns: Bool { self == .runsOutEarly || isUrgent }
}

/// One quota window as it stands at a given moment.
public struct WindowReading: Equatable, Sendable, Identifiable {
    static let separator = "\u{1F}"
    public var id: String { cardID + Self.separator + windowID }
    public var cardID: String
    public var windowID: String
    public var provider: String
    /// Set only when another card in the snapshot is the same provider, so a
    /// view can tell the two apart and otherwise says nothing.
    public var account: String?
    /// Set for widgets only: the letter of the login, when there are several.
    public var mark: String?
    public var kind: WindowKind
    public var label: String?
    /// Nil once the window has reset: the old figure says nothing about now.
    public var remaining: Double?
    public var resetsAt: Date?
    public var durationSeconds: Double?
    /// Nil when the reading is stale or the window has reset, so no view can
    /// show a prediction that nothing supports.
    public var runsOutAt: Date?
    /// Positive is reserve, negative is ahead of pace. Nil with `runsOutAt`'s
    /// rules, or when the computer had no pace.
    public var paceDelta: Double?
    /// The chance in percent of not lasting, when the computer knows one. No
    /// sentence may promise that such a window lasts.
    public var runOutRisk: Int?
    public var readAt: Date
    public var isStale: Bool
    public var hasReset: Bool
    /// The predicted moment has passed while the reading is still fresh.
    public var isPastRunOut = false
    /// Set when `remaining` is not a reading but what may be left by then.
    public var projectedAt: Date?
    /// What the pace the reader has assumed leaves at the reset. Nil when it
    /// does not last that long, or when no pace is assumed.
    public var expectedAtReset: Double?
    /// Percent used per second, when the reader has assumed another pace or
    /// looks ahead.
    var assumedRate: Double?

    /// Rounded for display, and the figure every "10% or less" rule uses, so a
    /// window never reads 10% while being treated as 11%.
    public var shownPercent: Int? { remaining.map { Int($0.rounded()) } }

    public var startsAt: Date? {
        guard let resetsAt, let durationSeconds else { return nil }
        return resetsAt.addingTimeInterval(-durationSeconds)
    }

    /// Seconds between running out and the reset, when there is such a gap.
    public var gapSeconds: Double? {
        guard let runsOutAt, let resetsAt, runsOutAt < resetsAt else { return nil }
        return resetsAt.timeIntervalSince(runsOutAt)
    }

    /// Predicted to end before its reset. Ending exactly at the reset lasts.
    var runsOutEarly: Bool {
        guard let runsOutAt else { return false }
        return resetsAt.map { runsOutAt < $0 } ?? true
    }
}

public enum Freshness {
    /// Past this a reading is history, not status.
    public static let limit: TimeInterval = 30 * 60
    /// The same for a widget, which the system draws when it likes: with the
    /// app's limit it would call a reading old that is simply not drawn yet.
    public static let widgetLimit: TimeInterval = 45 * 60
    /// How far ahead of the phone a computer's clock may run.
    public static let clockSkew: TimeInterval = 5 * 60

    public static func isStale(readAt: Date, now: Date, limit: TimeInterval = limit) -> Bool {
        let age = now.timeIntervalSince(readAt)
        return age > limit || age < -clockSkew
    }
}

/// The one line about every window that is not the main one.
public enum OthersSummary: Equatable, Sendable {
    case none
    case runOutEarly(Int)
    case nearlyGone(Int)
    /// Something is stale, has reset, has no pace or may not last, so no promise is made.
    case readAt(Date)
    case allLast
}

/// Today's figure and how it may be labelled.
public struct TodayFigure: Equatable, Sendable {
    public enum Label: Equatable, Sendable {
        case today
        case todayUntil(Date)
        case day(DayKey)
    }
    public var usd: Double
    public var tokens: Int64
    public var label: Label
}

public struct HomeModel: Equatable, Sendable {
    /// The moment the graphic shows. Ahead of `clock` while the reader looks ahead.
    public var now: Date
    /// The real time, for every sentence.
    public var clock: Date
    /// Always of the real reading: looking ahead does not change it.
    public var state: QuotaState
    /// What the graphic shows: the main window as it is, or as it may become.
    public var hero: WindowReading?
    /// The main window as it is, for every sentence.
    public var actual: WindowReading?
    /// The hero's card, for the plan name and account label.
    public var plan: String?
    public var accountLabel: String?
    /// Every other window, in the computer's order.
    public var others: [WindowReading]
    public var othersSummary: OthersSummary
    public var today: TodayFigure
    public var sourceName: String

    /// `assumingStale` treats every reading as old, whatever its age, for a
    /// view that will stay up after `now` with nothing to redraw it. `focus` is
    /// the window the reader wants first, whatever the others do.
    public init(_ snapshot: QuotaSnapshot, now: Date, focus: String? = nil, assumingStale: Bool = false, freshFor: TimeInterval = Freshness.limit) {
        let readings = snapshot.readings(now: now, assumingStale: assumingStale, freshFor: freshFor)
        let wanted = readings.filter { $0.id == focus }
        let (hero, state) = Self.pickHero(wanted.isEmpty ? readings : wanted)
        let others = readings.filter { $0.id != hero?.id }
        let card = snapshot.cards.first { $0.id == hero?.cardID }
        self.now = now
        self.clock = now
        self.state = state == .empty && snapshot.hasOnlyBalances ? .balanceOnly : state
        self.hero = hero?.settled
        self.actual = hero?.settled
        self.plan = card?.plan
        self.accountLabel = hero?.account
        self.others = others.map(\.settled)
        self.othersSummary = Self.summarise(others)
        self.today = snapshot.usage.figure(now: now, freshFor: freshFor)
        self.sourceName = Copy.computer(snapshot.source.name)
    }

    /// The page as it may be `fraction` of the way from now to the reset, at
    /// the present pace. Nil, or a window with no pace, leaves it as it is.
    public func lookingAhead(_ fraction: Double?) -> HomeModel {
        guard let fraction, let next = hero?.projected(fraction, from: clock) else { return self }
        var model = self
        (model.hero, model.now) = (next.0, next.1)
        return model
    }

    /// Tiers from most to least pressing; the first that has a window wins.
    /// Within a tier the earliest listed window wins a tie.
    static func pickHero(_ all: [WindowReading]) -> (WindowReading?, QuotaState) {
        let live = all.filter { !$0.isStale && !$0.hasReset }

        let early = live.filter(\.runsOutEarly)
        // `runsOutAt` only ever moves from ahead of now to behind it, so taking
        // the earliest across both tiers also puts the passed ones first.
        if let next = early.firstMin(by: { $0.runsOutAt! }) {
            if next.isPastRunOut { return (next, .likelyEmpty) }
            return (next, next.isLow ? .critical : .runsOutEarly)
        }
        if let low = live.filter(\.isLow).firstMin(by: { $0.remaining! }) { return (low, .critical) }

        let calm = live.filter { $0.kind == .session }.firstMin(by: { $0.remaining! })
            ?? live.firstMin(by: { $0.remaining! })
        if let calm { return (calm, calm.remaining! > 50 ? .plenty : .normal) }

        let old = all.filter { $0.isStale && !$0.hasReset }
        if let last = old.filter({ $0.kind == .session }).firstMin(by: { $0.remaining! })
            ?? old.firstMin(by: { $0.remaining! })
        {
            return (last, .stale)
        }
        // Everything left has reset. Latest reset first.
        if let done = all.firstMin(by: { -$0.resetsAt!.timeIntervalSince1970 }) { return (done, .reset) }
        return (nil, .empty)
    }

    static func summarise(_ others: [WindowReading]) -> OthersSummary {
        guard !others.isEmpty else { return .none }
        let early = others.filter { !$0.isStale && !$0.hasReset && $0.runsOutEarly }.count
        if early > 0 { return .runOutEarly(early) }
        let low = others.filter { !$0.isStale && !$0.hasReset && $0.isLow }.count
        if low > 0 { return .nearlyGone(low) }
        if others.contains(where: { $0.isStale || $0.hasReset || $0.paceDelta == nil || $0.runOutRisk != nil }) {
            return .readAt(others.map(\.readAt).min()!)
        }
        return .allLast
    }
}

extension QuotaSnapshot {
    /// Nothing at all, for a view that has to draw something.
    public static func waiting(now: Date) -> QuotaSnapshot {
        let day = DayKey(now, in: .autoupdatingCurrent).text
        return QuotaSnapshot(
            generatedAt: now, source: .init(id: "none", name: ""), cards: [],
            usage: UsageSummary(
                day: day, timeZone: TimeZone.autoupdatingCurrent.identifier, readAt: now, usd: 0, tokens: 0,
                models: [], devices: [], days: [.init(day: day, usd: 0, tokens: 0)]))
    }
}

extension WindowReading {
    /// Percent used per second from here on: down to nothing at the predicted
    /// moment, or else the window's average so far. Nil without a pace from the
    /// computer, and when it says the window lasts though that average would
    /// not: two answers on one page would leave the reader with none.
    func rate(from now: Date) -> Double? {
        if let assumedRate { return assumedRate }
        guard let remaining, paceDelta != nil, !isStale, !hasReset else { return nil }
        if let runsOutAt { return runsOutAt > now ? remaining / runsOutAt.timeIntervalSince(now) : nil }
        guard let average, let resetsAt else { return nil }
        return remaining - average * resetsAt.timeIntervalSince(min(readAt, now)) >= 0 ? average : nil
    }

    /// Percent used per second from the start to the reading. What is left was
    /// true then, so waiting for the next reading does not make it slower.
    private var average: Double? {
        guard let remaining, let startsAt else { return nil }
        // A window nobody has used can begin with its first reading.
        if remaining >= 100 { return 0 }
        guard readAt > startsAt else { return nil }
        return (100 - remaining) / readAt.timeIntervalSince(startsAt)
    }

    /// What the pace leaves at the reset, for a drawing that goes on to it. Nil
    /// when it runs out before, or when there is nothing to go by.
    public func leftAtReset(from now: Date) -> Double? {
        if let expectedAtReset { return expectedAtReset }
        guard let remaining, paceDelta != nil, runsOutAt == nil, let resetsAt, let rate = rate(from: now) else { return nil }
        return max(0, remaining - rate * resetsAt.timeIntervalSince(now))
    }

    /// What looking ahead goes by. The reader may put any quota first and expects
    /// to be able to move it, so without a pace it is the average so far, though
    /// never more than lasts: that it runs out is for the computer to say.
    private func lookAheadRate(from now: Date) -> Double? {
        if let rate = rate(from: now) { return rate }
        guard let remaining, !isStale, !hasReset, runsOutAt == nil, let average, let resetsAt, resetsAt > now
        else { return nil }
        // Short of nothing by one, or the figure would say what no sentence does.
        return min(average, max(0, remaining - 1) / resetsAt.timeIntervalSince(now))
    }

    /// Whether there is a reset to look ahead to, and something to go by.
    public func canLookAhead(from now: Date) -> Bool {
        lookAheadRate(from: now) != nil && resetsAt.map { $0 > now } == true
    }

    func projected(_ fraction: Double, from now: Date) -> (WindowReading, Date)? {
        guard let remaining, let resetsAt, resetsAt > now, let rate = lookAheadRate(from: now) else { return nil }
        // Stops a minute short, so that the reset itself never reads as 0%. Up to
        // there a share of the way is that share of the time, as for the marks.
        let whole = resetsAt.timeIntervalSince(now)
        let span = min(whole * min(max(fraction, 0), 1), max(0, whole - 60))
        var reading = self
        reading.remaining = max(0, remaining - rate * span)
        // The same slope from there on: this figure was never read.
        reading.assumedRate = rate
        reading.projectedAt = now.addingTimeInterval(span)
        return (reading, now.addingTimeInterval(span))
    }

    func slowed(by share: Double, from now: Date) -> WindowReading {
        guard let remaining, let rate = rate(from: now), share < 1 else { return self }
        var reading = self
        let slower = rate * (1 - share)
        reading.assumedRate = slower
        let end = now.addingTimeInterval(remaining / slower)
        reading.runsOutAt = resetsAt.map { end < $0 } ?? true ? end : nil
        reading.expectedAtReset = reading.runsOutAt == nil
            ? resetsAt.map { max(0, remaining - slower * $0.timeIntervalSince(now)) } : nil
        return reading
    }

    /// How much more slowly it has to be used to last to the reset, 0...1. Nil
    /// when it already does, or when nothing is left to save.
    public func slowdownToLast(from now: Date) -> Double? {
        guard let runsOutAt, let resetsAt, runsOutAt > now, runsOutAt < resetsAt else { return nil }
        return 1 - runsOutAt.timeIntervalSince(now) / resetsAt.timeIntervalSince(now)
    }

    /// A figure shown as 0% is called used up, while the moment predicted for
    /// that may still be minutes ahead. Dropped only once the main window has
    /// been chosen, for which it counts.
    var settled: WindowReading {
        var reading = self
        if shownPercent == 0 { reading.runsOutAt = nil }
        return reading
    }
    var isLow: Bool { (shownPercent ?? 100) <= 10 }
}

extension Array {
    /// Unlike `min(by:)`, the first of equal elements is guaranteed.
    fileprivate func firstMin<Key: Comparable>(by key: (Element) -> Key) -> Element? {
        guard var best = first else { return nil }
        for element in dropFirst() where key(element) < key(best) { best = element }
        return best
    }
}

extension QuotaSnapshot {
    public func readings(
        now: Date, assumingStale: Bool = false, freshFor: TimeInterval = Freshness.limit
    ) -> [WindowReading] {
        let cardsPerProvider = Dictionary(grouping: cards, by: \.provider).mapValues(\.count)
        return cards.flatMap { card -> [WindowReading] in
            let stale = assumingStale || Freshness.isStale(readAt: card.readAt, now: now, limit: freshFor)
            return card.windows.map { window in
                let reset = window.resetsAt.map { card.readAt < $0 && $0 <= now } ?? false
                let known = !stale && !reset
                var reading = WindowReading(
                    cardID: card.id, windowID: window.id, provider: card.provider,
                    account: cardsPerProvider[card.provider]! > 1 ? card.accountName ?? card.plan : nil,
                    kind: window.kind, label: window.label,
                    remaining: reset ? nil : window.remaining, resetsAt: window.resetsAt,
                    durationSeconds: window.durationSeconds,
                    runsOutAt: known ? window.pace?.runsOutAt : nil,
                    paceDelta: known ? window.pace?.deltaPercent : nil,
                    runOutRisk: known ? window.pace?.runOutRisk : nil,
                    readAt: card.readAt, isStale: stale, hasReset: reset)
                reading.isPastRunOut = reading.runsOutAt.map { $0 <= now } ?? false
                return reading
            }
        }
    }

    /// Every later moment at which some view would read differently for a
    /// reason other than a countdown. Widgets get one timeline entry for each,
    /// so none keeps a prediction after the facts behind it expire.
    public func transitionDates(after now: Date, freshFor: TimeInterval = Freshness.limit) -> [Date] {
        var dates: Set<Date> = []
        for card in cards {
            let times = card.windows.flatMap { [$0.pace?.runsOutAt, $0.resetsAt] }.compactMap(\.self)
            dates.formUnion(times)
            for time in times + [card.readAt] { dates.formUnion(Copy.rewordings(of: time)) }
        }
        for readAt in cards.map(\.readAt) + [usage.readAt] {
            dates.insert(readAt.addingTimeInterval(freshFor + 1))
            // A computer's fast clock is believed from here on.
            dates.insert(readAt.addingTimeInterval(-Freshness.clockSkew))
        }
        if let zone = TimeZone(identifier: usage.timeZone) {
            let calendar = DayKey.calendar(zone)
            if let midnight = calendar.nextDate(
                after: now, matching: DateComponents(hour: 0), matchingPolicy: .nextTime)
            {
                dates.insert(midnight)
            }
        }
        return dates.filter { $0 > now }.sorted()
    }
}

extension UsageSummary {
    public var zone: TimeZone { TimeZone(identifier: timeZone) ?? .current }

    public func figure(now: Date, freshFor: TimeInterval = Freshness.limit) -> TodayFigure {
        let label: TodayFigure.Label
        if DayKey(now, in: zone).text != day {
            label = .day(DayKey(day)!)
        } else if Freshness.isStale(readAt: readAt, now: now, limit: freshFor) {
            label = .todayUntil(readAt)
        } else {
            label = .today
        }
        return TodayFigure(usd: usd, tokens: tokens, label: label)
    }
}
