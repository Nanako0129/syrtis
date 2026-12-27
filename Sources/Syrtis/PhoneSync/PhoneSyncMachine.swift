import Foundation
import PhoneSyncCore
import SyrtisSnapshot

/// When to read, when to send and when to delete. Pure: the time comes in, and
/// `PhoneSyncCoordinator` carries out what comes back.
struct PhoneSyncMachine {
    /// At least this long between two writes, and between two readings.
    static let interval: TimeInterval = 300
    /// An unchanged reading is sent again after this long: the phone calls one
    /// older than half an hour out of date.
    static let heartbeat: TimeInterval = 900
    /// While the Mac has nothing to send yet, as in the first minute after launch.
    static let intervalWithoutReading: TimeInterval = 60
    static let retries: [TimeInterval] = [300, 600, 1200, 3600]
    /// A helper that was killed can still have its write arrive a moment later.
    static let settling: TimeInterval = 10
    /// The helper ends itself after this long when nobody else does.
    static let helperLifetime: TimeInterval = 30

    /// Kept over a relaunch. Fields added later must be optional: a memory that
    /// cannot be read forgets a record that still has to be deleted.
    struct Memory: Codable, Equatable {
        /// There may be a record in iCloud. With sync off, it is to be deleted.
        var mayExist = false
        var isRunning = false
        /// When a helper last ended without an answer.
        var lostAt: Date?
        /// Accounts written to since sync was turned on. In these, a missing
        /// record means the user deleted it.
        var writtenIn: [String] = []
        /// Accounts a record was written to and not yet deleted from.
        var heldIn: [String] = []
        var lastSuccess: Date?
        /// When a write was last begun, whatever became of it.
        var lastWrite: Date?
        /// Sync was turned off because the user deleted the record elsewhere.
        var wasRemoved = false
    }

    enum Problem: Equatable {
        case noAccount, offline, full, denied, later, failed
        /// The Mac has no reading of its own to send yet.
        case noReading
        case tooLarge
        /// Deleted here, but the record is still in the account used before.
        case earlierAccount
    }

    enum Phase: Equatable {
        case off
        case starting
        case synced(Date)
        case failing(Problem, lastSuccess: Date?)
        case deleting
        case deletionWaiting(Problem)
        /// Only after iCloud was asked and had no record.
        case deleted
        case removedByUser
    }

    enum Step: Equatable {
        /// Nil: nothing to do until something changes.
        case wait(TimeInterval?)
        case gather
        case delete
    }

    private struct Run {
        /// Nil for a deletion.
        var content: QuotaSnapshot?
        var startedAt: Date
        var consent: Int
        var mayHaveExisted: Bool
    }

    private(set) var memory: Memory
    private(set) var isOn: Bool
    private var running: Run?
    private var isGathering = false
    private var isManual = false
    /// What was read last is known to be out of date.
    private var isStale = false
    private var lastGather: Date?
    private var lastWrite: Date?
    private var sent: QuotaSnapshot?
    private var problem: Problem?
    private var failures = 0
    private var failedAt: Date?
    private var retryIsSoon = false
    private var looksAgain = false
    private var didDelete = false
    /// Counts the times sync was turned on or off, so that an answer to what was
    /// asked before does not decide about what the user wants now.
    private var consent = 0
    /// The app quit while a helper ran. It may still be running.
    private var orphanSince: Date?

    init(_ memory: Memory, isOn: Bool, now: Date) {
        self.memory = memory
        self.isOn = isOn
        if isOn { self.memory.wasRemoved = false }
        lastWrite = memory.lastWrite
        orphanSince = memory.isRunning ? now : nil
    }

    var phase: Phase {
        if isOn {
            if let problem { return .failing(problem, lastSuccess: memory.lastSuccess) }
            return memory.lastSuccess.map(Phase.synced) ?? .starting
        }
        if memory.mayExist { return problem.map(Phase.deletionWaiting) ?? .deleting }
        return memory.wasRemoved ? .removedByUser : didDelete ? .deleted : .off
    }

    // MARK: What the user does

    mutating func set(isOn: Bool) {
        guard isOn != self.isOn else { return }
        self.isOn = isOn
        consent += 1
        memory.writtenIn = []
        if isOn { memory.wasRemoved = false }
        didDelete = false
        // Whoever turns it on looks at the phone next. The pause since the last
        // write of the time before would leave it empty for minutes.
        isManual = isOn
        sent = nil
        isStale = true
        succeed()
    }

    /// Also tries a waiting deletion again.
    mutating func syncNow() { isManual = true }

    /// What is sent, or how, was changed: read again at the next allowed moment.
    mutating func inputsChanged() { isStale = true }

    // MARK: What happens next

    mutating func next(now: Date) -> Step {
        // A deletion does not wait for a reading, which can take minutes.
        guard running == nil, !(isOn && isGathering) else { return .wait(nil) }
        if let since = orphanSince {
            let left = Self.left(Self.helperLifetime, since: since, now)
            guard left == 0 else { return .wait(left) }
            orphanSince = nil
            memory.isRunning = false
            memory.lostAt = now
        }
        let retry = isManual ? 0 : Self.left(retryDelay, since: failedAt, now)
        guard isOn else {
            guard memory.mayExist else { return .wait(nil) }
            let left = max(retry, looksAgain ? Self.left(Self.settling, since: memory.lostAt, now) : 0)
            guard left == 0 else { return .wait(left) }
            start(nil, now)
            return .delete
        }
        let pause = problem == .noReading ? Self.intervalWithoutReading : Self.interval
        let read = isStale ? 0 : Self.left(pause, since: lastGather, now)
        let left = isManual ? 0 : max(retry, read, Self.left(Self.interval, since: lastWrite, now))
        guard left == 0 else { return .wait(left) }
        isGathering = true
        isStale = false
        lastGather = now
        return .gather
    }

