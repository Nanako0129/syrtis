import AppIntents
import Foundation
import MobileCore

/// What can be chosen in the settings of a widget. It is the reader who opened
/// them, so an address may stand here, and nowhere on the widget.
struct AccountEntity: AppEntity {
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Account"
    static let defaultQuery = AccountQuery()
    private static let all = "all:"

    /// A card's own id, or "all:claude" for every login of a service.
    var id: String
    var title: String
    var detail: String?
    var provider: String?

    var displayRepresentation: DisplayRepresentation { .make(title, detail, provider) }

    var scope: WidgetScope {
        id.hasPrefix(Self.all) ? .logins(provider: String(id.dropFirst(Self.all.count))) : .login(id)
    }

    static func every(_ provider: String) -> AccountEntity {
        AccountEntity(id: all + provider, title: Copy.allAccounts(provider), provider: provider)
    }
    init(_ option: WidgetOptions.Account) {
        self.init(id: option.id, title: option.name, detail: option.detail, provider: option.provider)
    }
    init(id: String, title: String, detail: String? = nil, provider: String? = nil) {
        self.id = id
        self.title = title
        self.detail = detail
        self.provider = provider
    }
}

struct AccountQuery: EntityQuery {
    /// One for each id even when it is gone: left out, the setting would turn
    /// empty by itself, and the widget show another account.
    func entities(for identifiers: [String]) async -> [AccountEntity] {
        let options = await WidgetOptions.current()
        return identifiers.map { id in
            if case .logins(let provider) = AccountEntity(id: id, title: "").scope { return .every(provider) }
            return options.account(id).map(AccountEntity.init) ?? AccountEntity(id: id, title: options.formerName(id))
        }
    }

    func suggestedEntities() async -> IntentItemCollection<AccountEntity> {
        let options = await WidgetOptions.current()
        var sections: [IntentItemSection<AccountEntity>] = []
        if !options.shared.isEmpty {
            sections.append(.init(.init(stringLiteral: Copy.wholeService), items: options.shared.map { .init(.every($0)) }))
        }
        sections += options.computers.map { computer in
            // Named only when there are several to tell apart.
            .init(
                .init(stringLiteral: options.computers.count > 1 ? computer.name : Copy.singleAccount),
                items: computer.accounts.map { .init(AccountEntity($0)) })
        }
        return IntentItemCollection(sections: sections)
    }
}

struct QuotaEntity: AppEntity {
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Quota"
    static let defaultQuery = QuotaQuery()

    var id: String
    /// Stands alone in the closed sheet, so it names the account as well.
    var title: String
    var provider: String?

    var displayRepresentation: DisplayRepresentation { .make(title, nil, provider) }
}

struct QuotaQuery: EntityQuery {
    func entities(for identifiers: [String]) async -> [QuotaEntity] {
        let options = await WidgetOptions.current()
        return identifiers.map { id in
            options.quota(id).map { QuotaEntity(id: id, title: $0.name, provider: $0.provider) }
                ?? QuotaEntity(id: id, title: options.formerName(id))
        }
    }

    func suggestedEntities() async -> IntentItemCollection<QuotaEntity> {
        let options = await WidgetOptions.current()
        let accounts = options.computers.flatMap(\.accounts)
        return IntentItemCollection(
            sections: accounts.filter { !$0.quotas.isEmpty }.map { account in
                .init(
                    .init(stringLiteral: [account.name, account.detail].compactMap(\.self).joined(separator: " \u{B7} ")),
                    items: account.quotas.map { .init(QuotaEntity(id: $0.id, title: $0.name, provider: $0.provider)) })
            })
    }
}

extension DisplayRepresentation {
    fileprivate static func make(_ title: String, _ detail: String?, _ provider: String?) -> DisplayRepresentation {
        DisplayRepresentation(
            title: .init(stringLiteral: title), subtitle: detail.map { .init(stringLiteral: $0) },
            image: provider.flatMap(ProviderIcon.file).map { .init(url: $0) })
    }
}

extension WidgetOptions {
    /// From what is held: the sheet cannot wait for iCloud.
    static func current() async -> WidgetOptions {
        guard let summary = await PhoneSync.shared?.held(), let shown = summary.shown else { return WidgetOptions([], defaults: nil) }
        return WidgetOptions(
            [shown] + summary.snapshots.filter { $0.source.id != shown.source.id }, defaults: PhoneSync.defaults)
    }
}
