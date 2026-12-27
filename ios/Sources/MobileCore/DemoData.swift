import Foundation

/// Made-up snapshots, each built around the moment it is asked for, so a
/// scenario means the same thing on any date.
public enum DemoScenario: String, CaseIterable, Sendable {
    case runsOutEarly, normal, plenty, critical, likelyEmpty, stale, reset
    /// One provider with one window.
    case minimal
    /// Twelve windows with long names.
    case crowded

    /// The home state the scenario exists to show.
    public var expectedState: QuotaState {
        switch self {
        case .runsOutEarly, .crowded: .runsOutEarly
        case .normal: .normal
        case .plenty, .minimal: .plenty
        case .critical: .critical
        case .likelyEmpty: .likelyEmpty
        case .stale: .stale
        case .reset: .reset
        }
    }
}

public enum DemoData {
    static let hour = 3600.0
    static let day = 86_400.0
    static let sessionLength = 5 * hour

    public static func snapshot(
        _ scenario: DemoScenario = .runsOutEarly, now: Date, zone: TimeZone = .current
    ) -> QuotaSnapshot {
        let readAt = switch scenario {
        case .stale: now.addingTimeInterval(-135 * 60)
        case .likelyEmpty: now.addingTimeInterval(-18 * 60)
        case .reset: now.addingTimeInterval(-25 * 60)
        default: now.addingTimeInterval(-60)
        }
        return QuotaSnapshot(
            generatedAt: readAt, source: .init(id: "demo-mac", name: "MacBook Pro"),
            cards: cards(scenario, now: now, readAt: readAt),
            usage: usage(scenario, now: now, readAt: readAt, zone: zone))
    }

    /// Builds a session window whose remaining figure and pace agree: `minutes`
    /// to the reset fix the even-burn figure, and `runsOut` is explicit.
    private static func session(
        _ remaining: Double, resets minutes: Double, runsOut: Double? = nil, now: Date
    ) -> QuotaWindow {
        let even = minutes * 60 / sessionLength * 100
        return QuotaWindow(
            id: "session", kind: .session, remaining: remaining,
            resetsAt: now.addingTimeInterval(minutes * 60), durationSeconds: sessionLength,
            pace: .init(
                deltaPercent: remaining - even,
                runsOutAt: runsOut.map { now.addingTimeInterval($0 * 60) }))
    }

    private static func long(
        _ id: String, _ kind: WindowKind, _ remaining: Double, days: Double, of length: Double,
        label: String? = nil, now: Date
    ) -> QuotaWindow {
        QuotaWindow(
            id: id, kind: kind, label: label, remaining: remaining,
            resetsAt: now.addingTimeInterval(days * day), durationSeconds: length * day,
            pace: .init(deltaPercent: remaining - days / length * 100))
    }

