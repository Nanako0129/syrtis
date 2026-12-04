import AppKit
import Observation
import ServiceManagement
import Sparkle

/// Sparkle auto-updates. Only armed when running from an assembled .app
/// bundle — the bare SwiftPM executable (dev runs, --selftest, CI) has no
/// Info.plist feed/key and Sparkle would refuse to start.
///
/// Besides the interactive check, a silent probe runs at launch and every
/// six hours; when it finds a newer version the popover footer grows a
/// one-click update button bound to `availableVersion`.
@MainActor
@Observable
final class UpdaterService: NSObject, SPUUpdaterDelegate {
    static let shared = UpdaterService()

    nonisolated static var isAvailable: Bool { Bundle.main.bundleURL.pathExtension == "app" }

    /// Display version of an available update (nil = up to date / unknown).
    private(set) var availableVersion: String?

    @ObservationIgnored private var controller: SPUStandardUpdaterController?
    @ObservationIgnored private var probeTask: Task<Void, Never>?
    @ObservationIgnored private var initialCheckCompleted = false

    nonisolated static let maxInitialAttempts = 3

    private override init() {
        super.init()
        guard Self.isAvailable else { return }
        controller = SPUStandardUpdaterController(
            startingUpdater: true, updaterDelegate: self, userDriverDelegate: nil)
        probeTask = Task { [weak self] in
            // Let the updater session finish starting before the first probe
            // (a check fired straight from init gets swallowed), retry briefly
            // only if the initial check fails transiently, then settle into the
            // 6-hour cadence once an answer arrives or the retry cap hits.
            await Self.runProbeLoop(
                probe: { self?.controller?.updater.checkForUpdateInformation() },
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
            guard (try? await sleep(6 * 3600)) != nil, !Task.isCancelled else { return }
            probe()
        }
    }

    /// The interactive Sparkle flow (update dialog with install button).
    func checkForUpdates() {
        controller?.checkForUpdates(nil)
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
        didFinishUpdateCycleFor updateCheck: SPUUpdateCheck,
        error: (any Error)?
    ) {
        if let error, !Self.isNoUpdateError(error) { return }
        let noUpdate = error != nil
        Task { @MainActor in
            if noUpdate { self.availableVersion = nil }
            self.initialCheckCompleted = true
        }
    }
}

/// Launch-at-login via SMAppService — also bundle-only (the bare executable
/// has no main-app service identity to register).
@MainActor
enum AutostartService {
    nonisolated static var isAvailable: Bool { UpdaterService.isAvailable }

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
