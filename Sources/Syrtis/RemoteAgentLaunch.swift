import Foundation
import os
import TokenBarCore

private let remoteAgentLog = Logger(subsystem: "com.nyanako.tokenbar", category: "remote-agent")

/// When and where the embedded remote-usage agent starts. The agent itself
/// (pairing, grants, sharing) lives in Rust (`remote_agent.rs`); this only
/// decides the root and calls `tb_remote_start` / `tb_remote_stop`.
///
/// The app starts it once the launch-time scan registry is installed
/// (`ExtraScanRoots.apply`'s completion). Each owner-input setter that
/// succeeds calls `inputsChanged()` afterwards: `tb_remote_start` re-reads the
/// scan inputs and restarts the agent only when they changed, so a root the
/// owner removed is not shared until the next launch.
enum RemoteAgentLaunch {
    nonisolated static let isDebugBuild: Bool = {
        #if DEBUG
        true
        #else
        false
        #endif
    }()

    /// nil = the real agent root (`~/Library/Application Support/
    /// com.nyanako.syrtis.agent`). Only the shipping bundle (the official
    /// identifier and none of the test or demo flags, `BuildIdentity.shipping`)
    /// in a non-DEBUG build gets nil; everything else — a bare `swift run`,
    /// `make run`, the selftest, a bundle with a temporary identifier, a DEBUG
    /// build — gets `/tmp/syrtis-agent-dev-<uid>/<bundle id or bare>`, so a
    /// development build never writes the real root. Fail-closed: any input
    /// that is not positively the shipping build is a development build.
    /// `/tmp` keeps the control socket path under the 104-byte `sun_path`;
    /// it is emptied on reboot, so development pairings do not survive one.
    nonisolated static func homeOverride(
        shipping: BuildIdentity? = BuildIdentity.shipping(),
        debugBuild: Bool = isDebugBuild,
        bundleIdentifier: String? = Bundle.main.bundleIdentifier,
        uid: uid_t = getuid()
    ) -> String? {
        if shipping != nil, !debugBuild { return nil }
        return "/tmp/syrtis-agent-dev-\(uid)/\(directoryName(bundleIdentifier))"
    }

    /// One path component: characters outside `[A-Za-z0-9.-]` become `_`,
    /// and nothing that names the directory itself or its parent.
    nonisolated static func directoryName(_ bundleIdentifier: String?) -> String {
        let allowed = Set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.-")
        let name = String((bundleIdentifier ?? "").map { allowed.contains($0) ? $0 : "_" })
        return name.isEmpty || name == "." || name == ".." ? "bare" : name
    }

    /// Unified lifecycle state machine for lazy/on-demand agent start, input
    /// restarts, and stop invalidation. Extracted with injectable dependencies
    /// so `SelfTest` exercises every branch and concurrency race without
    /// touching real roots or spawning agents.
    final class Controller: @unchecked Sendable {
        struct Dependencies: Sendable {
            var homeOverride: @Sendable () -> String?
            var sshNeedsAutostart: @Sendable () -> Bool
            var coreNeedsAutostart: @Sendable (String?) throws -> Bool
            var startCore: @Sendable (String?) throws -> RemoteAgentStatus
            var stopCore: @Sendable () -> Void
            var reapStale: @Sendable () -> Void
            var agentStarted: @Sendable () -> Void
            var logStartFailure: @Sendable (Error) -> Void
            var scheduleBackground: @Sendable (@escaping @Sendable () -> Void) -> Void
            /// Checks whether the embedded agent is running after `startCore`
            /// throws (e.g. `tb_remote_start` started the agent and monitor,
            /// then a transient `status_of` read failed).
            var isCoreRunning: @Sendable () -> Bool = { false }
            /// Optional test hook invoked after `startCore` succeeds and before
            /// acquiring `notifyLock` to test `stop()` racing the notification window.
            var beforeNotify: (@Sendable () -> Void)? = nil

