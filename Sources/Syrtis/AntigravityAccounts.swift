import Foundation
import TokenBarCore

/// Captured Antigravity accounts: extra Google logins copied from agy, each
/// fetched as its own Antigravity card after the primary.
///
/// UserDefaults holds only `{key, label}` per account. The credential lives in
/// a login-keychain item the core owns (`tb_antigravity_capture`), and the key
/// is a hash of the Google account id, never shown: every label surface goes
/// through `AccountIdentity.accountLabel`, which resolves the key here.
///
/// The core registry is in-memory and starts empty every launch, so the app
/// installs this list at launch and after every change, the same as
/// `ClaudeExtraRoots` and `GrokBotKeychainConsent`.
enum AntigravityAccounts {
    struct Account: Codable, Equatable, Sendable {
        let key: String
        let label: String
    }

    static let storageKey = "tokenbar.antigravity.accounts"

    static func load(defaults: UserDefaults = .standard) -> [Account] {
        decode(defaults.string(forKey: storageKey))
    }

    /// The stored value as a list; `[]` when absent or unreadable.
    static func decode(_ raw: String?) -> [Account] {
        guard let raw,
              let accounts = try? JSONDecoder().decode([Account].self, from: Data(raw.utf8))
        else { return [] }
        return accounts
    }

    static func save(_ accounts: [Account], defaults: UserDefaults = .standard) {
        defaults.set(payloadJSON(accounts), forKey: storageKey)
    }

    /// The stored list is also the `tb_set_antigravity_accounts` payload.
    static func payloadJSON(_ accounts: [Account]) -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let data = (try? encoder.encode(accounts)) ?? Data("[]".utf8)
        return String(data: data, encoding: .utf8) ?? "[]"
    }

    /// The registry's label for `key`, or nil when the key is not listed.
    static func label(for key: String, defaults: UserDefaults = .standard) -> String? {
        load(defaults: defaults).first { $0.key == key }?.label
    }

    /// Point `AccountIdentity.accountLabel` at this registry. Called at launch;
    /// the selftest passes its own suite.
    static func installLabelResolver(defaults: UserDefaults = .standard) {
        // UserDefaults is documented thread-safe; it is just not marked Sendable.
        nonisolated(unsafe) let defaults = defaults
        AccountIdentity.antigravityLabel = { label(for: $0, defaults: defaults) }
    }

    /// Install the stored list in the core and, when it differs from what this
    /// process installed last, wake the quota pollers so the cards follow.
    static func apply(defaults: UserDefaults = .standard) {
        let payload = payloadJSON(load(defaults: defaults))
        applyQueue.async {
            // The core starts empty each launch, so "nothing installed yet"
            // compares as `[]`: an empty list at launch costs no wake, and a
            // non-empty one wakes the launch poll that may have raced it.
            if payload == (lastInstalledPayload ?? payloadJSON([])) {
                lastInstalledPayload = payload
                return
            }
            // Cache only what the core accepted, so a failed install is
            // retried on the next `apply()` instead of being skipped as done.
            guard (try? TBCore.setAntigravityAccounts(json: payload)) != nil else { return }
            lastInstalledPayload = payload
            wakePollers()
        }
    }

    /// Wake the quota pollers after every install already enqueued by `apply`.
    /// Used when a re-capture refreshes a credential in place without changing
    /// the stored `{key, label}` list, so `apply()` skipped the wake.
    static func wakeAfterPendingInstalls() {
        applyQueue.async { wakePollers() }
    }

    private static func wakePollers() {
        Task { @MainActor in
            // Invalidate before signalling, as `ClaudeExtraRoots.install`
            // does: a woken poll must not be answered from the throttled
            // payload built for the previous account set.
            await AgentUsageThrottle.shared.invalidate()
            ClaudeExtraRoots.RegistryChange.signal()
        }
    }

    private static let applyQueue = DispatchQueue(
        label: "com.nyanako.tokenbar.antigravity-accounts", qos: .userInitiated)

    /// Run `body` after every install already enqueued by `apply`. Remove uses
    /// it so the keychain delete reaches the core only once the registry
    /// without that key is installed (security review S10): the core's token
    /// write-back checks registration before and after writing, and a delete
    /// that overtook the install would leave that check looking at the old
    /// list. Blocking; never call it on the main thread.
    static func afterPendingInstalls<T>(_ body: () throws -> T) rethrows -> T {
        try applyQueue.sync(execute: body)
    }
    /// Touched only on `applyQueue`.
    nonisolated(unsafe) private static var lastInstalledPayload: String?

    /// Whether the core registry this process last installed no longer lists
    /// `key`. Blocking: waits for every install already enqueued, so the answer
    /// is about the install that dropped the key. A failed install leaves the
    /// previous payload (which still lists it) as the last installed one, so a
    /// Remove whose install failed must not go on to delete the keychain item
    /// (the core's token write-back would then see a registered key whose
    /// item is gone). Never call it on the main thread.
    static func registryDropped(_ key: String) -> Bool {
        afterPendingInstalls {
            !decode(lastInstalledPayload).contains { $0.key == key }
        }
    }

    /// `accounts` with `captured` added, or its label refreshed when the same
    /// Google account was captured before.
    static func adding(_ captured: Account, to accounts: [Account]) -> [Account] {
        guard let index = accounts.firstIndex(where: { $0.key == captured.key }) else {
            return accounts + [captured]
        }
        var updated = accounts
        updated[index] = captured
        return updated
    }

    /// A short sentence for a capture or remove failure. The core's error is a
    /// fixed code naming no account; it is mapped here and never shown raw.
    static func message(for error: Error) -> String {
        guard case let TBCoreError.bridge(code) = error else {
            return AccountsCopy.agyGenericError
        }
        switch code {
        case "agy_not_signed_in": return AccountsCopy.agyNotSignedIn
        case "agy_login_unreadable": return AccountsCopy.agyLoginUnreadable
        case "agy_login_missing_identity": return AccountsCopy.agyMissingIdentity
        case "oauth_client_not_found": return AccountsCopy.agyClientNotFound
        case "oauth_client_rejected", "refresh_rejected": return AccountsCopy.agyRejected
        case "refresh_unreachable": return AccountsCopy.agyUnreachable
        case "account_mismatch": return AccountsCopy.agyMismatch
        case "invalid_credential_format": return AccountsCopy.agyBadFormat
        case "keychain_write_failed": return AccountsCopy.agyWriteFailed
        case "keychain_delete_failed": return AccountsCopy.agyDeleteFailed
        case "captured_accounts_disabled": return AccountsCopy.agyCapturedDisabled
        default: return AccountsCopy.agyGenericError
        }
    }
}

