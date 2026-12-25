import Foundation
import Testing

@testable import SyrtisSnapshot

private func at(_ seconds: Double) -> Date { Date(timeIntervalSince1970: seconds) }

/// Written out in `Fixtures/snapshot-v1.json`, byte for byte.
private var sample: QuotaSnapshot {
    QuotaSnapshot(
        generatedAt: at(1_798_183_200.5), source: .init(id: "mac", name: "MacBook Pro"),
        cards: [
            QuotaCard(
                id: "c1", provider: "claude", plan: "Max 5x", accountLabel: "2", readAt: at(1_798_183_140),
                windows: [
                    QuotaWindow(
                        id: "w1", kind: .session, remaining: 48.5, resetsAt: at(1_798_192_440),
                        durationSeconds: 18_000,
                        pace: .init(deltaPercent: -3.25, runsOutAt: at(1_798_191_300))),
                    QuotaWindow(id: "w2", kind: .model, label: "Fable", remaining: 100),
                ]),
            QuotaCard(
                id: "c2", provider: "codex", readAt: at(1_798_180_000), windows: [], problem: .signedOut),
        ],
        usage: UsageSummary(
            day: "2026-12-25", timeZone: "Asia/Taipei", readAt: at(1_798_183_100), usd: 480.41,
            tokens: 1_200_000_000, models: [.init(name: "claude-opus-5-5", usd: 480.41, tokens: 1_200_000_000)],
            devices: [
                .init(id: "d1", name: "MacBook Pro", usd: 480.41, tokens: 1_200_000_000,
                    updatedAt: at(1_798_183_100), isSource: true),
                .init(id: "d2", name: "Windows PC", usd: 0, tokens: 0, updatedAt: nil, state: .unread,
                    isSource: false),
            ],
            isIncomplete: true, mayDoubleCount: false,
            days: [
                .init(day: "2026-12-24", usd: 12, tokens: 34), .init(day: "2026-12-25", usd: 480.41, tokens: 1_200_000_000),
            ]))
}

private func fixture(_ name: String) throws -> Data {
    let url = try #require(Bundle.module.url(forResource: "Fixtures/\(name)", withExtension: "json"))
    return try Data(contentsOf: url)
}

@Suite struct Contract {
    /// Fails when a field is renamed, a date is written another way or a key is
    /// dropped. Apps already installed read what is in this file: change it only
    /// together with `currentSchema`.
    @Test func theWrittenFormStaysAsItIs() throws {
        let written = try fixture("snapshot-v1")
        #expect(String(decoding: try sample.encoded(), as: UTF8.self) + "\n" == String(decoding: written, as: UTF8.self))
        #expect(try QuotaSnapshot.decode(written) == sample)
    }

    @Test func aNewerFormIsToldFromADamagedOne() throws {
        #expect(throws: SnapshotError.newerSchema(2)) { try QuotaSnapshot.decode(fixture("snapshot-v2")) }
        #expect(throws: SnapshotError.malformed) { try QuotaSnapshot.decode(Data("{}".utf8)) }
    }

    /// The next version may add fields and values without a new schema.
    @Test func additionsAreIgnored() throws {
        var text = String(decoding: try fixture("snapshot-v1"), as: UTF8.self)
        text = text.replacingOccurrences(of: #""state":"unread""#, with: #""state":"asleep","extra":[1]"#)
            .replacingOccurrences(of: #""problem":"signedOut""#, with: #""problem":"paused""#)
            .replacingOccurrences(of: #""kind":"model""#, with: #""kind":"hourly""#)
        let value = try QuotaSnapshot.decode(Data(text.utf8))
        #expect(value.usage.devices[1].state == .stale && value.cards[1].problem == .other)
        #expect(value.cards[0].windows[1].kind == .other)
    }

    @Test func nothingBeyondTheLimitsIsReadOrWritten() throws {
        let long = String(repeating: "x", count: QuotaSnapshot.Limit.text + 1)
        let edits: [(String, (inout QuotaSnapshot) -> Void)] = [
            ("model name", { $0.usage.models[0].name = long }), ("device name", { $0.usage.devices[0].name = long }),
            ("source name", { $0.source.name = long }), ("plan", { $0.cards[0].plan = long }),
            ("account", { $0.cards[0].accountLabel = long }), ("window label", { $0.cards[0].windows[1].label = long }),
            ("control character", { $0.usage.models[0].name = "a\u{1b}[31m" }), ("line break", { $0.source.name = "a\nb" }),
            ("empty id", { $0.cards[0].id = "" }),
            ("long id", { $0.cards[0].windows[0].id = String(repeating: "x", count: 129) }),
            ("cards", { value in
                value.cards = (0...QuotaSnapshot.Limit.cards).map {
                    QuotaCard(id: "\($0)", provider: "claude", readAt: at(1), windows: [])
                }
            }),
            ("models", { $0.usage.models = Array(repeating: $0.usage.models[0], count: QuotaSnapshot.Limit.models + 1) }),
            ("days", { value in
                let last = DayKey(value.usage.day)!
                value.usage.days = (0...QuotaSnapshot.Limit.days).reversed().map {
                    .init(day: last.adding(days: -$0).text, usd: 0, tokens: 0)
                }
            }),
        ]
        for (name, edit) in edits {
            var value = sample
            edit(&value)
            #expect(throws: SnapshotError.malformed, "\(name)") { try value.encoded() }
        }
        #expect(throws: SnapshotError.malformed) {
            try QuotaSnapshot.decode(Data(repeating: 0x20, count: QuotaSnapshot.Limit.bytes) + fixture("snapshot-v1"))
        }
    }

    /// Within every count, and still more than may be sent.
    @Test func aSnapshotTooLargeToSendSaysSo() {
        var value = sample
        let name = String(repeating: "字", count: QuotaSnapshot.Limit.text)
        let windows = (0..<QuotaSnapshot.Limit.windows).map {
            QuotaWindow(id: "\($0)", kind: .other, label: name, remaining: 1)
        }
        value.cards = (0..<QuotaSnapshot.Limit.cards).map {
            QuotaCard(id: "\($0)", provider: "claude", readAt: at(1), windows: windows)
        }
        #expect(throws: SnapshotError.tooLarge) { try value.encoded() }
    }
}
