import Foundation
import SyrtisSnapshot
import TokenBarCore

/// Turns what this Mac shows into what the iPhone app reads.
///
/// Pure: everything it needs comes in, nothing is fetched and nothing is sent.
/// It selects and renames; it adds up only what the menu bar adds up as well,
/// the clients of one day that are not hidden. Figures of several computers are
/// merged by the core alone.
struct SnapshotExporter {
    struct Quota {
        /// After the Antigravity duplicate was removed: the coordinator's
        /// `latestPayload`, never what the FFI returned.
        var payload: AgentUsagePayload
        var mode: PaceMode
        /// `ClientRegistry.quotaExcludedClients()`.
        var excluded: Set<String>
    }

    struct Usage {
        /// This Mac's graph, or the core's merge when linked computers are included.
        var graph: UsagePayload
        /// When `graph` was asked for, and the zone the days were cut in then.
        var readAt: Date
        var zone: TimeZone
        /// `ClientRegistry.hiddenTabClients()`.
        var hidden: Set<String>
        /// Empty when linked computers are not included.
        var computers: [Computer] = []
        var mayDoubleCount = false
        var isCapped = false
    }

    struct Computer {
        var row: RemoteDevice
        /// The graph of this computer alone, from the core's cached answers. The
        /// row's own totals cover every day there is and are never "today".
        var graph: UsagePayload?
    }

    /// Kept between runs, so that a card keeps its id and its number.
    struct Memory: Codable, Equatable {
        /// Cards that have had a reading.
        var read: Set<String> = []
        /// Per provider, the accounts besides the primary, in the order they
        /// were first read. None is ever taken out, so no number moves.
        var others: [String: [String]] = [:]
        /// Per place in the menu bar, the account last seen there. Both as ids.
        var last: [String: String]? = [:]
        /// Per address of a Google account, the account whose key is known. Both as ids.
        var named: [String: String]? = [:]
    }

    var salt: Data
    /// Random, made on this Mac: the record's name.
    var sourceID: String
    /// Chosen by the user; nil sends no name.
    var computerName: String?
    /// Email addresses and folder names, which are sent only when asked for.
    var includesAccounts = false

    private var id: PublishedID { PublishedID(salt: salt) }

    func snapshot(_ quota: Quota, _ usage: Usage, memory: inout Memory, now: Date) -> QuotaSnapshot {
        let name = PublishedText.computer(computerName) ?? ""
        return QuotaSnapshot(
            generatedAt: now, source: .init(id: sourceID, name: name),
            cards: Array(cards(quota, &memory).prefix(QuotaSnapshot.Limit.cards)),
            usage: summary(usage, name: name))
    }

    /// The bytes to send. Older days go first when they would be too many.
    static func encode(_ snapshot: QuotaSnapshot) throws -> Data {
        var snapshot = snapshot
        for days in [QuotaSnapshot.Limit.days, 180, 90, 31] {
            snapshot.usage.days = snapshot.usage.days.suffix(days)
            do { return try snapshot.encoded() } catch SnapshotError.tooLarge { continue }
        }
        throw SnapshotError.tooLarge
    }

    /// The linked computers answer for this many days and no more.
    static let linkedDays = 370

    // MARK: Quota

    private func cards(_ quota: Quota, _ memory: inout Memory) -> [QuotaCard] {
        var seen = Set<String>()
        var cards: [QuotaCard] = []
        // Cursor names no account while there is one and all of them once there
        // are two. Where none is the unnamed first, the first one read is.
        // A first account that could not be read still is the first.
        let withPrimary = Set(quota.payload.agents.filter { $0.accountKey == nil }.map(\.clientId))
        let accounts = accounts(quota.payload.agents, &memory)
        for (agent, id) in zip(quota.payload.agents, accounts) where !quota.excluded.contains(agent.clientId) {
            guard let readAt = Self.moment(parseRFC3339(agent.updatedAt)), let provider = PublishedText.name(agent.clientId)
            else { continue }
            guard seen.insert(id).inserted else { continue }
            let windows = windows(agent, of: id, readAt: readAt, mode: quota.mode)
            // Rounded down, as on the Mac's card. More than the format holds is no balance.
            let credits = agent.shownCreditBalance.flatMap { $0 <= 1e12 ? Int64($0) : nil }
            let isRead = !windows.isEmpty || credits != nil
            // A login that never gave a reading is a service the user does not
            // use, not one they were signed out of.
            guard isRead || memory.read.contains(id) else { continue }
            memory.read.insert(id)
            var number: Int?
            if agent.accountKey != nil {
                var others = memory.others[agent.clientId] ?? []
                if !others.contains(id) { others.append(id) }
                memory.others[agent.clientId] = others
                let place = others.firstIndex(of: id)! + (withPrimary.contains(agent.clientId) ? 2 : 1)
                number = place > 1 ? place : nil
            }
            let problem = problem(agent)
            guard isRead || problem != nil else { continue }
            cards.append(
                QuotaCard(
                    id: id, provider: provider, plan: PublishedText.name(agent.identity?.plan),
                    account: includesAccounts ? Self.account(agent) : nil,
                    folder: includesAccounts ? Self.folder(agent) : nil, accountNumber: number, readAt: readAt, windows: windows, credits: credits,
                    problem: problem))
        }
        return cards
    }

