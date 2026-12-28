import Foundation
import Testing

@testable import MobileCore

private let now = Date(timeIntervalSince1970: 1_798_183_200)
private func at(_ minutes: Double) -> Date { now.addingTimeInterval(minutes * 60) }

private func value(_ id: String, _ minutes: Double, called: String? = nil) -> QuotaSnapshot {
    var value = DemoData.snapshot(now: now, zone: TimeZone(identifier: "Asia/Taipei")!)
    value.source = .init(id: id, name: called ?? "Mac \(id.prefix(8))")
    value.generatedAt = at(minutes)
    // One login has another id on each Mac.
    for index in value.cards.indices { value.cards[index].id += "-\(id.prefix(8))" }
    return value
}

private func record(
    _ id: String, _ minutes: Double, name: String? = nil, called: String? = nil
) throws -> SnapshotRecord {
    SnapshotRecord(name: name ?? "record-\(id)", payload: try value(id, minutes, called: called).encoded())
}

private func newer(_ name: String) -> SnapshotRecord {
    SnapshotRecord(name: name, payload: Data(#"{"schema":2,"cards":"moved"}"#.utf8))
}

private func broken(_ name: String) -> SnapshotRecord {
    SnapshotRecord(name: name, payload: Data(#"{"schema":1,"source":{"id":"#.utf8))
}

/// A cache in a directory of its own, removed at the end even when a test made
/// a file in it undeletable.
private final class Fixture {
    let directory = FileManager.default.temporaryDirectory.appending(path: "syrtis-cache-\(UUID())")
    lazy var cache = other()
    var index: URL { directory.appending(path: "state.json") }

    /// What the widget process would have: the same files and no shared memory.
    func other() -> SnapshotCache { SnapshotCache(directory: directory) }

    func files() -> [URL] {
        (try? FileManager.default.contentsOfDirectory(
            at: directory.appending(path: "macs"), includingPropertiesForKeys: nil)) ?? []
    }

    func lock(_ url: URL, _ isLocked: Bool = true) {
        #expect(chflags(url.path, isLocked ? UInt32(UF_IMMUTABLE) : 0) == 0)
    }

    func allBytes() -> Data {
        (files() + [index]).reduce(into: Data()) { $0 += (try? Data(contentsOf: $1)) ?? Data() }
    }

    @discardableResult func found(
        _ records: [SnapshotRecord], _ account: String = "A", began: Double = 0, now date: Date = now
    ) -> CacheSummary {
        cache.apply(.found(account: account, records: records), begunAt: at(began), now: date)
    }

    deinit {
        for url in files() + [index, directory.appending(path: "macs")] { chflags(url.path, 0) }
        try? FileManager.default.removeItem(at: directory)
    }
}

private func isCleared(_ summary: CacheSummary) -> Bool {
    summary.notices.contains { if case .cleared = $0 { true } else { false } }
}
private func isReplaced(_ summary: CacheSummary) -> Bool {
    summary.notices.contains { if case .replaced = $0 { true } else { false } }
}
extension SnapshotCache {
    fileprivate func acknowledgeAll() { summary().notices.forEach { _ = acknowledge($0) } }
}

@Suite struct ShownMac {
    @Test func nothingYet() {
        let fixture = Fixture()
        #expect(fixture.cache.summary().state == .nothing)
        #expect(fixture.cache.summary().macs.isEmpty)
    }

    @Test func firstSyncPicksTheNewestReading() throws {
        let fixture = Fixture()
        let summary = fixture.found([try record("a", -9), try record("b", -2), try record("c", -5)])
        #expect(summary.state == .showing)
        #expect(summary.shown == value("b", -2))
        #expect(summary.macs.map(\.id) == ["a", "b", "c"])
        #expect(summary.macs.map(\.writtenAt) == [at(-9), at(-2), at(-5)])
        #expect(!isReplaced(summary))
        #expect(fixture.other().summary() == summary)
    }

    @Test func aClockThatIsAheadDoesNotWinTheFirstPick() throws {
        #expect(Fixture().found([try record("a", 600), try record("b", -2)]).shown?.source.id == "b")
    }

    @Test func staysWhileTwoMacsTakeTurns() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0), try record("b", -1)])
        for turn in 1...6 {
            let minute = Double(turn)
            let pair = turn.isMultiple(of: 2) ? (minute, minute - 1) : (minute - 1, minute)
            let summary = fixture.found(
                [try record("b", pair.1), try record("a", pair.0)], began: minute, now: at(minute))
            #expect(summary.shown == value("a", pair.0))
            #expect(summary.macs.map(\.id) == ["a", "b"])
            #expect(!isReplaced(summary))
        }
    }

    @Test func theUsersChoiceStaysAndIsShared() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0), try record("b", -1)])
        #expect(fixture.cache.show("b").shown?.source.id == "b")
        #expect(fixture.other().summary().shown?.source.id == "b")
        let summary = fixture.found([try record("a", 5), try record("b", -1)], began: 5, now: at(5))
        #expect(summary.shown?.source.id == "b")
        #expect(fixture.cache.show("nobody").shown?.source.id == "b")
    }

    @Test func aDeletedMacGivesWayToTheNewestOther() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0), try record("b", -5), try record("c", -3)])
        fixture.cache.acknowledgeAll()
        // The widget finds out; the app has to hear of it.
        let summary = fixture.other().apply(
            .found(account: "A", records: [try record("b", -5), try record("c", -3)]), begunAt: at(1), now: at(1))
        #expect(summary.shown?.source.id == "c")
        #expect(isReplaced(summary) && !isCleared(summary))
        #expect(fixture.files().count == 2)

        let seen = fixture.cache.summary()
        #expect(seen.notices == summary.notices)
        #expect(fixture.cache.acknowledge(try #require(seen.notices.first)).notices.isEmpty)
        #expect(fixture.other().summary().notices.isEmpty)
    }

    @Test func anotherMacBeingDeletedIsNotNews() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0), try record("b", -5)])
        let summary = fixture.found([try record("a", 0)], began: 1)
        #expect(summary.shown?.source.id == "a" && !isReplaced(summary))
        #expect(summary.macs.map(\.id) == ["a"])
    }
}