    private static func cards(_ scenario: DemoScenario, now: Date, readAt: Date) -> [QuotaCard] {
        // Session left, minutes to reset, minutes to running out; then the
        // weekly, model, Codex session, Codex weekly, Grok and Cursor figures.
        let hero: QuotaWindow
        var rest = [93.0, 100, 81, 72, 64, 61]
        var codexReset = 220.0
        switch scenario {
        case .critical:
            hero = session(9, resets: 44, runsOut: 25, now: now)
            rest = [91, 100, 78, 71, 64, 61]
        case .likelyEmpty:
            hero = session(7, resets: 23, runsOut: -4, now: now)
            rest = [91, 100, 78, 71, 64, 61]
        case .plenty:
            hero = session(96, resets: 284, now: now)
            rest = [93, 100, 97, 74, 66, 62]
        case .normal:
            hero = session(38, resets: 70, now: now)
        case .stale:
            hero = session(94, resets: 154, runsOut: 140, now: now)
            rest = [93, 100, 86, 73, 65, 61]
            codexReset = -80
        case .reset:
            return [
                QuotaCard(
                    id: "c1", provider: "claude", plan: "Max 5x", readAt: readAt,
                    windows: [session(9, resets: -6, runsOut: -8, now: now)]),
                QuotaCard(
                    id: "c2", provider: "codex", readAt: readAt,
                    windows: [session(40, resets: -14, now: now)]),
            ]
        case .minimal:
            return [
                QuotaCard(
                    id: "c1", provider: "codex", readAt: readAt,
                    windows: [session(88, resets: 200, now: now)])
            ]
        case .runsOutEarly, .crowded:
            hero = session(48, resets: 154, runsOut: 135, now: now)
        }

        var cards = [
            QuotaCard(
                id: "c1", provider: "claude", plan: "Max 5x", account: "me@example.com", readAt: readAt,
                windows: [
                    hero,
                    long("weekly", .weekly, rest[0], days: 4.375, of: 7, now: now),
                    long("fable", .model, rest[1], days: 4.375, of: 7, label: "Fable", now: now),
                ]),
            QuotaCard(
                id: "c2", provider: "codex", readAt: readAt,
                windows: [
                    session(rest[2], resets: codexReset, now: now),
                    long("weekly", .weekly, rest[3], days: 5.0 + 1 / 12, of: 7, now: now),
                ]),
            QuotaCard(
                id: "c3", provider: "grok", readAt: readAt,
                windows: [long("weekly", .weekly, rest[4], days: 3.0 + 1 / 12, of: 7, now: now)]),
            QuotaCard(
                id: "c4", provider: "cursor", readAt: readAt,
                windows: [long("monthly", .monthly, rest[5], days: 12, of: 30, now: now)]),
        ]
        if scenario == .crowded {
            cards.append(
                QuotaCard(
                    id: "c5", provider: "claude", plan: "Pro", account: "work@example.com", folder: ".claude-work",
                    accountNumber: 2,
                    readAt: readAt,
                    windows: [
                        session(77, resets: 260, now: now),
                        long("weekly", .weekly, 55, days: 2, of: 7, now: now),
                    ]))
            // As they really are: several accounts, each with four long names.
            for (index, account) in ["someone.long@example.com", "another.person@example.com", "third@example.com"].enumerated() {
                cards.append(
                    QuotaCard(
                        id: "c6" + (index == 0 ? "" : "\(index)"), provider: "antigravity", plan: "Google AI Pro",
                        account: account, accountNumber: index == 0 ? nil : index + 1, readAt: readAt,
                        windows: [
                            long("a", .model, 69, days: 4, of: 7, label: "Gemini Models \u{B7} Weekly Limit Remaining", now: now),
                            long("b", .model, 95, days: 0.1, of: 0.21, label: "Gemini Models \u{B7} Five Hour Limit Remaining", now: now),
                            long("c", .model, 80, days: 4, of: 7, label: "Claude and GPT models \u{B7} Weekly Limit Remaining", now: now),
                            long("d", .model, 100, days: 0.1, of: 0.21, label: "Claude and GPT models \u{B7} Five Hour Limit Remaining", now: now),
                        ]))
            }
            cards.append(
                QuotaCard(
                    id: "c8", provider: "perplexity", plan: "Pro", account: "me@example.com", readAt: readAt,
                    windows: [long("weekly", .weekly, 64, days: 3.5, of: 7, now: now)], credits: 4_000))
            cards.append(
                QuotaCard(
                    id: "c7", provider: "brand-new-tool", readAt: readAt,
                    windows: [long("credits", .other, 70, days: 9, of: 30, label: "Credits", now: now)]))
        }
        return cards
    }

    private static func usage(
        _ scenario: DemoScenario, now: Date, readAt: Date, zone: TimeZone
    ) -> UsageSummary {
        let today = DayKey(readAt, in: zone)
        let total: Double =
            switch scenario {
            case .plenty: 21.40
            case .stale: 238.60
            case .critical, .likelyEmpty: 541.86
            default: DemoSeries.daily.last!
            }
        let scale = total / DemoSeries.daily.last!
        var series = DemoSeries.daily
        series[series.count - 1] = total
        func tokens(_ millions: Double) -> Int64 { Int64(millions * scale * 1_000_000) }
        func cents(_ usd: Double) -> Double { (usd * scale * 100).rounded() / 100 }
        let models: [(String, Double, Double)] = [
            ("claude-opus-5-5", 318.22, 812), ("claude-fable-5-1", 96.74, 214),
            ("gpt-5.6-sol", 41.30, 121), ("grok-4.7-build", 24.15, 53),
        ]
        let devices: [(String, Double, Double, Double)] = [
            ("MacBook Pro", 341.20, 868, 0), ("Windows PC", 118.06, 288, 2), ("build-server", 21.15, 44, 11),
        ]
        return UsageSummary(
            day: today.text, timeZone: zone.identifier, readAt: readAt, usd: total,
            tokens: tokens(1200),
            models: models.map { .init(name: $0.0, usd: cents($0.1), tokens: tokens($0.2)) },
            devices: devices.enumerated().map { index, item in
                .init(
                    id: "d\(index)", name: item.0, usd: cents(item.1), tokens: tokens(item.2),
                    updatedAt: readAt.addingTimeInterval(-item.3 * 60), isSource: index == 0)
            },
            days: series.enumerated().map { index, usd in
                // Tokens follow the cost loosely, as a day's mix of models does.
                .init(
                    day: today.adding(days: index - series.count + 1).text, usd: usd,
                    tokens: index == series.count - 1
                        ? tokens(1200) : Int64(usd * 2_500_000 * (1 + 0.28 * sin(Double(index) * 1.7))))
            })
    }
}
