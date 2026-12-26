import Foundation

/// The quota detail screen: one card, its main window, and the rest.
public struct DetailModel: Equatable, Sendable {
    /// The moment the graphic shows. Ahead of `clock` while the reader looks ahead.
    public var now: Date
    /// The real time, for every sentence.
    public var clock: Date
    /// What the graphic shows: the main window as it is, or as it may become.
    public var hero: WindowReading
    /// The main window as it is, for every sentence.
    public var actual: WindowReading
    /// The window at the pace being tried, without looking ahead: what a
    /// drawing along time is made from.
    public var present: WindowReading
    public var state: QuotaState
    public var plan: String?
    public var accountLabel: String?
    public var credits: Int64?
    public var sourceName: String
    public var others: [WindowReading]

    /// Nil when the card is not in the snapshot or has no windows. `focus` is the
    /// window the reader wants first, when it is one of this card's.
    public init?(_ snapshot: QuotaSnapshot, cardID: String, now: Date, focus: String? = nil) {
        guard let card = snapshot.cards.first(where: { $0.id == cardID }) else { return nil }
        let readings = snapshot.readings(now: now).filter { $0.cardID == cardID }
        let wanted = readings.filter { $0.id == focus }
        let (hero, state) = HomeModel.pickHero(wanted.isEmpty ? readings : wanted)
        guard let hero else { return nil }
        self.now = now
        self.clock = now
        self.hero = hero.settled
        self.actual = hero.settled
        self.present = hero.settled
        self.state = state
        self.plan = card.plan
        self.accountLabel = card.accountName
        self.credits = card.credits
        self.sourceName = Copy.computer(snapshot.source.name)
        self.others = readings.filter { $0.id != hero.id }.map(\.settled)
    }

    public func lookingAhead(_ fraction: Double?) -> DetailModel {
        guard let fraction, let next = hero.projected(fraction, from: clock) else { return self }
        var model = self
        (model.hero, model.now) = next
        return model
    }

    /// How much slower it has to be used to last, when a reader could do that.
    public var slowdownNeeded: Double? {
        actual.slowdownToLast(from: clock).flatMap { $0 < 0.9 ? $0 : nil }
    }

    /// The same window used `share` more slowly from now on.
    public func slowed(by share: Double) -> DetailModel {
        // Without its control on the page nothing would say why.
        guard share > 0, slowdownNeeded != nil else { return self }
        var model = self
        model.hero = hero.slowed(by: share, from: clock)
        model.present = model.hero
        return model
    }
}

/// What costs are counted in. The reader's choice, for every usage screen.
public enum UsageUnit: String, CaseIterable, Sendable {
    case cost, tokens

    func value(_ usd: Double, _ tokens: Int64) -> Double { self == .cost ? usd : Double(tokens) }
    /// "$480.41" or "1.2B".
    public func text(_ value: Double) -> String { self == .cost ? Copy.usd(value) : Copy.count(value) }
    /// For axes and small labels: "$480" or "1.2B".
    public func short(_ value: Double) -> String { self == .cost ? Copy.usdRound(value) : Copy.count(value) }
}

/// The usage page: one month by day, and today's breakdown.
public struct UsageModel: Equatable, Sendable {
    public struct DayPoint: Equatable, Sendable, Identifiable {
        public var id: Int { day }
        public var day: Int
        /// Nil for a day that has not happened or has no record.
        public var value: Double?
        /// The last day of the record, which the chart highlights.
        public var isLatest: Bool
    }
    public struct Model: Equatable, Sendable, Identifiable {
        /// Its place in the list: nothing stops two rows from sharing a name.
        public var id: Int
        public var name: String
        public var value: Double
        /// 0...1 of today's use.
        public var share: Double
    }
    public struct Device: Equatable, Sendable, Identifiable {
        public var id: String
        public var name: String
        public var value: Double
        public var updatedAt: Date?
        public var state: DeviceState
    }
    /// What to know about the figures of the latest day, if anything.
    public var caveat: String?