/// A Mac sends its model for a name, so two are easily called the same.
@Suite struct MacsOfOneName {
    private func names(_ summary: CacheSummary) -> [String: String] {
        Dictionary(uniqueKeysWithValues: summary.macs.map { ($0.id, $0.name) })
    }

    @Test func theSecondStaysTheSecond() throws {
        let expected = ["a": "MacBook Pro", "b": "MacBook Pro 2"]
        let fixture = Fixture()
        // The one that was here first, and is shown, has the later id.
        #expect(names(fixture.found([try record("b", 0, called: "MacBook Pro")])) == ["b": "MacBook Pro"])
        for turn in 1...4 {
            let minute = Double(turn)
            let first = try record("a", turn.isMultiple(of: 2) ? minute : minute - 1, called: "MacBook Pro")
            let second = try record("b", turn.isMultiple(of: 2) ? minute - 1 : minute, called: "MacBook Pro")
            let records = turn < 3 ? [first, second] : [second, first]
            let summary = fixture.found(records, began: minute, now: at(minute))
            #expect(names(summary) == expected && summary.shown?.source.id == "b")
            #expect(names(fixture.other().summary()) == expected)
        }
        // The Watch, which saw them in another order.
        #expect(names(Fixture().found([try record("a", 0, called: "MacBook Pro"), try record("b", 0, called: "MacBook Pro")])) == expected)
    }