private enum AntigravityGate {
    static func apply(
        key: String,
        defaults: UserDefaults,
        wake: Bool,
        push: (Bool) throws -> Bool
    ) {
        _ = try? push(defaults.bool(forKey: key))
        guard wake else { return }
        Task { @MainActor in
            await AgentUsageThrottle.shared.invalidate()
            ClaudeExtraRoots.RegistryChange.signal()
        }
    }
}

/// Tier 1: whether the primary Antigravity card may read `language_server`
/// process arguments and call local IDE loopback RPC. Off unless confirmed in
/// Settings.
enum AntigravityLocalIdeRpc {
    static let storageKey = "tokenbar.antigravity.localIdeRpc"

    static func isOn(defaults: UserDefaults = .standard) -> Bool {
        defaults.bool(forKey: storageKey)
    }

    static func apply(defaults: UserDefaults = .standard, wake: Bool) {
        AntigravityGate.apply(key: storageKey, defaults: defaults, wake: wake) {
            try TBCore.setAntigravityLocalIdeRpc($0)
        }
    }
}

/// Tier 2: whether the primary Antigravity card may use OAuth + Google Cloud
/// Code internal endpoints (`v1internal:*`). Off unless confirmed in Settings.
/// The core flag starts off every launch, so the stored choice is pushed
/// before the first quota poll and on every change.
enum AntigravityRemoteFallback {
    static let storageKey = "tokenbar.antigravity.remoteFallback"

    static func isOn(defaults: UserDefaults = .standard) -> Bool {
        defaults.bool(forKey: storageKey)
    }

    static func apply(defaults: UserDefaults = .standard, wake: Bool) {
        AntigravityGate.apply(key: storageKey, defaults: defaults, wake: wake) {
            try TBCore.setAntigravityRemoteFallback($0)
        }
    }
}

/// Tier 3: whether multi-account capture, auto-capture, bound substitution,
/// and captured-account polling are enabled. Off unless confirmed in Settings.
enum AntigravityCapturedAccountsGate {
    static let storageKey = "tokenbar.antigravity.capturedAccountsEnabled"

    static func isOn(defaults: UserDefaults = .standard) -> Bool {
        defaults.bool(forKey: storageKey)
    }

    static func apply(defaults: UserDefaults = .standard, wake: Bool) {
        AntigravityGate.apply(key: storageKey, defaults: defaults, wake: wake) {
            try TBCore.setAntigravityCapturedAccountsEnabled($0)
        }
    }
}

// MARK: - Registry mutations and removed keys (S4)