    public var now: Date
    public var unit: UsageUnit
    /// The first of the month shown.
    public var month: DayKey
    public var total: Double
    public var average: Double
    /// One entry for every calendar day of the month.
    public var days: [DayPoint]
    public var today: TodayFigure
    /// Empty for a month that is over: only today's are recorded.
    public var models: [Model]
    public var devices: [Device]
    /// Whether the month holds the last recorded day.
    public var isCurrentMonth: Bool
    public var hasEarlier: Bool
    /// The day under the reader's finger.
    public var selectedDay: Int?
    /// What a day with any use at all comes to: the middle one of the last four
    /// weeks before today. Nil while fewer than a week of them are known.
    public var usual: Double?
    /// The latest day against that. A day that is not over is never "less than
    /// usual", only so much of it.
    public var ofUsual: Double? {
        usual.map { (unit == .cost ? today.usd : Double(today.tokens)) / $0 }
    }
    /// The quota in one line, for the page that puts usage first.
    public var quota: HomeModel?

    /// `month` is any day of the month to show; nil shows the latest.
    public init(_ snapshot: QuotaSnapshot, now: Date, unit: UsageUnit = .cost, month: DayKey? = nil) {
        let usage = snapshot.usage
        let latest = DayKey(usage.day)!
        let first = usage.days.first.flatMap { DayKey($0.day) } ?? latest
        let shown = min(max(month ?? latest, DayKey(year: first.year, month: first.month, day: 1)), latest)
        var byDay: [Int: Double] = [:]
        for entry in usage.days {
            guard let key = DayKey(entry.day), key.year == shown.year, key.month == shown.month
            else { continue }
            byDay[key.day] = unit.value(entry.usd, entry.tokens)
        }
        let isCurrent = shown.year == latest.year && shown.month == latest.month
        let last = isCurrent ? latest.day : shown.daysInMonth
        self.now = now
        self.unit = unit
        let recent = latest.adding(days: -28).text
        let used = usage.days.filter { recent <= $0.day && $0.day < latest.text }.map { unit.value($0.usd, $0.tokens) }.filter { $0 > 0 }.sorted()
        self.usual = used.count < 7 ? nil : used.count % 2 == 1 ? used[used.count / 2] : (used[used.count / 2 - 1] + used[used.count / 2]) / 2
        self.month = DayKey(year: shown.year, month: shown.month, day: 1)
        self.isCurrentMonth = isCurrent
        self.hasEarlier = first < self.month
        self.total = byDay.values.reduce(0, +)
        // Averaged from where the record starts; a gap later on counts as nothing used.
        let from = first.year == shown.year && first.month == shown.month ? first.day : 1
        self.average = byDay.values.reduce(0, +) / Double(max(last - from + 1, 1))
        self.days = (1...shown.daysInMonth).map {
            DayPoint(day: $0, value: byDay[$0], isLatest: isCurrent && $0 == latest.day)
        }
        self.today = usage.figure(now: now)
        let whole = usage.models.reduce(0) { $0 + unit.value($1.usd, $1.tokens) }
        self.models = !isCurrent ? [] : usage.models.enumerated().map { index, model in
            let value = unit.value(model.usd, model.tokens)
            return Model(
                id: index, name: model.name.isEmpty ? Copy.otherModels : model.name, value: value, share: whole > 0 ? value / whole : 0)
        }
        self.devices = !isCurrent ? [] : usage.devices.enumerated().map { index, device in
            Device(
                id: device.id, name: Copy.computer(device.name, index + 1),
                value: unit.value(device.usd, device.tokens), updatedAt: device.updatedAt, state: device.state)
        }
        self.caveat = !isCurrent ? nil : Copy.caveat(incomplete: usage.isIncomplete, twice: usage.mayDoubleCount)
    }

    public func selecting(_ day: Int?) -> UsageModel {
        var model = self
        model.selectedDay = day.flatMap { day in days.contains { $0.day == day && $0.value != nil } ? day : nil }
        return model
    }

    public func text(_ value: Double) -> String { unit.text(value) }
    public func short(_ value: Double) -> String { unit.short(value) }

    /// The recorded day before or after the one being read.
    public func neighbour(_ step: Int) -> Int? {
        let known = days.filter { $0.value != nil }.map(\.day)
        guard let now = selectedDay else { return step < 0 ? known.last : known.first }
        return step < 0 ? known.last { $0 < now } : known.first { $0 > now }
    }

