import Foundation
import MobileCore
import Observation
import UserNotifications

/// Keeps the system's list of notices the same as what the reader asked for.
@Observable @MainActor
final class Reminders {
    private(set) var all = ResetReminder.load(.standard)
    /// The reader asked for one and the system may not show any.
    var isRefused = false
    private static let prefix = "reset."

    func contains(_ id: String) -> Bool { all.contains { $0.id == id } }

    func add(_ reading: WindowReading) async {
        guard let reminder = ResetReminder(reading, now: .now) else { return }
        // Asked when there is a reason to, never at the first launch.
        let isAllowed = (try? await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound])) ?? false
        guard isAllowed else {
            isRefused = true
            return
        }
        set(all.filter { $0.id != reminder.id } + [reminder])
    }

    func remove(_ id: String) { set(all.filter { $0.id != id }) }
    func removeAll() { set([]) }

    /// After every reading: the moment may have moved, or the quota may be back.
    /// `all` are the accounts of every computer, when they are known.
    func update(_ everything: QuotaSnapshot, _ choice: QuotaChoice, _ marks: AccountMarks, all held: Set<String>? = nil) {
        guard !all.isEmpty else { return }
        // Another computer's quotas are not in this snapshot and say nothing.
        let known = Set(everything.cards.map(\.id))
        let mine = all.filter { known.contains($0.cardID) || $0.at <= .now || held?.contains($0.cardID) == false }
        let unread = Set(everything.cards.filter { $0.windows.isEmpty }.map(\.id))
        let kept = ResetReminder.kept(mine, everything.named(choice, marks, now: .now), unread: unread, now: .now)
        set(all.filter { reminder in !mine.contains { $0.id == reminder.id } } + kept)
    }

    private func set(_ new: [ResetReminder]) {
        guard new != all else { return }
        let center = UNUserNotificationCenter.current()
        let gone = all.filter { old in !new.contains(old) }.map { Self.prefix + $0.id }
        center.removePendingNotificationRequests(withIdentifiers: gone)
        for reminder in new where !all.contains(reminder) {
            let content = UNMutableNotificationContent()
            content.title = reminder.title
            content.body = reminder.text
            content.sound = .default
            content.userInfo = ["reading": reminder.id]
            let wait = max(1, reminder.at.timeIntervalSinceNow)
            center.add(
                UNNotificationRequest(
                    identifier: Self.prefix + reminder.id, content: content,
                    trigger: UNTimeIntervalNotificationTrigger(timeInterval: wait, repeats: false)))
        }
        all = new
        ResetReminder.save(new, .standard)
    }
}