extension AntigravityAccounts {
    /// Keys (hashes only) the user removed while automatic capture was on.
    /// Automatic capture never writes them back: an agy login that stores an
    /// id_token is skipped before any request, one without (agy 1.4.x) after
    /// the refresh that names its account and before any write. Only a manual
    /// Capture of that account takes a key off this list.
    static let removedKeysKey = "tokenbar.antigravity.removedKeys"

    static func removedKeys(defaults: UserDefaults = .standard) -> [String] {
        defaults.stringArray(forKey: removedKeysKey) ?? []
    }

    /// The one path every registry change goes through. MainActor-isolated and
    /// synchronous: it re-reads UserDefaults, applies `change`, saves and
    /// installs with no suspension in between, so two changes cannot
    /// interleave and none starts from a stale copy (a Settings view's, or a
    /// capture that finished after a remove).
    @MainActor
    static func mutate(
        defaults: UserDefaults = .standard,
        install: (UserDefaults) -> Void = { apply(defaults: $0) },
        _ change: ([Account]) -> [Account]
    ) {
        save(change(load(defaults: defaults)), defaults: defaults)
        install(defaults)
    }
}

// MARK: - Automatic capture (S4)

/// Captures every Google account agy signs into, without a button press,
/// while the Settings toggle `enabledKey` is on (off by default).
///
/// Trigger: before each quota fetch, both poll loops await
/// `TrayAnimator.prepareAntigravityAutoCapture`, which runs `prepareForFetch()`
/// only when the toggle is on (it also hands the binding to the core, toggle on
/// or off). `poll()` reads agy's login
/// marker (attributes only, no secret) and, when it differs from the last
/// marker attempted, runs ONE automatic capture in the core. The marker is
/// recorded before the attempt, so a failure is not retried until the marker
/// changes again, the toggle is turned on again, or the user presses Capture.
///
/// `currentAgyKey` is the key of the account agy is signed into, bound to the
/// login marker it was confirmed under. It drives `AntigravityDedup`, which
/// also requires the primary card's marker to match, so a binding never
/// labels a card fetched under another login. While automatic capture is on
/// it is cleared the moment a new marker is seen (before the attempt) and on
/// a pause, and set by a `captured` / `unchanged` attempt. A successful
/// manual Capture sets it whether or not the toggle is on, when agy's marker
/// did not change during the capture. Turning the toggle off keeps it; Remove
/// of that account clears it. It is persisted (`currentKey`) across relaunch.
///
/// MainActor-isolated rather than a plain `actor`: the publication
/// coordinator reads `currentAgyKey` synchronously on the MainActor. The
/// blocking core calls run on detached tasks. One operation at a time:
/// `busy` covers the automatic attempt, manual Capture and Remove, so a
/// capture can never land between a remove's keychain delete and its
/// registry change.
@MainActor
final class AntigravityAutoCapture: ObservableObject {
    struct IO {
        var marker: @Sendable () throws -> String
        var autoCapture: @Sendable ([String]) throws -> AntigravityAutoCaptureResult
        var capture: @Sendable () throws -> AntigravityCapturedAccount
        var remove: @Sendable (String) throws -> Void
        /// After the install that drops `key`: did it land in the core?
        var registryDropped: @Sendable (String) -> Bool
        /// Install the stored list in the core (`AntigravityAccounts.apply`).
        var install: @MainActor (UserDefaults) -> Void

        static let live = IO(
            marker: { try TBCore.antigravityLoginMarker() },
            autoCapture: { try TBCore.antigravityAutoCapture(removedKeys: $0) },
            capture: { try TBCore.antigravityCapture() },
            remove: { key in
                try AntigravityAccounts.afterPendingInstalls { try TBCore.antigravityRemove(key: key) }
            },
            registryDropped: { AntigravityAccounts.registryDropped($0) },
            install: { AntigravityAccounts.apply(defaults: $0) })

        /// For a run that is not a user session (`--demo`, `--smoke`,
        /// `--selftest`, `--icon-gallery`): every call fails before reaching
        /// the core, so no marker query, keychain read, capture or delete runs
        /// there whatever the stored toggle says (MA-24).
        static let inert = IO(
            marker: { throw TBCoreError.bridge("not_user_runtime") },
            autoCapture: { _ in throw TBCoreError.bridge("not_user_runtime") },
            capture: { throw TBCoreError.bridge("not_user_runtime") },
            remove: { _ in throw TBCoreError.bridge("not_user_runtime") },
            registryDropped: { _ in false },
            install: { _ in })

        static func forRuntime(_ arguments: [String] = CommandLine.arguments) -> IO {
            CursorSync.isUserRuntime(arguments) ? .live : .inert
        }
    }

    static let enabledKey = "tokenbar.antigravity.autoCapture"