            static let live = Dependencies(
                homeOverride: { RemoteAgentLaunch.homeOverride() },
                sshNeedsAutostart: { SSHRemoteRuntime.shared.store.needsAgentAutostart() },
                coreNeedsAutostart: { try TBCore.remoteNeedsAutostart(homeOverride: $0) },
                startCore: { try RemoteAgentLaunch.start(home: $0) },
                stopCore: { _ = try? TBCore.remoteStop() },
                reapStale: { SSHRemoteRuntime.shared.reapStaleOnLaunch() },
                agentStarted: { SSHRemoteRuntime.shared.agentStarted() },
                logStartFailure: { RemoteAgentLaunch.logStartFailure($0) },
                scheduleBackground: { work in
                    Task.detached(priority: .utility) { work() }
                },
                isCoreRunning: { (try? TBCore.remoteStatus().running) == true }
            )
        }

        struct StateSnapshot: Equatable, Sendable {
            let started: Bool
            let inFlightStarts: Int
            let needsRestart: Bool
            let generation: UInt64
        }

        private let deps: Dependencies
        /// Strict lock order: `notifyLock` (outer, serializes `agentStarted`
        /// and `stopCore`) -> `lock` (inner, protects state fields). Never
        /// acquire `notifyLock` while holding `lock`, and never hold
        /// `notifyLock` across `startCore`.
        private let notifyLock = NSLock()
        private let lock = NSLock()
        private var started = false
        private var inFlightStarts = 0
        private var needsRestart = false
        private var generation: UInt64 = 0

        init(deps: Dependencies = .live) {
            self.deps = deps
        }

        func snapshot() -> StateSnapshot {
            lock.lock()
            defer { lock.unlock() }
            return StateSnapshot(
                started: started,
                inFlightStarts: inFlightStarts,
                needsRestart: needsRestart,
                generation: generation
            )
        }

        /// Starts the embedded agent through the unified state machine and
        /// notifies `agentStarted` on success, unless `stop()` advanced
        /// `generation` while the start was in flight. Blocking.
        @discardableResult
        func startAndNotify(home: String?) throws -> RemoteAgentStatus {
            try runStart(home: home, expectedGeneration: nil)!
        }

        /// Launch-time entry point (off-main-thread). Unconditionally runs
        /// `reapStale`; if the agent is already active or starting (e.g., an
        /// early on-demand start raced `ExtraScanRoots.apply`), schedules or
        /// queues a restart so the newly installed scan roots are absorbed.
        /// Otherwise starts only when SSH machines or the Rust read-only
        /// preflight require autostart (or on preflight error, fail-safe).
        func launch() {
            lock.lock()
            let launchGeneration = generation
            if inFlightStarts > 0 {
                needsRestart = true
                lock.unlock()
                deps.scheduleBackground { [deps] in
                    deps.reapStale()
                }
                return
            }
            if started {
                lock.unlock()
                deps.scheduleBackground { [self] in
                    deps.reapStale()
                    runBackgroundStart(home: deps.homeOverride(), expectedGeneration: launchGeneration)
                }
                return
            }
            lock.unlock()

            deps.scheduleBackground { [self] in
                deps.reapStale()
                let home = deps.homeOverride()
                let needsStart: Bool
                if deps.sshNeedsAutostart() {
                    needsStart = true
                } else {
                    needsStart = (try? deps.coreNeedsAutostart(home)) ?? true
                }
                guard needsStart else { return }
                runBackgroundStart(home: home, expectedGeneration: launchGeneration)
            }
        }

        /// Called after an owner-input setter succeeds. No-op while idle;
        /// queues a follow-up restart if a start is in flight, or schedules
        /// one immediately if the agent is already started.
        func inputsChanged() {
            lock.lock()
            if inFlightStarts > 0 {
                needsRestart = true
                lock.unlock()
                return
            }
            guard started else {
                lock.unlock()
                return
            }
            let currentGeneration = generation
            lock.unlock()
            scheduleRestart(expectedGeneration: currentGeneration)
        }

        /// Invalidates any in-flight start completions and stops the agent.
        /// Serializes with any in-flight `agentStarted()` notification via
        /// `notifyLock` so `agentStarted()` never runs after `stop()` returns.
        func stop() {
            lock.lock()
            generation &+= 1
            started = false
            inFlightStarts = 0
            needsRestart = false
            lock.unlock()

            notifyLock.lock()
            defer { notifyLock.unlock() }
            deps.stopCore()
        }

        private func scheduleRestart(expectedGeneration: UInt64) {
            deps.scheduleBackground { [self] in
                runBackgroundStart(home: deps.homeOverride(), expectedGeneration: expectedGeneration)
            }
        }

