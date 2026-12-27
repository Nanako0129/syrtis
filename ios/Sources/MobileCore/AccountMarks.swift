import Foundation

/// What tells the logins of one service apart where others can see it: a letter,
/// or a sign or two of the reader's own. A number would stand among percentages
/// and times, and an address is nobody else's business.
public struct AccountMarks: Equatable, Sendable {
    /// Two signs hold a word in Chinese, and still fit under a graphic.
    public static let most = 2
    private var marks: [String: String] = [:]

    /// From everything the computer sent: a login keeps its letter when others
    /// are hidden.
    public init(_ snapshot: QuotaSnapshot, own: [String: String] = [:]) {
        for cards in Dictionary(grouping: snapshot.cards, by: \.provider).values {
            // The same ones however many logins there are, or one would change its
            // mark when another goes. A third digit would not fit.
            var free = (1...max(99, cards.count)).map(Self.letter)
            // In the order of the numbers, so that a later login never takes the
            // letter of an earlier one.
            for card in cards.sorted(by: { ($0.accountNumber ?? 1, $0.id) < ($1.accountNumber ?? 1, $1.id) }) {
                let wanted = Self.letter(card.accountNumber ?? 1)
                let letter = free.contains(wanted) ? wanted : free[0]
                free.removeAll { $0 == letter }
                if let mark = own[card.id].flatMap(Self.clean) {
                    marks[card.id] = mark
                } else if cards.count > 1 {
                    marks[card.id] = letter
                }
            }
        }
    }

    /// Nil for the only login of a service that was given none.
    public subscript(cardID: String) -> String? { marks[cardID] }

    /// Of several computers, whose ids never meet.
    func joined(_ other: AccountMarks) -> AccountMarks {
        var all = self
        all.marks.merge(other.marks) { mine, _ in mine }
        return all
    }

    static func letter(_ number: Int) -> String {
        (1...26).contains(number) ? String(UnicodeScalar(UInt8(64 + number))) : String(number)
    }

    /// Nil when nothing is left. An address does not become one by accident.
    public static func clean(_ text: String) -> String? {
        let kept = text.filter { !$0.isWhitespace && !$0.isNewline && $0 != "@" }.prefix(most)
        return kept.isEmpty ? nil : String(kept)
    }

    // MARK: The reader's own

    /// Each computer has its own ids.
    private static let prefix = "settings.marks."
    public static func own(_ defaults: UserDefaults?, source: String) -> [String: String] {
        defaults?.dictionary(forKey: prefix + source) as? [String: String] ?? [:]
    }
    public static func save(_ own: [String: String], _ defaults: UserDefaults?, source: String) {
        defaults?.set(own.compactMapValues(clean), forKey: prefix + source)
    }
    static func forget(_ defaults: UserDefaults?) {
        for key in defaults?.dictionaryRepresentation().keys.filter({ $0.hasPrefix(prefix) }) ?? [] {
            defaults?.removeObject(forKey: key)
        }
    }
}

extension HomeModel {
    func marked(_ marks: AccountMarks) -> HomeModel {
        var model = self
        model.hero?.mark = hero.flatMap { marks[$0.cardID] }
        model.actual?.mark = actual.flatMap { marks[$0.cardID] }
        model.others = others.map { $0.marked(marks) }
        return model
    }
}
// The phone's own pages name an account by its address. The letter goes before it
// there, so that "Claude B" on a widget or the Watch can be looked up.
extension AccountMarks {
    func before(_ name: String?, _ cardID: String) -> String? {
        // One whose address stays on the computer still has its letter.
        let all = [self[cardID], name].compactMap(\.self)
        return all.isEmpty ? nil : all.joined(separator: " \u{B7} ")
    }
}
extension HomeModel {
    public func lettered(_ marks: AccountMarks) -> HomeModel {
        var model = self
        if let hero { model.accountLabel = marks.before(accountLabel, hero.cardID) }
        model.hero?.account = hero.flatMap { marks.before($0.account, $0.cardID) }
        model.actual?.account = actual.flatMap { marks.before($0.account, $0.cardID) }
        for index in others.indices { model.others[index].account = marks.before(others[index].account, others[index].cardID) }
        return model
    }
}
extension DetailModel {
    public func lettered(_ marks: AccountMarks) -> DetailModel {
        var model = self
        model.accountLabel = marks.before(accountLabel ?? plan, hero.cardID)
        return model
    }
}
extension WindowReading {
    func marked(_ marks: AccountMarks) -> WindowReading {
        var reading = self
        reading.mark = marks[cardID]
        return reading
    }
}