    /// The id of each card. The menu bar knows most cards by their place, but
    /// what the reader hides must stay with the account when another signs in
    /// there, and when Cursor names its accounts only once there are two.
    private func accounts(_ agents: [AgentUsageSnapshot], _ memory: inout Memory) -> [String] {
        var named = memory.named ?? [:]
        var known = agents.map { agent in Self.login(agent).map { self.id("account", agent.clientId, $0) } }
        // agy names its account by its address alone, a stored login by its
        // key as well: they are one account.
        let addresses = agents.map { agent in
            agent.clientId == "antigravity" ? Self.address(agent).map { self.id("account", agent.clientId, $0) } : nil
        }
        for (address, account) in zip(addresses, known) {
            if let address, let account, address != account { named[address] = account }
        }
        memory.named = named
        // Two cards with the id of one: the stored login's own card has it.
        let own = Set(zip(agents, known).compactMap { $0.clientId == "antigravity" && $0.accountKey != nil ? $1 : nil })
        var isBeside = Set<Int>()
        for (index, address) in addresses.enumerated() {
            guard let address, address == known[index], let account = named[address] else { continue }
            known[index] = account
            if own.contains(account) { isBeside.insert(index) }
        }
        let taken = Set(known.compactMap { $0 })
        var given = Set<String>()
        var last = memory.last ?? [:]
        defer { memory.last = last }
        return zip(agents, known).enumerated().map { index, pair in
            let (agent, known) = pair
            let place = self.id("account", agent.clientId, agent.accountKey ?? "")
            if isBeside.contains(index) { return place }
            // Two logins under one address are two cards still.
            if let known, given.insert(known).inserted {
                last[place] = known
                return known
            }
            // One failed answer does not make it another account, unless that
            // account has a card of its own now.
            return known != nil ? place : last[place].flatMap { taken.contains($0) ? nil : $0 } ?? place
        }
    }

    /// Who is signed in, as far as this answer says.
    private static func login(_ agent: AgentUsageSnapshot) -> String? {
        let key = agent.accountKey ?? agent.loginAccountKey
        // Google's account, which has cards both with and without an address.
        if agent.clientId == "antigravity", let key { return key }
        guard let address = address(agent) else { return nil }
        // Two Claude folders may have the same login and are two cards.
        return agent.clientId == "claude" ? (key ?? "") + "\u{1F}" + address : address
    }

    private static func address(_ agent: AgentUsageSnapshot) -> String? {
        let key = agent.accountKey ?? agent.loginAccountKey
        let label = agent.clientId == "cursor" ? key.flatMap(AccountIdentity.cursorLabel) : nil
        guard let email = agent.identity?.email ?? label else { return nil }
        return "email:" + email.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    }

    /// What the menu bar calls the account.
    private static func account(_ agent: AgentUsageSnapshot) -> String? {
        if let email = PublishedText.account(agent.identity?.email) { return email }
        // For these the app keeps a name.
        guard let key = agent.accountKey else { return nil }
        switch agent.clientId {
        case "cursor": return PublishedText.account(AccountIdentity.cursorLabel(key))
        case "antigravity": return PublishedText.account(AccountIdentity.antigravityLabel(key))
        default: return nil
        }
    }

    /// Only a further Claude login has a folder for its key.
    private static func folder(_ agent: AgentUsageSnapshot) -> String? {
        guard agent.clientId == "claude", let path = agent.accountKey else { return nil }
        return PublishedText.folder(path)
    }

    /// Error text is never read, only what the core tells apart by itself. An
    /// expired login arrives as text alone and is `other`.
    private func problem(_ agent: AgentUsageSnapshot) -> ReadProblem? {
        if agent.source == "unconfigured" { return .signedOut }
        // An answer that says "too many requests" or "server error" is an answer.
        if let transport = agent.transportDiagnostic, transport.status == nil { return .unreachable }
        return agent.isSetupPlaceholder || agent.error != nil ? .other : nil
    }

