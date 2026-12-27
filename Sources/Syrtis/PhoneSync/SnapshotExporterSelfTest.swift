import Foundation
import SyrtisSnapshot
import TokenBarCore

/// Checks for what the iPhone app is sent. Runs inside `--selftest`, or alone
/// with `--selftest-phone`. Fixed inputs only: reads no log, no setting and no
/// account, and connects to nothing.
enum SnapshotExporterSelfTest {
    typealias Expect = (Bool, String) -> Void

    // 2026-12-25 23:58 in Taipei.
    static let readAt = Date(timeIntervalSince1970: 1_798_214_280)
    static let zone = TimeZone(identifier: "Asia/Taipei")!
    private static let salt = Data(repeating: 7, count: 32)
    static let secrets = [
        "someone@example.com", "/Users/someone/.claude-work", "10.0.0.2:4000", "10.0.0.2", "0123456789abcdef",
        "agy-marker-1", "HTTP 401 for token sk-abc", "/users/someone/models/private.gguf",
        "arn:aws:bedrock:us-west-2:123456789012:model", "row-secret-path", "dnsFailure",
    ]

    static func run(_ expect: Expect) {
        do {
            try quota(expect)
            try usage(expect)
            try size(expect)
            names(expect)
        } catch {
            expect(false, "PHONE fixtures decode and export: \(error)")
        }
    }

    // MARK: Fixtures

    static func decode<T: Decodable>(_ type: T.Type, _ object: Any) throws -> T {
        try JSONDecoder().decode(type, from: JSONSerialization.data(withJSONObject: object))
    }

    private static func text(_ date: Date) -> String { ISO8601DateFormatter().string(from: date) }

    static func window(
        _ card: String, _ label: String, used: Double, resetsIn minutes: Double = 150, seconds: Int = 18_000,
        historical: [String: Any]? = nil, scope: String? = nil
    ) -> [String: Any] {
        var window: [String: Any] = [
            "cardId": card, "label": label, "usedPercent": used, "remainingPercent": 100 - used,
            "resetsAt": text(readAt.addingTimeInterval(minutes * 60)),
            "windowMinutes": seconds / 60,
            "paceStatus": [
                "state": historical == nil ? "learningHistory" : "available", "windowKey": card,
                "durationSeconds": seconds, "durationSource": "contract", "completeCycles": 6,
            ] as [String: Any],
        ]
        window["historicalPace"] = historical
        window["modelScope"] = scope
        return window
    }

    static func agent(
        _ client: String, _ windows: [[String: Any]], account: String? = nil, source: String = "oauth",
        plan: String? = nil, error: String? = nil, transport: String? = nil,
        email: String? = "someone@example.com"
    ) -> [String: Any] {
        var agent: [String: Any] = [
            "clientId": client, "source": source, "updatedAt": text(readAt), "windows": windows,
            "identity": ["email": email as Any? ?? NSNull(), "plan": plan as Any? ?? NSNull()],
            "agyLoginMarker": "agy-marker-1",
        ]
        agent["accountKey"] = account
        agent["error"] = error
        if let transport { agent["transportDiagnostic"] = ["category": transport] }
        return agent
    }

    static func payload(_ agents: [[String: Any]]) throws -> AgentUsagePayload {
        try decode(AgentUsagePayload.self, ["generatedAt": text(readAt), "agents": agents])
    }

    /// Each day as (client, model, cost, tokens).
    static func graph(_ days: [(String, [(String, String, Double, Int)])]) throws -> UsagePayload {
        try decode(
            UsagePayload.self,
            [
                "meta": ["generatedAt": "", "version": "", "dateRange": ["start": "", "end": ""]],
                "summary": [
                    "totalTokens": 0, "totalCost": 0, "totalDays": 0, "activeDays": 0, "averagePerDay": 0,
                    "maxCostInSingleDay": 0, "clients": [], "models": [],
                ] as [String: Any],
                "years": [],
                "contributions": days.map { day, rows in
                    [
                        "date": day, "intensity": 0,
                        "totals": [
                            "tokens": rows.reduce(0) { $0 + $1.3 }, "cost": rows.reduce(0) { $0 + $1.2 },
                            "messages": 1,
                        ] as [String: Any],
                        "tokenBreakdown": tokens(0),
                        "clients": rows.map {
                            [
                                "client": $0.0, "modelId": $0.1, "providerId": "", "cost": $0.2,
                                "tokens": tokens($0.3), "messages": 1,
                            ] as [String: Any]
                        },
                    ] as [String: Any]
                },
            ])
    }
    private static func tokens(_ count: Int) -> [String: Int] {
        ["input": count, "output": 0, "cacheRead": 0, "cacheWrite": 0, "reasoning": 0]
    }

    private static let exporter = SnapshotExporter(salt: salt, sourceID: "source-1", computerName: "MacBook Pro")