    @Test func everyPlaceSaysTheSame() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0, called: "MacBook Pro"), try record("b", -1, called: "MacBook Pro")])
        let summary = fixture.cache.show("b")
        let shown = try #require(summary.shown)
        let card = try #require(shown.cards.first)
        #expect(HomeModel(shown, now: now).sourceName == "MacBook Pro 2")
        #expect(DetailModel(shown, cardID: card.id, now: now)?.sourceName == "MacBook Pro 2")
        let devices = DevicesModel(shown, now: now)
        #expect(devices.sourceName == "MacBook Pro 2")
        #expect(devices.devices.first(where: \.isSource)?.name == "MacBook Pro 2")
        #expect(Set(WidgetOptions(summary.snapshots, defaults: nil).computers.map(\.name)) == ["MacBook Pro", "MacBook Pro 2"])

        var notice = summary
        notice.shown?.cards = []
        notice.notices = [.replaced(UUID())]
        #expect(PageNotice(notice) == .replaced(source: "MacBook Pro 2"))
        notice.state = .needsUpdate
        #expect(PageNotice(notice) == .needsUpdate(source: "MacBook Pro 2"))
    }

    @Test func aTypedNumberIsNotGivenTwice() throws {
        let called = ["a": "MacBook Pro", "b": "MacBook Pro", "c": "MacBook Pro 2", "d": "MacBook Pro"]
        let summary = Fixture().found(try called.map { try record($0.key, 0, called: $0.value) })
        #expect(names(summary) == ["a": "MacBook Pro", "b": "MacBook Pro 3", "c": "MacBook Pro 2", "d": "MacBook Pro 4"])
    }

    @Test func thoseWithoutANameAreToldApart() throws {
        let called = ["a": "", "b": "", "c": "Mac"]
        let summary = Fixture().found(try called.map { try record($0.key, 0, called: $0.value) })
        #expect(names(summary) == ["a": "Mac", "b": "Mac 2", "c": "Mac 3"])
        #expect(names(Fixture().found([try record("a", 0, called: "")])) == ["a": ""])
    }

    /// The menu had numbered an unnamed one by its place, which may be the
    /// number that another Mac was given.
    @Test func theMenuOfAWidgetNumbersNothingItself() throws {
        func menu(_ called: [String: String]) throws -> [String] {
            let summary = Fixture().found(try called.map { try record($0.key, 0, called: $0.value) })
            return WidgetOptions(summary.snapshots, defaults: nil).computers.map(\.name).sorted()
        }
        #expect(try menu(["a": "", "b": "Studio"]) == ["Mac", "Studio"])
        #expect(try menu(["a": "", "b": "Computer", "c": "Computer"]) == ["Computer", "Computer 2", "Mac"])
    }

    @Test func theNumberGoesWithTheOtherMacAndAWidgetStays() throws {
        let fixture = Fixture()
        let two = fixture.found([try record("a", 0, called: "MacBook Pro"), try record("b", -1, called: "MacBook Pro")])
        let login = try #require(two.snapshots.first { $0.source.id == "b" }?.cards.first).id
        func source(_ summary: CacheSummary) throws -> QuotaSnapshot.Source {
            WidgetSource(.login(login), shown: try #require(summary.shown), snapshots: summary.snapshots).everything.source
        }
        // Set to the one that the app does not show.
        #expect(two.shown?.source.id == "a")
        #expect(try source(two) == .init(id: "b", name: "MacBook Pro 2"))
        let one = fixture.found([try record("b", 1, called: "MacBook Pro")], began: 1, now: at(1))
        #expect(names(one) == ["b": "MacBook Pro"])
        #expect(try source(one) == .init(id: "b", name: "MacBook Pro"))
        #expect(one.shown == value("b", 1, called: "MacBook Pro"))
    }
}

@Suite struct Clearing {
    static let definite: [FetchResult] = [.noAccount, .empty(account: "A"), .found(account: "A", records: [])]

