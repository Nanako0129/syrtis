import Foundation

/// What a computer publishes for the phone to show.
///
/// The computer owns every calculation that needs history: the phone never
/// recomputes pace, it only counts down, ages the reading and notices a window
/// that has already reset. There is deliberately no field for a path, a
/// credential or raw error text; an account's name is there only when the user
/// asked for it.
public struct QuotaSnapshot: Codable, Equatable, Sendable {
    public static let currentSchema = 1

    /// What a snapshot may hold. The computer trims to these; the phone refuses
    /// anything beyond them, since what comes out of iCloud is input like any other.
    public enum Limit {
        public static let bytes = 128 * 1024
        public static let cards = 64
        public static let windows = 32
        public static let models = 200
        public static let devices = 64
        /// Entries, and the days from the first to the last.
        public static let days = 400
        /// 1970 to 2200.
        public static let moments = Date(timeIntervalSince1970: 0)...Date(timeIntervalSince1970: 7_258_118_400)
        /// Characters in a name somebody else chose.
        public static let text = 60
        /// Bytes in an opaque id.
        public static let id = 128
    }

    public var schema: Int
    public var generatedAt: Date
    public var source: Source
    public var cards: [QuotaCard]
    public var usage: UsageSummary

    public struct Source: Codable, Equatable, Sendable {
        public var id: String
        /// Empty when the user gave none: the phone then has its own word for it.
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
    /// The email address signed in with, or another name the user gave the
    /// account. Nil when the computer knows none or was told not to send it.
    public var account: String?
    /// The last part of the folder the login lives in, such as ".claude-work".
    /// Never the path. Nil for the usual folder.
    public var folder: String?
    /// 2 and up for further accounts of one provider, nil for the first: what
    /// tells accounts apart that have no name.
    public var accountNumber: Int?
    public var readAt: Date
    public var windows: [QuotaWindow]
    /// Whole credits left of a balance that has no total, and so no percentage.
    /// A card can have one without any window.
    public var credits: Int64?
    public var problem: ReadProblem?