    private static func export(
        _ agents: [[String: Any]], mode: PaceMode = .historical, excluded: Set<String> = [],
        usage: SnapshotExporter.Usage? = nil, memory: inout SnapshotExporter.Memory, now: Date = readAt
    ) throws -> QuotaSnapshot {
        let usage = try usage ?? .init(graph: graph([]), readAt: readAt, zone: zone, hidden: [])
        return exporter.snapshot(
            .init(payload: try payload(agents), mode: mode, excluded: excluded), usage, memory: &memory, now: now)
    }

    // MARK: Checks

    private static func quota(_ expect: Expect) throws {
        var memory = SnapshotExporter.Memory()
        // Half of five hours has gone.
        let deficit = window("session.v1", "Session", used: 60)
        let reserve = window("weekly.v1", "Weekly", used: 10, resetsIn: 5040, seconds: 604_800)
        for mode in [PaceMode.linear, .historical] {
            let late = readAt.addingTimeInterval(600)
            let card = try export([agent("claude", [deficit, reserve], plan: "Max 5x")], mode: mode, memory: &memory, now: late)
                .cards[0]
            let raw = try payload([agent("claude", [deficit, reserve])]).agents[0].uniqueCardWindows
            let mac = raw.map { UsagePace.compute(window: $0, mode: mode, now: readAt)! }
            expect(
                card.windows[0].pace?.deltaPercent == -mac[0].deltaPercent && card.windows[0].pace?.deltaPercent == -10
                    && card.windows[1].pace?.deltaPercent == -mac[1].deltaPercent && card.windows[1].pace?.deltaPercent == 40,
                "PHONE \(mode): ahead of pace is negative on the phone, reserve is positive")
            expect(
                card.windows[0].pace?.runsOutAt == readAt.addingTimeInterval(6000)
                    && card.windows[1].pace?.runsOutAt == nil && card.readAt == readAt,
                "PHONE \(mode): the run-out counts from the reading, not from the export ten minutes later")
        }
        let off = try export([agent("claude", [deficit])], mode: .off, memory: &memory)
        expect(off.cards[0].windows[0].pace == nil && off.cards[0].windows[0].remaining == 40, "PHONE pace off sends no pace")

        func projected(_ eta: Any, _ lasts: Bool, risk: Double? = nil) throws -> QuotaWindow.Pace? {
            let window = window(
                "session.v1", "Session", used: 60,
                historical: [
                    "expectedUsedPercent": 35.0, "etaSeconds": eta, "willLastToReset": lasts,
                    "runOutProbability": risk as Any? ?? NSNull(),
                ])
            return try export([agent("claude", [window])], memory: &memory).cards[0].windows[0].pace
        }
        expect(
            try projected(1800.0, false) == .init(deltaPercent: -25, runsOutAt: readAt.addingTimeInterval(1800))
                && projected(NSNull(), true) == .init(deltaPercent: -25),
            "PHONE the learned pace is passed on as the core gave it")
        expect(
            try [0.004, 0.01, 0.3, 0.49].map { try projected(NSNull(), true, risk: $0)?.runOutRisk } == [nil, 1, 30, 49],
            "PHONE a risk the Mac shows in place of the promise is sent with it")
        let justReset = window("session.v1", "Session", used: 0, resetsIn: 300)
        expect(
            try export([agent("claude", [justReset])], memory: &memory).cards[0].windows[0].pace == nil,
            "PHONE a window that reset this moment has no pace: not sent as lasting")

        let kinds = try export(
            [
                agent(
                    "codex",
                    [
                        window("main.session.v1", "5h", used: 1), window("main.weekly.v1", "Week", used: 1, seconds: 604_800),
                        window("weekly_scoped.fable.v1", "Fable only", used: 1, seconds: 604_800, scope: "fable"),
                        window("core.weekly.v1", "Core Weekly", used: 1, seconds: 604_800),
                        window("premium_interactions.v1", "Premium", used: 1, seconds: 2_592_000),
                        window("row.0.v1", "/Users/someone/x", used: 1, seconds: 604_800),
                    ])
            ], memory: &memory
        ).cards[0].windows
        expect(
            kinds.map(\.kind) == [.session, .weekly, .model, .other, .other, .weekly]
                && kinds.map(\.label) == [nil, nil, "Fable only", "Core Weekly", "Premium", nil],
            "PHONE windows keep the provider's names unless plainly the session, week or month")

        memory = .init()
        let two = [agent("claude", [deficit]), agent("claude", [reserve], account: "/Users/someone/.claude-work")]
        let first = try export(two, memory: &memory)
        let known = memory
        let gone = try export(
            [agent("claude", [], source: "unconfigured"), agent("claude", [reserve], account: "/other"), two[1]], memory: &memory)
        expect(
            first.cards.map(\.accountNumber) == [nil, 2] && gone.cards.map(\.accountNumber) == [nil, 3, 2]
                && gone.cards[2].id == first.cards[1].id && Set(first.cards.map(\.id)).count == 2,
            "PHONE accounts keep their number and id when others come and go")
        var again = known
        let other = SnapshotExporter(salt: Data(repeating: 8, count: 32), sourceID: "x", computerName: nil).snapshot(
            .init(payload: try payload(two), mode: .historical, excluded: []),
            .init(graph: try graph([]), readAt: readAt, zone: zone, hidden: []), memory: &again, now: readAt)
        expect(Set(other.cards.map(\.id)).isDisjoint(with: first.cards.map(\.id)), "PHONE another Mac gives other ids")

        func numbers(_ agents: [[String: Any]]) throws -> [Int?] { try export(agents, memory: &memory).cards.map(\.accountNumber) }
        memory = .init()
        let (one, a, b) = (
            agent("cursor", [deficit], email: "a@example.com"), agent("cursor", [deficit], account: "a", email: "a@example.com"),
            agent("cursor", [reserve], account: "b", email: "b@example.com"))
        expect(
            try numbers([one]) == [nil] && numbers([a, b]) == [nil, 2] && numbers([b, a]) == [2, nil] && numbers([one]) == [nil],
            "PHONE an account does not become the second because another signed in")
        memory = .init()
        let failing = agent("claude", [], error: "x")
        expect(
            try numbers([failing, two[1]]) == [2] && numbers(two) == [nil, 2],
            "PHONE the second account is the second from the start, whatever happens to the first")
        memory = .init()
        _ = try numbers(two)
        expect(
            try numbers([agent("claude", [], source: "unconfigured"), two[1]]) == [nil, 2],
            "PHONE the second account stays the second while the first is signed out")

        for never in ["0001-01-01T00:00:00Z", "9999-12-31T00:00:00Z"] {
            var odd = window("monthly.v1", "Month", used: 5, seconds: 2_592_000)
            odd["resetsAt"] = never
            let sent = try QuotaSnapshot.decode(
                SnapshotExporter.encode(export([agent("claude", [deficit]), agent("copilot", [odd])], memory: &memory)))
            expect(
                sent.cards.count == 2 && sent.cards[1].windows[0].resetsAt == nil && sent.cards[0].windows[0].resetsAt != nil,
                "PHONE a reset of \(never.prefix(4)) is left out and the rest is sent")
        }

        memory = .init()
        func problems(_ agents: [[String: Any]]) throws -> [ReadProblem?] {
            try export(agents, memory: &memory).cards.map(\.problem)
        }
        let out = agent("claude", [], source: "unconfigured", error: "Run claude")
        expect(try problems([out]).isEmpty, "PHONE a service never read is not called signed out")
        _ = try export([agent("claude", [deficit])], memory: &memory)
        expect(
            try problems([out]) == [.signedOut]
                && problems([agent("claude", [], error: "HTTP 401 for token sk-abc")]) == [.other]
                && problems([agent("claude", [deficit], error: "x", transport: "dnsFailure")]) == [.unreachable]
                && problems([agent("claude", [], source: "keychain-denied", error: "x")]) == [.other],
            "PHONE signed out, unreachable and other problems are told apart without reading text")
        expect(
            try export([agent("claude", [deficit]), agent("codex", [deficit])], excluded: ["codex"], memory: &memory)
                .cards.map(\.provider) == ["claude"], "PHONE a quota hidden on the Mac is not sent")

        // A balance alone is a whole card; another provider's credits are not shown on the Mac either.
        func balance(_ client: String, _ credits: Double, _ windows: [[String: Any]] = []) -> [String: Any] {
            agent(client, windows, plan: "Pro").merging(["credits": ["remaining": credits, "unlimited": false]]) { $1 }
        }
        memory = .init()
        let weekly = window("included.weekly.v1", "Weekly", used: 36, resetsIn: 5040, seconds: 604_800)
        let both = try export([balance("perplexity", 4000.9, [weekly]), balance("codex", 5, [deficit])], memory: &memory).cards
        let alone = try export([balance("perplexity", 4000.9)], memory: &memory).cards
        expect(
            both.map(\.credits) == [4000, nil] && both[0].windows[0].kind == .weekly && alone.map(\.credits) == [4000]
                && alone[0].windows.isEmpty && alone[0].problem == nil,
            "PHONE a credit balance is sent rounded down, also without a window")
        expect(
            try export([balance("perplexity", 1e300), balance("perplexity", -1)], memory: &memory).cards.isEmpty,
            "PHONE a balance that is no amount is not sent")

        // The Mac tells equal labels apart by adding words to them.
        let files = [
            window("model.a", "private.gguf", used: 5), window("model.b", "private.gguf", used: 5, seconds: 604_800),
            window("model.c", "Fable", used: 5), window("model.d", "Fable", used: 5, seconds: 604_800),
        ]
        memory = .init()
        let labels = try export([agent("claude", files)], memory: &memory).cards[0].windows.map(\.label)
        expect(
            labels.prefix(2) == [nil, nil] && Set(labels.suffix(2)).count == 2 && labels.suffix(2).allSatisfy { $0?.hasPrefix("Fable ") == true },
            "PHONE the name of a model file does not leave when two windows carry it")

        // The consent sheet names whatever a card carries. A new field fails here until it does.
        let named = [
            "provider": "service", "plan": "plan", "label": "name", "kind": "name", "durationSeconds": "length",
            "remaining": "percent", "credits": "credits", "readAt": "reading", "resetsAt": "reset", "runsOutAt": "running out",
            "deltaPercent": "pace", "runOutRisk": "pace", "problem": "whether a login could be read",
        ]
        let elsewhere: Set = ["id", "account", "folder", "accountNumber", "windows", "pace"]
        let full = QuotaCard(
            id: "a", provider: "p", plan: "p", account: "a", folder: "f", accountNumber: 2, readAt: readAt,
            windows: [
                .init(
                    id: "w", kind: .other, label: "l", remaining: 1, resetsAt: readAt, durationSeconds: 1,
                    pace: .init(deltaPercent: 1, runsOutAt: readAt, runOutRisk: 1))
            ], credits: 1, problem: .other)
        func keys(_ value: Any) -> Set<String> {
            if let list = value as? [Any] { return list.reduce(into: []) { $0.formUnion(keys($1)) } }
            guard let object = value as? [String: Any] else { return [] }
            return object.values.reduce(into: Set(object.keys)) { $0.formUnion(keys($1)) }
        }
        let sent = keys(try JSONSerialization.jsonObject(with: JSONEncoder().encode(full)))
        expect(
            sent == elsewhere.union(named.keys) && named.values.allSatisfy(PhoneSyncCopy.sentItems[0].contains)
                && Mirror(reflecting: full).children.count == 10 && Mirror(reflecting: full.windows[0]).children.count == 7,
            "PHONE the consent sheet names everything a card carries")
        expect(
            PhoneSyncCopy.sentItems[1].contains("\(QuotaSnapshot.Limit.days) days")
                && PhoneSyncCopy.includeNote.contains("\(SnapshotExporter.linkedDays) days"),
            "PHONE the consent sheet says for how many days usage is sent, and that of linked devices with it")
    }