    /// The page's big figure and the line under it: the month's, or those of
    /// the day under the finger.
    public var figure: Double { selected?.value ?? total }
    public var figureText: String { text(figure) }
    public var figureNote: String {
        if let selected { return Copy.date_(date(selected.day)) }
        return unit == .cost ? Copy.averageAndListPrice(average) : averageNote
    }
    /// "$248.74 a day", for a page that says the rest itself.
    public var averageNote: String {
        selected.map { Copy.date_(date($0.day)) } ?? Copy.average(unit == .cost ? text(average) : text(average) + " tokens")
    }
    /// The day the chart lights up: the one being read, or else the latest.
    public var lit: DayPoint? { selected ?? days.first(where: \.isLatest) }
    /// "Today" under the latest day when it is today, otherwise its number.
    public func name(_ day: DayPoint) -> String {
        guard day.isLatest else { return String(day.day) }
        if case .day = today.label { return String(day.day) }
        var figure = today
        figure.label = .today
        return Copy.today(figure)
    }
    public var selected: DayPoint? { selectedDay.flatMap { day in days.first { $0.day == day } } }
    public func date(_ day: Int) -> DayKey { month.adding(days: day - 1) }

    /// The chart in a sentence, for a reader who cannot see it.
    public var summary: String {
        var parts = [Copy.month(month) + " " + text(total)]
        if isCurrentMonth { parts.append(Copy.today(today) + " " + todayText) }
        if let peak, let value = peak.value {
            parts.append("\(Copy.highestDay) \(Copy.date_(date(peak.day))) \(text(value))")
        }
        return parts.joined(separator: ", ")
    }

    public var todayText: String { text(unit.value(today.usd, today.tokens)) }
    /// Today in the unit that is not chosen.
    public var todayOtherText: String { unit == .cost ? Copy.tokens(today.tokens) : Copy.usd(today.usd) }

    public var peak: DayPoint? { days.filter { $0.value != nil }.max { $0.value! < $1.value! } }

    /// A round axis top at or above the peak, with the step between gridlines.
    public var axis: (top: Double, step: Double) { Self.axis(for: peak?.value ?? 0) }

    public static func axis(for peak: Double) -> (top: Double, step: Double) {
        guard peak > 0 else { return (1, 0.5) }
        let magnitude = pow(10, floor(log10(peak)))
        let step = [0.1, 0.2, 0.25, 0.5, 1, 2, 2.5, 5].map { $0 * magnitude }
            .first { peak / $0 <= 3 } ?? 5 * magnitude
        return ((peak / step).rounded(.up) * step, step)
    }
}

/// The statistics screen: everything the snapshot has, by day and month.
public struct StatsModel: Equatable, Sendable {
    public struct Month: Equatable, Sendable, Identifiable {
        public var id: String { key.text }
        public var key: DayKey
        public var value: Double
        /// Days the figure covers, and how many the month has.
        public var covered: Int
        public var length: Int
    }

    public var firstDay: DayKey
    public var lastDay: DayKey
    public var unit: UsageUnit
    public var total: Double
    public var activeDays: Int
    public var averageActive: Double
    public var currentStreak: Int
    public var longestStreak: Int
    public var top: (day: DayKey, value: Double)?
    public var daily: [DayKey: Double]
    public var months: [Month]
    /// Whole weeks, Monday first; nil outside the recorded range.
    public var weeks: [[DayKey?]]

