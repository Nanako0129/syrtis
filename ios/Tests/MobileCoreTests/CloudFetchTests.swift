import Foundation
import Testing

@testable import MobileCore

private struct Offline: Error {}

private actor FakeCloud: CloudDatabase {
    var states: [CloudStatus] = [.available]
    var accounts = ["one"]
    var pages: [Result<CloudPage<Int>, any Error>] = []
    var deletion: (any Error)?
    var isEmptyAfterDeleting = true
    private(set) var asked: [Int?] = []

    init(_ pages: [Result<CloudPage<Int>, any Error>] = [], accounts: [String] = ["one"], status: CloudStatus = .available) {
        self.pages = pages
        self.accounts = accounts
        states = [status]
    }
    func fails(_ error: any Error) { deletion = error }
    func keepsRecords() { isEmptyAfterDeleting = false }

    func status() throws -> CloudStatus { states[0] }
    func account() throws -> String {
        guard let first = accounts.first else { throw Offline() }
        if accounts.count > 1 { accounts.removeFirst() }
        return first
    }
    func page(after cursor: Int?) throws -> CloudPage<Int> {
        asked.append(cursor)
        return try pages[cursor ?? 0].get()
    }
    func deleteAll() throws {
        if let deletion { throw deletion }
        if isEmptyAfterDeleting { pages = [.failure(NoCloudRecords())] }
    }
}

private func record(_ name: String, _ text: String = "x") -> SnapshotRecord {
    SnapshotRecord(name: name, payload: Data(text.utf8))
}
private func page(_ records: [SnapshotRecord], deleted: [String] = [], next: Int? = nil) -> Result<CloudPage<Int>, any Error> {
    .success(CloudPage(records: records, deleted: deleted, next: next))
}

@Suite struct CloudFetching {
    @Test func everyPageIsRead() async {
        let cloud = FakeCloud([
            page([record("a", "old"), record("b")], next: 1), page([record("a", "new"), record("c")], deleted: ["b"]),
        ])
        #expect(await CloudFetch(cloud).run() == .found(account: "one", records: [record("a", "new"), record("c")]))
        #expect(await cloud.asked == [nil, 1])
    }

    /// Some of the records must never pass for all of them: the rest would be
    /// taken as deleted.
    @Test func aPageThatFailsFailsTheFetch() async {
        let cloud = FakeCloud([page([record("a")], next: 1), .failure(Offline())])
        #expect(await CloudFetch(cloud).run() == .failed(account: "one"))
    }

    @Test func nothingThereIsNotAFailure() async {
        #expect(await CloudFetch(FakeCloud([.failure(NoCloudRecords())])).run() == .empty(account: "one"))
        #expect(await CloudFetch(FakeCloud([page([])])).run() == .empty(account: "one"))
        // Deleted while it was being read.
        let cloud = FakeCloud([page([record("a")], next: 1), .failure(NoCloudRecords())])
        #expect(await CloudFetch(cloud).run() == .empty(account: "one"))
    }

    @Test func signedOutIsSaidOnlyWhenICloudSaysIt() async {
        #expect(await CloudFetch(FakeCloud(status: .signedOut)).run() == .noAccount)
        #expect(await CloudFetch(FakeCloud(status: .unknown)).run() == .failed())
        #expect(await CloudFetch(FakeCloud(accounts: [])).run() == .failed())
    }

    @Test func anAccountSwitchedMeanwhileSpoilsTheFetch() async {
        let cloud = FakeCloud([page([record("a")])], accounts: ["one", "two"])
        #expect(await CloudFetch(cloud).run() == .failed(account: "two"))
    }

    @Test func theAccountIsKeptWhenThePagesNeverCome() async {
        struct Slow: CloudDatabase {
            func status() async throws -> CloudStatus { .available }
            func account() async throws -> String { "two" }
            func page(after cursor: Int?) async throws -> CloudPage<Int> {
                await withCheckedContinuation { done in
                    DispatchQueue.global().asyncAfter(deadline: .now() + 30) { done.resume() }
                }
                throw NoCloudRecords()
            }
            func deleteAll() async throws {}
        }
        #expect(await CloudFetch(Slow()).run(within: .milliseconds(300)) == .failed(account: "two"))
    }

    /// One that read before the deletion was done must lose to what was found after.
    @Test func whatIsFoundAfterADeletionBeganAfterIt() async {
        struct Slow: CloudDatabase {
            func status() async throws -> CloudStatus { .available }
            func account() async throws -> String { "one" }
            func page(after cursor: Int?) async throws -> CloudPage<Int> { throw NoCloudRecords() }
            func deleteAll() async throws { try await Task.sleep(for: .milliseconds(50)) }
        }
        let begun = Date.now
        let (result, at) = await CloudFetch(Slow()).erase()
        #expect(result == .empty(account: "one") && at.timeIntervalSince(begun) >= 0.05)
    }

    @Test func aFetchThatHangsIsGivenUp() async {
        struct Hanging: CloudDatabase {
            func status() async throws -> CloudStatus {
                // Deaf to cancellation, as a system call may be.
                await withCheckedContinuation { done in
                    DispatchQueue.global().asyncAfter(deadline: .now() + 30) { done.resume() }
                }
                return .available
            }
            func account() async throws -> String { "one" }
            func page(after cursor: Int?) async throws -> CloudPage<Int> { throw NoCloudRecords() }
            func deleteAll() async throws {}
        }
        let begun = ContinuousClock.now
        #expect(await CloudFetch(Hanging()).run(within: .milliseconds(50)) == .failed())
        #expect(ContinuousClock.now - begun < .seconds(10))
        #expect(await CloudFetch(FakeCloud([page([])])).run(within: .seconds(5)) == .empty(account: "one"))
    }

    @Test func deletedIsWhatALookAfterwardsFinds() async {
        let cloud = FakeCloud([page([record("a")])])
        #expect(await CloudFetch(cloud).erase().result == .empty(account: "one"))
        let stubborn = FakeCloud([page([record("a")])])
        await stubborn.keepsRecords()
        #expect(await CloudFetch(stubborn).erase().result == .found(account: "one", records: [record("a")]))
        let offline = FakeCloud([page([record("a")])])
        await offline.fails(Offline())
        #expect(await CloudFetch(offline).erase().result == .failed())
        let already = FakeCloud([.failure(NoCloudRecords())])
        await already.fails(NoCloudRecords())
        #expect(await CloudFetch(already).erase().result == .empty(account: "one"))
        #expect(await CloudFetch(FakeCloud(status: .signedOut)).erase().result == .failed())
    }
}