    private static func usage(_ expect: Expect) throws {
        var memory = SnapshotExporter.Memory()
        func export(_ usage: SnapshotExporter.Usage, now: Date = readAt) throws -> UsageSummary {
            try Self.export([], usage: usage, memory: &memory, now: now).usage
        }
        let days = try graph([
            ("2026-12-24", [("claude", "claude-opus-5-5", 5, 50)]),
            ("2026-12-25", [("claude", "claude-opus-5-5", 3, 30), ("codex", "gpt-5.6-sol", 1.25, 20), ("codex", "claude-opus-5-5", 1, 5)]),
            ("2026-12-26", [("claude", "later", 9, 90)]),
        ])
        let local = SnapshotExporter.Usage(graph: days, readAt: readAt, zone: zone, hidden: [])
        let sent = try export(local, now: readAt.addingTimeInterval(240))
        expect(
            sent.day == "2026-12-25" && sent.usd == 5.25 && sent.tokens == 55 && sent.readAt == readAt
                && sent.days.map(\.day) == ["2026-12-24", "2026-12-25"],
            "PHONE read at 23:58 and sent at 00:02 is about the day it was read")
        expect(
            sent.models == [
                .init(name: "claude-opus-5-5", usd: 4, tokens: 35), .init(name: "gpt-5.6-sol", usd: 1.25, tokens: 20),
            ], "PHONE one row per model, for that day only")
        expect(
            sent.usd == days.trayTotals(hidden: [], today: "2026-12-25").todayCost
                && sent.tokens == days.trayTotals(hidden: [], today: "2026-12-25").todayTokens,
            "PHONE today is the menu bar's today")
        var hidden = local
        hidden.hidden = ["codex"]
        let without = try export(hidden)
        let tray = days.trayTotals(hidden: ["codex"], today: "2026-12-25")
        expect(
            without.usd == tray.todayCost && without.tokens == tray.todayTokens && without.models.count == 1,
            "PHONE a hidden client is missing from the day and from its models")
        var west = local
        west.zone = TimeZone(identifier: "America/Los_Angeles")!
        expect(
            try export(west).day == "2026-12-25" && export(west).timeZone == "America/Los_Angeles",
            "PHONE the zone is the one the days were cut in")
        let quiet = try export(.init(graph: graph([("2026-12-24", [("claude", "m", 5, 50)])]), readAt: readAt, zone: zone, hidden: []))
        expect(
            quiet.day == "2026-12-25" && quiet.usd == 0 && quiet.days.last?.usd == 0 && quiet.models.isEmpty,
            "PHONE a day without use is zero, not the day before")

        // Two linked computers, one without a name, one never read.
        let mine = try graph([("2026-12-24", [("claude", "m", 5, 50)]), ("2026-12-25", [("claude", "m", 3, 30)])])
        let theirs = try graph([("2026-12-24", [("claude", "m", 700, 7000)]), ("2026-12-25", [("claude", "m", 2, 20)])])
        let both = try graph([("2026-12-24", [("claude", "m", 705, 7050)]), ("2026-12-25", [("claude", "m", 5, 50)])])
        func row(_ id: String, _ label: String?, _ state: String, ago: Double? = 60, incomplete: Bool = false) -> RemoteDevice {
            RemoteDevice(
                id: id, label: label, state: state,
                lastSuccessAt: ago.map { Int64(readAt.timeIntervalSince1970 - $0) },
                totals: [DeviceClientTotal(client: "claude", messages: 1, tokens: 7020, costUsd: 702)],
                address: id == "local" ? nil : "10.0.0.2:4000", costIncomplete: incomplete)
        }
        var linked = SnapshotExporter.Usage(graph: both, readAt: readAt, zone: zone, hidden: [])
        linked.computers = [
            .init(row: row("local", nil, "local", ago: nil), graph: mine),
            .init(row: row("0123456789abcdef", "10.0.0.2:4000", "lastGood"), graph: theirs),
        ]
        linked.mayDoubleCount = true
        let merged = try export(linked)
        expect(
            merged.devices.map(\.usd) == [3, 2] && merged.devices.map(\.tokens) == [30, 20] && merged.usd == 5,
            "PHONE each computer shows today, not everything it ever used")
        expect(
            merged.devices.map(\.name) == ["MacBook Pro", ""] && merged.devices.map(\.isSource) == [true, false]
                && merged.devices.map(\.state) == [.current, .current] && merged.mayDoubleCount && !merged.isIncomplete,
            "PHONE a computer without a name is sent without its address")
        let old = DayKey("2026-12-25")!
        var ranged = linked
        ranged.graph = try graph([370, 369].map { (old.adding(days: -$0).text, [("claude", "m", 1, 1)]) })
        var alone = ranged
        alone.computers = []
        expect(
            try export(ranged).days.map(\.day) == [old.adding(days: -369).text, old.text] && export(alone).days.count == 3,
            "PHONE days the linked computers do not answer for are not sent as everybody's")
        linked.computers[1].row = row("0123456789abcdef", "Office", "stale", ago: nil, incomplete: true)
        linked.computers.append(.init(row: row("fedcba9876543210", "Lab", "unavailable", ago: nil), graph: nil))
        let partial = try export(linked)
        expect(
            partial.devices.map(\.state) == [.current, .stale, .unread] && partial.devices[1].updatedAt == nil
                && partial.devices[2].usd == 0 && partial.isIncomplete,
            "PHONE old, unread and underpriced computers are marked")
        linked.computers = [
            linked.computers[0],
            .init(row: RemoteDevice(id: "0123456789abcdef", label: "Old", state: "stale", lastSuccessAt: nil), graph: try graph([])),
        ]
        for seconds in [Int64.min, -1, 1_798_214_280_000, .max] {
            var odd = linked
            odd.computers.append(.init(
                row: RemoteDevice(id: "fedcba9876543210", label: "Lab", state: "fresh", lastSuccessAt: seconds), graph: theirs))
            let sent = try QuotaSnapshot.decode(SnapshotExporter.encode(Self.export([], usage: odd, memory: &memory)))
            expect(sent.usage.devices.last?.updatedAt == nil, "PHONE a computer's impossible time (\(seconds)) is left out")
        }
        expect(try export(linked).devices.count == 1, "PHONE a link that was replaced is not a computer that used nothing")
        linked.computers = [.init(row: row("local", nil, "local", ago: nil), graph: mine), .init(row: row("peers", nil, "unavailable"), graph: nil)]
        let unlisted = try export(linked)
        expect(unlisted.devices.count == 1 && unlisted.isIncomplete, "PHONE an unreadable list of computers is not a computer")
    }