    @Test(arguments: definite) func removesEverythingHeld(_ result: FetchResult) throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0), try record("b", -1)])
        _ = fixture.cache.show("b")
        fixture.cache.acknowledgeAll()
        let summary = fixture.cache.apply(result, begunAt: at(1), now: at(1))
        #expect(summary.state == (result == .noAccount ? .noAccount : .nothing))
        #expect(summary.shown == nil && summary.macs.isEmpty && isCleared(summary))
        #expect(fixture.other().summary() == summary)
        #expect(fixture.files().isEmpty)
        #expect(fixture.allBytes().range(of: Data("Mac".utf8)) == nil)
        // The choice went too: the newest is picked again.
        #expect(fixture.found([try record("a", 0), try record("b", -1)], began: 2).shown?.source.id == "a")
    }

    @Test func anotherAccountRemovesTheFirstOnes() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        fixture.cache.acknowledgeAll()
        // The same id on purpose: the account alone has to tell them apart.
        let summary = fixture.found([try record("a", -9)], "B", began: 1)
        #expect(summary.shown == value("a", -9))
        #expect(isCleared(summary) && !isReplaced(summary))
        #expect(fixture.other().summary() == summary)
        #expect(fixture.files().count == 1)
    }

    @Test func aFailureThatKnowsOfAnotherAccountClearsToo() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        fixture.cache.acknowledgeAll()
        let summary = fixture.cache.apply(.failed(account: "B"), begunAt: at(1), now: at(1))
        #expect(summary.state == .failed && summary.shown == nil && summary.macs.isEmpty && isCleared(summary))
        #expect(fixture.other().summary() == summary)
        #expect(fixture.files().isEmpty)
    }

    /// A failed fetch knew the account at minute 3. What began before it may
    /// still bring that account's records, but not say that nobody is signed in.
    @Test(arguments: [true, false]) func startingOverForTheSameAccountKeepsItKnown(_ isIndexLost: Bool) throws {
        let fixture = Fixture()
        if isIndexLost {
            fixture.found([try record("b", -5)], "B")
            try Data("{".utf8).write(to: fixture.index)
        } else {
            fixture.found([try record("a", -5)])
        }
        func apply(_ result: FetchResult, _ began: Double) -> CacheSummary {
            fixture.cache.apply(result, begunAt: at(began), now: at(4))
        }
        _ = apply(.failed(account: "B"), 3)
        #expect(apply(.found(account: "B", records: [try record("b", -4)]), 1).macs.map(\.id) == ["b"])
        // The last Mac is gone, which starts over too.
        if !isIndexLost { #expect(apply(.empty(account: "B"), 1.5).macs.isEmpty) }
        let late = apply(.noAccount, 2)
        #expect(late.state != .noAccount && late.macs.map(\.id) == (isIndexLost ? ["b"] : []))
        #expect(apply(.found(account: "A", records: [try record("a", -4)]), 2.5).macs.allSatisfy { $0.id != "a" })
        // A sign-out that began later counts.
        #expect(apply(.noAccount, 3.5).state == .noAccount)
    }

    @Test func aConfirmationYetToComeIsDroppedWhenStartingOver() throws {
        let fixture = Fixture()
        fixture.found([try record("b", -5)], "B")
        try Data("{".utf8).write(to: fixture.index)
        _ = fixture.cache.apply(.failed(account: "B"), begunAt: at(3), now: at(4))
        // The clock was set back before the records were found again.
        #expect(fixture.found([try record("b", -4)], "B", began: -1, now: at(0)).macs.map(\.id) == ["b"])
        #expect(fixture.cache.apply(.noAccount, begunAt: at(2), now: at(4)).state == .noAccount)
    }

    @Test func aFileThatCannotBeDeletedIsNeverReturned() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        let left = try #require(fixture.files().first)
        fixture.lock(left)
        for (minute, result) in [
            FetchResult.found(account: "B", records: [try record("b", -9)]), .noAccount,
            // Back to the first account, in which that Mac no longer exists.
            .found(account: "A", records: [try record("c", -9)]), .empty(account: "A"),
        ].enumerated() {
            let began = at(Double(minute + 1))
            let summary = fixture.cache.apply(result, begunAt: began, now: began)
            #expect(!summary.macs.contains { $0.id == "a" })
            #expect(fixture.other().summary() == summary)
            #expect(FileManager.default.fileExists(atPath: left.path))
        }
        // Not even when the index is lost and files have to be matched again.
        try Data("{".utf8).write(to: fixture.index)
        let rebuilt = fixture.found([try record("b", -9), broken("record-a")], "B", began: 9, now: at(9))
        #expect(rebuilt.macs.map(\.id) == ["b"])
        fixture.lock(left, false)
        fixture.found([try record("b", -9)], "B", began: 10, now: at(10))
        #expect(!FileManager.default.fileExists(atPath: left.path))
    }

    @Test func anIndexThatCannotBeReplacedIsNotBelievedAnyMore() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        fixture.lock(fixture.index)
        let switched = fixture.found([try record("b", -9)], "B", began: 2, now: at(2))
        #expect(switched.macs.map(\.id) == ["b"] && !switched.isSaved)
        #expect(fixture.cache.summary().macs.isEmpty)
        #expect(fixture.cache.show("a").macs.isEmpty)
        #expect(fixture.cache.apply(.failed(), begunAt: at(3), now: at(3)).macs.isEmpty)
        // A fetch from before the switch cannot bring the first account back.
        #expect(fixture.found([try record("a", 0)], "A", began: 1, now: at(3)).macs.isEmpty)
        fixture.lock(fixture.index, false)
        #expect(fixture.cache.summary().macs.isEmpty)
        #expect(fixture.found([try record("b", -9)], "B", began: 4, now: at(4)).isSaved)
        #expect(fixture.other().summary().macs.map(\.id) == ["b"])
        #expect(fixture.cache.summary().macs.map(\.id) == ["b"])
    }

    @Test func removingStillWorksWhereNothingCanBeWritten() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        // Every write goes through this name first.
        let incoming = fixture.directory.appending(path: "macs/incoming")
        try FileManager.default.createDirectory(at: incoming, withIntermediateDirectories: false)
        fixture.lock(incoming)
        #expect(!fixture.cache.apply(.noAccount, begunAt: at(1), now: at(1)).isSaved)
        #expect(fixture.other().summary().macs.isEmpty)
        #expect(fixture.files().count == 1)
        fixture.lock(incoming, false)
    }

    @Test func signedOutIsReportedOnce() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        _ = fixture.cache.apply(.noAccount, begunAt: at(1), now: at(1))
        fixture.cache.acknowledgeAll()
        let summary = fixture.cache.apply(.noAccount, begunAt: at(2), now: at(2))
        #expect(summary.state == .noAccount && summary.notices.isEmpty)
    }
}

