import Foundation
import TokenBarCore

/// Cursor plan quota cards (`cursor` quota provider). Off unless the user
/// turns it on in Settings › Accounts › Cursor. The core switch
/// (`tb_set_cursor_quota`) is in-memory and off every launch, so the stored
/// choice is pushed before the first quota poll and on every change — the
/// `AntigravityCapturedAccountsGate` pattern. While the core switch is off the
/// provider reads no Cursor login and sends nothing (decided in Rust).
/// Nothing here is `#if DEBUG`: the release-bundle selftest reads it.
enum CursorQuota {
    static let storageKey = "tokenbar.cursor.quotaEnabled"

    /// Default off: an absent key is off.
    static func isOn(defaults: UserDefaults = .standard) -> Bool {
        defaults.bool(forKey: storageKey)
    }

    /// What the core is told: the stored choice, and never in a test mode
    /// (S-3, as `CursorSync.shouldSync`).
    static func coreEnabled(
        defaults: UserDefaults = .standard, arguments: [String] = CommandLine.arguments
    ) -> Bool {
        CursorSync.isUserRuntime(arguments) && isOn(defaults: defaults)
    }

    /// Push the choice to the core (an atomic store, safe on the main
    /// thread). `wake` refreshes the quota cards so the change shows at once.
    /// With the stored switch off (at launch or on a change) the cached
    /// Cursor e-mails (`CursorAccountEmails`) are removed: only this
    /// provider fills them.
    static func apply(defaults: UserDefaults = .standard, wake: Bool) {
        if !isOn(defaults: defaults) {
            defaults.removeObject(forKey: CursorAccountEmails.storageKey)
        }
        _ = try? TBCore.setCursorQuota(enabled: coreEnabled(defaults: defaults))
        guard wake else { return }
        Task { @MainActor in
            await AgentUsageThrottle.shared.invalidate()
            ClaudeExtraRoots.RegistryChange.signal()
        }
    }

    /// The snapshot `source` the core publishes for a sealed Cursor sign-in
    /// it has no key for (`agent_cursor::NEEDS_KEY_MESSAGE`).
    static let needsKeySource = "cursor-needs-key"

    /// The card's one line for that state. The key exists only while Cursor
    /// sync is on and has read it, so the line depends on the sync switch.
    static func needsKeyLine(syncOn: Bool) -> String {
        syncOn ? Copy.needsKeySyncOn : Copy.needsKeySyncOff
    }

    /// Proposed copy (plan pr602 P1/P2), awaiting the maintainer's approval
    /// in the real UI. The English text is the catalog key.
    enum Copy {
        static let toggle = "Cursor quota"
        static let caption = "Off by default. When on, Syrtis reads your Cursor plan and usage from cursor.com with the Cursor sign-in on this Mac, each time quotas refresh."
        static let needsKeySyncOn = "Cursor stores its sign-in encrypted. Allow Keychain access in Settings › Accounts › Cursor, then sync once."
        static let needsKeySyncOff = "Cursor stores its sign-in encrypted. To read it, turn on Cursor sync in Settings › Accounts › Cursor and allow Keychain access."
    }
}