    /// Replaced only by the selftest, with a fake `IO` and a throwaway suite.
    static var shared = AntigravityAutoCapture(io: .forRuntime(), defaults: .standard)

    let io: IO
    let defaults: UserDefaults

    private(set) var lastAttemptedMarker: String?
    private(set) var currentAgyKey: String? {
        didSet {
            persistCurrent()
            // Wake the pollers so the dedup follows now, not a cycle later.
            if currentAgyKey != oldValue { ClaudeExtraRoots.RegistryChange.signal() }
        }
    }

    /// `currentAgyKey` with the marker it was confirmed under, kept across
    /// relaunches: a hash and a keychain modification date, no secret. Safe to
    /// restore without re-reading agy's login, because dedup also requires the
    /// primary card to have been fetched under that same marker, and any agy
    /// sign-in change since moves the marker. The same holds for the core: it
    /// fills the primary from the bound captured account only after reading
    /// agy's live marker before AND after the fetch and finding it equal to
    /// this one (`TrayAnimator.prepareAntigravityAutoCapture` hands the binding
    /// over before every fetch, toggle on or off), so a stale binding restored
    /// here can never substitute another login's data.
    static let currentKey = "tokenbar.antigravity.currentAgy"

    private func persistCurrent() {
        if let key = currentAgyKey {
            defaults.set(["key": key, "marker": currentAgyMarker ?? ""], forKey: Self.currentKey)
        } else {
            defaults.removeObject(forKey: Self.currentKey)
        }
    }
    @Published private(set) var busy = false
    private var checking = false
    private var pollAgain = false
    @Published private(set) var paused = false
    /// The marker query cannot see a modification date on this Mac, so a
    /// login change cannot be detected.
    @Published private(set) var unavailable = false
    /// A sentence from `AntigravityAccounts.message(for:)` for the last manual
    /// Capture or Remove that failed, or automatic attempt that failed; never a
    /// raw code.
    @Published private(set) var message: String? {
        didSet { autoMessage = false }
    }
    /// The current `message` came from an automatic attempt (set right after
    /// the assignment that resets it).
    private var autoMessage = false

    init(io: IO, defaults: UserDefaults) {
        self.io = io
        self.defaults = defaults
        if let stored = defaults.dictionary(forKey: Self.currentKey) as? [String: String],
           let key = stored["key"], let marker = stored["marker"], !marker.isEmpty {
            currentAgyMarker = marker
            currentAgyKey = key
        }
    }

    /// The multi-account switch, read from this object's own defaults (the
    /// quota coordinator asks here, so a test suite's switch is honoured).
    var capturedAccountsOn: Bool { AntigravityCapturedAccountsGate.isOn(defaults: defaults) }

    var isEnabled: Bool {
        capturedAccountsOn && defaults.bool(forKey: Self.enabledKey)
    }

