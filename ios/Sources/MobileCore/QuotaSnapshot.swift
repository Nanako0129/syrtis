import Foundation

/// What a computer publishes for the phone to show.
///
/// The computer owns every calculation that needs history: the phone never
/// recomputes pace, it only counts down, ages the reading and notices a window
/// that has already reset. There is deliberately no field for an email, a
/// path, a credential or raw error text.
public struct QuotaSnapshot: Codable, Equatable, Sendable {
    public static let currentSchema = 1

    public var schema: Int
    public var generatedAt: Date
    public var source: Source
    public var cards: [QuotaCard]
    public var usage: UsageSummary

    public struct Source: Codable, Equatable, Sendable {
        public var id: String
        public var name: String
        public init(id: String, name: String) {
            self.id = id
            self.name = name
        }
    }

    public init(
        schema: Int = QuotaSnapshot.currentSchema, generatedAt: Date, source: Source,
        cards: [QuotaCard], usage: UsageSummary
    ) {
        self.schema = schema
        self.generatedAt = generatedAt
        self.source = source
        self.cards = cards
        self.usage = usage
    }
}

public struct QuotaCard: Codable, Equatable, Sendable, Identifiable {
    /// Opaque. Never the desktop app's account key, which can be a folder path.
    public var id: String
    /// Client id such as "claude". An id this build does not know still shows.
    public var provider: String
    public var plan: String?
    /// A name the user chose. Never an email address.
    public var accountLabel: String?
    public var readAt: Date
    public var windows: [QuotaWindow]
    public var problem: ReadProblem?

    public init(
        id: String, provider: String, plan: String? = nil, accountLabel: String? = nil,
        readAt: Date, windows: [QuotaWindow], problem: ReadProblem? = nil
    ) {
        self.id = id
        self.provider = provider
        self.plan = plan
        self.accountLabel = accountLabel
        self.readAt = readAt
        self.windows = windows
        self.problem = problem
    }
}

public struct QuotaWindow: Codable, Equatable, Sendable, Identifiable {
    public var id: String
    public var kind: WindowKind
    /// The provider's own name for a `model` or `other` window.
    public var label: String?
    /// Percent of the allowance left, 0...100.
    public var remaining: Double
    public var resetsAt: Date?
    public var durationSeconds: Double?
    public var pace: Pace?

    public struct Pace: Codable, Equatable, Sendable {
        /// Remaining minus what an even burn would have left. Positive is
        /// reserve, negative is ahead of pace.
        public var deltaPercent: Double
        /// Nil when the window lasts to its reset.
        public var runsOutAt: Date?
        public init(deltaPercent: Double, runsOutAt: Date? = nil) {
            self.deltaPercent = deltaPercent
            self.runsOutAt = runsOutAt
        }
    }

    public init(
        id: String, kind: WindowKind, label: String? = nil, remaining: Double,
        resetsAt: Date? = nil, durationSeconds: Double? = nil, pace: Pace? = nil
    ) {
        self.id = id
        self.kind = kind
        self.label = label
        self.remaining = remaining
        self.resetsAt = resetsAt
        self.durationSeconds = durationSeconds
        self.pace = pace
    }
}

/// An unknown value decodes to `.other` so a newer computer never blanks an
/// older phone.
public enum WindowKind: String, Codable, Equatable, Sendable {
    case session, weekly, monthly, model, other
    public init(from decoder: Decoder) throws {
        self = WindowKind(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .other
    }
}

public enum ReadProblem: String, Codable, Equatable, Sendable {
    case signedOut, unreachable, other
    public init(from decoder: Decoder) throws {
        self = ReadProblem(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .other
    }
}

public struct UsageSummary: Codable, Equatable, Sendable {
    /// The day `usd`, `tokens`, `models` and `devices` describe, "yyyy-MM-dd"
    /// in `timeZone`.
    public var day: String
    /// IANA identifier of the computer's zone: it decides where a day starts.
    public var timeZone: String
    public var readAt: Date
    public var usd: Double
    public var tokens: Int64
    public var models: [Model]
    public var devices: [Device]
    /// Oldest first, one entry per day, ending with `day`.
    public var days: [Day]

    public struct Model: Codable, Equatable, Sendable {
        public var name: String
        public var usd: Double
        public var tokens: Int64
        public init(name: String, usd: Double, tokens: Int64) {
            self.name = name
            self.usd = usd
            self.tokens = tokens
        }
    }

    public struct Device: Codable, Equatable, Sendable, Identifiable {
        public var id: String
        public var name: String
        public var usd: Double
        public var tokens: Int64
        public var updatedAt: Date
        /// The computer that wrote the snapshot; the others reached it first.
        public var isSource: Bool
        public init(
            id: String, name: String, usd: Double, tokens: Int64, updatedAt: Date, isSource: Bool
        ) {
            self.id = id
            self.name = name
            self.usd = usd
            self.tokens = tokens
            self.updatedAt = updatedAt
            self.isSource = isSource
        }
    }

    public struct Day: Codable, Equatable, Sendable {
        public var day: String
        public var usd: Double
        public var tokens: Int64
        public init(day: String, usd: Double, tokens: Int64) {
            self.day = day
            self.usd = usd
            self.tokens = tokens
        }
    }