    /// Nil when there is no history to show.
    public init?(_ snapshot: QuotaSnapshot, unit: UsageUnit = .cost) {
        let days = snapshot.usage.days.compactMap { entry in
            DayKey(entry.day).map { ($0, unit.value(entry.usd, entry.tokens)) }
        }
        guard let first = days.first?.0, let last = days.last?.0 else { return nil }
        let daily = Dictionary(uniqueKeysWithValues: days)
        var run = 0
        var longest = 0
        var cursor = first
        var weeks: [[DayKey?]] = [Array(repeating: nil, count: 7)]
        var months: [Month] = []
        while cursor <= last {
            // A day with no entry breaks a streak exactly as a zero does.
            let value = daily[cursor] ?? 0
            run = value > 0 ? run + 1 : 0
            longest = max(longest, run)
            if cursor.weekday == 0, cursor != first { weeks.append(Array(repeating: nil, count: 7)) }
            weeks[weeks.count - 1][cursor.weekday] = cursor
            if months.last?.key.month != cursor.month || months.last?.key.year != cursor.year {
                months.append(
                    Month(
                        key: DayKey(year: cursor.year, month: cursor.month, day: 1), value: 0,
                        covered: 0, length: cursor.daysInMonth))
            }
            months[months.count - 1].value += value
            months[months.count - 1].covered += 1
            cursor = cursor.adding(days: 1)
        }
        let active = days.filter { $0.1 > 0 }
        let total = days.reduce(0) { $0 + $1.1 }
        self.firstDay = first
        self.lastDay = last
        self.unit = unit
        self.total = total
        self.activeDays = active.count
        self.averageActive = active.isEmpty ? 0 : total / Double(active.count)
        self.currentStreak = run
        self.longestStreak = longest
        self.top = active.max { $0.1 < $1.1 }.map { (day: $0.0, value: $0.1) }
        self.daily = daily
        self.months = months
        self.weeks = weeks
    }

    public func text(_ value: Double) -> String { unit.text(value) }
    /// Cents only where a rounded amount would say too little.
    public func short(_ value: Double) -> String {
        unit == .cost && value > 0 && value < 10 ? unit.text(value) : unit.short(value.rounded())
    }

    public static func == (a: StatsModel, b: StatsModel) -> Bool {
        a.unit == b.unit && a.daily == b.daily && a.lastDay == b.lastDay && a.firstDay == b.firstDay
    }
}

/// The devices screen.
public struct DevicesModel: Equatable, Sendable {
    public var now: Date
    public var sourceName: String
    public var syncedAt: Date
    public var isStale: Bool
    /// Sample data: nothing was synced, so the screen may not say so.
    public var isDemo: Bool
    public var unit: UsageUnit
    public var devices: [Device]
    public var today: TodayFigure

    public struct Device: Equatable, Sendable, Identifiable {
        public var id: String
        public var name: String
        public var value: Double
        /// Today in the unit that is not chosen.
        public var otherText: String
        /// 0...1 of today's use on all computers.
        public var share: Double
        public var updatedAt: Date?
        public var state: DeviceState
        public var isSource: Bool
    }
    /// Every computer that writes to this iCloud, when there are several.
    public var sources: [KnownMac] = []
    public var sourceID: String

    public func text(_ value: Double) -> String { unit.text(value) }

    public init(_ snapshot: QuotaSnapshot, now: Date, isDemo: Bool = false, unit: UsageUnit = .cost) {
        let all = snapshot.usage.devices
        let whole = all.reduce(0) { $0 + unit.value($1.usd, $1.tokens) }
        self.now = now
        self.sourceName = Copy.computer(snapshot.source.name)
        self.sourceID = snapshot.source.id
        self.syncedAt = snapshot.generatedAt
        self.isStale = Freshness.isStale(readAt: snapshot.generatedAt, now: now)
        self.isDemo = isDemo
        self.unit = unit
        self.devices = all.enumerated().map { index, device in
            let value = unit.value(device.usd, device.tokens)
            return Device(
                id: device.id, name: Copy.computer(device.name, index + 1), value: value,
                otherText: unit == .cost ? Copy.tokens(device.tokens) : Copy.usd(device.usd),
                share: whole > 0 ? value / whole : 0, updatedAt: device.updatedAt,
                state: device.state, isSource: device.isSource)
        }
        self.today = snapshot.usage.figure(now: now)
    }
}

extension StatsModel {
    /// What the lightest square stands for: the highest day, unless it towers
    /// over the rest. One such day left all others in the same dark shade.
    public var brightest: Double {
        let amounts = daily.values.filter { $0 > 0 }.sorted()
        guard let most = amounts.last else { return 1 }
        // Among a handful of days none can be told to be the exception.
        guard amounts.count >= 10 else { return most }
        let usual = amounts[(amounts.count - 1) * 98 / 100]
        return most > usual * 2 ? usual : most
    }
    /// Whether some day is above what the lightest square stands for.
    public var isCapped: Bool { (daily.values.max() ?? 0) > brightest }
}