    /// One check, from a quota poll or right after the toggle turns on. The
    /// caller gates on the toggle; this only refuses to overlap and to run
    /// while paused.
    func poll(marker known: String? = nil) async {
        guard !paused else { return }
        // A poll refused because something is running (the toggle turned on
        // mid-attempt, say) is owed, and runs when that work ends.
        guard !busy, !checking else {
            pollAgain = true
            return
        }
        // The marker check alone is not `busy`: Settings shows "Capturing…"
        // only for an actual capture, not every five minutes.
        let io = io
        var marker = known
        if marker == nil {
            checking = true
            marker = try? await Self.detached({ try io.marker() })
            checking = false
        }
        // A failed marker query (a timeout, a stray `security` exit) is
        // transient: `unavailable` stays as it was and the next poll asks
        // again. Only a "present" marker means this Mac cannot be watched.
        guard let marker else { return await pollIfOwed() }
        unavailable = marker == "present"
        guard marker != lastAttemptedMarker, !busy else { return await pollIfOwed() }
        // The toggle is checked here, right before an attempt, and not only by
        // callers: they check it before the marker read this function (or
        // `prepareForFetch`) awaits, and the user can turn capture off during
        // that read. No new attempt starts after the toggle is off.
        guard isEnabled else { return }
        busy = true
        // Both before the attempt: the old key may not be agy's account any
        // more, and a failed attempt must not be retried for this marker.
        currentAgyKey = nil
        lastAttemptedMarker = marker
        let removed = AntigravityAccounts.removedKeys(defaults: defaults)
        let result = await Self.detached { Result { try io.autoCapture(removed) } }
        switch result {
        case let .success(outcome):
            // Any successful automatic outcome (skipped_removed included) clears
            // an automatic failure's sentence; a repeated failure (Google
            // unreachable, retried every check) keeps it steady.
            if autoMessage { message = nil }
            guard let key = outcome.key, let label = outcome.label,
                  outcome.status == "captured" || outcome.status == "unchanged"
            else { break }
            let before = AntigravityAccounts.load(defaults: defaults)
            AntigravityAccounts.mutate(defaults: defaults, install: io.install) { accounts in
                // `unchanged` keeps a label already listed; only a fresh
                // capture refreshes it.
                outcome.status == "unchanged" && accounts.contains { $0.key == key }
                    ? accounts
                    : AntigravityAccounts.adding(.init(key: key, label: label), to: accounts)
            }
            // A fresh capture overwrote the keychain credential; if the stored
            // list did not change, `apply()` skipped its wake, so wake after
            // pending installs so the refreshed account is polled now.
            if outcome.status == "captured",
               AntigravityAccounts.load(defaults: defaults) == before {
                AntigravityAccounts.wakeAfterPendingInstalls()
            }
            if isEnabled {
                // Bound only if agy's marker did not move during the attempt,
                // as `manualCapture`: the key is the account agy was signed
                // into when the core read it, and a sign-in that landed
                // meanwhile would label the next login's card with this one's
                // email. Moved: left unbound, and the next check sees the new
                // marker and attempts again. Unreadable: left unbound and the
                // attempted marker forgotten, so the next check retries this
                // marker instead of waiting for agy's login to change (the
                // core answers `unchanged` with no Google request while its
                // stored token equals agy's). Syrtis-Windows W7b does the same.
                let after = try? await Self.detached({ try io.marker() })
                // Re-checked after the await: the toggle may have been turned
                // off while the marker was being read.
                if after == marker, isEnabled {
                    setCurrent(key, marker: marker)
                } else if after == nil {
                    lastAttemptedMarker = nil
                }
            }
        case .failure(TBCoreError.bridge("paused")):
            paused = true
            currentAgyKey = nil
        case let .failure(error):
            // Shown the way a manual Capture's failure is, with the same fixed
            // sentences; "agy is not signed in" is a normal state, not a failure.
            // Published only while capture is still on: an attempt that was in
            // flight when the user turned it off must not bring a sentence back.
            if case TBCoreError.bridge("not_signed_in") = error {
                if autoMessage { message = nil }
            } else if isEnabled {
                message = AntigravityAccounts.message(for: error)
                autoMessage = true
            }
            // Google could not be reached: transient, so the next check retries
            // this marker and a success clears the sentence. Every other failure
            // (a rejected token, a keychain error) keeps the marker, so Google is
            // not asked again until agy's login changes.
            if case TBCoreError.bridge("refresh_unreachable") = error { lastAttemptedMarker = nil }
        }
        busy = false
        await pollIfOwed()
    }

    /// The marker agy's login item carried when `currentAgyKey` was
    /// confirmed. Dedup also requires the primary card to have been fetched
    /// under this same marker: a card fetched before an agy sign-in change is
    /// never labelled as the account signed in after it (observed on the test
    /// bundle: B's quota shown under A's email right after agy switched to A).
    private(set) var currentAgyMarker: String?

    private func setCurrent(_ key: String, marker: String?) {
        currentAgyMarker = marker
        currentAgyKey = key
    }

    /// Before a quota fetch, awaited by both poll loops: read agy's login
    /// marker (attributes only, milliseconds) and, when it differs from the
    /// last attempt, forget the current account NOW. Without this the fetch
    /// that follows a login change in agy is drawn as the previous account
    /// until the next check, up to one tray cycle later: observed on the test
    /// bundle, where the primary card showed account A's quota under B's email
    /// and B's own card was hidden as its duplicate. The capture attempt is
    /// returned, not awaited here: the caller waits for it, for a limited time
    /// (`TrayAnimator.prepareAntigravityAutoCapture`).
    func prepareForFetch() async -> Task<Void, Never>? {
        guard !paused, !checking else { return nil }
        checking = true
        let io = io
        let marker = try? await Self.detached({ try io.marker() })
        checking = false
        guard let marker else { return nil }
        if marker != lastAttemptedMarker { currentAgyKey = nil }
        startedPolls += 1
        return Task {
            await self.poll(marker: marker)
            startedPolls -= 1
        }
    }

    /// Polls that `prepareForFetch` started and that have not ended; counts one
    /// from before its task first runs, when `busy` does not say so yet.
    private var startedPolls = 0

    /// Callers inside `settle`, for the selftest: two loops really wait at once.
    private(set) var settling = 0

