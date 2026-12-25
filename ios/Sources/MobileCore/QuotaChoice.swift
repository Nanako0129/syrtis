import Foundation

/// Which quotas the reader wants to see, and which one first. By the ids in
/// the snapshot, which stay the same for an account on one computer.
public struct QuotaChoice: Codable, Hashable, Sendable {
    /// Of cards, and of windows as `WindowReading.id` has them. What is hidden is
    /// kept and not what is shown, so that a new account appears by itself.
    public var hidden: Set<String> = []
    /// Nil for whichever is most pressing.
    public var focus: String?

    public init(hidden: Set<String> = [], focus: String? = nil) {
        self.hidden = hidden
        self.focus = focus
    }

    public func shows(_ reading: WindowReading) -> Bool {
        !hidden.contains(reading.cardID) && !hidden.contains(reading.id)
    }

    /// Hiding the quota that comes first gives up its place.
    public mutating func toggle(_ id: String) {
        if hidden.remove(id) == nil { hidden.insert(id) }
        if let focus, hidden.contains(focus) || hidden.contains(where: { focus.hasPrefix($0 + WindowReading.separator) }) {
            self.focus = nil
        }
    }

    /// Puts a reading first, and shows it if it was hidden. A second time takes
    /// it back.
    public mutating func star(_ reading: WindowReading) {
        guard focus != reading.id else { return focus = nil }
        hidden.subtract([reading.id, reading.cardID])
        focus = reading.id
    }

    // MARK: Kept where the widgets can read it

    private static let key = "settings.quotas"

    public init(_ defaults: UserDefaults?) {
        self = defaults?.data(forKey: Self.key).flatMap { try? JSONDecoder().decode(Self.self, from: $0) } ?? .init()
    }

    public func save(_ defaults: UserDefaults?) {
        defaults?.set(try? JSONEncoder().encode(self), forKey: Self.key)
    }
}

extension QuotaSnapshot {
    public func showing(_ choice: QuotaChoice) -> QuotaSnapshot {
        var shown = self
        shown.cards = cards.compactMap { card in
            guard !choice.hidden.contains(card.id) else { return nil }
            var card = card
            let had = card.windows.count
            card.windows.removeAll { choice.hidden.contains(card.id + WindowReading.separator + $0.id) }
            return had > 0 && card.windows.isEmpty ? nil : card
        }
        return shown
    }

    /// For the Lock Screen and widgets, which others can see.
    public var withoutAccountNames: QuotaSnapshot {
        var shown = self
        for index in cards.indices { (shown.cards[index].account, shown.cards[index].folder) = (nil, nil) }
        return shown
    }
}

extension QuotaCard {
    /// The address, else the folder as on the Mac, else a number.
    public var accountName: String? { account ?? folder ?? accountNumber.map(Copy.account) }
}