@Suite struct KeepingWhatIsHeld {
    @Test func aFailureKeepsEverything() throws {
        let fixture = Fixture()
        let before = fixture.found([try record("a", 0), try record("b", -1)])
        for result in [FetchResult.failed(), .failed(account: "A")] {
            let summary = fixture.cache.apply(result, begunAt: at(1), now: at(1))
            #expect(summary.state == .failed)
            #expect(summary.shown == before.shown && summary.macs == before.macs)
            #expect(fixture.other().summary() == summary)
        }
        #expect(fixture.found([try record("a", 0), try record("b", -1)], began: 2).state == .showing)
    }

    @Test func aFailureWithNothingHeld() {
        let fixture = Fixture()
        #expect(fixture.cache.apply(.failed(), begunAt: now, now: now).state == .failed)
        #expect(fixture.other().summary().state == .failed)
    }

    @Test func aNewerSchemaKeepsThePreviousSnapshot() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0), try record("b", -1)])
        let summary = fixture.found([newer("record-a"), try record("b", 1)], began: 1, now: at(1))
        #expect(summary.state == .needsUpdate)
        #expect(summary.shown == value("a", 0))
        #expect(summary.problems == [.init(macID: "a", reason: .newerSchema(2))])
        #expect(!isReplaced(summary))
        #expect(fixture.other().summary() == summary)
        // A failure afterwards does not make the update less needed.
        #expect(fixture.cache.apply(.failed(), begunAt: at(2), now: at(2)).state == .needsUpdate)
        #expect(fixture.found([try record("a", 3), try record("b", 1)], began: 3, now: at(3)).problems.isEmpty)
    }

    @Test func aNewerSchemaOfAnotherMacDoesNotTakeOverTheScreen() throws {
        let fixture = Fixture()
        let summary = fixture.found([try record("a", 0), newer("unknown")])
        #expect(summary.state == .showing)
        #expect(summary.problems == [.init(macID: nil, reason: .newerSchema(2))])
    }

    @Test func aNewerSchemaWithNothingHeld() {
        let summary = Fixture().found([newer("unknown")])
        #expect(summary.state == .needsUpdate && summary.shown == nil && summary.macs.isEmpty)
    }

    @Test func updatingTheAppSettlesIt() {
        var state = CacheState()
        state.problems = [.init(macID: nil, reason: .newerSchema(QuotaSnapshot.currentSchema))]
        #expect(state.summary.state == .nothing && state.summary.problems.isEmpty)
    }

    @Test func aBrokenRecordKeepsThePreviousSnapshot() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        for payload in [broken("").payload, Data(), Data(count: QuotaSnapshot.Limit.bytes + 1)] {
            let summary = fixture.found([.init(name: "record-a", payload: payload)], began: 1)
            #expect(summary.state == .showing && summary.shown == value("a", 0))
            #expect(summary.problems == [.init(macID: "a", reason: .unreadable)])
        }
    }

    @Test func aBrokenRecordOfAnotherNameDoesNotKeepADeletedMac() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        fixture.cache.acknowledgeAll()
        let summary = fixture.found([broken("other")], began: 1)
        #expect(summary.macs.isEmpty && summary.shown == nil && isCleared(summary))
        #expect(summary.problems == [.init(macID: nil, reason: .unreadable)])
        #expect(fixture.files().isEmpty)
    }
}

@Suite struct Order {
    @Test func aFetchThatBeganEarlierChangesNothing() throws {
        let fixture = Fixture()
        let before = fixture.found([try record("a", 0), try record("b", 0)], began: 5, now: at(6))
        for late in [
            FetchResult.found(account: "A", records: [try record("a", 9)]), .empty(account: "A"), .noAccount,
            .found(account: "B", records: [try record("b", 9)]), .failed(), .failed(account: "B"),
        ] {
            #expect(fixture.other().apply(late, begunAt: at(4), now: at(6)) == before)
            #expect(fixture.cache.summary() == before)
        }
    }

