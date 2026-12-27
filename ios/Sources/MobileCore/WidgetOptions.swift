import Foundation

/// The accounts and quotas a widget can be set to. What is hidden in the app is
/// left out: a widget would not show it.
public struct WidgetOptions: Sendable {
    public struct Quota: Equatable, Sendable {
        public var id: String
        public var name: String
        public var provider: String
    }
    public struct Account: Equatable, Sendable {
        public var id: String
        /// "Claude B".
        public var name: String
        /// The address or folder, and the plan.
        public var detail: String?
        public var provider: String
        public var quotas: [Quota]
    }
    public struct Computer: Equatable, Sendable {
        public var name: String
        public var accounts: [Account]
    }
    public var computers: [Computer] = []
    /// Services with several logins on the computer the app shows.
    public var shared: [String] = []
    private var names: [String: String] = [:]

    /// The computer the app shows comes first.
    public init(_ snapshots: [QuotaSnapshot], defaults: UserDefaults?) {
        names = WidgetNames.load(defaults)
        for (index, snapshot) in snapshots.enumerated() {
            let source = WidgetSource(.automatic, shown: snapshot, defaults: defaults)
            let shown = snapshot.showing(source.choice)
            let accounts = shown.cards.map { card in
                let name = source.name(card)
                return Account(
                    id: card.id, name: name,
                    detail: [card.account ?? card.folder, card.account == nil ? nil : card.folder, card.plan].compactMap(\.self).first,
                    provider: card.provider,
                    quotas: card.windows.map {
                        Quota(
                            id: card.id + WindowReading.separator + $0.id,
                            name: name + " \u{B7} " + Copy.window(kind: $0.kind, label: $0.label), provider: card.provider)
                    })
            }
            computers.append(Computer(name: Copy.computer(snapshot.source.name, index + 1), accounts: accounts))
            if index == 0 {
                for account in accounts where accounts.filter({ $0.provider == account.provider }).count > 1 {
                    if !shared.contains(account.provider) { shared.append(account.provider) }
                }
            }
        }
    }

    public func account(_ id: String) -> Account? { computers.lazy.flatMap(\.accounts).first { $0.id == id } }
    public func quota(_ id: String) -> Quota? {
        computers.lazy.flatMap(\.accounts).flatMap(\.quotas).first { $0.id == id }
    }
    /// For what is hidden or gone.
    public func formerName(_ id: String) -> String { names[WidgetSource.cardID(id)] ?? "\u{2014}" }
}
