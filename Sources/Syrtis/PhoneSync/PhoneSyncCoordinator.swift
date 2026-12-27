import Foundation
import Observation
import PhoneSyncCore
import SyrtisSnapshot
import TokenBarCore

/// Keeps this Mac's record in the user's iCloud up to date for the iPhone app,
/// while the user wants that, and deletes it when they no longer do.
///
/// It reads the usage itself instead of taking what the menu bar read: every
/// send then follows its own reading, with the day and the zone it was asked
/// for, also after midnight, sleep or a journey.
@MainActor @Observable
final class PhoneSyncCoordinator {
    /// Everything the user set that decides what is sent.
    struct Options: Equatable {
        var includesComputers: Bool
        var includesAccounts: Bool
        var computerName: String?
        var mode: PaceMode
        var excluded: Set<String>
        var hidden: Set<String>

        static func current(_ defaults: UserDefaults) -> Options {
            Options(
                includesComputers: PhoneSyncSettings.includesComputers(defaults),
                includesAccounts: PhoneSyncSettings.includesAccounts(defaults),
                computerName: PhoneSyncSettings.computerName(defaults),
                mode: defaults.string(forKey: "tokenbar.limits.paceMode").flatMap(PaceMode.init) ?? .historical,
                excluded: ClientRegistry.quotaExcludedClients(), hidden: ClientRegistry.hiddenTabClients())
        }
    }

    /// What comes from outside, so that the checks can stand in for it.
    struct Surroundings {
        var defaults = UserDefaults.standard
        var store = PhoneSyncStore()
        var source: any UsageDataSource
        var quota: @MainActor () -> AgentUsagePayload? = { AgentUsagePublicationCoordinator.latestPayload }
        var options: @MainActor (UserDefaults) -> Options = Options.current
        var isPanelOpen: @MainActor () -> Bool
        var zone: @MainActor () -> TimeZone = { .current }
        var now: @MainActor () -> Date = { Date() }
        var notices = NotificationCenter.default
        /// Nil in a build that cannot sync. Blocking.
        var helper: (@Sendable (SyncCommand, Data) -> PhoneSyncHelper.Outcome)?
    }

    enum Status: Equatable {
        /// Without the helper or its profile. Nothing was tried.
        case unsupported
        case phase(PhoneSyncMachine.Phase)
    }

    private(set) var status: Status
    /// For the settings, which are built without the app's own objects.
    private(set) static var current: PhoneSyncCoordinator?

    @ObservationIgnored private let world: Surroundings
    @ObservationIgnored private var saved: PhoneSyncSaved
    @ObservationIgnored private var machine: PhoneSyncMachine
    @ObservationIgnored private var options: Options?
    @ObservationIgnored private var timer: Task<Void, Never>?
    /// Counts the changes of the list of linked computers.
    @ObservationIgnored private var peers = 0
    @ObservationIgnored private var lastRefresh: Date?
    /// The zone the core's kept graph has its days in. The core does not notice
    /// a new one. Nil once the zone has changed: others read the same graph, and
    /// may have cut its days anew before this Mac came back to the zone it had.
    @ObservationIgnored private var graphZone: TimeZone?
    @ObservationIgnored private var zoneChanges = 0

    /// Nil in a run that shows made-up figures or is a check.
    static func make(
        source: any UsageDataSource, arguments: [String] = CommandLine.arguments,
        isPanelOpen: @escaping @MainActor () -> Bool
    ) -> PhoneSyncCoordinator? {
        guard !arguments.contains(where: DiscordPresence.testArguments.contains) else { return nil }
        var world = Surroundings(source: source, isPanelOpen: isPanelOpen)
        if let helper = PhoneSyncHelper() { world.helper = { helper.run($0, input: $1) } }
        let made = PhoneSyncCoordinator(world)
        current = made
        return made
    }

