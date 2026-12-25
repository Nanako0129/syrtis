import CryptoKit
import Foundation
import IOKit

/// What the user chose. Both switches are off until the user turns them on, and
/// only a real Bool counts (`DiscordPresence.strictBool`).
enum PhoneSyncSettings {
    static let enabledKey = "tokenbar.phoneSync.enabled"
    static let includeComputersKey = "tokenbar.phoneSync.includeComputers"
    /// Absent is off, so a yes given before this was asked does not cover it.
    static let includeAccountsKey = "tokenbar.phoneSync.includeAccounts"
    /// Absent: `model`. Empty: no name is sent.
    static let computerNameKey = "tokenbar.phoneSync.computerName"

    /// A value given on the command line or by an administrator is nobody's yes.
    static func enabled(_ defaults: UserDefaults) -> Bool {
        DiscordPresence.strictBool(enabledKey, defaults: defaults) && !defaults.objectIsForced(forKey: enabledKey)
            && defaults.volatileDomain(forName: UserDefaults.argumentDomain)[enabledKey] == nil
    }

    static func includesComputers(_ defaults: UserDefaults) -> Bool {
        DiscordPresence.strictBool(includeComputersKey, defaults: defaults)
    }

    static func includesAccounts(_ defaults: UserDefaults) -> Bool {
        DiscordPresence.strictBool(includeAccountsKey, defaults: defaults)
    }

    static func computerName(_ defaults: UserDefaults) -> String? {
        defaults.object(forKey: computerNameKey) == nil ? model : defaults.string(forKey: computerNameKey)
    }

    /// "MacBook Pro". Not the computer's own name, which often is the user's.
    static let model: String? = {
        let entry = IORegistryEntryFromPath(kIOMainPortDefault, "IODeviceTree:/product")
        guard entry != 0 else { return nil }
        defer { IOObjectRelease(entry) }
        let value = IORegistryEntryCreateCFProperty(entry, "product-name" as CFString, nil, 0)?.takeRetainedValue()
        guard let data = value as? Data else { return nil }
        let name = String(decoding: data.prefix { $0 != 0 }, as: UTF8.self)
        return name.components(separatedBy: " (").first
    }()
}

/// What this Mac has to remember about its record in iCloud.
struct PhoneSyncSaved: Codable, Equatable {
    var record = UUID()
    /// Of the ids that are sent (`PublishedID`).
    var salt = SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) }
    /// Hashed ids only.
    var exporter = SnapshotExporter.Memory()
    var machine = PhoneSyncMachine.Memory()
}

/// Kept for this user on this computer alone (`kCFPreferencesCurrentHost`):
/// moved to a new Mac, the settings must not make both write one record.
struct PhoneSyncStore {
    var key = "tokenbar.phoneSync.state"
    var domain: String = kCFPreferencesCurrentApplication as String

    func load() -> PhoneSyncSaved? {
        let value = CFPreferencesCopyValue(
            key as CFString, domain as CFString, kCFPreferencesCurrentUser, kCFPreferencesCurrentHost)
        return (value as? Data).flatMap { try? JSONDecoder().decode(PhoneSyncSaved.self, from: $0) }
    }

    /// False when it did not reach the disk. A record nobody remembers could
    /// never be deleted, so then none is written.
    func save(_ saved: PhoneSyncSaved) -> Bool {
        guard let data = try? JSONEncoder().encode(saved) else { return false }
        CFPreferencesSetValue(
            key as CFString, data as CFData, domain as CFString, kCFPreferencesCurrentUser,
            kCFPreferencesCurrentHost)
        return CFPreferencesSynchronize(domain as CFString, kCFPreferencesCurrentUser, kCFPreferencesCurrentHost)
    }
}