        private func runBackgroundStart(home: String?, expectedGeneration: UInt64) {
            do {
                _ = try runStart(home: home, expectedGeneration: expectedGeneration)
            } catch {
                deps.logStartFailure(error)
            }
        }

        private func runStart(home: String?, expectedGeneration: UInt64?) throws -> RemoteAgentStatus? {
            lock.lock()
            if let expectedGeneration, generation != expectedGeneration {
                lock.unlock()
                return nil
            }
            inFlightStarts += 1
            let startGeneration = generation
            lock.unlock()

            let result: Result<RemoteAgentStatus, Error>
            do {
                result = .success(try deps.startCore(home))
            } catch {
                result = .failure(error)
            }

            let runningAfterFailure: Bool
            if case .failure = result {
                runningAfterFailure = deps.isCoreRunning()
            } else {
                runningAfterFailure = false
            }

            lock.lock()
            let stale = (generation != startGeneration)
            var shouldNotify = false
            var shouldFollowUpRestart = false
            if !stale {
                inFlightStarts -= 1
                switch result {
                case .success:
                    started = true
                    shouldNotify = true
                    if needsRestart {
                        needsRestart = false
                        shouldFollowUpRestart = true
                    }
                case .failure where runningAfterFailure:
                    started = true
                    shouldNotify = true
                    if needsRestart {
                        needsRestart = false
                        shouldFollowUpRestart = true
                    }
                case .failure:
                    if started && needsRestart {
                        needsRestart = false
                        shouldFollowUpRestart = true
                    } else if inFlightStarts == 0 {
                        needsRestart = false
                    }
                }
            }
            lock.unlock()

            if shouldNotify {
                deps.beforeNotify?()
                notifyLock.lock()
                let stillCurrent: Bool = {
                    lock.lock()
                    defer { lock.unlock() }
                    return generation == startGeneration
                }()
                if stillCurrent {
                    deps.agentStarted()
                }
                notifyLock.unlock()
            }
            if shouldFollowUpRestart {
                scheduleRestart(expectedGeneration: startGeneration)
            }

            return try result.get()
        }
    }

    private static let controller = Controller(deps: .live)

    /// The one start path the app and the selftest share. Blocking.
    @discardableResult
    nonisolated static func start(home: String?) throws -> RemoteAgentStatus {
        try TBCore.remoteStart(homeOverride: home)
    }

    /// Starts the embedded agent via the unified state machine and notifies
    /// `SSHRemoteRuntime.shared.agentStarted()` on success (unless invalidated
    /// by a concurrent `stop()`). Blocking.
    @discardableResult
    nonisolated static func startAndNotify(home: String?) throws -> RemoteAgentStatus {
        try controller.startAndNotify(home: home)
    }

    /// Blocking; the app calls it while terminating.
    nonisolated static func stop() {
        controller.stop()
    }

    /// The launch-time entry point, off the main thread. Unconditionally reaps
    /// stale SSH tunnels; starts the agent only when SSH machines or the Rust
    /// read-only preflight require autostart (or on preflight error, fail-safe),
    /// or triggers a restart if an early on-demand start already activated it.
    @MainActor static func launch() {
        controller.launch()
    }

    /// After an owner-input setter succeeded. Does nothing while the agent is
    /// idle; triggers (or queues) a background restart once the agent is active.
    nonisolated static func inputsChanged() {
        controller.inputsChanged()
    }

    /// The Rust side answers every `tb_remote_*` failure with a fixed class
    /// string (`remote_agent.rs`: `storage_class`, `agent_class`,
    /// `control_class`, `code_class`, `client_class` and literals such as
    /// `notRunning`, `homeRequired`, `panic`), never a path, token, Pair URL
    /// or address, so the class is logged publicly. Anything that is not a
    /// bare word, and any other error, gets a constant message instead.
    nonisolated static func logStartFailure(_ error: Error) {
        if case TBCoreError.bridge(let reason) = error, isClassString(reason) {
            remoteAgentLog.error("agent start failed: \(reason, privacy: .public)")
        } else {
            remoteAgentLog.error("agent start failed")
        }
    }

    /// A class string: ASCII letters only, at most 32 of them.
    nonisolated static func isClassString(_ text: String) -> Bool {
        !text.isEmpty && text.count <= 32 && text.allSatisfy { $0.isASCII && $0.isLetter }
    }
}
