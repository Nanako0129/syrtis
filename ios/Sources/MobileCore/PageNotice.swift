import Foundation

/// The one line above a page that says why its figures may not be the whole
/// story. Only the most important is said; the Devices page has room for more.
public enum PageNotice: Equatable, Sendable {
    /// The computer writes a format that this app cannot read yet.
    case needsUpdate(source: String)
    case unread(provider: String, ReadProblem, source: String)
    case severalUnread(Int)
    /// The computer that was shown has gone, and another took its place.
    case replaced(source: String)

    public init?(_ summary: CacheSummary) {
        guard let shown = summary.shown else { return nil }
        let source = Copy.computer(shown.source.name)
        let unread = shown.cards.filter { $0.problem != nil }
        if summary.state == .needsUpdate {
            self = .needsUpdate(source: source)
        } else if unread.count > 1 {
            self = .severalUnread(unread.count)
        } else if let card = unread.first, let problem = card.problem {
            // One of several accounts must not pass for the whole service, nor
            // for another login with the same address.
            let others = shown.cards.filter { $0.provider == card.provider && $0.id != card.id }
            var name = Copy.provider(card.provider)
            if !others.isEmpty {
                let account = card.accountName ?? Copy.account(1)
                name += " " + account
                if others.contains(where: { $0.accountName == account }) {
                    let isOwnFolder = card.folder != nil && !others.contains { $0.folder == card.folder }
                    name += " (" + (isOwnFolder ? card.folder! : Copy.account(card.accountNumber ?? 1)) + ")"
                }
            }
            self = .unread(provider: name, problem, source: source)
        } else if summary.notices.contains(where: { if case .replaced = $0 { true } else { false } }) {
            self = .replaced(source: source)
        } else {
            return nil
        }
    }

    public var text: String {
        switch self {
        case .needsUpdate(let source): Copy.t("%@ has a newer Syrtis. Update this app", source)
        case .unread(let provider, .signedOut, let source): Copy.t("%@ is signed out on %@", provider, source)
        case .unread(let provider, .unreachable, let source): Copy.t("%@ could not reach %@", source, provider)
        case .unread(let provider, .other, let source): Copy.t("%@ could not read %@", source, provider)
        case .severalUnread(let count): Copy.t("%lld accounts could not be read", count)
        case .replaced(let source): Copy.t("Now showing %@", source)
        }
    }
}

/// Why there is nothing to show, which decides what the reader is asked to do.
public enum SetupReason: String, Equatable, Sendable, CaseIterable {
    case notStarted, noAccount, needsUpdate, unreadable, offline

    public init(_ summary: CacheSummary) {
        self = switch summary.state {
        case .noAccount: .noAccount
        case .needsUpdate: .needsUpdate
        // Something was written, so sync is on.
        case _ where !summary.problems.isEmpty || !summary.macs.isEmpty: .unreadable
        case .failed: .offline
        default: .notStarted
        }
    }

    /// Each device asks iCloud by itself, so each has its own trouble.
    #if os(watchOS)
        private static let isWatch = true
    #else
        private static let isWatch = false
    #endif

    public var title: String {
        switch self {
        case .notStarted: Copy.setupTitle
        case .noAccount: Self.isWatch ? Copy.t("This Apple Watch is not signed in to iCloud") : Copy.t("This iPhone is not signed in to iCloud")
        case .needsUpdate: Copy.t("Your Mac has a newer Syrtis, update this app")
        case .unreadable: Copy.t("Something arrived, but it cannot be read")
        case .offline: Copy.t("iCloud cannot be reached yet")
        }
    }
    public var steps: [(title: String, detail: String)] {
        switch self {
        case .notStarted:
            [(Copy.setupStepSync, Copy.setupStepSyncDetail), (Copy.setupStepAccount, Copy.setupStepAccountDetail)]
        case .noAccount:
            [
                (Copy.t("Sign in to your Apple Account"), Copy.t("Settings, at the very top. Use the same one as on your Mac.")),
                (Copy.t("Let Syrtis use iCloud"), Copy.t("Settings \u{2192} your name \u{2192} iCloud")),
            ]
        case .needsUpdate:
            [(Self.isWatch ? Copy.t("Update Syrtis on this Apple Watch") : Copy.t("Update Syrtis on this iPhone"), Copy.t("Nothing is lost, it appears after the update"))]
        case .unreadable:
            [(Copy.t("Press \u{201C}Sync now\u{201D} on your Mac"), Copy.t("Syrtis \u{2192} Settings \u{2192} Devices"))]
        case .offline:
            [(Self.isWatch ? Copy.t("Check this Apple Watch's connection") : Copy.t("Check this iPhone's connection"), Copy.t("Pull down to try again"))]
        }
    }
}