    @Test func theOldAccountCannotComeBackLate() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        _ = fixture.cache.apply(.failed(account: "B"), begunAt: at(2), now: at(2))
        let late = fixture.other().apply(
            .found(account: "A", records: [try record("a", 1)]), begunAt: at(1), now: at(3))
        #expect(late.shown == nil && late.macs.isEmpty)
        // One of the new account, which began before the one that failed, counts.
        #expect(fixture.found([try record("b", 1)], "B", began: 1, now: at(3)).shown == value("b", 1))
    }

    @Test func aLaterFailureStillSaysWhoseAccountItIs() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        // The one that began at 2 found the account of before, and then failed.
        _ = fixture.cache.apply(.failed(account: "A"), begunAt: at(2), now: at(2))
        for late in [FetchResult.found(account: "B", records: [try record("b", 9)]), .empty(account: "B"), .failed(account: "B"), .noAccount] {
            #expect(fixture.other().apply(late, begunAt: at(1), now: at(3)).shown == value("a", 0))
        }
        // One that began after the change counts, whether it failed or not.
        let changed = Fixture()
        changed.found([try record("a", 0)])
        _ = changed.cache.apply(.failed(account: "A"), begunAt: at(2), now: at(2))
        #expect(changed.cache.apply(.failed(account: "B"), begunAt: at(3), now: at(3)).macs.isEmpty)
        #expect(changed.found([try record("b", 4)], "B", began: 4, now: at(4)).shown == value("b", 4))
        // An earlier answer of the same account is still worth having.
        #expect(fixture.found([try record("a", 1)], began: 1, now: at(3)).shown == value("a", 1))
        #expect(fixture.found([try record("b", 4)], "B", began: 4, now: at(4)).shown == value("b", 4))
    }

    @Test func anOlderReadingDoesNotReplaceANewerOne() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        #expect(fixture.found([try record("a", -3)], began: 1).shown == value("a", 0))
        #expect(fixture.other().summary().shown == value("a", 0))
    }

    @Test func aMacWhoseClockWasAheadIsNotStuck() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 600)])
        #expect(fixture.found([try record("a", 1)], began: 1, now: at(1)).shown == value("a", 1))
    }

    @Test func aPhoneWhoseClockWasAheadIsNotStuck() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)], began: 600, now: at(600))
        #expect(fixture.found([try record("a", 1)], began: 1, now: at(1)).shown == value("a", 1))
    }
}

@Suite struct Files {
    static let ids = [
        "../x", "../../state.json", "/etc/passwd", ".", "..", "a/b", "nul", String(repeating: "é", count: 64),
    ]

    @Test func idsAreNeverFileNames() throws {
        let fixture = Fixture()
        let summary = fixture.found(try Self.ids.map { try record($0, 0) })
        #expect(summary.problems.isEmpty)
        #expect(Set(fixture.other().summary().macs.map(\.id)) == Set(Self.ids))
        for id in Self.ids { #expect(fixture.cache.show(id).shown?.source.id == id) }
        #expect(fixture.files().count == Self.ids.count)
        for url in fixture.files() {
            #expect(url.lastPathComponent.wholeMatch(of: /[0-9a-f]{64}/) != nil)
        }
        #expect(try Set(FileManager.default.contentsOfDirectory(atPath: fixture.directory.path))
            == ["lock", "macs", "state.json"])
    }

    /// Stored under a clock that was ahead, its time never ends up behind the
    /// fetch that proved it to be another account's.
    @Test func anotherAccountIsNotTrustedForATimeYetToCome() throws {
        let fixture = Fixture()
        let present = Date.now
        fixture.found([try record("a", 0)], began: present.timeIntervalSince(now) / 60 + 500, now: present + 30_000)
        #expect(chmod(fixture.index.path, 0) == 0)
        _ = fixture.cache.apply(.found(account: "B", records: [try record("b", 0)]), begunAt: present, now: present)
        #expect(chmod(fixture.index.path, 0o600) == 0)
        #expect(fixture.cache.summary().shown == nil && fixture.cache.summary().macs.isEmpty)
        #expect(fixture.cache.apply(.failed(), begunAt: present + 1, now: present + 1).shown == nil)
    }

