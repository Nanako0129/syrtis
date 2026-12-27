import Foundation
import PhoneSyncCore
import SyrtisSnapshot
import TokenBarCore

/// Checks of how the iPhone snapshot leaves this Mac and is deleted again. Runs
/// inside `--selftest`, or with `--selftest-phone`. The clock, iCloud, the
/// computers and the helper are stand-ins; settings go to a throwaway suite.
@MainActor
enum PhoneSyncSelfTest {
    typealias Expect = (Bool, String) -> Void
    typealias Fixtures = SnapshotExporterSelfTest

    nonisolated private static let mine = String(repeating: "a", count: 32)
    nonisolated private static let other = String(repeating: "b", count: 32)
    /// Two minutes before midnight.
    nonisolated private static let start = Fixtures.readAt
    /// Far from any midnight, for what is about minutes.
    nonisolated private static let noon = start.addingTimeInterval(-43_200)

    static func run(_ expect: Expect) {
        do {
            words(expect)
            try cloud(expect)
            try sending(expect)
            try deleting(expect)
            try helper(expect)
            try coordinator(expect)
            try linked(expect)
            try privacy(expect)
        } catch {
            expect(false, "PHONESYNC fixtures: \(error)")
        }
    }

    // MARK: Fixtures

    nonisolated private static func snapshot(at date: Date, used: Double = 60, name: String? = "MacBook Pro") throws -> QuotaSnapshot {
        var memory = SnapshotExporter.Memory()
        let agent = Fixtures.agent("claude", [Fixtures.window("session.v1", "Session", used: used)], plan: "Max 5x")
        var snapshot = SnapshotExporter(salt: Data(repeating: 7, count: 32), sourceID: "source-1", computerName: name).snapshot(
            .init(payload: try Fixtures.payload([agent]), mode: .linear, excluded: []),
            .init(graph: try Fixtures.graph([]), readAt: date, zone: Fixtures.zone, hidden: []), memory: &memory, now: date)
        // The reading is as old as the snapshot, and its pace moves with the clock.
        snapshot.cards[0].readAt = date
        snapshot.cards[0].windows[0].pace = .init(
            deltaPercent: date.timeIntervalSince(noon) / 3600, runsOutAt: date.addingTimeInterval(6000))
        return snapshot
    }

    private final class Box<Value>: @unchecked Sendable {
        private let lock = NSLock()
        private var stored: Value
        init(_ value: Value) { stored = value }
        var value: Value { lock.withLock { stored } }
        func set(_ value: Value) { lock.withLock { stored = value } }
        func change<T>(_ body: (inout Value) -> T) -> T { lock.withLock { body(&stored) } }
    }

