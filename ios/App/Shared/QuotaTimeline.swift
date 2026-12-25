import Foundation
import MobileCore

/// When a widget must be drawn again. Free of WidgetKit so it can be tested on
/// a Mac.
enum QuotaTimeline {
    /// How soon to ask for a new snapshot, whatever the current one says.
    static let refresh: TimeInterval = 30 * 60

    /// Now, then every moment at which the same snapshot reads differently.
    static func dates(_ snapshot: QuotaSnapshot, now: Date) -> [Date] {
        [now] + snapshot.transitionDates(after: now)
    }

    static func reload(_ dates: [Date], now: Date) -> Date {
        min(dates.last ?? .distantFuture, now.addingTimeInterval(refresh))
    }
}
