import Foundation
import TokenBarCore

/// Cached Cursor `user_…` → login email map for every surface that qualifies
/// an account through `AccountIdentity.accountLabel` (Overview tightest/burn,
/// weekly window account pills, heatmap/history pickers, Agent Limits).
///
/// The opaque id stays the stable `accountKey`. Email is presentation-only and
/// is refreshed from each successful agent-usage publication that carries
/// `identity.email`. UserDefaults keeps the map across launches so the first
/// paint after relaunch does not flash `user_…` while the next poll is in
/// flight — the same role Antigravity's label registry plays for captured keys.
enum CursorAccountEmails {
    static let storageKey = "tokenbar.cursor.accountEmails"

    /// Upsert emails from Cursor rows in a published payload. Empty / missing
    /// emails are ignored so a blip on `auth/me` cannot wipe a known address.
    static func remember(
        from payload: AgentUsagePayload,
        defaults: UserDefaults = .standard
    ) {
        var map = load(defaults: defaults)
        var changed = false
        for agent in payload.agents where agent.clientId == "cursor" {
            guard let key = agent.accountKey?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !key.isEmpty,
                  let email = agent.identity?.email?.trimmingCharacters(in: .whitespacesAndNewlines),
                  email.contains("@")
            else { continue }
            if map[key] != email {
                map[key] = email
                changed = true
            }
        }
        if changed {
            save(map, defaults: defaults)
        }
    }

    static func email(for key: String, defaults: UserDefaults = .standard) -> String? {
        let trimmed = key.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        return load(defaults: defaults)[trimmed]
    }

    /// Point `AccountIdentity.accountLabel` at this cache. Called at launch;
    /// the selftest passes its own suite.
    static func installLabelResolver(defaults: UserDefaults = .standard) {
        nonisolated(unsafe) let defaults = defaults
        AccountIdentity.cursorLabel = { email(for: $0, defaults: defaults) }
    }

    // MARK: - Storage

    static func load(defaults: UserDefaults = .standard) -> [String: String] {
        decode(defaults.string(forKey: storageKey))
    }

    static func decode(_ raw: String?) -> [String: String] {
        guard let raw,
              let data = raw.data(using: .utf8),
              let map = try? JSONDecoder().decode([String: String].self, from: data)
        else { return [:] }
        return map
    }

    static func save(_ map: [String: String], defaults: UserDefaults = .standard) {
        defaults.set(payloadJSON(map), forKey: storageKey)
    }

    static func payloadJSON(_ map: [String: String]) -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let data = (try? encoder.encode(map)) ?? Data("{}".utf8)
        return String(data: data, encoding: .utf8) ?? "{}"
    }
}
