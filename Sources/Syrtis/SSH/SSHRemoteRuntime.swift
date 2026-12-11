import Foundation
import TokenBarCore

/// The app's one SSH machine runtime: the saved list, the tunnel supervisor and
/// the coordinator the Devices page drives. `agentStarted()` runs after the
/// embedded agent is up (`RemoteAgentLaunch`), `stop()` while terminating.
final class SSHRemoteRuntime: @unchecked Sendable {
    static let shared = SSHRemoteRuntime()

    let store: SSHMachines
    let supervisor: SSHTunnelSupervisor
    let coordinator: SSHMachineCoordinator
    let pricing: SSHPricingPush

    private let reapLock = NSLock()
    private var reaped = false
    private var stopped = false
    private let reapHandler: (@Sendable () -> Void)?
    private let startMachineHandler: (@Sendable (SSHMachine) -> Void)?
    private let onReapEnter: (@Sendable () -> Void)?

    init(
        store: SSHMachines = SSHMachines(), resources: URL? = Bundle.main.resourceURL,
        stateDirectory: URL = SSHRemoteRuntime.defaultStateDirectory(),
        reapHandler: (@Sendable () -> Void)? = nil,
        startMachineHandler: (@Sendable (SSHMachine) -> Void)? = nil,
        onReapEnter: (@Sendable () -> Void)? = nil
    ) {
        self.store = store
        self.reapHandler = reapHandler
        self.startMachineHandler = startMachineHandler
        self.onReapEnter = onReapEnter
        supervisor = SSHTunnelSupervisor(options: .init(stateDirectory: stateDirectory))
        let tunnels = supervisor
        pricing = SSHPricingPush(store: store)
        pricing.observe(supervisor)
        coordinator = SSHMachineCoordinator(.init(
            store: store, tunnels: tunnels, local: LiveSSHLocalPairing(),
            makeRemote: { target, cancel in SSHCtl(target: target, cancel: cancel) },
            binaryFor: { SSHAgentPin.bundledBinary(triple: $0, resources: resources) },
            pin: SSHAgentPin.pin(resources: resources), pricing: pricing))
    }

    /// Pid files of the tunnels, kept apart for a development build exactly as
    /// the agent's root is: `reapStale` ends processes by these files, and a
    /// development run must not end the installed app's tunnels.
    static func defaultStateDirectory() -> URL {
        if let home = RemoteAgentLaunch.homeOverride() {
            return URL(fileURLWithPath: home + "-ssh-tunnels", isDirectory: true)
        }
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        return support.appendingPathComponent("com.nyanako.syrtis.ssh-tunnels", isDirectory: true)
    }

    /// Ends stale ssh tunnel processes left by an earlier run, at most once.
    /// Serialized to completion under `reapLock` so a concurrent
    /// `agentStarted()` waits until reaping finishes before starting any new
    /// tunnel, and no-ops once `stop()` has been called.
    func reapStaleOnLaunch() {
        onReapEnter?()
        reapLock.lock()
        defer { reapLock.unlock() }
        reapStaleLocked()
    }

    /// After the embedded agent started (also after each restart over changed
    /// inputs). Serialized under `reapLock` with `reapStaleOnLaunch()` and
    /// `stop()`: no-ops once `stop()` has been called, ensures stale tunnels
    /// are reaped to completion first, then makes sure each enabled machine
    /// has its forward (a running one is kept).
    func agentStarted() {
        onReapEnter?()
        reapLock.lock()
        defer { reapLock.unlock() }
        guard !stopped else { return }
        reapStaleLocked()
        for machine in store.all() where machine.enabled {
            if let startMachineHandler {
                startMachineHandler(machine)
            } else {
                supervisor.start(machine)
            }
        }
    }

    /// Blocking, bounded: permanently marks this runtime stopped under
    /// `reapLock` so no later `agentStarted()` or `reapStaleOnLaunch()` can
    /// spawn new tunnels, then ends all running tunnels and their ssh children.
    func stop() {
        reapLock.lock()
        defer { reapLock.unlock() }
        stopped = true
        reaped = false
        supervisor.stopAll()
    }

    private func reapStaleLocked() {
        guard !stopped, !reaped else { return }
        if let reapHandler {
            reapHandler()
        } else {
            supervisor.reapStale()
        }
        reaped = true
    }
}