    private static func pump(_ condition: () -> Bool) -> Bool {
        let deadline = Date(timeIntervalSinceNow: 10)
        while !condition(), Date() < deadline { RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.002)) }
        return condition()
    }

    // MARK: The helper's words

    private static func words(_ expect: Expect) {
        let id = UUID()
        let commands: [SyncCommand] = [
            .write(record: id, writtenIn: []), .write(record: id, writtenIn: [mine, other]), .delete(record: id),
        ]
        expect(commands.allSatisfy { SyncCommand(arguments: $0.arguments) == $0 }, "PHONESYNC the helper reads the command the app gives")
        let bad: [[String]] = [
            [], ["write"], ["delete", "x"], ["read", id.uuidString], ["write", id.uuidString], ["write", id.uuidString, "me@x.org"],
            ["write", id.uuidString, ""], ["delete", id.uuidString, "new"], ["check", id.uuidString, "new"],
        ]
        expect(bad.allSatisfy { SyncCommand(arguments: $0) == nil }, "PHONESYNC and no other: there is none that reads")
        let answers = SyncCode.allCases.map { SyncAnswer($0, account: mine) } + [SyncAnswer(.offline)]
        expect(answers.allSatisfy { SyncAnswer(line: Data($0.line.utf8)) == $0 }, "PHONESYNC the app reads the helper's line")
        let garbage = [
            "", "written", "written -\n", "absent -\n", "written \(mine)", "written \(mine)\nwritten \(mine)\n", "ok \(mine)\n",
            "written \(mine.uppercased())\n", "written me@x.org\n", "written \(mine) more\n", " written \(mine)\n",
        ]
        expect(garbage.allSatisfy { SyncAnswer(line: Data($0.utf8)) == nil }, "PHONESYNC anything else is no answer")
    }

    // MARK: What the helper decides

    /// A private database that does what the checks need. `beforeSave` is what
    /// others do between the helper's look and its save.
    private final class FakeCloud: SnapshotDatabase, @unchecked Sendable {
        struct State {
            var account: Result<String, SyncCode> = .success(mine)
            var hasZone = false
            var keysWereReset = false
            var record: (payload: Data?, version: Int)?
            var deletesNothing = false
            var calls: [String] = []
            var beforeSave: [@Sendable (inout State) -> Void] = []
        }
        let state = Box(State())

        func account() async throws(SyncCode) -> String {
            let account = state.change { state in
                state.calls.append("account")
                return state.account
            }
            return try account.get()
        }
        func read() async throws(SyncCode) -> StoredSnapshot<Int> {
            state.change { state in
                state.calls.append("read")
                guard state.hasZone else { return .noZone(keysWereReset: state.keysWereReset) }
                return state.record.map { .found(payload: $0.payload, $0.version) } ?? .noRecord
            }
        }
        func createZone(replacing: Bool) async throws(SyncCode) {
            state.change { state in
                state.calls.append(replacing ? "new zone" : "zone")
                state.hasZone = true
                state.keysWereReset = false
            }
        }
        func save(_ payload: Data, over version: Int?) async throws(SyncCode) -> SaveResult {
            state.change { state in
                state.calls.append("save")
                if !state.beforeSave.isEmpty { state.beforeSave.removeFirst()(&state) }
                guard state.hasZone else { return .gone }
                if let record = state.record, record.version != version { return .conflict }
                if state.record == nil, version != nil { return .gone }
                state.record = (payload, (version ?? 0) + 1)
                return .saved
            }
        }
        func delete() async throws(SyncCode) {
            state.change { state in
                state.calls.append("delete")
                if !state.deletesNothing { state.record = nil }
            }
        }

        /// As the helper's process does: runs to its end. Blocking.
        func run(_ command: SyncCommand, _ input: Data) -> SyncAnswer {
            let done = DispatchSemaphore(value: 0)
            let answer = Box<SyncAnswer?>(nil)
            Task.detached {
                answer.set(await SnapshotSync(self, now: PhoneSyncSelfTest.start).run(command, input: input))
                done.signal()
            }
            done.wait()
            return answer.value!
        }
    }

    private static func cloud(_ expect: Expect) throws {
        let id = UUID()
        func bytes(_ minutes: Double) throws -> Data { try snapshot(at: start.addingTimeInterval(minutes * 60)).encoded() }
        func ask(_ cloud: FakeCloud, _ input: Data, writtenIn: [String] = []) -> SyncAnswer {
            cloud.state.change { $0.calls = [] }
            return cloud.run(.write(record: id, writtenIn: writtenIn), input)
        }
        func holding(_ payload: Data?) -> FakeCloud {
            let cloud = FakeCloud()
            cloud.state.change { ($0.hasZone, $0.record) = (true, (payload, 5)) }
            return cloud
        }
        func calls(_ cloud: FakeCloud) -> [String] { cloud.state.value.calls }
        func stored(_ cloud: FakeCloud) -> Data? { cloud.state.value.record?.payload }
        let (old, now, written) = (try bytes(-10), try bytes(0), SyncAnswer(.written, account: mine))

        let first = FakeCloud()
        expect(
            ask(first, now) == written && calls(first) == ["account", "read", "zone", "save"] && stored(first) == now,
            "PHONESYNC the first write makes the zone and the record")
        let later = holding(old)
        expect(
            ask(later, now, writtenIn: [mine]) == written && calls(later) == ["account", "read", "save"] && stored(later) == now,
            "PHONESYNC a newer reading replaces an older one")
        let newer = holding(try bytes(4))
        expect(
            ask(newer, now, writtenIn: [mine]) == .init(.older, account: mine) && !calls(newer).contains("save"),
            "PHONESYNC an older reading does not replace a newer one")
        let ahead = holding(try bytes(6))
        expect(ask(ahead, now) == written && stored(ahead) == now, "PHONESYNC a stored time over five minutes ahead does not keep every later one out")
        expect(
            ask(holding(nil), now) == written && ask(holding(Data("{}".utf8)), now) == written,
            "PHONESYNC a record nobody can read is replaced")

        // Somebody else saves between the look and the save.
        func raced(_ payloads: [Data]) -> FakeCloud {
            let cloud = holding(old)
            cloud.state.change { state in
                state.beforeSave = payloads.map { payload in { $0.record = (payload, $0.record!.version + 1) } }
            }
            return cloud
        }
        let lost = raced([try bytes(2)])
        expect(
            ask(lost, now) == .init(.older, account: mine) && calls(lost).filter { $0 == "save" }.count == 1 && stored(lost) != now,
            "PHONESYNC after a conflict the times are compared again, and the newer one stays")
        let won = raced([try bytes(-1)])
        expect(ask(won, now) == written && stored(won) == now, "PHONESYNC after a conflict with an older one it is written")
        let twice = raced([try bytes(-2), try bytes(-1)])
        expect(ask(twice, now) == .init(.later, account: mine), "PHONESYNC a second conflict is left for later")

        // Deleted by the user.
        let noRecord = FakeCloud()
        noRecord.state.change { $0.hasZone = true }
        let noZone = FakeCloud()
        for (name, cloud) in [("record", noRecord), ("zone", noZone)] {
            expect(
                ask(cloud, now, writtenIn: [other, mine]) == .init(.removed, account: mine) && calls(cloud) == ["account", "read"]
                    && stored(cloud) == nil,
                "PHONESYNC a \(name) this Mac wrote and that is gone was deleted by the user: nothing is written or made")
        }
        expect(ask(noZone, now, writtenIn: [other]) == written, "PHONESYNC another iCloud account never had one: that is a first write")
        let during = holding(old)
        during.state.change { state in state.beforeSave = [{ ($0.record, $0.hasZone) = (nil, false) }] }
        expect(
            ask(during, now) == .init(.removed, account: mine) && !calls(during).contains("zone") && stored(during) == nil,
            "PHONESYNC deleted while it was being written: it is not made again")
        let reset = FakeCloud()
        reset.state.change { $0.keysWereReset = true }
        expect(
            ask(reset, now, writtenIn: [mine]) == written && stored(reset) == now && calls(reset).contains("new zone"),
            "PHONESYNC after a key reset the old zone goes and a new one is made")

        // Before iCloud is asked anything.
        for input in [Data(), Data("hello".utf8), Data(repeating: 0x20, count: QuotaSnapshot.Limit.bytes) + now] {
            let cloud = holding(old)
            expect(ask(cloud, input) == .init(.invalid) && calls(cloud).isEmpty, "PHONESYNC \(input.count) bytes that are no snapshot go nowhere")
        }
        let signedOut = FakeCloud()
        signedOut.state.change { $0.account = .failure(.noAccount) }
        expect(ask(signedOut, now) == .init(.noAccount) && calls(signedOut) == ["account"], "PHONESYNC without an account nothing is changed")

        func delete(_ cloud: FakeCloud) -> SyncAnswer {
            cloud.state.change { $0.calls = [] }
            return cloud.run(.delete(record: id), Data())
        }
        let gone = holding(old)
        expect(
            delete(gone) == .init(.absent, account: mine) && calls(gone) == ["account", "delete", "read"]
                && delete(FakeCloud()) == .init(.absent, account: mine), "PHONESYNC a deletion is looked up before it is called one")
        let stays = holding(old)
        stays.state.change { $0.deletesNothing = true }
        expect(delete(stays) == .init(.present, account: mine), "PHONESYNC a record that is still there is not called deleted")
    }

    // MARK: The schedule

    /// The machine with a clock of its own.
    private struct Drive {
        var machine: PhoneSyncMachine
        var now = PhoneSyncSelfTest.noon

        init(isOn: Bool = true) { machine = PhoneSyncMachine(.init(), isOn: isOn, now: now) }

        mutating func next(after seconds: TimeInterval = 0) -> PhoneSyncMachine.Step {
            now += seconds
            return machine.next(now: now)
        }
        /// Reads and offers; true when that started a write.
        mutating func offers(_ used: Double, after seconds: TimeInterval = 0) throws -> Bool {
            guard next(after: seconds) == .gather else { return false }
            return machine.offer(try PhoneSyncSelfTest.snapshot(at: now, used: used), now: now)
        }
        mutating func ends(_ code: SyncCode, _ account: String? = PhoneSyncSelfTest.mine, after seconds: TimeInterval = 1) {
            now += seconds
            machine.ended(.answered(.init(code, account: account)), now: now)
        }
        mutating func loses(after seconds: TimeInterval = 1) {
            now += seconds
            machine.ended(.lost, now: now)
        }
        /// The same Mac five seconds later, after the app was started again.
        func relaunched(isOn: Bool) -> Drive {
            var next = self
            next.now += 5
            next.machine = PhoneSyncMachine(machine.memory, isOn: isOn, now: next.now)
            return next
        }
        static func written() throws -> Drive {
            var drive = Drive()
            _ = try drive.offers(60)
            drive.ends(.written)
            return drive
        }
        /// A second write under way, five minutes after the first.
        static func writing() throws -> Drive {
            var drive = try written()
            _ = try drive.offers(61, after: 300)
            return drive
        }
    }

    private static func sending(_ expect: Expect) throws {
        var off = Drive(isOn: false)
        let before = off.next()
        off.machine.syncNow()
        expect(
            before == .wait(nil) && off.next(after: 86_400) == .wait(nil) && off.machine.phase == .off,
            "PHONESYNC off: nothing is read or started, not even when asked")

        var drive = Drive()
        let first = try drive.offers(60)
        let whileRunning = drive.next(after: 1)
        expect(
            first && whileRunning == .wait(nil) && drive.machine.phase == .starting && drive.machine.memory.isRunning
                && drive.machine.memory.mayExist, "PHONESYNC on: it sends at once, one at a time")
        drive.ends(.written)
        expect(
            drive.machine.phase == .synced(drive.now) && drive.machine.memory.writtenIn == [mine] && !drive.machine.memory.isRunning,
            "PHONESYNC a write that was answered is a sync")
        let early = try drive.offers(61, after: 290)
        let due = try drive.offers(61, after: 10)
        expect(!early && due, "PHONESYNC a change is sent, five minutes after the last write at the earliest")

        var same = try Drive.written()
        let quiet = try [300, 300, 300].map { try same.offers(60, after: $0) }
        expect(quiet == [false, false, true], "PHONESYNC what did not change is sent every fifteen minutes")
        var manual = try Drive.written()
        manual.machine.syncNow()
        let asked = try manual.offers(60, after: 1)
        expect(asked, "PHONESYNC asked for by the user it is sent at once, changed or not")
        let (moment, after) = (try snapshot(at: noon), try snapshot(at: noon.addingTimeInterval(120)))
        let renamed = try snapshot(at: noon, name: "Other")
        expect(
            moment != after && PhoneSyncMachine.content(moment) == PhoneSyncMachine.content(after)
                && PhoneSyncMachine.content(moment) != PhoneSyncMachine.content(renamed),
            "PHONESYNC the time alone is no change, a name is")
        var changed = try Drive.written()
        _ = try changed.offers(60, after: 300)
        changed.machine.inputsChanged()
        let soon = try changed.offers(61, after: 1)
        expect(soon, "PHONESYNC a changed setting does not wait for the next reading")

        var failing = Drive()
        var waits: [PhoneSyncMachine.Step] = []
        for code in [SyncCode.offline, .full, .denied, .later, .misconfigured] {
            _ = try failing.offers(60)
            failing.ends(code)
            waits.append(failing.next())
            if case .wait(let seconds?) = waits.last { failing.now += seconds }
        }
        expect(waits == [300, 600, 1200, 3600, 3600].map { .wait($0) }, "PHONESYNC failures wait 5, 10, 20 and then 60 minutes")
        expect(failing.machine.phase == .failing(.failed, lastSuccess: nil), "PHONESYNC and are shown as what they are")
        _ = try failing.offers(60)
        failing.ends(.offline)
        failing.machine.syncNow()
        let retried = try failing.offers(60)
        expect(retried, "PHONESYNC the user can try again at once")
        failing.ends(.written)
        _ = try failing.offers(61, after: 300)
        failing.ends(.offline)
        expect(failing.next() == .wait(300), "PHONESYNC after a success the waiting starts over")

        var never = Drive()
        _ = try never.offers(60)
        never.ends(.noAccount, nil)
        never.machine.set(isOn: false)
        expect(never.machine.phase == .off && never.next() == .wait(nil), "PHONESYNC what never reached an account leaves nothing to delete")
        var clock = try Drive.written()
        clock.now -= 86_400 * 365
        let back = try clock.offers(61)
        expect(back, "PHONESYNC a clock set back a year does not stop it for a year")
        var empty = Drive()
        _ = empty.next()
        empty.machine.gatherFailed(.noReading)
        expect(
            empty.machine.phase == .failing(.noReading, lastSuccess: nil) && empty.next() == .wait(60) && !empty.machine.memory.mayExist,
            "PHONESYNC without a reading nothing is sent, and it looks again in a minute")
        var gap = try Drive.written()
        _ = gap.next(after: 300)
        gap.machine.gatherFailed(.noReading)
        let unchanged = try gap.offers(60, after: 60)
        expect(
            !unchanged && gap.machine.phase == .synced(noon.addingTimeInterval(1)), "PHONESYNC a reading that came back unchanged is no problem any more")
        var beat = try Drive.written()
        beat.now += 900
        _ = try beat.offers(60)
        beat.ends(.offline)
        let again = try beat.offers(60, after: 300)
        expect(again, "PHONESYNC an unchanged reading that did not arrive is tried again like any other")
    }

    private static func deleting(_ expect: Expect) throws {
        var drive = try Drive.written()
        drive.machine.set(isOn: false)
        let phases = [drive.machine.phase]
        let step = drive.next()
        expect(
            phases == [.deleting] && step == .delete && drive.machine.phase == .deleting,
            "PHONESYNC turned off: the record is deleted at once, and not called deleted before that is known")
        drive.ends(.absent)
        expect(
            drive.machine.phase == .deleted && !drive.machine.memory.mayExist && drive.next(after: 86_400) == .wait(nil),
            "PHONESYNC deleted and looked up: done, and nothing starts again")

        var busy = try Drive.writing()
        busy.machine.set(isOn: false)
        let waiting = busy.next(after: 1)
        busy.ends(.written)
        expect(waiting == .wait(nil) && busy.next() == .delete, "PHONESYNC turned off during a write: it ends by itself, then the record goes")

        var slow = try Drive.written()
        _ = slow.next(after: 300)
        slow.machine.set(isOn: false)
        let meanwhile = slow.next()
        slow.machine.set(isOn: true)
        let crossed = slow.machine.offer(try snapshot(at: slow.now), now: slow.now)
        slow.ends(.absent)
        expect(
            meanwhile == .delete && !crossed && slow.next(after: 300) == .gather,
            "PHONESYNC turned off during a slow reading: the deletion does not wait for it, and one helper runs at a time")

        // The write may still arrive after the first look found nothing.
        var killed = try Drive.writing()
        killed.machine.set(isOn: false)
        killed.loses(after: 30)
        let first = killed.next()
        killed.ends(.absent)
        let phase = killed.machine.phase
        let pause = killed.next()
        let second = killed.next(after: 9)
        killed.ends(.absent)
        expect(
            first == .delete && phase == .deleting && pause == .wait(9) && second == .delete && killed.machine.phase == .deleted,
            "PHONESYNC after a killed write a second look comes ten seconds later, before it is called deleted")
        var calm = try Drive.writing()
        calm.loses(after: 30)
        calm.machine.set(isOn: false)
        _ = calm.next(after: 60)
        calm.ends(.absent)
        expect(calm.machine.phase == .deleted, "PHONESYNC a minute after a killed write one look is enough")

        var again = try Drive.written()
        again.machine.set(isOn: false)
        _ = again.next()
        again.loses()
        expect(again.next() == .wait(10) && again.next(after: 10) == .delete, "PHONESYNC a killed deletion is tried again after ten seconds")
        again.loses()
        expect(again.next() == .wait(600), "PHONESYNC and then waits like any failure")
        var stubborn = try Drive.written()
        stubborn.machine.set(isOn: false)
        _ = stubborn.next()
        stubborn.ends(.present)
        expect(
            stubborn.machine.phase == .deletionWaiting(.failed) && stubborn.machine.memory.mayExist && stubborn.next() == .wait(10),
            "PHONESYNC a record that is still there stays to be deleted")

        var pending = try Drive.written()
        pending.machine.set(isOn: false)
        _ = pending.next()
        pending.ends(.offline, nil)
        var relaunched = pending.relaunched(isOn: false)
        expect(
            pending.machine.phase == .deletionWaiting(.offline) && relaunched.next() == .delete,
            "PHONESYNC an unfinished deletion goes on after a relaunch")
        var orphan = try Drive.writing().relaunched(isOn: false)
        let steps = [orphan.next(), orphan.next(after: 30)]
        orphan.ends(.absent)
        expect(
            steps == [.wait(30), .delete] && orphan.next() == .wait(9) && orphan.next(after: 9) == .delete,
            "PHONESYNC the app quit during a write: the helper left behind may end first, and is looked after twice")

        var moved = try Drive.written()
        moved.machine.set(isOn: false)
        _ = moved.next()
        moved.ends(.absent, other)
        expect(
            moved.machine.phase == .deletionWaiting(.earlierAccount) && moved.machine.memory.heldIn == [mine],
            "PHONESYNC deleted in another account: the record is still in the earlier one, and that is said")
        _ = moved.next(after: 300)
        moved.ends(.absent, mine)
        expect(moved.machine.phase == .deleted, "PHONESYNC back in the earlier account it is deleted there")

        var gone = try Drive.written()
        gone.machine.set(isOn: false)
        var waits: [PhoneSyncMachine.Step] = []
        for _ in 0..<5 {
            guard gone.next() == .delete else { break }
            gone.ends(.absent, other)
            let wait = gone.next()
            waits.append(wait)
            if case .wait(let seconds?) = wait { gone.now += seconds }
        }
        expect(
            waits == [300, 600, 1200, 3600, 3600].map { .wait($0) },
            "PHONESYNC while the data is in an earlier account it is asked for less and less often: \(waits)")

        // It arrived, though iCloud answered with an error.
        for code in [SyncCode.offline, .later, .older] {
            var unsure = Drive()
            _ = try unsure.offers(60)
            unsure.ends(code)
            unsure.machine.set(isOn: false)
            _ = unsure.next()
            unsure.ends(.absent, other)
            expect(
                unsure.machine.phase == .deletionWaiting(.earlierAccount),
                "PHONESYNC a write answered with \(code) is not said to be deleted from another account")
        }
        var older = Drive()
        _ = try older.offers(60)
        older.ends(.older)
        var twice = try Drive.writing()
        twice.machine.set(isOn: false)
        twice.machine.set(isOn: true)
        twice.ends(.written)
        expect(
            older.machine.memory.writtenIn == [mine] && twice.machine.memory.writtenIn == [mine],
            "PHONESYNC wherever a record was seen, its absence is the user's deletion")
        var quick = Drive()
        _ = try quick.offers(60)
        quick.loses()
        quick = quick.relaunched(isOn: true)
        expect(quick.next(after: 60) == .wait(234), "PHONESYNC a relaunch does not shorten the five minutes")

        // The phone deleted everything.
        var removed = try Drive.writing()
        removed.ends(.removed)
        expect(
            !removed.machine.isOn && removed.machine.phase == .removedByUser && removed.next(after: 86_400) == .wait(nil),
            "PHONESYNC deleted by the user elsewhere: sync turns itself off and starts nothing")
        expect(removed.relaunched(isOn: false).machine.phase == .removedByUser, "PHONESYNC and still says why after a relaunch")
        removed.machine.set(isOn: true)
        let anew = try removed.offers(60)
        expect(anew && removed.machine.memory.writtenIn.isEmpty, "PHONESYNC turned on again by the user it starts anew")
        var soon = try Drive.writing()
        soon.ends(.removed)
        soon.machine.set(isOn: true)
        let atOnce = try soon.offers(60, after: 10)
        expect(atOnce, "PHONESYNC and at once, not five minutes after the last write of the time before")
        var renewed = try Drive.writing()
        renewed.machine.set(isOn: false)
        renewed.machine.set(isOn: true)
        renewed.ends(.removed)
        expect(renewed.machine.isOn, "PHONESYNC an answer to an earlier question does not turn off what was turned on since")
    }

    // MARK: Running the helper

    private static func helper(_ expect: Expect) throws {
        let files = FileManager.default
        let app = files.temporaryDirectory.appendingPathComponent("phonesync-\(UUID().uuidString)")
        defer { try? files.removeItem(at: app) }
        let contents = app.appendingPathComponent(PhoneSyncHelper.path)
        let program = contents.appendingPathComponent("MacOS/SyrtisSync")
        try files.createDirectory(at: program.deletingLastPathComponent(), withIntermediateDirectories: true)
        expect(PhoneSyncHelper(app: app) == nil, "PHONESYNC no helper in the app: not supported")
        func script(_ body: String) throws {
            try Data("#!/bin/bash\n\(body)\n".utf8).write(to: program)
            try files.setAttributes([.posixPermissions: 0o755], ofItemAtPath: program.path)
        }
        try script("exit 0")
        expect(PhoneSyncHelper(app: app) == nil, "PHONESYNC no profile: not supported, and not tried")
        try Data().write(to: contents.appendingPathComponent("embedded.provisionprofile"))
        guard var helper = PhoneSyncHelper(app: app) else { return expect(false, "PHONESYNC both are there: supported") }
        helper.deadline = 20

        let input = Data(repeating: 0x41, count: QuotaSnapshot.Limit.bytes)
        let command = SyncCommand.write(record: UUID(), writtenIn: [mine])
        let seen = app.appendingPathComponent("seen").path
        // The names of what it was given, never the values.
        try script(
            """
            [ "$(wc -c)" -eq \(input.count) ] || exit 1
            echo "$@" > '\(seen)'
            compgen -e >> '\(seen)'
            echo "written \(mine)"
            """)
        setenv("SYRTIS_PHONESYNC_TEST", "1", 1)
        let answer = helper.run(command, input: input)
        unsetenv("SYRTIS_PHONESYNC_TEST")
        let lines = ((try? String(contentsOfFile: seen, encoding: .utf8)) ?? "").split(separator: "\n").map(String.init)
        expect(
            answer == .answered(.init(.written, account: mine)) && lines.first == command.arguments.joined(separator: " "),
            "PHONESYNC the helper gets the command and the whole snapshot, and is heard")
        // bash adds three of its own, and the system one.
        let names = Set(lines.dropFirst()).subtracting(["PWD", "SHLVL", "_", "__CF_USER_TEXT_ENCODING"])
        expect(
            names.contains("HOME") && names.isSubset(of: PhoneSyncHelper.inheritedEnvironment),
            "PHONESYNC and of the app's environment only what is allowed: \(names.sorted())")

        let lost: [(String, String)] = [
            ("exits early without reading", "exit 0"), ("fails", "echo \"written \(mine)\"; exit 1"),
            ("is killed", "echo \"written \(mine)\"; kill -9 $$"), ("prints garbage", "cat > /dev/null; echo 'MacBook Pro'"),
            ("prints two lines", "echo \"written \(mine)\"; echo \"written \(mine)\""),
        ]
        for (name, body) in lost {
            try script(body)
            expect(helper.run(command, input: input) == .lost, "PHONESYNC a helper that \(name) has given no answer")
        }
        for (name, body) in [("hangs", "exec sleep 60"), ("ignores being told to stop", "trap '' TERM; while :; do :; done")] {
            try script(body)
            helper.deadline = 0.5
            let began = Date()
            expect(
                helper.run(command, input: input) == .lost && Date().timeIntervalSince(began) < 10, "PHONESYNC a helper that \(name) is ended")
        }
        helper.deadline = 20
        try script("exec yes 'MacBook Pro'")
        let began = Date()
        expect(
            helper.run(command, input: input) == .lost && Date().timeIntervalSince(began) < 15,
            "PHONESYNC a helper that floods is ended before its time is up")
        try files.removeItem(at: program)
        expect(helper.run(command, input: input) == .notStarted, "PHONESYNC a helper that cannot start changed nothing")
    }

    // MARK: All of it

    /// Graphs and computers that count how often they were asked.
    private final class FakeSource: UsageDataSource, @unchecked Sendable {
        struct State {
            var asked: [String] = []
            var peers: [RemotePeer] = []
            var today: UsagePayload
            /// Runs while the graph is being read.
            var during: (@MainActor @Sendable () -> Void)?
            /// Runs once, while the graph is being refreshed.
            var duringRefresh: (@MainActor @Sendable () async -> Void)?
        }
        struct Unused: Error {}
        let state: Box<State>
        let allowsQuotaCachePersistence = false

        init(_ today: UsagePayload) { state = Box(State(today: today)) }

        private func ask(_ what: String) -> State {
            state.change { state in
                state.asked.append(what)
                return state
            }
        }
        func graph(year: String?, priority: TaskPriority) async throws -> UsagePayload {
            let state = ask("graph")
            if let during = state.during { await during() }
            return state.today
        }
        func refreshGraph(year: String?, priority: TaskPriority) async throws -> UsagePayload {
            let state = ask("refreshGraph")
            self.state.change { $0.duringRefresh = nil }
            if let during = state.duringRefresh { await during() }
            return state.today
        }
        func remotePeers() throws -> [RemotePeer] { ask("peers").peers }
        func graphDevices(year: String?, selection: DeviceSelection, mode: DeviceFetchMode) throws -> DeviceAwarePayload<UsagePayload> {
            let who = (selection.local ? ["local"] : []) + selection.peers.map { String($0.prefix(2)) }
            let state = ask("\(who.joined(separator: "+")) \(mode.rawValue)")
            var object = try JSONSerialization.jsonObject(with: JSONEncoder().encode(state.today)) as! [String: Any]
            var rows: [[String: Any]] = selection.local ? [["id": "local", "state": "local"]] : []
            for peer in selection.peers.compactMap({ key in state.peers.first { $0.producerStatic == key } }) {
                let address = "\(peer.host):\(peer.port)"
                rows.append([
                    "id": peer.fingerprint, "label": peer.nodeLabel ?? address, "address": address, "state": "fresh",
                    "lastSuccessAt": Int(PhoneSyncSelfTest.start.timeIntervalSince1970),
                ])
            }
            object["devices"] = rows
            object["duplicateWarning"] = !selection.peers.isEmpty
            object["saturated"] = false
            object["remoteRangeLimited"] = true
            return try Fixtures.decode(DeviceAwarePayload<UsagePayload>.self, object)
        }
        func modelReport(year: String?, priority: TaskPriority) async throws -> ModelReport { throw Unused() }
        func hourlyReport(year: String?, clients: [String]?, priority: TaskPriority) async throws -> HourlyReport { throw Unused() }
        func agentsReport(year: String?, clients: [String]?, priority: TaskPriority) async throws -> AgentsReport { throw Unused() }
        func agentUsage() async throws -> AgentUsagePayload { throw Unused() }
        func usageTrace(windowSecs: Int64) async throws -> [TraceBucket] { throw Unused() }
        func tokensPerMin() async throws -> Double { throw Unused() }
    }

    private struct Launch: Sendable {
        var command: SyncCommand
        var input: Data
    }

    /// A coordinator with everything around it made up. The helper is the real
    /// `SnapshotSync` on a `FakeCloud`, unless `outcome` says how it ends.
    @MainActor
    private final class Stage {
        /// A folder of its own, since a suite by name leaves a file behind for
        /// every run. For this computer alone there are only names: one, then,
        /// and a key for each stage.
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("phonesync-\(UUID().uuidString)")
        let defaults: UserDefaults
        var store: PhoneSyncStore
        let cloud = FakeCloud()
        let source: FakeSource
        let launches = Box<[Launch]>([])
        let outcome = Box<PhoneSyncHelper.Outcome?>(nil)
        var hasHelper = true
        var quotaReads = 0
        var optionReads = 0
        var zone = Fixtures.zone
        let notices = NotificationCenter()
        var isPanelOpen = false
        var now = PhoneSyncSelfTest.start
        var coordinator: PhoneSyncCoordinator!

        /// `cameFromAnotherMac`: the settings are here, what is kept per computer is not.
        init(isOn: Any?, cameFromAnotherMac: Bool = false) throws {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            defaults = UserDefaults(suiteName: folder.appendingPathComponent("settings").path)!
            store = PhoneSyncStore(key: folder.lastPathComponent, domain: "test.phonesync")
            source = FakeSource(try Fixtures.graph([("2026-12-25", [("claude", "claude-opus-5-5", 3.21, 987_654_321)])]))
            defaults.set(isOn, forKey: PhoneSyncSettings.enabledKey)
            defaults.set("Desk", forKey: PhoneSyncSettings.computerNameKey)
            if isOn as? Bool == true, isOn is Bool, !cameFromAnotherMac { _ = store.save(PhoneSyncSaved()) }
        }

        /// The app starts, a second time when called again.
        func launch() throws {
            let payload = try Fixtures.payload([
                Fixtures.agent("claude", [Fixtures.window("session.v1", "Session", used: 60)], plan: "Max 5x")
            ])
            var world = PhoneSyncCoordinator.Surroundings(source: source, isPanelOpen: { [unowned self] in isPanelOpen })
            world.defaults = defaults
            world.store = store
            world.quota = { [unowned self] in
                quotaReads += 1
                return payload
            }
            world.options = { [unowned self] defaults in
                optionReads += 1
                return .init(
                    includesComputers: PhoneSyncSettings.includesComputers(defaults),
                    includesAccounts: PhoneSyncSettings.includesAccounts(defaults),
                    computerName: PhoneSyncSettings.computerName(defaults), mode: .linear, excluded: [], hidden: [])
            }
            world.zone = { [unowned self] in zone }
            world.now = { [unowned self] in now }
            world.notices = notices
            if hasHelper {
                world.helper = { [launches, outcome, cloud] command, input in
                    launches.change { $0.append(Launch(command: command, input: input)) }
                    return outcome.value ?? .answered(cloud.run(command, input))
                }
            }
            coordinator = PhoneSyncCoordinator(world)
            coordinator.start()
        }

        func set(_ value: Bool, _ key: String = PhoneSyncSettings.enabledKey) {
            defaults.set(value, forKey: key)
            coordinator.settingsChanged()
        }
        func later(_ seconds: TimeInterval) {
            now += seconds
            coordinator.start()
        }
        var asked: [String] { source.state.value.asked }
        /// The snapshot in the last write.
        var sent: QuotaSnapshot? { launches.value.last.flatMap { try? QuotaSnapshot.decode($0.input) } }
        func has(_ phase: PhoneSyncMachine.Phase) -> Bool { PhoneSyncSelfTest.pump { coordinator.status == .phase(phase) } }
        /// That many helpers were started, and the last one was heard.
        func ran(_ count: Int) -> Bool {
            PhoneSyncSelfTest.pump { launches.value.count >= count && store.load()?.machine.isRunning == false }
                && launches.value.count == count
        }
        func settle() { RunLoop.current.run(until: Date(timeIntervalSinceNow: 0.1)) }
        func clear() {
            CFPreferencesSetValue(
                store.key as CFString, nil, store.domain as CFString, kCFPreferencesCurrentUser, kCFPreferencesCurrentHost)
            CFPreferencesSynchronize(store.domain as CFString, kCFPreferencesCurrentUser, kCFPreferencesCurrentHost)
            try? FileManager.default.removeItem(at: folder)
        }

        /// What is stored, as it is.
        func stored(_ host: CFString) -> Data? {
            CFPreferencesCopyValue(store.key as CFString, store.domain as CFString, kCFPreferencesCurrentUser, host) as? Data
        }
    }

    private static func coordinator(_ expect: Expect) throws {
        // Everything that is not a yes.
        for (what, value) in [("nothing", nil), ("no", false), ("the text true", "true"), ("the number 1", 1)] as [(String, Any?)] {
            let stage = try Stage(isOn: value)
            defer { stage.clear() }
            try stage.launch()
            stage.coordinator.syncNow()
            NotificationCenter.default.post(name: DevicesModel.peersChanged, object: nil)
            stage.coordinator.settingsChanged()
            stage.later(3600)
            stage.settle()
            expect(
                stage.launches.value.isEmpty && stage.asked.isEmpty && stage.quotaReads == 0 && stage.optionReads == 0
                    && stage.store.load() == nil && stage.coordinator.status == .phase(.off),
                "PHONESYNC consent is \(what): no helper, no reading, nothing stored")
        }
        let forced = try Stage(isOn: false)
        defer { forced.clear() }
        let arguments = forced.defaults.volatileDomain(forName: UserDefaults.argumentDomain)
        forced.defaults.setVolatileDomain(
            arguments.merging([PhoneSyncSettings.enabledKey: true]) { $1 }, forName: UserDefaults.argumentDomain)
        try forced.launch()
        forced.later(3600)
        forced.settle()
        expect(
            forced.launches.value.isEmpty && forced.asked.isEmpty && forced.coordinator.status == .phase(.off),
            "PHONESYNC a yes given on the command line is not the user's")
        forced.defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
        for argument in DiscordPresence.testArguments {
            let sync = PhoneSyncCoordinator.make(
                source: FakeSource(try Fixtures.graph([])), arguments: ["Syrtis", argument], isPanelOpen: { false })
            expect(sync == nil, "PHONESYNC \(argument): there is no sync at all")
        }
        let bare = try Stage(isOn: true, cameFromAnotherMac: true)
        defer { bare.clear() }
        bare.hasHelper = false
        try bare.launch()
        bare.coordinator.syncNow()
        bare.settle()
        expect(
            bare.coordinator.status == .unsupported && bare.asked.isEmpty && bare.store.load() == nil,
            "PHONESYNC a build without the helper says so and reads nothing")
        // A record that could not be remembered is not made.
        let forgetful = try Stage(isOn: false)
        defer { forgetful.clear() }
        forgetful.store = PhoneSyncStore(domain: "/var/empty/none")
        try forgetful.launch()
        forgetful.set(true)
        expect(
            forgetful.has(.failing(.failed, lastSuccess: nil)) && forgetful.launches.value.isEmpty,
            "PHONESYNC when its id cannot be stored, nothing is written that could not be deleted later")

        let moved = try Stage(isOn: true, cameFromAnotherMac: true)
        defer { moved.clear() }
        try moved.launch()
        moved.later(3600)
        moved.settle()
        expect(
            moved.launches.value.isEmpty && moved.asked.isEmpty && !PhoneSyncSettings.enabled(moved.defaults),
            "PHONESYNC a yes given on another Mac does not count here")
        // The button is heard before the pass over the settings.
        moved.defaults.set(true, forKey: PhoneSyncSettings.enabledKey)
        moved.coordinator.syncNow()
        try moved.launch()
        expect(moved.has(.synced(moved.now)), "PHONESYNC a yes given here does, also after a relaunch")

        // Looking comes before the yes.
        let curious = try Stage(isOn: false)
        defer { curious.clear() }
        try curious.launch()
        let looked = Box<Data?>(nil)
        Task { looked.set(await curious.coordinator.preview(name: "Elsewhere", includesAccounts: true, includesComputers: true)) }
        let isShown = pump { looked.value != nil }
        let shown = looked.value.flatMap { try? QuotaSnapshot.decode($0) }
        expect(
            isShown && shown?.source.name == "Elsewhere" && shown?.cards.count == 1 && curious.launches.value.isEmpty
                && curious.store.load() == nil && !curious.asked.contains { $0.contains("refresh") }
                && curious.coordinator.status == .phase(.off),
            "PHONESYNC looking at what would be sent sends, stores and asks nothing: \(curious.asked)")

        let stage = try Stage(isOn: true)
        defer { stage.clear() }
        try stage.launch()
        expect(stage.has(.synced(start)) && stage.launches.value.count == 1, "PHONESYNC on: read, written and answered")
        guard let saved = stage.store.load(), let sent = stage.sent else { return expect(false, "PHONESYNC the first write is kept") }
        expect(
            sent.source.id == saved.record.uuidString && sent.source.name == "Desk" && sent.cards.count == 1
                && sent.usage.tokens == 987_654_321 && sent.usage.devices.count == 1 && stage.asked == ["graph"]
                && stage.launches.value[0].command == .write(record: saved.record, writtenIn: []),
            "PHONESYNC with this Mac's own graph, and without asking for other computers")
        expect(saved.salt.count == 32 && saved.machine.writtenIn == [mine], "PHONESYNC the id, the salt and the account are kept")
        expect(
            stage.stored(kCFPreferencesCurrentHost) != nil && stage.stored(kCFPreferencesAnyHost) == nil,
            "PHONESYNC for this computer alone, not with what moves to a new one")

        stage.zone = TimeZone(identifier: "America/Los_Angeles")!
        stage.coordinator.syncNow()
        expect(
            stage.ran(2) && stage.asked == ["graph", "refreshGraph"] && stage.sent?.usage.timeZone == "America/Los_Angeles",
            "PHONESYNC in a new zone the days are cut again first")
        // 00:03 in Taipei. The graph has no entry for the new day.
        stage.zone = Fixtures.zone
        stage.later(300)
        expect(
            stage.ran(3) && stage.sent?.usage.day == "2026-12-26" && stage.sent?.usage.usd == 0,
            "PHONESYNC after midnight it is read again, and today is the new day")

        // Abroad and back, while only the menu bar read the usage there.
        let travelled = try Stage(isOn: true)
        defer { travelled.clear() }
        try travelled.launch()
        let isSent = travelled.ran(1)
        travelled.notices.post(name: .NSSystemTimeZoneDidChange, object: nil)
        travelled.coordinator.syncNow()
        expect(
            isSent && travelled.ran(2) && travelled.asked == ["graph", "refreshGraph"],
            "PHONESYNC back in the zone of before, the days are cut again too")
        // The user looks at what is sent while the days are being cut again.
        travelled.source.state.change { [coordinator = travelled.coordinator!] in
            $0.duringRefresh = { _ = await coordinator.preview(name: "Desk", includesAccounts: false, includesComputers: false) }
        }
        travelled.notices.post(name: .NSSystemTimeZoneDidChange, object: nil)
        travelled.coordinator.syncNow()
        expect(
            travelled.ran(3) && Array(travelled.asked.dropFirst(2)) == ["refreshGraph", "refreshGraph"],
            "PHONESYNC another reading meanwhile does not take the days of before")

        // The phone deletes everything.
        stage.cloud.state.change { ($0.record, $0.hasZone) = (nil, false) }
        stage.coordinator.syncNow()
        expect(stage.has(.removedByUser), "PHONESYNC everything deleted from the phone: it stops")
        stage.later(86_400)
        stage.coordinator.syncNow()
        stage.settle()
        expect(
            stage.defaults.object(forKey: PhoneSyncSettings.enabledKey) as? Bool == false && stage.launches.value.count == 4
                && stage.cloud.state.value.record == nil && !stage.cloud.state.value.hasZone,
            "PHONESYNC the setting is off then, and nothing comes back")
        stage.set(true)
        expect(stage.ran(5) && stage.cloud.state.value.record != nil, "PHONESYNC until the user turns it on again")

        // Off, and the deletion does not work out before the app quits.
        stage.outcome.set(.answered(.init(.offline)))
        stage.set(false)
        expect(
            stage.has(.deletionWaiting(.offline)) && stage.cloud.state.value.record != nil, "PHONESYNC a deletion that failed is not called done")
        stage.outcome.set(nil)
        let reads = stage.asked.count
        try stage.launch()
        expect(
            stage.has(.deleted) && stage.launches.value.last?.command == .delete(record: saved.record)
                && stage.cloud.state.value.record == nil && stage.asked.count == reads,
            "PHONESYNC after a relaunch it is finished without reading anything")
        let count = stage.launches.value.count
        try stage.launch()
        stage.later(86_400)
        stage.settle()
        expect(
            stage.launches.value.count == count && stage.coordinator.status == .phase(.off), "PHONESYNC and then nothing starts any more")
    }

    private static func linked(_ expect: Expect) throws {
        let stage = try Stage(isOn: true)
        defer { stage.clear() }
        func peer(_ letter: String, _ name: String?, _ state: String = "active") throws -> RemotePeer {
            let fields: [String: Any] = [
                "producerStatic": String(repeating: letter, count: 64), "fingerprint": String(repeating: letter, count: 16),
                "nodeLabel": name as Any? ?? NSNull(), "host": "10.0.0.2", "port": 4000, "createdAt": 1, "expiresAt": 2, "state": state,
            ]
            return try Fixtures.decode(RemotePeer.self, fields)
        }
        let peers = try [peer("d", "Office"), peer("c", nil), peer("e", "Sold", "revoked")]
        stage.source.state.change { $0.peers = peers }
        stage.defaults.set("true", forKey: PhoneSyncSettings.includeComputersKey)
        try stage.launch()
        expect(
            stage.has(.synced(start)) && stage.asked == ["graph"] && stage.sent?.usage.devices.count == 1,
            "PHONESYNC linked computers are not asked for or sent without a yes of their own")

        /// What was asked for the next write.
        func round(_ body: () -> Void) -> [String] {
            stage.source.state.change { $0.asked = [] }
            let count = stage.launches.value.count
            body()
            _ = stage.ran(count + 1)
            stage.settle()
            return stage.asked
        }
        let on = round {
            stage.set(true, PhoneSyncSettings.includeComputersKey)
            stage.later(300)
        }
        let alone = ["local cached", "cc cached", "dd cached"]
        expect(on == ["peers", "local+cc+dd refresh"] + alone, "PHONESYNC with it: all together from the core, then each alone without connecting: \(on)")
        expect(
            stage.sent?.usage.devices.map(\.name) == ["Desk", "", "Office"] && stage.sent?.usage.mayDoubleCount == true,
            "PHONESYNC an unlinked computer is not among them, nor is an address")
        let soon = round { stage.coordinator.syncNow() }
        expect(soon == ["peers", "local+cc+dd cached"] + alone, "PHONESYNC the computers are asked every five minutes at most")
        stage.isPanelOpen = true
        let open = round { stage.later(900) }
        expect(open == ["peers", "local+cc+dd cached"] + alone, "PHONESYNC and not at all while the panel is open")

        // Changed while it was being read.
        _ = round {
            stage.set(false, PhoneSyncSettings.includeComputersKey)
            stage.coordinator.syncNow()
        }
        func during(_ change: @escaping @MainActor @Sendable () -> Void) -> [String] {
            let state = stage.source.state
            state.change {
                $0.during = {
                    state.change { $0.during = nil }
                    change()
                }
            }
            return round { stage.coordinator.syncNow() }
        }
        let defaults = stage.defaults
        let twice = during { defaults.set("Studio", forKey: PhoneSyncSettings.computerNameKey) }
        expect(
            twice == ["graph", "graph"] && stage.sent?.source.name == "Studio",
            "PHONESYNC changed while it was read: that reading is not sent, a new one is")
        let unlinked = during { NotificationCenter.default.post(name: DevicesModel.peersChanged, object: nil) }
        expect(unlinked == ["graph", "graph"], "PHONESYNC the same when a computer was unlinked meanwhile")
        let count = stage.launches.value.count
        let off = during { defaults.set(false, forKey: PhoneSyncSettings.enabledKey) }
        expect(
            off == ["graph"] && stage.has(.deleted)
                && stage.launches.value.dropFirst(count).map(\.command) == [.delete(record: stage.store.load()!.record)],
            "PHONESYNC turned off while it was read: nothing is sent, and the record goes")
    }

    /// What was sent must be found nowhere else.
    private static func privacy(_ expect: Expect) throws {
        let stage = try Stage(isOn: true)
        defer { stage.clear() }
        try stage.launch()
        _ = stage.has(.synced(start))
        let input = stage.launches.value[0].input
        let bytes = String(decoding: input, as: UTF8.self)
        let telling = ["Desk", "Max 5x", "claude-opus-5-5", "3.21", "987654321", "2026-12-25", "Taipei", "session"]
        let sent = telling.filter { bytes.contains($0) }
        stage.outcome.set(.lost)
        stage.coordinator.syncNow()
        _ = stage.has(.failing(.failed, lastSuccess: start))
        let text = String(decoding: stage.stored(kCFPreferencesCurrentHost) ?? Data(), as: UTF8.self)
        let leaks = (telling + Fixtures.secrets).filter { text.contains($0) }
        expect(sent == telling && !text.isEmpty && leaks.isEmpty, "PHONESYNC what is stored holds nothing of what was sent: \(leaks)")
        let arguments = stage.launches.value.flatMap(\.command.arguments).joined(separator: " ")
        expect(!(telling + Fixtures.secrets).contains { arguments.contains($0) }, "PHONESYNC nor does the helper's command line")
        expect(SyncAnswer(line: input + Data("\n".utf8)) == nil, "PHONESYNC nor would a line that repeats it be taken for an answer")
    }
}
