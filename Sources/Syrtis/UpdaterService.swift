import AppKit
import Observation
import ServiceManagement
import Sparkle

/// Sparkle auto-updates. Only armed when running from an assembled .app
/// bundle — the bare SwiftPM executable (dev runs, --selftest, CI) has no
/// Info.plist feed/key and Sparkle would refuse to start.
///
/// Besides the interactive check, a silent probe runs at launch, every hour,
/// and (with a 15-minute cooldown) when the popover opens or the Mac wakes
/// from sleep; when it finds a newer version the popover footer grows a
/// one-click update button bound to `availableVersion`.
@MainActor
@Observable
final class UpdaterService: NSObject, SPUUpdaterDelegate, SPUStandardUserDriverDelegate {
    static let shared = UpdaterService()

    nonisolated static func isAvailable(
        bundleURL: URL = Bundle.main.bundleURL,
        arguments: [String] = CommandLine.arguments
    ) -> Bool {
        bundleURL.pathExtension == "app" && !BuildIdentity.isNonUserRuntime(arguments)
    }

    nonisolated static var isAvailable: Bool { isAvailable() }

    /// Display version of an available update (nil = up to date / unknown).
    private(set) var availableVersion: String?

    @ObservationIgnored private var controller: SPUStandardUpdaterController?
    @ObservationIgnored private var canCheckForUpdatesObservation: NSKeyValueObservation?
    @ObservationIgnored private var probeTask: Task<Void, Never>?
    @ObservationIgnored private var wakeObserver: NSObjectProtocol?
    @ObservationIgnored private var wakeProbeTask: Task<Void, Never>?
    @ObservationIgnored private var initialCheckCompleted = false
    @ObservationIgnored private var lastProbeAt: Date?
    @ObservationIgnored private var pendingRequest: PendingRequest = .none

    enum PendingRequest: Equatable {
        case none
        case forcedProbe
        case interactiveCheck

        mutating func enqueueForcedProbe() {
            if self == .none { self = .forcedProbe }
        }

        mutating func enqueueInteractiveCheck() {
            self = .interactiveCheck
        }

        /// Consumes and returns the queued request only when Sparkle's current
        /// readiness permits dispatching it; otherwise preserves the request
        /// for the next readiness or cycle-completion transition.
        mutating func takeReady(
            canCheckForUpdates: Bool,
            sessionInProgress: Bool
        ) -> PendingRequest {
            switch self {
            case .none:
                return .none
            case .interactiveCheck:
                guard canCheckForUpdates else { return .none }
                self = .none
                return .interactiveCheck
            case .forcedProbe:
                guard !sessionInProgress else { return .none }
                self = .none
                return .forcedProbe
            }
        }
    }

    nonisolated static let maxInitialAttempts = 3
    nonisolated static let steadyProbeInterval: TimeInterval = 3600
    nonisolated static let onDemandCooldown: TimeInterval = 15 * 60
    nonisolated static let transientRetryCooldown: TimeInterval = 60
    nonisolated static let wakeProbeDelay: TimeInterval = 10

