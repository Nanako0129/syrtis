import Foundation

/// Which quotas of one computer the reader wants to see, and which one first. By
/// the ids in its snapshots, which stay the same for an account.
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

    /// Hiding the last quota of an account hides the account: it would come back
    /// by itself with the news that it could not be read.
    public mutating func toggle(_ reading: WindowReading, of card: QuotaCard) {
        toggle(reading.id)
        let all = card.windows.map { card.id + WindowReading.separator + $0.id }
        if hidden.isSuperset(of: all) {
            hidden.subtract(all)
            toggle(card.id)
        }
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

    /// Each computer has its own ids, so each has its own choice.
    private static func key(_ source: String) -> String { "settings.quotas." + source }

    public init(_ defaults: UserDefaults?, source: String) {
        self = defaults?.data(forKey: Self.key(source)).flatMap { try? JSONDecoder().decode(Self.self, from: $0) } ?? .init()
    }

    public func save(_ defaults: UserDefaults?, source: String) {
        defaults?.set(try? JSONEncoder().encode(self), forKey: Self.key(source))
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

    /// Read, and nothing of it is a share of something: there are only balances,
    /// or usage and no account at all. Not the same as waiting.
    public var hasOnlyBalances: Bool {
        guard !cards.isEmpty else { return usage.days.contains { $0.usd > 0 || $0.tokens > 0 } }
        return cards.allSatisfy(\.windows.isEmpty) && cards.contains { $0.credits != nil }
    }

    /// Whether the choice is why there is no quota to show. An account may have
    /// none by itself: it has only a balance, or could not be read. A balance
    /// that is still there was not hidden along with another one.
    public func isAllHidden(by choice: QuotaChoice) -> Bool {
        let shown = showing(choice).cards
        guard shown.allSatisfy(\.windows.isEmpty), shown != cards else { return false }
        return !cards.allSatisfy(\.windows.isEmpty) || !shown.contains { $0.credits != nil }
    }

    /// For the Lock Screen and widgets, which others can see.
    public var withoutAccountNames: QuotaSnapshot {
        var shown = self
        for index in cards.indices { (shown.cards[index].account, shown.cards[index].folder) = (nil, nil) }
        return shown
    }
}

extension UsageSummary {
    /// With the sign for "at least" when something is known to be missing.
    public func atLeast(_ text: String) -> String { (isIncomplete ? "\u{2265}" : "") + text }
}

extension QuotaCard {
    /// The address, else the folder as on the Mac, else a number.
    public var accountName: String? { account ?? folder ?? accountNumber.map(Copy.account) }
}