    /// True: write it now. The caller stores `memory` before it does.
    mutating func offer(_ snapshot: QuotaSnapshot, now: Date) -> Bool {
        isGathering = false
        // Off since it was read: not sent.
        guard isOn, running == nil else {
            isStale = true
            return false
        }
        if failures == 0 { problem = nil }
        // A reading takes a while, and so the third one after a write comes a
        // little less than the full heartbeat after it.
        let isDue = Self.left(Self.heartbeat - 60, since: lastWrite, now) == 0
        guard isManual || isDue || Self.content(snapshot) != sent else { return false }
        start(Self.content(snapshot), now)
        lastWrite = now
        memory.lastWrite = now
        memory.mayExist = true
        return true
    }

    /// Nothing to offer. Without a problem, what was read is out of date already.
    mutating func gatherFailed(_ problem: Problem?) {
        isGathering = false
        guard isOn else { return }
        guard let problem else {
            isStale = true
            return
        }
        isManual = false
        self.problem = problem
    }

    mutating func ended(_ outcome: PhoneSyncHelper.Outcome, now: Date) {
        guard let run = running else { return }
        running = nil
        memory.isRunning = false
        guard case .answered(let answer) = outcome else {
            if outcome == .lost { memory.lostAt = now } else { memory.mayExist = run.mayHaveExisted }
            return fail(.failed, run, now, soon: outcome == .lost)
        }
        guard let account = answer.account else {
            memory.mayExist = run.mayHaveExisted
            return fail(Self.problem(answer.code), run, now)
        }
        // A write that was answered with an error may have arrived all the same.
        if run.content != nil, answer.code != .removed, !memory.heldIn.contains(account) { memory.heldIn.append(account) }
        // In these a record of this Mac was seen, whichever yes it was sent under.
        if isOn, [.written, .older].contains(answer.code), !memory.writtenIn.contains(account) {
            memory.writtenIn.append(account)
        }
        switch answer.code {
        case .written:
            memory.lastSuccess = now
            guard run.consent == consent else { return }
            sent = run.content
            succeed()
        case .older:
            // What is there is newer by this Mac's own clock, by minutes at most.
            succeed()
        case .removed:
            memory.heldIn.removeAll { $0 == account }
            memory.lastSuccess = nil
            // Turned off and on again since it was asked: that is a new yes.
            guard run.consent == consent else { return }
            set(isOn: false)
            memory.mayExist = !memory.heldIn.isEmpty
            memory.wasRemoved = true
        case .absent:
            guard Self.left(Self.settling, since: memory.lostAt, run.startedAt) == 0 else {
                succeed()
                looksAgain = true
                return
            }
            memory.heldIn.removeAll { $0 == account }
            memory.lastSuccess = nil
            memory.mayExist = !memory.heldIn.isEmpty
            // Asked again and again this gives the same answer until the user
            // signs in to the other account, so it backs off like a failure.
            guard !memory.mayExist else { return fail(.earlierAccount, run, now) }
            succeed()
            didDelete = !isOn
        default: fail(Self.problem(answer.code), run, now, soon: answer.code == .present)
        }
    }

    // MARK: Parts

    private mutating func start(_ content: QuotaSnapshot?, _ now: Date) {
        running = Run(content: content, startedAt: now, consent: consent, mayHaveExisted: memory.mayExist)
        memory.isRunning = true
        isManual = false
        looksAgain = false
    }

    private mutating func succeed() {
        problem = nil
        failures = 0
        failedAt = nil
        retryIsSoon = false
    }

    /// `soon`: the record may be there after all, so the first look at it is not
    /// put off for minutes.
    private mutating func fail(_ problem: Problem, _ run: Run, _ now: Date, soon: Bool = false) {
        // Turned on or off since: what the user wants now has not failed yet.
        guard run.consent == consent else { return }
        // Whatever it was, it is not there: the next try is not "unchanged".
        if run.content != nil { sent = nil }
        self.problem = problem
        failures += 1
        failedAt = now
        retryIsSoon = soon && failures == 1
    }

    private var retryDelay: TimeInterval {
        guard failures > 0 else { return 0 }
        return retryIsSoon && !isOn ? Self.settling : Self.retries[min(failures, Self.retries.count) - 1]
    }

    /// Of `seconds` since `date`, what is left. None when the clock was set back
    /// to before it: waiting for that time to come again could take years.
    private static func left(_ seconds: TimeInterval, since date: Date?, _ now: Date) -> TimeInterval {
        guard let date, now >= date else { return 0 }
        return max(seconds - now.timeIntervalSince(date), 0)
    }

    private static func problem(_ code: SyncCode) -> Problem {
        switch code {
        case .noAccount: .noAccount
        case .offline: .offline
        case .full: .full
        case .denied: .denied
        case .later: .later
        default: .failed
        }
    }

    /// Without the times of the readings, and without what moves only because
    /// time does: the pace of a window nobody used changes every minute.
    static func content(_ snapshot: QuotaSnapshot) -> QuotaSnapshot {
        var content = snapshot
        let never = Date(timeIntervalSince1970: 0)
        content.generatedAt = never
        content.usage.readAt = never
        for card in content.cards.indices {
            content.cards[card].readAt = never
            for window in content.cards[card].windows.indices {
                guard let pace = content.cards[card].windows[window].pace else { continue }
                content.cards[card].windows[window].pace = .init(
                    deltaPercent: 0, runsOutAt: pace.runsOutAt.map { _ in never }, runOutRisk: pace.runOutRisk)
            }
        }
        for device in content.usage.devices.indices where content.usage.devices[device].updatedAt != nil {
            content.usage.devices[device].updatedAt = never
        }
        return content
    }
}
