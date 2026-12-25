import Foundation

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

    public static func calendar(_ zone: TimeZone) -> Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone
        return calendar
    }
}