    /// Returns when no marker check and no capture work is running, or after
    /// `limit`. Both poll loops wait here before they read `currentAgyKey`: the
    /// one that finds the other's attempt in flight starts none itself, and the
    /// key is cleared until that attempt ends.
    func settle(atMost limit: Duration) async {
        settling += 1
        defer { settling -= 1 }
        let end = ContinuousClock.now + limit
        while checking || busy || startedPolls > 0, !Task.isCancelled, ContinuousClock.now < end {
            try? await Task.sleep(for: .milliseconds(10))
        }
    }

    private func pollIfOwed() async {
        guard pollAgain else { return }
        pollAgain = false
        // An owed poll is an automatic attempt, so it honours the toggle as
        // the callers of `poll` do. Without this, a poll owed during an
        // attempt whose marker re-read failed (which forgets the attempted
        // marker) would re-attempt after the user turned capture off.
        guard isEnabled else { return }
        await poll()
    }

    /// Turning automatic capture ON from Settings: the confirmation first,
    /// then `setEnabled(true)`. Port of Syrtis-Windows `TurnOn(confirm)`
    /// (security review S12). Until the user confirms, the setting is not
    /// written, so both poll loops still see it off and make no marker query
    /// and no capture call; Cancel writes nothing and calls nothing. A switch
    /// already on at upgrade never passes through here and stays on with no
    /// prompt (maintainer decision 2026-11-03). With the multi-account switch
    /// off it refuses before asking and writes nothing (as Syrtis-Windows
    /// does); turning it OFF there goes through `setEnabled(false)` as usual.
    /// Returns whether it turned on.
    @discardableResult
    func turnOn(confirm: @MainActor () async -> Bool) async -> Bool {
        guard capturedAccountsOn else {
            message = AccountsCopy.agyCapturedDisabled
            return false
        }
        clearGateRefusal()
        guard await confirm() else { return false }
        await setEnabled(true)
        return true
    }

    /// Drops the "turn on multi-account first" sentence once that switch is
    /// on (Settings calls this when it turns on); any other message stays.
    func clearGateRefusal() {
        if capturedAccountsOn, message == AccountsCopy.agyCapturedDisabled { message = nil }
    }

    /// The Settings confirmation is showing (`requestTurnOn`).
    @Published private(set) var confirmPending = false
    private var pendingAnswer: CheckedContinuation<Bool, Never>?

    /// `turnOn` with the Settings popover as the confirmation; it resolves
    /// through `answerTurnOn`. A second request while one is showing answers
    /// the first with No.
    func requestTurnOn() async {
        await turnOn {
            await withCheckedContinuation { continuation in
                pendingAnswer?.resume(returning: false)
                pendingAnswer = continuation
                confirmPending = true
            }
        }
    }

    /// The popover's answer. Cancel, Escape, clicking away and leaving the page
    /// are all No.
    func answerTurnOn(_ yes: Bool) {
        confirmPending = false
        pendingAnswer?.resume(returning: yes)
        pendingAnswer = nil
    }

    /// The Settings toggle. On: forget the last marker and try now. Off: stop
    /// watching agy's login; the current account stays, still bound to its
    /// marker, so a manual capture's dedup survives (maintainer decision
    /// 2026-10-03). Either way a pause ends. Settings turns it on only through
    /// `turnOn` / `requestTurnOn`.
    func setEnabled(_ on: Bool) async {
        defaults.set(on, forKey: Self.enabledKey)
        paused = false
        if on {
            lastAttemptedMarker = nil
            await poll()
        } else {
            unavailable = false
            // Only the sentence of an automatic attempt goes: `message` also
            // carries a manual Capture's or Remove's failure.
            if autoMessage { message = nil }
        }
    }

