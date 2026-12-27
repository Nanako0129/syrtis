import Foundation

/// A notice the reader asked for, once, at the moment a quota is due to reset.
///
/// The phone knows that moment in advance, so it needs no server and no Mac that
/// is awake. Running out is another matter: that moment moves with every
/// reading, and a notice about it would be a guess.
public struct ResetReminder: Codable, Equatable, Sendable, Identifiable {
    /// The reading's.
    public var id: String
    public var at: Date
    /// "Claude B Weekly". The Lock Screen shows it, so never an address.
    public var name: String

    public init?(_ reading: WindowReading, now: Date) {
        guard let at = reading.resetsAt, at > now else { return nil }
        id = reading.id
        self.at = at
        name = Copy.who(reading) + " " + Copy.windowName(reading)
    }

    public var cardID: String { WidgetSource.cardID(id) }
    public var title: String { name }
    /// Nobody has read it yet, so it does not say that the quota is full.
    public var text: String { Copy.t("Was due to reset at %@", Copy.clock(at)) }

    /// What is still to come, by what the computer says now. `shown` is what the
    /// reader has not hidden, with their marks.
    public static func kept(_ held: [ResetReminder], _ shown: [WindowReading], unread: Set<String>, now: Date) -> [ResetReminder] {
        held.compactMap { reminder in
            guard reminder.at > now else { return nil }
            guard let reading = shown.first(where: { $0.id == reminder.id }) else {
                // An account that could not be read this time has not gone.
                return unread.contains(WidgetSource.cardID(reminder.id)) ? reminder : nil
            }
            // It came back early: there is nothing left to wait for.
            if let at = reading.resetsAt, at > reminder.at.addingTimeInterval(30 * 60), (reading.remaining ?? 0) >= 95 { return nil }
            return ResetReminder(reading, now: now)
        }
    }

    /// The same for all of one computer's. What is hidden goes, also while its
    /// account cannot be read.
    public static func kept(
        _ held: [ResetReminder], in everything: QuotaSnapshot, _ choice: QuotaChoice, _ marks: AccountMarks, now: Date
    ) -> [ResetReminder] {
        let unread = Set(everything.showing(choice).cards.filter { $0.windows.isEmpty }.map(\.id))
        return kept(held.filter { !choice.hidden.contains($0.id) }, everything.named(choice, marks, now: now), unread: unread, now: now)
    }

    // MARK: Kept by the app

    private static let key = "settings.reminders"
    public static func load(_ defaults: UserDefaults) -> [ResetReminder] {
        defaults.data(forKey: key).flatMap { try? JSONDecoder().decode([ResetReminder].self, from: $0) } ?? []
    }
    public static func save(_ all: [ResetReminder], _ defaults: UserDefaults) {
        defaults.set(try? JSONEncoder().encode(all), forKey: key)
    }
}

extension QuotaSnapshot {
    /// Everything the reader has not hidden, named as on the widgets.
    public func named(_ choice: QuotaChoice, _ marks: AccountMarks, now: Date) -> [WindowReading] {
        showing(choice).readings(now: now).map { $0.marked(marks) }
    }
}