    private func windows(_ agent: AgentUsageSnapshot, of account: String, readAt: Date, mode: PaceMode) -> [QuotaWindow] {
        var kinds = Set<WindowKind>()
        // Judged as the provider sent it: a repeated label gets words added at
        // its end, where the end is what gives a file away.
        let sent = Dictionary(agent.rawCardWindows.map { ($0.cardId, $0.label) }) { first, _ in first }
        return agent.uniqueCardWindows.prefix(QuotaSnapshot.Limit.windows).map { window in
            let label = PublishedText.name(sent[window.cardId]).flatMap { _ in PublishedText.name(window.label) }
            var kind = Self.kind(window, hasLabel: label != nil)
            // Two windows may not both be "the" weekly one: the later keeps its name.
            if [.session, .weekly, .monthly].contains(kind), !kinds.insert(kind).inserted, label != nil {
                kind = .other
            }
            let isNamed = kind == .model || kind == .other
            return QuotaWindow(
                id: id("window", account, window.cardId), kind: kind,
                label: isNamed ? label : nil, remaining: min(max(window.remainingPercent, 0), 100),
                resetsAt: Self.moment(window.resetsAt.flatMap(parseRFC3339)),
                durationSeconds: window.durationSeconds.map(Double.init),
                pace: Self.pace(window, readAt: readAt, mode: mode))
        }
    }

    /// Only a window that is plainly the session, the week or the month is
    /// called that. A provider with several of a kind keeps its own names, and
    /// the length decides only where there is no name to show.
    static func kind(_ window: UsageWindow, hasLabel: Bool) -> WindowKind {
        if window.modelScope != nil { return .model }
        switch window.cardId {
        case "session.v1", "main.session.v1": return .session
        case "weekly.v1", "main.weekly.v1", "billing.weekly.v1", "included.weekly.v1": return .weekly
        case "monthly.v1", "billing.monthly.v1", "cycle.v1": return .monthly
        default: break
        }
        if ["model.", "agy.", "weekly_scoped."].contains(where: window.cardId.hasPrefix) { return .model }
        guard !hasLabel, let seconds = window.durationSeconds else { return .other }
        switch seconds {
        case 18_000: return .session
        case 7 * 86_400: return .weekly
        case 28 * 86_400...31 * 86_400: return .monthly
        default: return .other
        }
    }

    /// The Mac's own answer, as of the reading. The Mac counts use above the
    /// even pace as positive and the phone counts it as negative.
    static func pace(_ window: UsageWindow, readAt: Date, mode: PaceMode) -> QuotaWindow.Pace? {
        guard let pace = UsagePace.compute(window: window, mode: mode, now: readAt),
            pace.deltaPercent.isFinite
        else { return nil }
        let delta = min(max(-pace.deltaPercent, -100), 100)
        if pace.willLastToReset {
            // As on the Mac's card: a risk worth showing takes the promise's place.
            let risk = mode == .historical ? runOutRiskPercent(window: window, pace: pace) : nil
            return .init(deltaPercent: delta, runOutRisk: risk)
        }
        // Neither lasting nor a moment to name: to the phone, no moment means it
        // lasts, which nobody has said.
        guard let seconds = pace.etaSeconds, seconds.isFinite, seconds >= 0 else { return nil }
        return moment(readAt.addingTimeInterval(seconds)).map { .init(deltaPercent: delta, runsOutAt: $0) }
    }

    /// A provider's "never" can be the year 1 or 9999. Without its date a window
    /// can still be sent; with it, nothing could.
    private static func moment(_ date: Date?) -> Date? {
        date.flatMap { QuotaSnapshot.Limit.moments.contains($0) ? $0 : nil }
    }

    // MARK: Usage

    private func summary(_ usage: Usage, name: String) -> UsageSummary {
        // The day of the reading, not of the sending: read at 23:58 and sent at
        // 00:02, it is still about the day before.
        let today = DayKey(usage.readAt, in: usage.zone)
        var isExact = true
        // Before that, the sum would be of this Mac alone.
        let most = usage.computers.isEmpty ? QuotaSnapshot.Limit.days : Self.linkedDays
        let days = Array(
            Self.days(usage.graph, upTo: today, hidden: usage.hidden, isExact: &isExact)
                .drop { $0.day < today.adding(days: 1 - most).text })
        let entry = usage.graph.contributions.last { $0.date == today.text }
        var devices = [
            UsageSummary.Device(
                id: id("computer", "local"), name: name, usd: days.last!.usd, tokens: days.last!.tokens,
                updatedAt: usage.readAt, isSource: true)
        ]
        if !usage.computers.isEmpty {
            devices = []
            for computer in usage.computers {
                // Not a computer: the core could not read the list of them.
                guard computer.row.id != "peers" else {
                    isExact = false
                    continue
                }
                // An earlier link to a computer that was linked again since: the
                // newer row is the same computer.
                if computer.row.state == "stale", computer.row.totals == nil { continue }
                let device = device(computer, today, usage, name: name, isExact: &isExact)
                if device.state == .unread || computer.row.costIncomplete { isExact = false }
                devices.append(device)
            }
        }
        return UsageSummary(
            day: today.text, timeZone: usage.zone.identifier, readAt: usage.readAt,
            usd: days.last!.usd, tokens: days.last!.tokens,
            models: Self.models(entry, hidden: usage.hidden),
            devices: Array(devices.prefix(QuotaSnapshot.Limit.devices)),
            isIncomplete: !isExact || usage.isCapped, mayDoubleCount: usage.mayDoubleCount, days: days)
    }