    /// Capture agy's current login (the Settings button). Takes the account
    /// off the removed list, ends a pause, and then tries automatic capture
    /// once more when it is on.
    func manualCapture() async {
        guard AntigravityCapturedAccountsGate.isOn(defaults: defaults) else {
            message = AccountsCopy.agyCapturedDisabled
            return
        }
        guard !busy else { return }
        busy = true
        message = nil
        let io = io
        // The marker before AND after the capture: the Settings steps say to
        // sign agy back in right after pressing Capture, and a sign-in that
        // lands while the capture runs would otherwise bind the captured key
        // to the NEXT login's marker, labelling that account's card with this
        // one's email (verifier advisory, 2026-10-03). Bound only if equal.
        let markerBefore = try? await Self.detached({ try io.marker() })
        let result = await Self.detached { Result { try io.capture() } }
        var resume = false
        switch result {
        case let .success(captured):
            let before = AntigravityAccounts.load(defaults: defaults)
            AntigravityAccounts.mutate(defaults: defaults, install: io.install) {
                AntigravityAccounts.adding(.init(key: captured.key, label: captured.label), to: $0)
            }
            // Re-capturing an already-listed account with the same label leaves
            // the payload unchanged, so `apply()` skips its wake; enqueue the
            // wake after pending installs so the new credential is polled now.
            if AntigravityAccounts.load(defaults: defaults) == before {
                AntigravityAccounts.wakeAfterPendingInstalls()
            }
            defaults.set(
                AntigravityAccounts.removedKeys(defaults: defaults).filter { $0 != captured.key },
                forKey: AntigravityAccounts.removedKeysKey)
            // This read agy's login as it is now, so the key is agy's account,
            // under the marker agy's item carries now. Whether or not automatic
            // capture is on (maintainer decision 2026-10-03): the button is the
            // consent, and no further secret is read for it. When agy signs in
            // elsewhere the marker moves and dedup stops by itself.
            let markerAfter = try? await Self.detached({ try io.marker() })
            if let markerBefore, markerBefore == markerAfter {
                setCurrent(captured.key, marker: markerAfter)
            } else {
                currentAgyKey = nil
            }
            if paused {
                paused = false
                lastAttemptedMarker = nil
                resume = isEnabled
            }
        case let .failure(error):
            message = AntigravityAccounts.message(for: error)
        }
        busy = false
        if resume { await poll() }
        await pollIfOwed()
    }

    /// Drop one account from the list, then delete its keychain copy. While
    /// automatic capture is on, the key also goes on the removed list so the
    /// next login change does not add it back.
    ///
    /// Registry first, delete second (security review S10): a token refresh
    /// already in flight for this account writes a rotated token back only
    /// while the key is registered, and re-checks after writing. With the
    /// delete first, that write-back recreated the item just deleted. The live
    /// `IO.remove` waits for the install (`afterPendingInstalls`).
    func remove(_ account: AntigravityAccounts.Account) async {
        guard !busy else { return }
        busy = true
        message = nil
        let io = io
        let key = account.key
        let position = AntigravityAccounts.load(defaults: defaults).firstIndex { $0.key == key }
        AntigravityAccounts.mutate(defaults: defaults, install: io.install) {
            $0.filter { $0.key != key }
        }
        // The keychain item goes only once the core registry without the key is
        // installed (S10). If that install failed, nothing is deleted: the row
        // comes back and the existing delete-failed sentence is shown.
        let outcome: Result<Void, Error> = await Self.detached {
            guard io.registryDropped(key) else {
                return .failure(TBCoreError.bridge("keychain_delete_failed"))
            }
            let first = Result { try io.remove(key) }
            // A delete that reports failure may still have left no item (the
            // core's write-back re-check deletes it when the key left the
            // registry). The core counts an already-missing item as removed,
            // so asking once more tells the two apart; an item that is still
            // there fails again and the failure stands.
            if case let .failure(error) = first {
                if case TBCoreError.bridge("invalid_key") = error { return first }
                if case .success = Result(catching: { try io.remove(key) }) { return .success(()) }
            }
            return first
        }
        switch outcome {
        case .success, .failure(TBCoreError.bridge("invalid_key")):
            // An invalid key has no keychain item and no card: the core
            // registry rejects it. Dropping the row is all that is left.
            if currentAgyKey == key { currentAgyKey = nil }
            // The saved choice, not `isEnabled`. Settings clears the saved
            // choice when it turns the multi-account switch off, so this
            // differs from `isEnabled` only for someone who upgraded with
            // automatic capture on and has not touched that switch: there
            // automatic capture resumes when the switch is first turned on,
            // and an account removed meanwhile must still be on the list.
            if defaults.bool(forKey: Self.enabledKey) {
                let removed = AntigravityAccounts.removedKeys(defaults: defaults)
                if !removed.contains(key) {
                    defaults.set(removed + [key], forKey: AntigravityAccounts.removedKeysKey)
                }
            }
        case let .failure(error):
            // The item is still there: put the row back where it was, so the
            // list keeps matching the keychain and Remove can be retried.
            if let position {
                AntigravityAccounts.mutate(defaults: defaults, install: io.install) { accounts in
                    guard !accounts.contains(where: { $0.key == key }) else { return accounts }
                    var restored = accounts
                    restored.insert(account, at: min(position, accounts.count))
                    return restored
                }
            }
            message = AntigravityAccounts.message(for: error)
        }
        busy = false
        await pollIfOwed()
    }

    private static func detached<T: Sendable>(
        _ work: @escaping @Sendable () throws -> T
    ) async throws -> T {
        try await Task.detached(priority: .userInitiated) { try work() }.value
    }

    private static func detached<T: Sendable>(_ work: @escaping @Sendable () -> T) async -> T {
        await Task.detached(priority: .userInitiated) { work() }.value
    }