    public init(
        day: String, timeZone: String, readAt: Date, usd: Double, tokens: Int64,
        models: [Model], devices: [Device], days: [Day]
    ) {
        self.day = day
        self.timeZone = timeZone
        self.readAt = readAt
        self.usd = usd
        self.tokens = tokens
        self.models = models
        self.devices = devices
        self.days = days
    }
}

public enum SnapshotError: Error, Equatable, Sendable {
    /// Written by a newer app: ask the user to update this one.
    case newerSchema(Int)
    case malformed
}

extension QuotaSnapshot {
    public static func decode(_ data: Data) throws -> QuotaSnapshot {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .custom { decoder in
            let millis = try decoder.singleValueContainer().decode(Int64.self)
            return Date(timeIntervalSince1970: Double(millis) / 1000)
        }
        struct Probe: Decodable { var schema: Int }
        guard let probe = try? decoder.decode(Probe.self, from: data) else {
            throw SnapshotError.malformed
        }
        // Checked before the body: a newer schema may not decode at all.
        guard probe.schema <= currentSchema else { throw SnapshotError.newerSchema(probe.schema) }
        guard probe.schema >= 1, let value = try? decoder.decode(QuotaSnapshot.self, from: data),
            value.isValid
        else { throw SnapshotError.malformed }
        return value
    }

    public func encoded() throws -> Data {
        guard isValid else { throw SnapshotError.malformed }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        encoder.dateEncodingStrategy = .custom { date, encoder in
            var container = encoder.singleValueContainer()
            try container.encode(Int64((date.timeIntervalSince1970 * 1000).rounded()))
        }
        return try encoder.encode(self)
    }

    /// One bad number rejects the whole snapshot, and the caller keeps the last
    /// good one: a partly believed snapshot is harder to notice than an old one.
    var isValid: Bool {
        // The ceilings are far above anything real. They keep a corrupt figure
        // from overflowing the arithmetic and calendars behind the screens.
        func amount(_ value: Double) -> Bool { (0...1e12).contains(value) }
        func moment(_ date: Date?) -> Bool {
            date.map { (0...7_258_118_400).contains($0.timeIntervalSince1970) } ?? true
        }
        guard Set(cards.map(\.id)).count == cards.count else { return false }
        for card in cards {
            guard moment(card.readAt) else { return false }
            guard Set(card.windows.map(\.id)).count == card.windows.count else { return false }
            for window in card.windows {
                guard window.remaining.isFinite, (0...100).contains(window.remaining) else { return false }
                if let duration = window.durationSeconds {
                    guard duration > 0, duration <= 10 * 366 * 86_400 else { return false }
                }
                guard moment(window.resetsAt), moment(window.pace?.runsOutAt),
                    (-1000...1000).contains(window.pace?.deltaPercent ?? 0)
                else { return false }
            }
        }
        guard TimeZone(identifier: usage.timeZone) != nil, amount(usage.usd), usage.tokens >= 0,
            moment(usage.readAt), moment(generatedAt), usage.devices.allSatisfy({ moment($0.updatedAt) }),
            usage.models.allSatisfy({ amount($0.usd) && $0.tokens >= 0 }),
            usage.devices.allSatisfy({ amount($0.usd) && $0.tokens >= 0 }),
            Set(usage.devices.map(\.id)).count == usage.devices.count,
            usage.days.allSatisfy({ amount($0.usd) && $0.tokens >= 0 && DayKey($0.day) != nil }),
            DayKey(usage.day) != nil, usage.days.last?.day == usage.day
        else { return false }
        // "yyyy-MM-dd" sorts as text, so this is both order and uniqueness.
        return zip(usage.days, usage.days.dropFirst()).allSatisfy { $0.day < $1.day }
    }
}

/// A calendar day with no time in it.
public struct DayKey: Hashable, Comparable, Sendable {
    public var year: Int
    public var month: Int
    public var day: Int

    public init?(_ text: String) {
        let parts = text.split(separator: "-", omittingEmptySubsequences: false)
        guard text.utf8.count == 10, parts.count == 3, let year = Int(parts[0]),
            let month = Int(parts[1]), let day = Int(parts[2])
        else { return nil }
        self.init(year: year, month: month, day: day)
        // Rejects 2026-02-30, which DateComponents would roll into March.
        guard let date = noonUTC, DayKey(date, in: .gmt) == self, self.text == text else { return nil }
    }

    public init(year: Int, month: Int, day: Int) {
        self.year = year
        self.month = month
        self.day = day
    }

    public init(_ date: Date, in zone: TimeZone) {
        let parts = Self.calendar(zone).dateComponents([.year, .month, .day], from: date)
        self.init(year: parts.year!, month: parts.month!, day: parts.day!)
    }

    public var text: String { String(format: "%04d-%02d-%02d", year, month, day) }

    /// Noon, so whole-day arithmetic never lands on a clock change.
    public var noonUTC: Date? {
        Self.calendar(.gmt).date(from: DateComponents(year: year, month: month, day: day, hour: 12))
    }

    public func adding(days: Int) -> DayKey {
        DayKey(noonUTC!.addingTimeInterval(Double(days) * 86_400), in: .gmt)
    }

    /// 0 = Monday ... 6 = Sunday.
    public var weekday: Int { (Self.calendar(.gmt).component(.weekday, from: noonUTC!) + 5) % 7 }

    public var daysInMonth: Int {
        Self.calendar(.gmt).range(of: .day, in: .month, for: noonUTC!)!.count
    }

    public static func < (a: DayKey, b: DayKey) -> Bool {
        (a.year, a.month, a.day) < (b.year, b.month, b.day)
    }

    static func calendar(_ zone: TimeZone) -> Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone
        return calendar
    }
}
