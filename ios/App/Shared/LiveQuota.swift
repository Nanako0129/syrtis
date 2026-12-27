import Foundation
import MobileCore

/// One card, cut down to what a Live Activity may carry.
struct LiveQuota: Codable, Hashable, Sendable {
    private(set) var snapshot: QuotaSnapshot
    private(set) var sentAt: Date
    /// The window to put first, when the reader chose one of this card.
    private(set) var focus: String?

    /// The system refuses attributes and state above 4096 bytes together. The
    /// attributes are a theme name and a card id, so this leaves room for them.
    static let byteLimit = 3500

    /// Nil when the card is missing, has no windows or cannot be made to fit.
    init?(_ source: QuotaSnapshot, cardID: String, focus: String? = nil, now: Date) {
        // On the Lock Screen anyone can read it.
        guard let card = source.withoutAccountNames.cards.first(where: { $0.id == cardID }), !card.windows.isEmpty else {
            return nil
        }
        var usage = source.usage
        usage.models = []
        usage.devices = []
        usage.days = usage.days.suffix(1)
        snapshot = QuotaSnapshot(
            generatedAt: source.generatedAt, source: source.source, cards: [card], usage: usage)
        sentAt = now
        self.focus = snapshot.readings(now: now).contains { $0.id == focus } ? focus : nil

        // The main window is the last thing to go.
        let hero = HomeModel(snapshot, now: now, focus: self.focus).hero?.windowID
        while byteCount > Self.byteLimit {
            guard let index = snapshot.cards[0].windows.lastIndex(where: { $0.id != hero }) else {
                return nil
            }
            snapshot.cards[0].windows.remove(at: index)
        }
    }

    /// Infinite when it cannot be encoded, so such a state is never sent.
    var byteCount: Int { (try? JSONEncoder().encode(self).count) ?? .max }

    /// The first moment the card's reading stops being the whole truth: it gets
    /// old, or a window it describes runs out or resets. The system marks the
    /// activity stale then, the only redraw it gives an app that is not running.
    var staleDate: Date? {
        let card = snapshot.cards[0]
        let times = card.windows.flatMap { [$0.pace?.runsOutAt, $0.resetsAt] }.compactMap(\.self)
        return (times + [card.readAt.addingTimeInterval(Freshness.limit + 1)]).filter { $0 > sentAt }.min()
    }

    /// What to draw. A stale activity stays on screen for hours without another
    /// redraw, so it may hold only facts that do not expire: the last reading,
    /// when it was taken, and when the window resets.
    func model(isStale: Bool, at date: Date) -> HomeModel {
        guard isStale else { return HomeModel(snapshot, now: max(date, sentAt), focus: focus) }
        // The stale redraw can be prepared ahead of time.
        var model = HomeModel(snapshot, now: max(date, staleDate ?? date), focus: focus, assumingStale: true)
        // "Today" would turn false at midnight, with nothing to redraw it.
        if let day = DayKey(snapshot.usage.day) { model.today.label = .day(day) }
        return model
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(sentAt)
        hasher.combine(snapshot.cards[0].id)
    }
}
