import Foundation

/// Daily usage that has already been counted, kept so it outlives the session
/// files it came from (issue #493).
///
/// The unit is one CLIENT-DAY: every model row one client had on one day,
/// saved and replaced together. Comparing single model rows instead would
/// count a day twice when a parser change gives the same usage another model
/// name, because the old row and the new one would both survive.
///
/// Holds only what `UsagePayload.contributions` already carries. No session
/// ids, paths or text.
public struct UsageHistoryLedger: Codable, Sendable, Equatable {
    public static let schemaVersion = 1

    /// After an app update, days this recent take the new scan's numbers even
    /// when they are lower, so a parser fix can correct them. Kept well inside
    /// the shortest known cleanup (Claude Code, 30 days): their files should
    /// still be there to read again.
    public static let correctableDays = 14

    public struct Row: Codable, Sendable, Equatable {
        enum CodingKeys: String, CodingKey {
            case modelId, providerId, tokens, cost, messages
        }
        public let modelId: String
        public let providerId: String
        public let tokens: TokenBreakdown
        public let cost: Double
        public let messages: Int
    }

    public struct ClientDay: Codable, Sendable, Equatable {
        enum CodingKeys: String, CodingKey { case build, turns, rows }
        /// The app build whose scan produced these rows.
        public let build: String
        public let turns: Int64?
        public let rows: [Row]

        var total: Int64 { rows.reduce(0) { $0.saturatingAdding($1.tokens.total) } }
        /// Corrupt logs reach Swift as lanes clamped to `Int64.max`. "Larger
        /// wins" would keep such a day for good, so it is never saved.
        var isPlausible: Bool {
            total < .max && rows.allSatisfy { row in
                let t = row.tokens
                return row.cost.isFinite
                    && [t.input, t.output, t.cacheRead, t.cacheWrite, t.reasoning]
                        .allSatisfy { $0 >= 0 }
            }
        }
    }

    enum CodingKeys: String, CodingKey { case schema, timeZone, days }
    public let schema: Int
    /// Days are local dates, so rows are comparable only within one time zone.
    public let timeZone: String
    /// date -> client id -> that client's day.
    public private(set) var days: [String: [String: ClientDay]]

    public init(timeZone: String) {
        schema = Self.schemaVersion
        self.timeZone = timeZone
        days = [:]
    }

    /// Takes in one finished scan. `today` is the local date in `timeZone`.
    ///
    /// A client-day missing from the scan is left alone: that is the case this
    /// type exists for. Under another time zone nothing is saved, because the
    /// same usage would land on neighbouring dates.
    public mutating func observe(
        _ payload: UsagePayload, build: String, today: String, timeZone: String
    ) {
        guard timeZone == self.timeZone else { return }
        let correctableFrom = Self.day(today, offset: -Self.correctableDays)
        for contribution in payload.contributions {
            for (client, scanned) in Self.clientDays(contribution, build: build) {
                guard scanned.isPlausible else { continue }
                if let saved = days[contribution.date]?[client], saved.total > scanned.total {
                    let correctable = saved.build != build
                        && correctableFrom.map { contribution.date >= $0 } == true
                    guard correctable else { continue }
                }
                days[contribution.date, default: [:]][client] = scanned
            }
        }
    }

    /// `payload` with every client-day the scan no longer has in full put back.
    /// Returned unchanged when there is nothing to put back.
    public func restoring(into payload: UsagePayload, year: String?, timeZone: String) -> UsagePayload {
        let scannedByDate = Dictionary(
            payload.contributions.map { ($0.date, $0) }, uniquingKeysWith: { first, _ in first })
        var rebuilt: [String: Contribution] = [:]
        for (date, saved) in days where year.map({ date.hasPrefix($0 + "-") }) ?? true {
            let contribution = scannedByDate[date]
            var clients = contribution.map { Self.clientDays($0, build: "") } ?? [:]
            var changed = false
            for (client, savedDay) in saved {
                let scanned = clients[client]
                if timeZone == self.timeZone {
                    guard savedDay.total > (scanned?.total ?? -1) else { continue }
                } else {
                    // The same usage may now be dated a day earlier or later, so
                    // a day is put back only when the scan has nothing from this
                    // client on it or on either neighbour.
                    let nearby = [-1, 0, 1].compactMap { Self.day(date, offset: $0) }
                    guard !nearby.contains(where: { near in
                        scannedByDate[near]?.clients.contains { $0.client == client } == true
                    }) else { continue }
                }
                clients[client] = savedDay
                changed = true
            }
            if changed { rebuilt[date] = Self.contribution(date: date, clients: clients) }
        }
        guard !rebuilt.isEmpty else { return payload }
        let merged = scannedByDate.merging(rebuilt) { _, new in new }
            .values.sorted { $0.date < $1.date }
        return Self.payload(merged, meta: payload.meta)
    }

