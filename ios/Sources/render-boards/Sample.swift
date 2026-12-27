import Foundation
import MobileCore
import MobileRender

/// Seven logins of four services, as a heavy user has them.
enum Sample {
    static let now = ThemeRenderer.now
    static let read = now.addingTimeInterval(-60)

    static func at(_ minutes: Double?) -> Date? { minutes.map { now.addingTimeInterval($0 * 60) } }

    static func window(
        _ id: String, _ kind: WindowKind, _ left: Double, resets: Double, of length: Double, out: Double? = nil,
        label: String? = nil
    ) -> QuotaWindow {
        QuotaWindow(
            id: id, kind: kind, label: label, remaining: left, resetsAt: at(resets), durationSeconds: length * 60,
            pace: .init(deltaPercent: left - resets / length * 100, runsOutAt: at(out)))
    }
    static let session = 300.0, week = 10_080.0

    static let snapshot: QuotaSnapshot = {
        var value = DemoData.snapshot(.runsOutEarly, now: now, zone: ThemeRenderer.zone)
        func card(_ id: String, _ provider: String, _ number: Int?, _ windows: [QuotaWindow]) -> QuotaCard {
            QuotaCard(id: id, provider: provider, accountNumber: number, readAt: read, windows: windows)
        }
        value.cards = [
            card("a", "claude", nil, [
                window("s", .session, 48, resets: 154, of: session, out: 135),
                window("w", .weekly, 93, resets: 6300, of: week),
                window("f", .model, 100, resets: 6300, of: week, label: "Fable"),
            ]),
            card("b", "claude", 2, [
                window("s", .session, 77, resets: 220, of: session), window("w", .weekly, 55, resets: 3900, of: week),
                window("f", .model, 91, resets: 3900, of: week, label: "Fable"),
            ]),
            card("c", "claude", 3, [
                window("s", .session, 9, resets: 71, of: session, out: 25), window("w", .weekly, 88, resets: 8100, of: week),
                window("f", .model, 100, resets: 8100, of: week, label: "Fable"),
            ]),
            card("d", "codex", nil, [
                window("s", .session, 81, resets: 220, of: session), window("w", .weekly, 72, resets: 7320, of: week),
            ]),
            card("e", "codex", 2, [
                window("s", .session, 34, resets: 96, of: session), window("w", .weekly, 61, resets: 2000, of: week),
            ]),
            card("g", "grok", nil, [window("w", .weekly, 64, resets: 4440, of: week)]),
            card("u", "cursor", nil, [window("m", .monthly, 61, resets: 17_280, of: 43_200)]),
        ]
        return value
    }()

    static let all = snapshot.readings(now: now)
    static func reading(_ card: String, _ window: String) -> WindowReading {
        all.first { $0.cardID == card && $0.windowID == window }!
    }
    /// The letter of a login; nil when the service has only one.
    static func mark(_ reading: WindowReading) -> String? {
        ["a": "A", "b": "B", "c": "C", "d": "A", "e": "B"][reading.cardID]
    }
    static func who(_ reading: WindowReading) -> String {
        [Copy.providerShort(reading.provider), mark(reading)].compactMap(\.self).joined(separator: " ")
    }
    static func model(_ reading: WindowReading) -> HomeModel { HomeModel(snapshot, now: now, focus: reading.id) }

    static func clock(_ date: Date?) -> String { date.map { Copy.moment($0, now: now) } ?? "" }
    static func isLow(_ reading: WindowReading) -> Bool { (reading.shownPercent ?? 100) <= 10 }
    static func warns(_ reading: WindowReading) -> Bool { reading.gapSeconds != nil || isLow(reading) }
    static func sentence(_ reading: WindowReading) -> String {
        reading.gapSeconds != nil ? "預計 \(clock(reading.runsOutAt)) 用盡" : "撐得到重置"
    }
    static func reset(_ reading: WindowReading) -> String { "\(clock(reading.resetsAt)) 重置" }
    static func gap(_ reading: WindowReading) -> String {
        reading.gapSeconds != nil ? "\(clock(reading.runsOutAt)) 用盡" : reset(reading)
    }
    static func id(_ card: String, _ window: String) -> String { reading(card, window).id }
}