    private func device(
        _ computer: Computer, _ today: DayKey, _ usage: Usage, name: String, isExact: inout Bool
    ) -> UsageSummary.Device {
        let row = computer.row
        let isLocal = row.id == "local"
        let readAt = isLocal ? usage.readAt : Self.moment(row.lastSuccessAt.map { Date(timeIntervalSince1970: Double($0)) })
        let state: DeviceState =
            switch row.state {
            case _ where computer.graph == nil: .unread
            case "local", "fresh": .current
            // Without a connection the core calls every kept answer that, old or not.
            case "lastGood":
                readAt.map { usage.readAt.timeIntervalSince($0) <= 1800 } == true ? .current : .stale
            case "stale": .stale
            default: .unread
            }
        let figure = state == .unread ? nil : computer.graph.map {
            Self.days($0, upTo: today, hidden: usage.hidden, isExact: &isExact).last!
        }
        return UsageSummary.Device(
            id: id("computer", row.id),
            name: isLocal ? name : PublishedText.computer(row.label, address: row.address) ?? "",
            usd: figure?.usd ?? 0, tokens: figure?.tokens ?? 0, updatedAt: readAt, state: state, isSource: isLocal)
    }

    /// One entry per recorded day of the last 400, oldest first, always ending with `today`: the
    /// graph was read on that day, so without an entry nothing was used yet.
    static func days(
        _ graph: UsagePayload, upTo today: DayKey, hidden: Set<String>, isExact: inout Bool
    ) -> [UsageSummary.Day] {
        var days: [String: UsageSummary.Day] = [:]
        let first = today.adding(days: 1 - QuotaSnapshot.Limit.days).text
        for day in graph.contributions where first <= day.date && day.date <= today.text && DayKey(day.date) != nil {
            // As the menu bar does: the day's own totals unless some are hidden.
            var (tokens, cost) = (day.totals.tokens, day.totals.cost)
            if !hidden.isEmpty {
                (tokens, cost) = (0, 0)
                for client in day.clients where !hidden.contains(client.client) {
                    tokens = tokens.saturatingAdding(client.tokens.total)
                    cost += client.cost
                }
            }
            if !cost.isFinite || cost < 0 || tokens < 0 { isExact = false }
            days[day.date] = .init(day: day.date, usd: amount(cost), tokens: max(tokens, 0))
        }
        days[today.text] = days[today.text] ?? .init(day: today.text, usd: 0, tokens: 0)
        return days.values.sorted { $0.day < $1.day }
    }

    /// One row per model, dearest first. Those whose names stay here share the
    /// row without a name.
    static func models(_ day: Contribution?, hidden: Set<String>) -> [UsageSummary.Model] {
        var rows: [String: (usd: Double, tokens: Int64)] = [:]
        for client in day?.clients ?? [] where !hidden.contains(client.client) {
            let name = PublishedText.name(client.modelId) ?? ""
            let row = rows[name] ?? (0, 0)
            rows[name] = (row.usd + client.cost, row.tokens.saturatingAdding(max(client.tokens.total, 0)))
        }
        var models = rows.map { UsageSummary.Model(name: $0.key, usd: amount($0.value.usd), tokens: $0.value.tokens) }
            .filter { $0.usd > 0 || $0.tokens > 0 }
            .sorted { ($0.usd, $0.tokens, $1.name) > ($1.usd, $1.tokens, $0.name) }
        let most = QuotaSnapshot.Limit.models
        if models.count > most {
            let rest = models[(most - 1)...] + models[..<(most - 1)].filter { $0.name.isEmpty }
            models = models[..<(most - 1)].filter { !$0.name.isEmpty }
            models.append(
                .init(
                    name: "", usd: rest.reduce(0) { $0 + $1.usd },
                    tokens: rest.reduce(0) { $0.saturatingAdding($1.tokens) }))
        }
        return models
    }

    /// A hundredth of a cent is far below what is shown.
    private static func amount(_ value: Double) -> Double {
        value.isFinite ? min(max((value * 10_000).rounded() / 10_000, 0), 1e12) : 0
    }
}