    private override init() {
        super.init()
        guard Self.isAvailable else { return }
        let controller = SPUStandardUpdaterController(
            startingUpdater: true, updaterDelegate: self, userDriverDelegate: self)
        self.controller = controller
        canCheckForUpdatesObservation = controller.updater.observe(
            \.canCheckForUpdates, options: [.new]
        ) { [weak self] _, change in
            guard change.newValue == true else { return }
            Task { @MainActor [weak self] in
                self?.flushPendingRequest()
            }
        }
        wakeObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didWakeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.scheduleWakeProbe()
            }
        }
        probeTask = Task { [weak self] in
            // Let the updater session finish starting before the first probe
            // (a check fired straight from init gets swallowed), retry briefly
            // only if the initial check fails transiently, then settle into the
            // hourly cadence once an answer arrives or the retry cap hits.
            await Self.runProbeLoop(
                probe: { self?.performProbe() },
                isSettled: { self?.initialCheckCompleted ?? true }
            )
        }
    }

    static func runProbeLoop(
        sleep: @escaping @Sendable (TimeInterval) async throws -> Void = {
            try await Task.sleep(for: .seconds($0))
        },
        probe: @escaping @MainActor () -> Void,
        isSettled: @escaping @MainActor () -> Bool
    ) async {
        guard (try? await sleep(5)) != nil, !Task.isCancelled else { return }
        for attempt in 1...maxInitialAttempts {
            guard !Task.isCancelled else { return }
            probe()
            guard (try? await sleep(60)) != nil, !Task.isCancelled else { return }
            if isSettled() || attempt >= maxInitialAttempts { break }
        }
        while !Task.isCancelled {
            guard (try? await sleep(steadyProbeInterval)) != nil, !Task.isCancelled else { return }
            probe()
        }
    }

    /// Decides whether an on-demand probe (popover open, system wake, or
    /// forced channel switch) should run now.
    ///
    /// Non-forced callers defer while `lastProbe == nil` so opening the
    /// popover in the first 5 seconds after launch does not race Sparkle's
    /// startup probe.
    nonisolated static func shouldRunOnDemandProbe(
        now: Date,
        lastProbe: Date?,
        cooldown: TimeInterval = onDemandCooldown,
        force: Bool = false
    ) -> Bool {
        if force { return true }
        guard let lastProbe else { return false }
        return now.timeIntervalSince(lastProbe) >= cooldown
    }

    /// Silent check triggered by user activity (popover open, wake, or beta
    /// channel toggle). Rate-limited by `onDemandCooldown` unless `force` is
    /// true.
    func probeIfStale(force: Bool = false, now: Date = Date()) {
        guard Self.isAvailable else { return }
        guard Self.shouldRunOnDemandProbe(now: now, lastProbe: lastProbeAt, force: force) else {
            return
        }
        performProbe(now: now, deferIfBusy: force)
    }

    private func scheduleWakeProbe() {
        wakeProbeTask?.cancel()
        wakeProbeTask = Task { [weak self] in
            // Give Wi-Fi / VPN a brief moment to reconnect after wake before
            // probing the appcast.
            guard (try? await Task.sleep(for: .seconds(Self.wakeProbeDelay))) != nil,
                  !Task.isCancelled
            else { return }
            self?.probeIfStale()
        }
    }

    private func performProbe(now: Date = Date(), deferIfBusy: Bool = false) {
        guard let updater = controller?.updater else { return }
        guard !updater.sessionInProgress else {
            if deferIfBusy { pendingRequest.enqueueForcedProbe() }
            return
        }
        if pendingRequest == .forcedProbe { pendingRequest = .none }
        lastProbeAt = now
        updater.checkForUpdateInformation()
    }

    /// The interactive Sparkle flow (update dialog with install button).
    /// When a silent information probe is mid-flight (`canCheckForUpdates == false`),
    /// queues the interactive check so it fires as soon as the probe cycle finishes
    /// instead of silently dropping the user's click.
    func checkForUpdates() {
        NSApp.activate(ignoringOtherApps: true)
        guard let updater = controller?.updater else { return }
        if updater.canCheckForUpdates {
            pendingRequest = .none
            controller?.checkForUpdates(nil)
        } else {
            pendingRequest.enqueueInteractiveCheck()
        }
    }

    /// Single readiness/completion drain point for both queued interactive
    /// checks and queued forced probes. Preserves whichever request cannot be
    /// dispatched yet (e.g. during asynchronous rescheduling or an open
    /// gentle-reminder session) until the next transition allows it.
    private func flushPendingRequest() {
        guard let updater = controller?.updater else { return }
        switch pendingRequest.takeReady(
            canCheckForUpdates: updater.canCheckForUpdates,
            sessionInProgress: updater.sessionInProgress
        ) {
        case .none:
            return
        case .interactiveCheck:
            NSApp.activate(ignoringOtherApps: true)
            controller?.checkForUpdates(nil)
        case .forcedProbe:
            performProbe(deferIfBusy: true)
        }
    }

    // MARK: - SPUStandardUserDriverDelegate (gentle reminders for LSUIElement)

    nonisolated var supportsGentleScheduledUpdateReminders: Bool { true }

    nonisolated func standardUserDriverShouldHandleShowingScheduledUpdate(
        _ update: SUAppcastItem,
        andInImmediateFocus immediateFocus: Bool
    ) -> Bool {
        // Accessory menu-bar app: never pop an unfocused alert behind other
        // apps on scheduled checks. `standardUserDriverWillHandleShowingUpdate`
        // exposes the version on the popover footer instead.
        false
    }

    nonisolated func standardUserDriverWillHandleShowingUpdate(
        _ handleShowingUpdate: Bool,
        forUpdate update: SUAppcastItem,
        state: SPUUserUpdateState
    ) {
        let version = update.displayVersionString
        Task { @MainActor in
            self.availableVersion = version
            self.initialCheckCompleted = true
        }
    }

    // MARK: - SPUUpdaterDelegate

    /// Prerelease appcast items are tagged <sparkle:channel>beta</sparkle:channel>;
    /// only installs that opt in (Settings → "Receive beta updates") see them.
    nonisolated func allowedChannels(for updater: SPUUpdater) -> Set<String> {
        UserDefaults.standard.bool(forKey: "tokenbar.updates.beta") ? ["beta"] : []
    }

    nonisolated static func isNoUpdateError(_ error: any Error) -> Bool {
        let nsError = error as NSError
        return nsError.domain == SUSparkleErrorDomain
            && nsError.code == Int(SUError.noUpdateError.rawValue)
    }

    nonisolated func updater(_ updater: SPUUpdater, didFindValidUpdate item: SUAppcastItem) {
        let version = item.displayVersionString
        Task { @MainActor in
            self.availableVersion = version
            self.initialCheckCompleted = true
        }
    }

    nonisolated func updaterDidNotFindUpdate(_ updater: SPUUpdater) {
        Task { @MainActor in
            self.availableVersion = nil
            self.initialCheckCompleted = true
        }
    }

    nonisolated func updater(
        _ updater: SPUUpdater,
        userDidMake choice: SPUUserUpdateChoice,
        forUpdate updateItem: SUAppcastItem,
        state: SPUUserUpdateState
    ) {
        guard choice == .skip else { return }
        Task { @MainActor in
            self.availableVersion = nil
        }
    }

    nonisolated func updater(
        _ updater: SPUUpdater,
        didFinishUpdateCycleFor updateCheck: SPUUpdateCheck,
        error: (any Error)?
    ) {
        if let error, !Self.isNoUpdateError(error) {
            Task { @MainActor in
                // Allow on-demand probes to retry shortly after a transient
                // failure (offline at startup or right after wake) instead of
                // waiting out the full 15-minute cooldown.
                let retryBase = Date().addingTimeInterval(
                    -(Self.onDemandCooldown - Self.transientRetryCooldown))
                if let current = self.lastProbeAt {
                    self.lastProbeAt = min(current, retryBase)
                }
                self.flushPendingRequest()
            }
            return
        }
        let noUpdate = error != nil
        Task { @MainActor in
            if noUpdate { self.availableVersion = nil }
            self.initialCheckCompleted = true
            self.lastProbeAt = Date()
            self.flushPendingRequest()
        }
    }
}

/// Launch-at-login via SMAppService — also bundle-only (the bare executable
/// has no main-app service identity to register).
@MainActor
enum AutostartService {
    nonisolated static var isAvailable: Bool { Bundle.main.bundleURL.pathExtension == "app" }

    nonisolated static func readEnabled() async -> Bool {
        await Task.detached(priority: .utility) {
            SMAppService.mainApp.status == .enabled
        }.value
    }

    @discardableResult
    static func setEnabled(_ enabled: Bool) -> Bool {
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
            return true
        } catch {
            return false
        }
    }
}