    /// Test seam only: a fresh state with nothing attempted.
    func resetForTesting() {
        lastAttemptedMarker = nil
        currentAgyKey = nil
        busy = false
        checking = false
        pollAgain = false
        paused = false
        unavailable = false
        message = nil
        answerTurnOn(false)
    }
}

// MARK: - One card for agy's current account (S4)

/// Once agy's current account is known (automatic capture, or a manual
/// Capture), the account agy is signed into is also a captured account, so it would be drawn twice: once as the primary card
/// (the agy route) and once as its captured card. This drops the captured
/// card and labels the primary with its email, ONLY when all of these hold:
/// - `currentAgyKey` is set (verified for the current agy login marker);
/// - the primary Antigravity snapshot (`accountKey == nil`) has no error, was
///   fetched under `currentAgyMarker`, and is agy's account: either it came
///   from the agy route (`source == "agy"`), or the core substituted the bound
///   captured account's OAuth result for the agy run (`source == "oauth"` with
///   `boundAccountKey == currentAgyKey`). The second route's safety rests on
///   the core's live pre/post marker check as well as on the marker equality
///   here; the marker stays an opaque string in Swift. An `oauth_creds.json`
///   primary has neither a marker nor a `boundAccountKey` and is never merged;
/// - a captured snapshot carries that key.
/// Otherwise (IDE `cli` or `oauth` source) both are shown. Any error on the
/// primary (e.g. agy timed out) leaves both cards: a failed card carries source
/// "oauth" and no login marker, so it cannot be bound to agy's account.
///
/// The primary keeps its own windows and values (gauge, tray, selection), but
/// the agy route and the substituted route have no trusted history identity
/// (the substituted primary carries no history scope; the captured card
/// records the history once), so its windows carry no history key. When the captured account's snapshot has no error, the merged
/// primary adopts that account's pace status, historical pace and the window
/// duration they describe (the engine clears the agy primary's duration with
/// the `accountScope` mark) per matching card id, and records it as
/// `historyAccountKey`, so the card's curve, cycles
/// and strip are read under the captured account's own scope
/// (`AgentUsageSnapshot.adoptingHistory(of:)`). `accountKey` stays nil and no
/// scope is rewritten; the captured account is still fetched and recorded in
/// the core. If it has no windows the primary is left as it was. If it
/// errored (e.g. Google blocked the account), its card is still dropped, and
/// the primary's `accountScope` windows say `accountFetchFailed`
/// ("this account's quota check failed") instead of an unknown identity.
/// Applied to BOTH `AgentUsagePublicationCoordinator.resolve` and
/// `.latestPayload`, which every quota consumer reads. Idempotent.
enum AntigravityDedup {
    static func apply(
        _ payload: AgentUsagePayload, currentAgyKey: String?, currentAgyMarker: String?,
        capturedAccountsOn: Bool = true
    ) -> AgentUsagePayload {
        // Multi-account switch off: the captured cards are paused, not
        // failed. Merging one would label the primary's windows "this
        // account's quota check failed" when nothing was checked.
        guard capturedAccountsOn else { return payload }
        guard let key = currentAgyKey,
              let marker = currentAgyMarker, marker != "present",
              let primaryIndex = payload.agents.firstIndex(where: {
                  $0.clientId == "antigravity" && $0.accountKey == nil
              }),
              let capturedIndex = payload.agents.firstIndex(where: {
                  $0.clientId == "antigravity" && $0.accountKey == key
              })
        else { return payload }
        var agents = payload.agents
        let primary = agents[primaryIndex]
        let captured = agents[capturedIndex]
        guard primary.error == nil, primary.agyLoginMarker == marker else { return payload }
        // "agy": fetched by running agy. "oauth" with a marker AND a
        // boundAccountKey naming this very account: the core substituted the
        // bound captured account's OAuth result for the agy run (it checked
        // the live marker before and after). An `oauth_creds.json` or failed
        // card carries neither and never merges.
        guard primary.source == "agy"
            || (primary.source == "oauth" && primary.boundAccountKey == key)
        else { return payload }
        var merged = primary
        // Google answers some sign-ins with a placeholder, which is refused and
        // leaves no identity. The name kept at the capture is still right.
        if let label = captured.identity?.email ?? AccountIdentity.antigravityLabel(key) {
            // The agy route carries no plan; the captured snapshot is the same
            // account (marker-bound above), so its plan labels the primary too.
            merged = merged.replacingIdentity(.make(
                email: label, plan: primary.identity?.plan ?? captured.identity?.plan))
        }
        agents[primaryIndex] = merged.adoptingHistory(of: captured).namingLogin(key)
        agents.remove(at: capturedIndex)
        return payload.replacingAgents(agents)
    }
}