    @Test func anIndexThatCannotBeReplacedKeepsItsSnapshots() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 1), try record("b", 0)])
        #expect(fixture.cache.summary().shown?.source.id == "a")
        fixture.lock(fixture.index)
        let answer = fixture.found([try record("b", 0)], began: 1)
        #expect(answer.shown?.source.id == "b" && !answer.isSaved)
        #expect(fixture.other().summary().shown?.source.id == "a")
    }

    @Test func onlySoManyMacsAreHeld() throws {
        let fixture = Fixture()
        fixture.found([try record("old", -9)])
        let crowd = try (0..<40).map { try record("m\($0)", Double($0) / 10) }
        let summary = fixture.found(crowd + [try record("old", -9)], began: 1)
        #expect(summary.macs.count == 16 && fixture.files().count == 16)
        #expect(summary.shown?.source.id == "old" && summary.macs.contains { $0.id == "m39" })
        #expect(fixture.other().summary() == summary)
    }

    @Test func anIdThatIsTooLongIsRefused() throws {
        let long = String(repeating: "x", count: QuotaSnapshot.Limit.id + 1)
        var object = try #require(
            try JSONSerialization.jsonObject(with: value("a", 0).encoded()) as? [String: Any])
        object["source"] = ["id": long, "name": "Mac"]
        let payload = try JSONSerialization.data(withJSONObject: object)
        let summary = Fixture().found([.init(name: "r", payload: payload)])
        #expect(summary.macs.isEmpty && summary.problems == [.init(macID: nil, reason: .unreadable)])
    }

    @Test func aDamagedSnapshotCostsOnlyItself() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        let file = try #require(fixture.files().first)
        fixture.found([try record("a", 0), try record("b", -1)], began: 1)
        let whole = try Data(contentsOf: file)
        for damage in [Data(), whole.prefix(whole.count / 2), Data("[]".utf8)] {
            try damage.write(to: file)
            let summary = fixture.cache.summary()
            // Still the chosen one: a bad file does not mean its Mac is gone.
            #expect(summary.shown == nil && summary.state != .showing && summary.macs.map(\.id) == ["a", "b"])
            #expect(fixture.cache.apply(.failed(), begunAt: at(2), now: at(2)).macs.count == 2)
            #expect(fixture.cache.show("b").shown == value("b", -1))
            _ = fixture.cache.show("a")
        }
        try FileManager.default.removeItem(at: file)
        #expect(fixture.cache.summary().macs.count == 2)
        #expect(fixture.found([try record("a", 0), try record("b", -1)], began: 3).shown == value("a", 0))
        #expect(fixture.other().summary().shown == value("a", 0))
    }

    @Test(arguments: [true, false]) func aLostIndexRemovesNoSnapshot(_ isDamaged: Bool) throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0), try record("b", -1)])
        if isDamaged {
            try Data(contentsOf: fixture.index).prefix(40).write(to: fixture.index)
        } else {
            try FileManager.default.removeItem(at: fixture.index)
        }
        // Whose they are is not certain until a fetch says so.
        #expect(fixture.cache.summary().shown == nil)
        #expect(fixture.cache.apply(.failed(), begunAt: at(1), now: at(1)).shown == nil)
        #expect(fixture.files().count == 2)
        let summary = fixture.found([broken("record-a")], began: 2)
        #expect(summary.shown == value("a", 0) && summary.macs.map(\.id) == ["a"])
        #expect(fixture.files().count == 1)
    }

    @Test func anInterruptedWriteChangesNothing() throws {
        let fixture = Fixture()
        let before = fixture.found([try record("a", 0)])
        let incoming = fixture.directory.appending(path: "macs/incoming")
        try Data("{\"account\":\"A\",\"pay".utf8).write(to: incoming)
        #expect(fixture.other().summary() == before)
        fixture.found([try record("a", 0)], began: 1)
        #expect(!FileManager.default.fileExists(atPath: incoming.path))
    }

    @Test func aKnownMacWithoutItsFileIsWaitedFor() throws {
        let fixture = Fixture()
        #expect(fixture.cache.summary().isUntouched && !fixture.cache.summary().hasRecords)
        fixture.found([try record("a", 0)])
        for url in fixture.files() { try FileManager.default.removeItem(at: url) }
        let summary = fixture.other().summary()
        #expect(summary.state == .nothing && summary.shown == nil && !summary.isUntouched && summary.hasRecords)
    }

    @Test func aWholeEntryLeftBehindIsNotASnapshot() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        let stored = try #require(fixture.files().first)
        try FileManager.default.moveItem(at: stored, to: stored.deletingLastPathComponent().appending(path: "incoming"))
        try FileManager.default.removeItem(at: fixture.index)
        // It cannot be read, so only what is held could be shown.
        #expect(fixture.found([broken("record-a")], began: 1).shown == nil)
        #expect(fixture.found([try record("a", 2)], began: 2).shown == value("a", 2))
        #expect(fixture.other().summary().shown == value("a", 2) && fixture.files().count == 1)
    }

    @Test func aDirectoryThatCannotBeUsedNeverThrows() throws {
        let file = FileManager.default.temporaryDirectory.appending(path: "syrtis-cache-\(UUID())")
        try Data().write(to: file)
        defer { try? FileManager.default.removeItem(at: file) }
        let cache = SnapshotCache(directory: file)
        let summary = cache.apply(
            .found(account: "A", records: [try record("a", 0)]), begunAt: now, now: now)
        #expect(summary.shown == value("a", 0) && !summary.isSaved)
        #expect(cache.summary().shown == nil)
    }

    @Test func anIndexThatCannotBeReadIsLeftAlone() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0), try record("b", -1)])
        _ = fixture.cache.show("b")
        #expect(chmod(fixture.index.path, 0) == 0)
        let summary = fixture.found([try record("c", 0)], "B", began: 1)
        #expect(summary.macs.map(\.id) == ["c"] && !summary.isSaved)
        #expect(chmod(fixture.index.path, 0o600) == 0)
        // Readable again, but this process knows better by now.
        #expect(fixture.cache.summary().shown == nil)
        #expect(fixture.found([try record("a", 0), try record("b", -1)], began: 2).shown?.source.id == "b")
    }

    @Test func filesStayOutOfBackups() throws {
        let fixture = Fixture()
        fixture.found([try record("a", 0)])
        fixture.found([try record("a", 1)], began: 1, now: at(1))
        #expect(fixture.files().count == 1)
        for url in fixture.files() + [fixture.index] {
            let values = try URL(filePath: url.path).resourceValues(forKeys: [.isExcludedFromBackupKey])
            #expect(values.isExcludedFromBackup == true)
        }
    }
}