    public init(
        id: String, provider: String, plan: String? = nil, account: String? = nil, folder: String? = nil,
        accountNumber: Int? = nil,
        readAt: Date, windows: [QuotaWindow], credits: Int64? = nil, problem: ReadProblem? = nil
    ) {
        self.id = id
        self.provider = provider
        self.plan = plan
        self.account = account
        self.folder = folder
        self.accountNumber = accountNumber
        self.readAt = readAt
        self.windows = windows
        self.credits = credits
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
        /// Nil when the window is expected to last to its reset.
        public var runsOutAt: Date?
        /// The chance in percent that it does not, when the computer knows one.
        /// With it, nothing may promise that the window lasts.
        public var runOutRisk: Int?
        public init(deltaPercent: Double, runsOutAt: Date? = nil, runOutRisk: Int? = nil) {
            self.deltaPercent = deltaPercent
            self.runsOutAt = runsOutAt
            self.runOutRisk = runOutRisk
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

/// How a computer's figures were obtained. An unknown value decodes to `.stale`.
public enum DeviceState: String, Codable, Equatable, Sendable {
    /// Read just now, or the computer that wrote the snapshot.
    case current
    /// An earlier answer, kept because the last attempt failed.
    case stale
    /// Never answered: its figures are zero because they are unknown.
    case unread
    public init(from decoder: Decoder) throws {
        self = DeviceState(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .stale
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
    /// The computer knows its figures are too low: a price or a device was missing.
    public var isIncomplete: Bool
    /// Two computers may have counted the same work.
    public var mayDoubleCount: Bool
    /// Oldest first, at most one entry per day, ending with `day`. A missing
    /// day is one without use. The first is within `Limit.days` of the last.
    public var days: [Day]

    public struct Model: Codable, Equatable, Sendable {
        /// Empty for the models whose names stayed on the computer.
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
        /// Empty for a computer nobody named.
        public var name: String
        public var usd: Double
        public var tokens: Int64
        /// Nil when the computer has figures for it but no longer knows from when.
        public var updatedAt: Date?
        public var state: DeviceState
        /// The computer that wrote the snapshot; the others reached it first.
        public var isSource: Bool
        public init(
            id: String, name: String, usd: Double, tokens: Int64, updatedAt: Date?,
            state: DeviceState = .current, isSource: Bool
        ) {
            self.id = id
            self.name = name
            self.usd = usd
            self.tokens = tokens
            self.updatedAt = updatedAt
            self.state = state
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
        models: [Model], devices: [Device], isIncomplete: Bool = false, mayDoubleCount: Bool = false,
        days: [Day]
    ) {
        self.day = day
        self.timeZone = timeZone
        self.readAt = readAt
        self.usd = usd
        self.tokens = tokens
        self.models = models
        self.devices = devices
        self.isIncomplete = isIncomplete
        self.mayDoubleCount = mayDoubleCount
        self.days = days
    }
}

public enum SnapshotError: Error, Equatable, Sendable {
    /// Written by a newer app: ask the user to update this one.
    case newerSchema(Int)
    case malformed
    /// More than `QuotaSnapshot.Limit.bytes` once encoded.
    case tooLarge
}

extension QuotaSnapshot {
    public static func decode(_ data: Data) throws -> QuotaSnapshot {
        guard data.count <= Limit.bytes else { throw SnapshotError.malformed }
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
        let data = try encoder.encode(self)
        guard data.count <= Limit.bytes else { throw SnapshotError.tooLarge }
        return data
    }

    /// One bad number rejects the whole snapshot, and the caller keeps the last
    /// good one: a partly believed snapshot is harder to notice than an old one.
    var isValid: Bool {
        // The ceilings are far above anything real. They keep a corrupt figure
        // from overflowing the arithmetic and calendars behind the screens.
        func amount(_ value: Double) -> Bool { (0...1e12).contains(value) }
        func moment(_ date: Date?) -> Bool { date.map(Limit.moments.contains) ?? true }
        func isOneLine(_ value: String) -> Bool {
            !value.unicodeScalars.contains {
                [.control, .lineSeparator, .paragraphSeparator].contains($0.properties.generalCategory)
            }
        }
        func text(_ value: String?) -> Bool {
            guard let value else { return true }
            return value.count <= Limit.text && value.utf8.count <= 8 * Limit.text && isOneLine(value)
        }
        func id(_ value: String) -> Bool { !value.isEmpty && value.utf8.count <= Limit.id && isOneLine(value) }
        guard (1...Self.currentSchema).contains(schema) else { return false }
        guard cards.count <= Limit.cards, usage.models.count <= Limit.models,
            usage.devices.count <= Limit.devices, usage.days.count <= Limit.days,
            id(source.id), text(source.name), usage.models.allSatisfy({ text($0.name) }),
            usage.devices.allSatisfy({ id($0.id) && text($0.name) })
        else { return false }
        guard Set(cards.map(\.id)).count == cards.count else { return false }
        for card in cards {
            guard moment(card.readAt), id(card.id), id(card.provider), text(card.plan),
                text(card.account), text(card.folder),
                (2...10_000).contains(card.accountNumber ?? 2),
                card.windows.count <= Limit.windows, amount(Double(card.credits ?? 0))
            else { return false }
            guard Set(card.windows.map(\.id)).count == card.windows.count else { return false }
            for window in card.windows {
                guard id(window.id), text(window.label) else { return false }
                guard window.remaining.isFinite, (0...100).contains(window.remaining) else { return false }
                if let duration = window.durationSeconds {
                    guard duration > 0, duration <= 10 * 366 * 86_400 else { return false }
                }
                guard moment(window.resetsAt), moment(window.pace?.runsOutAt),
                    (-1000...1000).contains(window.pace?.deltaPercent ?? 0),
                    (1...100).contains(window.pace?.runOutRisk ?? 1)
                else { return false }
            }
        }
        guard TimeZone(identifier: usage.timeZone) != nil, amount(usage.usd), usage.tokens >= 0,
            moment(usage.readAt), moment(generatedAt), usage.devices.allSatisfy({ moment($0.updatedAt) }),
            usage.models.allSatisfy({ amount($0.usd) && $0.tokens >= 0 }),
            usage.devices.allSatisfy({ amount($0.usd) && $0.tokens >= 0 }),
            Set(usage.devices.map(\.id)).count == usage.devices.count,
            usage.days.allSatisfy({ amount($0.usd) && $0.tokens >= 0 && DayKey($0.day) != nil }),
            let last = DayKey(usage.day), usage.days.last?.day == usage.day,
            // The screens walk every day in between, recorded or not.
            usage.days[0].day >= last.adding(days: 1 - Limit.days).text
        else { return false }
        // "yyyy-MM-dd" sorts as text, so this is both order and uniqueness.
        return zip(usage.days, usage.days.dropFirst()).allSatisfy { $0.day < $1.day }
    }
}