    init(_ world: Surroundings) {
        self.world = world
        let known = world.store.load()
        // Settings can arrive from another Mac, by migration or a restore. The
        // user said yes there and not here, where nothing is remembered of it.
        if known == nil, PhoneSyncSettings.enabled(world.defaults) {
            world.defaults.set(false, forKey: PhoneSyncSettings.enabledKey)
        }
        let saved = known ?? PhoneSyncSaved()
        self.saved = saved
        machine = PhoneSyncMachine(saved.machine, isOn: PhoneSyncSettings.enabled(world.defaults), now: world.now())
        graphZone = world.zone()
        options = machine.isOn ? world.options(world.defaults) : nil
        status = world.helper == nil ? .unsupported : .phase(machine.phase)
        guard world.helper != nil else { return }
        _ = world.notices.addObserver(forName: .NSSystemTimeZoneDidChange, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.graphZone = nil
                self?.zoneChanges += 1
            }
        }
        // A computer that was unlinked must not be sent from what was read before.
        _ = NotificationCenter.default.addObserver(
            forName: DevicesModel.peersChanged, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.peers += 1
                self.machine.inputsChanged()
                self.step()
            }
        }
    }

    /// Also finishes a deletion the last run of the app did not.
    func start() { step() }

    func syncNow() {
        machine.syncNow()
        step()
    }

    /// Call after any write to the defaults: most are about something else, and
    /// then this does nothing.
    func settingsChanged() {
        let isOn = PhoneSyncSettings.enabled(world.defaults)
        let options = isOn ? world.options(world.defaults) : nil
        guard isOn != machine.isOn || options != self.options else { return }
        self.options = options
        machine.inputsChanged()
        step()
    }

    private func followConsent() {
        let isOn = PhoneSyncSettings.enabled(world.defaults)
        guard isOn != machine.isOn else { return }
        // What makes the yes this Mac's own, and lets it outlive a quit. See `init`.
        if isOn { _ = world.store.save(saved) }
        machine.set(isOn: isOn)
    }

    /// Every way to the helper and to a reading leads through here.
    private func step() {
        guard world.helper != nil else { return }
        followConsent()
        timer?.cancel()
        timer = nil
        switch machine.next(now: world.now()) {
        case .wait(let seconds):
            guard let seconds else { break }
            timer = Task { [weak self] in
                guard (try? await Task.sleep(for: .seconds(seconds))) != nil else { return }
                self?.step()
            }
        case .gather: Task { await gather() }
        case .delete: launch(.delete(record: saved.record), Data())
        }
        status = .phase(machine.phase)
    }

    private func launch(_ command: SyncCommand, _ input: Data) {
        guard let helper = world.helper else { return }
        saved.machine = machine.memory
        guard world.store.save(saved) else { return ended(.notStarted) }
        Task {
            let outcome = await AppDelegate.onOwnThread { helper(command, input) }
            ended((try? outcome.get()) ?? .notStarted)
        }
    }

    private func ended(_ outcome: PhoneSyncHelper.Outcome) {
        followConsent()
        let wasOn = machine.isOn
        machine.ended(outcome, now: world.now())
        if wasOn, !machine.isOn { world.defaults.set(false, forKey: PhoneSyncSettings.enabledKey) }
        saved.machine = machine.memory
        _ = world.store.save(saved)
        step()
    }

    // MARK: Reading

    /// What would be sent now with these choices, for the user to read before
    /// they decide. It starts no helper, asks no linked computer and stores
    /// nothing. Nil without a reading.
    func preview(name: String, includesAccounts: Bool, includesComputers: Bool) async -> Data? {
        var options = world.options(world.defaults)
        options.computerName = name
        options.includesComputers = includesComputers
        guard let payload = world.quota(), let usage = try? await usage(options, world.zone(), asksComputers: false)
        else { return nil }
        var memory = saved.exporter
        return try? SnapshotExporter.encode(
            SnapshotExporter(
                salt: saved.salt, sourceID: saved.record.uuidString, computerName: name, includesAccounts: includesAccounts
            ).snapshot(
                .init(payload: payload, mode: options.mode, excluded: options.excluded), usage, memory: &memory,
                now: world.now()))
    }

    private func gather() async {
        let asked = world.options(world.defaults)
        let peers = peers
        let zone = world.zone()
        let usage = world.quota() == nil ? nil : try? await usage(asked, zone)
        // Whether the user still wants it, `offer` decides below.
        followConsent()
        defer { step() }
        // An option, the linked computers or the zone changed meanwhile: what
        // was read is not what the user wants sent now.
        guard asked == world.options(world.defaults), peers == self.peers, zone == world.zone() else {
            return machine.gatherFailed(nil)
        }
        guard let usage, let payload = world.quota() else { return machine.gatherFailed(.noReading) }
        let now = world.now()
        let snapshot = SnapshotExporter(
            salt: saved.salt, sourceID: saved.record.uuidString, computerName: asked.computerName,
            includesAccounts: asked.includesAccounts
        ).snapshot(
            .init(payload: payload, mode: asked.mode, excluded: asked.excluded), usage, memory: &saved.exporter, now: now)
        guard let data = try? SnapshotExporter.encode(snapshot) else { return machine.gatherFailed(.tooLarge) }
        guard machine.offer(snapshot, now: now) else { return }
        launch(.write(record: saved.record, writtenIn: machine.memory.writtenIn), data)
    }

    private func usage(
        _ options: Options, _ zone: TimeZone, asksComputers: Bool = true
    ) async throws -> SnapshotExporter.Usage {
        let source = world.source
        let readAt = world.now()
        var graph: UsagePayload?
        if zone != graphZone {
            // Only once it is done, or another read meanwhile would take the days
            // of before; and not if the zone changed again during it.
            let changes = zoneChanges
            graph = try await source.refreshGraph(year: nil, priority: .utility)
            if changes == zoneChanges { graphZone = zone }
        }
        if options.includesComputers {
            // As for Discord: the computers are asked every five minutes at
            // most, and not at all while the dashboard does it.
            let isDue = lastRefresh.map { abs(readAt.timeIntervalSince($0)) >= PhoneSyncMachine.interval } ?? true
            let refreshes = asksComputers && isDue && !world.isPanelOpen()
            if refreshes { lastRefresh = readAt }
            let linked = await AppDelegate.onOwnThread { try Self.linked(source, refreshes ? .refresh : .cached) }
            if let linked = try linked.get() {
                return .init(
                    graph: linked.all.payload, readAt: readAt, zone: zone, hidden: options.hidden,
                    computers: linked.computers, mayDoubleCount: linked.all.duplicateWarning,
                    isCapped: linked.all.saturated || linked.isPartial)
            }
        }
        if graph == nil { graph = try await source.graph(year: nil, priority: .utility) }
        return .init(graph: graph!, readAt: readAt, zone: zone, hidden: options.hidden)
    }

    /// All of them as the core adds them up, then each alone from what the core
    /// kept, which connects to nothing. Nil when none is linked.
    nonisolated private static func linked(
        _ source: any UsageDataSource, _ mode: DeviceFetchMode
    ) throws -> (all: DeviceAwarePayload<UsagePayload>, computers: [SnapshotExporter.Computer], isPartial: Bool)? {
        let active = try source.remotePeers().filter { $0.state == "active" }.sorted { $0.producerStatic < $1.producerStatic }
        guard !active.isEmpty else { return nil }
        let peers = active.prefix(DiscordPresence.maxSelectedPeers)
        let all = try source.graphDevices(
            year: nil, selection: .init(local: true, peers: peers.map(\.producerStatic)), mode: mode)
        let computers = all.devices.map { row in
            let alone =
                row.id == "local"
                ? DeviceSelection(local: true, peers: [])
                : peers.first { $0.fingerprint == row.id }.map { DeviceSelection(local: false, peers: [$0.producerStatic]) }
            return SnapshotExporter.Computer(
                row: row, graph: alone.flatMap { try? source.graphDevices(year: nil, selection: $0, mode: .cached).payload })
        }
        return (all, computers, peers.count < active.count)
    }
}