    // MARK: - Shapes

    private static func clientDays(
        _ contribution: Contribution, build: String
    ) -> [String: ClientDay] {
        Dictionary(grouping: contribution.clients, by: \.client).reduce(into: [:]) { result, entry in
            result[entry.key] = ClientDay(
                build: build, turns: contribution.turnsByClient?[entry.key],
                rows: entry.value.map {
                    Row(
                        modelId: $0.modelId, providerId: $0.providerId, tokens: $0.tokens,
                        cost: $0.cost, messages: $0.messages)
                })
        }
    }

    private static func contribution(date: String, clients: [String: ClientDay]) -> Contribution {
        let rows = clients.sorted { $0.key < $1.key }.flatMap { client, day in
            day.rows.map {
                ContributionClient(
                    client: client, modelId: $0.modelId, providerId: $0.providerId,
                    tokens: $0.tokens, cost: $0.cost, messages: $0.messages)
            }
        }
        let tokens = rows.reduce(TokenBreakdown()) { sum, row in
            TokenBreakdown(
                input: sum.input.saturatingAdding(row.tokens.input),
                output: sum.output.saturatingAdding(row.tokens.output),
                cacheRead: sum.cacheRead.saturatingAdding(row.tokens.cacheRead),
                cacheWrite: sum.cacheWrite.saturatingAdding(row.tokens.cacheWrite),
                reasoning: sum.reasoning.saturatingAdding(row.tokens.reasoning))
        }
        return Contribution(
            date: date,
            totals: .init(
                tokens: tokens.total, cost: rows.reduce(0) { $0 + $1.cost },
                messages: rows.reduce(0) { $0 + $1.messages }),
            intensity: 0, tokenBreakdown: tokens, clients: rows,
            turnsByClient: clients.compactMapValues(\.turns))
    }

    /// Same definitions as `calculate_summary`, `calculate_years` and
    /// `calculate_intensities` in the engine's `aggregator.rs`.
    private static func payload(_ days: [Contribution], meta: UsagePayload.Meta) -> UsagePayload {
        let maxCost = days.map(\.totals.cost).max() ?? 0
        let contributions = days.map { day in
            let ratio = maxCost > 0 ? day.totals.cost / maxCost : 0
            let intensity = ratio >= 0.75 ? 4 : ratio >= 0.5 ? 3 : ratio >= 0.25 ? 2 : ratio > 0 ? 1 : 0
            return Contribution(
                date: day.date, totals: day.totals, intensity: intensity,
                tokenBreakdown: day.tokenBreakdown, clients: day.clients,
                turnsByClient: day.turnsByClient)
        }
        let cost = days.reduce(0) { $0 + $1.totals.cost }
        let active = days.filter {
            $0.totals.tokens > 0 || $0.totals.cost > 0 || $0.totals.messages > 0
        }.count
        let years = Dictionary(grouping: days, by: { String($0.date.prefix(4)) })
            .sorted { $0.key < $1.key }
            .map { year, days in
                YearMeta(
                    year: year,
                    totalTokens: days.reduce(0) { $0.saturatingAdding($1.totals.tokens) },
                    totalCost: days.reduce(0) { $0 + $1.totals.cost },
                    range: DateRange(start: days[0].date, end: days[days.count - 1].date))
            }
        return UsagePayload(
            meta: .init(
                generatedAt: meta.generatedAt, version: meta.version,
                dateRange: DateRange(start: days.first?.date ?? "", end: days.last?.date ?? "")),
            summary: .init(
                totalTokens: days.reduce(0) { $0.saturatingAdding($1.totals.tokens) },
                totalCost: cost, totalDays: days.count, activeDays: active,
                averagePerDay: active > 0 ? cost / Double(active) : 0, maxCostInSingleDay: maxCost,
                clients: Set(days.flatMap { $0.clients.map(\.client) }).sorted(),
                models: Set(days.flatMap { $0.clients.map(\.modelId) }).sorted()),
            years: years, contributions: contributions)
    }

    static func day(_ date: String, offset: Int) -> String? {
        let parts = date.split(separator: "-").compactMap { Int($0) }
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "UTC")!
        guard parts.count == 3,
              let start = calendar.date(
                  from: DateComponents(year: parts[0], month: parts[1], day: parts[2])),
              let moved = calendar.date(byAdding: .day, value: offset, to: start)
        else { return nil }
        let c = calendar.dateComponents([.year, .month, .day], from: moved)
        return String(format: "%04d-%02d-%02d", c.year!, c.month!, c.day!)
    }
}
