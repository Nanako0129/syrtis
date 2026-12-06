import Foundation
import TokenBarCore

/// Legacy cleanup helper for Antigravity accounts captured by earlier Syrtis
/// versions (`tokenbar.antigravity.accounts` + `com.nyanako.tokenbar.antigravity-account`
/// login-keychain items). New captures and multi-account polling are removed;
/// only deletion of existing local entries remains.
enum AntigravityAccounts {
    struct Account: Codable, Equatable, Sendable {
        let key: String
        let label: String
    }

    static let storageKey = "tokenbar.antigravity.accounts"

    /// Obsolete UserDefaults keys written by earlier versions for removed
    /// non-compliant Antigravity routes. Cleared on launch in user sessions.
    static let obsoleteStorageKeys = [
        "tokenbar.antigravity.removedKeys",
        "tokenbar.antigravity.autoCapture",
        "tokenbar.antigravity.currentAgy",
        "tokenbar.antigravity.localIdeRpc",
        "tokenbar.antigravity.remoteFallback",
        "tokenbar.antigravity.capturedAccountsEnabled",
    ]

    static func load(defaults: UserDefaults = .standard) -> [Account] {
        decode(defaults.string(forKey: storageKey))
    }

    static func decode(_ raw: String?) -> [Account] {
        guard let raw,
              let accounts = try? JSONDecoder().decode([Account].self, from: Data(raw.utf8))
        else { return [] }
        return accounts
    }

    static func save(_ accounts: [Account], defaults: UserDefaults = .standard) {
        if accounts.isEmpty {
            defaults.removeObject(forKey: storageKey)
            return
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let data = (try? encoder.encode(accounts)) ?? Data("[]".utf8)
        defaults.set(String(data: data, encoding: .utf8) ?? "[]", forKey: storageKey)
    }

    static func clearObsoleteDefaults(defaults: UserDefaults = .standard) {
        for key in obsoleteStorageKeys {
            defaults.removeObject(forKey: key)
        }
    }

    /// Delete one legacy captured account's keychain item off the main thread,
    /// then drop it from `UserDefaults` on success (or if its key is invalid).
    @MainActor
    static func removeLegacy(
        _ account: Account,
        defaults: UserDefaults = .standard,
        removeKeychain: @escaping @Sendable (String) throws -> Void = { try TBCore.antigravityRemove(key: $0) }
    ) async -> String? {
        let key = account.key
        let outcome: Result<Void, Error> = await Task.detached(priority: .userInitiated) {
            Result { try removeKeychain(key) }
        }.value
        switch outcome {
        case .success, .failure(TBCoreError.bridge("invalid_key")):
            save(load(defaults: defaults).filter { $0.key != key }, defaults: defaults)
            return nil
        case let .failure(error):
            return message(for: error)
        }
    }

    static func message(for error: Error) -> String {
        if case TBCoreError.bridge("keychain_delete_failed") = error {
            return AccountsCopy.agyDeleteFailed
        }
        return AccountsCopy.agyGenericError
    }
}