@Suite struct TwoProcesses {
    @Test func manyWritersLeaveTheLatestFetch() async throws {
        let fixture = Fixture()
        let caches = (0..<4).map { _ in fixture.other() }
        fixture.found([try record("a", 0), try record("b", 0)])
        _ = fixture.cache.show("b")
        await withTaskGroup(of: Void.self) { group in
            for turn in (1...80).shuffled() {
                let cache = caches[turn % caches.count]
                group.addTask {
                    let minute = Double(turn) / 100
                    let records = ["a", "b"].compactMap { try? record($0, minute) }
                    _ = cache.apply(.found(account: "A", records: records), begunAt: at(minute), now: at(1))
                }
                group.addTask {
                    // Never half of a write, and never a jump to the other Mac.
                    let seen = cache.summary()
                    #expect(seen.state == .showing && seen.shown?.source.id == "b")
                    #expect(Set(seen.macs.map(\.writtenAt)).count == 1)
                }
            }
        }
        #expect(fixture.other().summary().shown == value("b", 0.8))
        #expect(fixture.files().count == 2)
    }

    @Test func accountsNeverMix() async throws {
        let fixture = Fixture()
        await withTaskGroup(of: Void.self) { group in
            for turn in (1...60).shuffled() {
                let cache = fixture.other()
                group.addTask {
                    let account = turn.isMultiple(of: 2) ? "A" : "B"
                    let records = ["1", "2"].compactMap { try? record(account + $0, 0) }
                    _ = cache.apply(
                        .found(account: account, records: records), begunAt: at(Double(turn) / 100), now: at(1))
                    let owners = Set(cache.summary().macs.compactMap(\.id.first))
                    #expect(owners.count == 1)
                }
            }
        }
        #expect(fixture.other().summary().macs.map(\.id) == ["A1", "A2"])
    }

    #if os(macOS)
        @Test func anotherProcessHoldingTheLockIsWaitedFor() throws {
            let fixture = Fixture()
            fixture.found([try record("a", 0)])
            let other = Process()
            let output = Pipe()
            other.executableURL = URL(filePath: "/usr/bin/lockf")
            other.arguments = [
                "-k", fixture.directory.appending(path: "lock").path, "/bin/sh", "-c", "echo held; sleep 1",
            ]
            other.standardOutput = output
            try other.run()
            _ = output.fileHandleForReading.availableData
            let started = ContinuousClock.now
            #expect(fixture.cache.summary().state == .showing)
            #expect(ContinuousClock.now - started > .milliseconds(500))
            other.waitUntilExit()
        }
    #endif
}