    private static func size(_ expect: Expect) throws {
        var memory = SnapshotExporter.Memory()
        let start = DayKey("2026-12-25")!
        let many = try graph(
            (0..<500).reversed().map { (start.adding(days: -$0).text, [("claude", "m", 1234.5678, 123_456_789)]) })
        let snapshot = try export(
            [agent("claude", [window("session.v1", "Session", used: 1)])],
            usage: .init(graph: many, readAt: readAt, zone: zone, hidden: []), memory: &memory)
        let data = try SnapshotExporter.encode(snapshot)
        expect(
            snapshot.usage.days.count == QuotaSnapshot.Limit.days && data.count < QuotaSnapshot.Limit.bytes / 2,
            "PHONE four hundred days fit (\(data.count) bytes)")
        let sparse = try graph([
            ("2025-01-01", [("claude", "m", 1, 1)]), ("2025-11-21", [("claude", "m", 1, 1)]), ("2025-11-22", [("claude", "m", 1, 1)]),
        ])
        expect(
            try export([], usage: .init(graph: sparse, readAt: readAt, zone: zone, hidden: []), memory: &memory).usage.days.map(\.day)
                == ["2025-11-21", "2025-11-22", "2026-12-25"], "PHONE days older than the format allows stay here")
        let models = try graph([
            ("2026-12-25", (0..<300).map { ("claude", "model-\($0)", Double($0 + 1), 1) } + [("claude", "/users/someone/x", 1000, 1)])
        ])
        let capped = try export([], usage: .init(graph: models, readAt: readAt, zone: zone, hidden: []), memory: &memory).usage
        expect(
            (190...QuotaSnapshot.Limit.models).contains(capped.models.count) && capped.models.filter { $0.name.isEmpty }.count == 1
                && abs(capped.models.reduce(0) { $0 + $1.usd } - capped.usd) < 0.01,
            "PHONE models past the limit are counted in the row without a name")
        var large = snapshot
        let long = String(repeating: "字", count: 60)
        large.cards = (0..<20).map { card in
            QuotaCard(
                id: "\(card)", provider: "claude", readAt: readAt,
                windows: (0..<24).map { QuotaWindow(id: "\($0)", kind: .other, label: long, remaining: 1) })
        }
        let trimmed = try QuotaSnapshot.decode(SnapshotExporter.encode(large))
        expect(
            trimmed.usage.days.count < 400 && trimmed.usage.days.last?.day == "2026-12-25" && trimmed.cards.count == 20,
            "PHONE too large: the oldest days go, the quotas stay")

        // Everything private at once, wherever the payloads can carry it.
        let usage = SnapshotExporter.Usage(
            graph: try graph([
                ("2026-12-25", [
                    ("claude", "/users/someone/models/private.gguf", 1, 1),
                    ("codex", "arn:aws:bedrock:us-west-2:123456789012:model", 1, 1),
                ])
            ]), readAt: readAt, zone: zone, hidden: [],
            computers: [
                .init(
                    row: RemoteDevice(
                        id: "0123456789abcdef", label: "10.0.0.2:4000", state: "fresh", lastSuccessAt: 1,
                        address: "10.0.0.2:4000"), graph: try graph([]))
            ])
        let dirty = [
            agent("claude", [window("model.row-secret-path.v1", "someone@example.com", used: 1)],
                account: "/Users/someone/.claude-work", plan: "/Users/someone/.claude-work",
                error: "HTTP 401 for token sk-abc", transport: "dnsFailure")
        ]
        let bytes = String(
            decoding: try SnapshotExporter.encode(export(dirty, usage: usage, memory: &memory)), as: UTF8.self
        ).replacingOccurrences(of: "\\/", with: "/").lowercased()
        let leaks = secrets.filter { bytes.contains($0.lowercased()) }
        expect(leaks.isEmpty && bytes.contains(#""provider":"claude""#), "PHONE nothing private is in the bytes: \(leaks)")
        var named = exporter
        named.includesAccounts = true
        let clean = agent("claude", [window("session.v1", "Session", used: 1)])
        let shown = named.snapshot(
            .init(payload: try payload([clean] + dirty), mode: .linear, excluded: []), usage, memory: &memory, now: readAt)
        let text = String(decoding: try SnapshotExporter.encode(shown), as: UTF8.self)
            .replacingOccurrences(of: "\\/", with: "/").lowercased()
        let others = secrets.filter { $0 != "someone@example.com" && text.contains($0.lowercased()) }
        expect(
            shown.cards.map(\.account) == ["someone@example.com", "someone@example.com"]
                && shown.cards.map(\.folder) == [nil, ".claude-work"] && shown.cards[1].windows[0].label == nil && others.isEmpty,
            "PHONE account names go when asked for: the address and the folder's own name, never its path: \(others)")
        expect(
            PublishedText.account("Work laptop") == "Work laptop" && PublishedText.account("/Users/x/a@b.co") == nil
                && PublishedText.account("a@b.co /tmp") == nil && PublishedText.folder("/") == nil,
            "PHONE an account's name is an address or a plain name")
        // agy signs in to another account: the first card is that one's now.
        func first(_ login: String) throws -> QuotaCard? {
            let agents = [
                agent("antigravity", [window("agy.weekly", "Weekly", used: 10)], source: "agy"),
                agent("antigravity", [window("agy.weekly", "Weekly", used: 10)], account: "login-a"),
                agent("antigravity", [window("agy.weekly", "Weekly", used: 20)], account: "login-b"),
            ]
            let merged = AntigravityDedup.apply(try payload(agents), currentAgyKey: login, currentAgyMarker: "agy-marker-1")
            return exporter.snapshot(
                .init(payload: merged, mode: .linear, excluded: []), usage, memory: &memory, now: readAt).cards.first
        }
        let alone = exporter.snapshot(
            .init(payload: try payload([agent("antigravity", [window("agy.weekly", "Weekly", used: 10)], account: "login-a")]),
                mode: .linear, excluded: []), usage, memory: &memory, now: readAt).cards.first
        let (a, b) = (try first("login-a"), try first("login-b"))
        expect(
            a != nil && a?.id == alone?.id && a?.windows.first?.id == alone?.windows.first?.id && a?.id != b?.id,
            "PHONE an Antigravity card is named after its login, not after its place")

        /// The ids of a payload's cards, after the Mac's own merge.
        func ids(_ agents: [[String: Any]], agy: String? = nil, marker: String = "agy-marker-1", _ memory: inout SnapshotExporter.Memory) throws -> [String] {
            let merged = AntigravityDedup.apply(try payload(agents), currentAgyKey: agy, currentAgyMarker: marker)
            return exporter.snapshot(
                .init(payload: merged, mode: .linear, excluded: []), usage, memory: &memory, now: readAt).cards.map(\.id)
        }
        let agyWindow = window("agy.weekly", "Weekly", used: 10)
        let agy = agent("antigravity", [agyWindow], source: "agy", email: nil)
        let captured = agent("antigravity", [agyWindow], account: "login-a")
        let broken = agent("antigravity", [], account: "login-a", error: "HTTP 500")
        let agyDown = agent("antigravity", [], source: "agy", error: "agy timed out", email: nil)
        var run = SnapshotExporter.Memory()
        let whole = try ids([agy, captured], agy: "login-a", &run)
        let unchecked = try ids([agy, broken], agy: "login-a", &run)
        let renewed = try ids([agy, captured], agy: "login-a", marker: "agy-marker-2", &run)
        let failed = try ids([agyDown, captured], agy: "login-a", &run)
        let bothFailed = try ids([agyDown, broken], agy: "login-a", &run)
        var fresh = SnapshotExporter.Memory()
        let neverChecked = try ids([agy, broken], agy: "login-a", &fresh)
        let otherLogin = try ids([agy, agent("antigravity", [], account: "login-b", error: "x")], agy: "login-b", &fresh)
        expect(
            whole.count == 1 && unchecked == whole && neverChecked == whole && renewed.contains(whole[0]) && failed.contains(whole[0])
                && bothFailed.contains(whole[0]) && otherLogin != whole,
            "PHONE an Antigravity login keeps its id through a failed check, a renewed sign-in and agy not answering")
        expect(
            renewed.count == 2 && Set(renewed).count == 2,
            "PHONE a card of agy that nobody can name is not taken for the account beside it")

        // agy's run names its account: its card has an address before, or without, the Mac matching it to a stored login.
        let agyNamed = agent("antigravity", [agyWindow], source: "agy", email: "A@example.com")
        let ownA = agent("antigravity", [agyWindow], account: "login-a", email: "a@example.com")
        let ownB = agent("antigravity", [agyWindow], account: "login-b", email: "b@example.com")
        run = .init()
        let matched = try ids([agyNamed, ownA, ownB], agy: "login-a", &run)
        let notMatched = try ids([agyNamed, ownA, ownB], &run)
        let onlyNamed = try ids([agyNamed, ownB], &run)
        let ownDown = try ids([agyNamed, agent("antigravity", [], account: "login-a", error: "x", email: nil), ownB], &run)
        let again = try ids([agyNamed, ownA, ownB], agy: "login-a", &run)
        expect(
            matched.count == 2 && onlyNamed == matched && again == matched,
            "PHONE an Antigravity login has one id whether its card is known by the key or by the address")
        expect(
            notMatched.count == 3 && Set(notMatched).count == 3 && Array(notMatched[1...]) == matched && ownDown == notMatched,
            "PHONE an Antigravity account beside agy's card of the same address keeps its own id")
        let stranger = agent("antigravity", [agyWindow], source: "agy", email: "c@example.com")
        let other = try ids([stranger, ownB], &run)
        let otherBack = try ids([agyNamed, ownB], &run)
        expect(
            other.count == 2 && !matched.contains(other[0]) && otherBack == matched,
            "PHONE agy signed in to an account that is not stored is another account")
        // The address comes from agy's own log, which cannot always be read.
        run = .init()
        let onlyAgy = try ids([stranger], &run)
        let (noAddress, noAnswer) = (try ids([agy], &run), try ids([agyDown], &run))
        let addressAgain = try ids([stranger], &run)
        expect(
            onlyAgy.count == 1 && noAddress == onlyAgy && noAnswer == onlyAgy && addressAgain == onlyAgy,
            "PHONE agy's only card keeps its id when its log names nobody, with and without an answer")
        run = .init()
        let storedToo = try ids([agyNamed, ownA, ownB], agy: "login-a", &run)
        let unnamed = try ids([agy, ownB], &run)
        let unnamedDown = try ids([agyDown, ownB], &run)
        expect(
            storedToo.count == 2 && unnamed == storedToo && unnamedDown == storedToo,
            "PHONE agy's card keeps a stored login's id when neither the key nor the address is known")

        let (soleA, soleB) = (agent("cursor", [agyWindow], email: "a@example.com"), agent("cursor", [agyWindow], email: "B@example.com "))
        let (cursorA, cursorB) = (
            agent("cursor", [agyWindow], account: "user-a", email: "a@example.com"),
            agent("cursor", [agyWindow], account: "user-b", email: "b@example.com"))
        run = .init()
        let sole = try ids([soleA], &run)
        let two = try ids([cursorA, cursorB], &run)
        let left = try ids([soleB], &run)
        let mute = try ids([agent("cursor", [], error: "x", email: nil)], &run)
        let muteOfTwo = try ids([agent("cursor", [], account: "user-a", error: "x", email: nil), cursorB], &run)
        let same = try ids([cursorA, agent("cursor", [agyWindow], account: "user-c", email: "a@example.com")], &run)
        expect(
            sole.count == 1 && two.count == 2 && two[0] == sole[0] && left == [two[1]] && mute == left && muteOfTwo == two,
            "PHONE a Cursor account keeps its id when another comes, when one goes and when it cannot be read")
        expect(same.count == 2 && same[0] == sole[0] && same[1] != same[0], "PHONE two logins under one address are two cards")

        for client in ["claude", "codex", "grok"] {
            run = .init()
            let first = try ids([agent(client, [agyWindow], email: "a@example.com")], &run)
            let next = try ids([agent(client, [agyWindow], email: "b@example.com")], &run)
            let back = try ids([agent(client, [agyWindow], email: "a@example.com")], &run)
            let silent = try ids([agent(client, [agyWindow], email: nil)], &run)
            expect(first != next && back == first && silent == first, "PHONE another \(client) login in the same place is another account")
        }
        run = .init()
        let folders = try ids(
            [agent("claude", [agyWindow]), agent("claude", [agyWindow], account: "/Users/someone/.claude-work")], &run)
        let second = try ids([agent("claude", [agyWindow], account: "/Users/someone/.claude-work")], &run)
        expect(Set(folders).count == 2 && second == [folders[1]], "PHONE two Claude folders with one login are two cards, each with its own id")
        let old = try JSONDecoder().decode(SnapshotExporter.Memory.self, from: Data(#"{"read":["x"],"others":{}}"#.utf8))
        expect(old.read == ["x"] && old.last == nil, "PHONE what an earlier build remembered can still be read")

        let suite = UserDefaults(suiteName: "test.phonesync.names")!
        defer { suite.removePersistentDomain(forName: "test.phonesync.names") }
        let absent = PhoneSyncSettings.includesAccounts(suite)
        suite.set("true", forKey: PhoneSyncSettings.includeAccountsKey)
        let text2 = PhoneSyncSettings.includesAccounts(suite)
        suite.set(true, forKey: PhoneSyncSettings.includeAccountsKey)
        expect(
            !absent && !text2 && PhoneSyncSettings.includesAccounts(suite),
            "PHONE names need a yes of their own: a sync turned on before they were asked for sends none")
        let kept = String(decoding: try JSONEncoder().encode(memory), as: UTF8.self)
        expect(!secrets.contains { kept.contains($0) }, "PHONE what is remembered between runs holds ids only")
    }

    private static func names(_ expect: Expect) {
        let kept = ["claude-opus-5-5", "vendor/model", "accounts/fireworks/models/x", "qwen/qwen3.5-32b", "model@20260101", "llama3:8b", "Max 5x", "模型 一", "Fable only"]
        expect(kept.allSatisfy { PublishedText.name($0) == $0 }, "PHONE ordinary names are sent as they are")
        let dropped = [
            "/opt/x", "~/x", "c:/x", "C:\\x", "file:x", "https://x", "a arn:aws:x", "me@x.org", "ollama/users/me/x",
            "local:/home/me", "../models/Llama-Q4.gguf", "./x", "users/me/x", "vllm//data/acme/llama", "Llama-3.1-8B-Q4_K_M.gguf",
            "accounts/acme/models/x", "llama-Q4.gguf:latest", "weights/llama.pt", "llama.ckpt", "x.safetensors.index.json",
            "$HOME/models/x", "a/..", "opt/models/x", "projects/acme/locations/us/x", "ft:gpt-4o-mini:acme-corp::id", "192.168.1.20:8080/qwen", "\u{7}", " ", "",
        ]
        let passed = dropped.filter { PublishedText.name($0) != nil }
        expect(passed.isEmpty, "PHONE paths, addresses and accounts are not: \(passed)")
        expect(
            PublishedText.name("a\u{1b}[31mb") == "a[31mb" && PublishedText.name(String(repeating: "字", count: 99))?.count == 60,
            "PHONE names lose control characters and end at sixty")
        let long = String(repeating: "x", count: 61)
        expect(
            PublishedText.name(long + ".gguf") == nil && PublishedText.name(long + "me@x.org") == nil
                && PublishedText.account(long + "@x.org") == nil && PublishedText.folder("/a/" + long + "me@x.org") == nil
                && PublishedText.computer(long + ":4000") == nil && PublishedText.computer(long, address: "xxxx:4000") == nil
                && PublishedText.name(long)?.count == 60 && PublishedText.computer(long)?.count == 60,
            "PHONE a long name is judged whole and shortened after")
        let hosts = ["10.0.0.2", "10.0.0.2:4000", "[fe80::1]:4000", "fe80::1", "nas.local:4000"]
        expect(
            hosts.allSatisfy { PublishedText.computer($0) == nil } && PublishedText.computer("Office", address: "10.0.0.2:4000") == "Office"
                && PublishedText.computer("nas (nas.lan)", address: "nas.lan:4000") == nil && PublishedText.computer("Mac 2") == "Mac 2"
                && ["SK-MacBook", "Home/Office", "Localhost", "Studio.bin"].allSatisfy { PublishedText.computer($0) == $0 }
                && PublishedText.computer("/Users/me/x") == nil,
            "PHONE a computer is never named by its address")
    }
}
