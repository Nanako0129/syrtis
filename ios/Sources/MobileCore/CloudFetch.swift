import Foundation
import Synchronization

public enum CloudStatus: Sendable { case available, signedOut, unknown }

/// Thrown when there is no zone to read: nothing was written, or all of it was deleted.
public struct NoCloudRecords: Error { public init() {} }

public struct CloudPage<Cursor: Sendable>: Sendable {
    public var records: [SnapshotRecord]
    public var deleted: [String]
    /// Nil on the last page.
    public var next: Cursor?
    public init(records: [SnapshotRecord], deleted: [String], next: Cursor?) {
        self.records = records
        self.deleted = deleted
        self.next = next
    }
}

/// The few things asked of iCloud, so that the rest can be tested without it.
public protocol CloudDatabase: Sendable {
    associatedtype Cursor: Sendable
    func status() async throws -> CloudStatus
    /// Tells one iCloud account from another without naming it.
    func account() async throws -> String
    func page(after cursor: Cursor?) async throws -> CloudPage<Cursor>
    func deleteAll() async throws
}

public struct CloudFetch<Database: CloudDatabase>: Sendable {
    let database: Database
    public init(_ database: Database) { self.database = database }

    /// The account as soon as it is known, for a fetch that never ends.
    private final class Learned: Sendable { let account = Mutex<String?>(nil) }

    /// Every record or none: the cache takes a missing one as deleted.
    public func run() async -> FetchResult { await run(Learned()) }

    private func run(_ learned: Learned) async -> FetchResult {
        let account: String
        do {
            switch try await database.status() {
            case .signedOut: return .noAccount
            case .unknown: return .failed()
            case .available: account = try await database.account()
            }
        } catch { return .failed() }
        learned.account.withLock { $0 = account }
        var records: [String: SnapshotRecord] = [:]
        do {
            var cursor: Database.Cursor?
            repeat {
                try Task.checkCancellation()
                let page = try await database.page(after: cursor)
                for record in page.records { records[record.name] = record }
                for name in page.deleted { records[name] = nil }
                cursor = page.next
            } while cursor != nil
        } catch is NoCloudRecords {
            records = [:]
        } catch { return .failed(account: account) }
        // Switched while this was reading: the records may be anybody's.
        // Whose they are not is known, and what is held of another must go.
        guard let now = try? await database.account() else { return .failed() }
        guard now == account else { return .failed(account: now) }
        guard !records.isEmpty else { return .empty(account: account) }
        return .found(account: account, records: records.values.sorted { $0.name < $1.name })
    }

    /// Asking for the account has no time limit of its own, and a widget is
    /// ended when it takes too long. What comes later is dropped.
    public func run(within limit: Duration) async -> FetchResult {
        let (answers, answer) = AsyncStream.makeStream(of: FetchResult.self)
        let learned = Learned()
        let fetch = Task { answer.yield(await run(learned)) }
        let clock = Task {
            try await Task.sleep(for: limit)
            answer.yield(.failed(account: learned.account.withLock { $0 }))
        }
        defer {
            fetch.cancel()
            clock.cancel()
        }
        for await first in answers { return first }
        return .failed()
    }

    /// Deletes what every Mac wrote. Only `.empty` means that it is gone: that
    /// is what a look afterwards found, not what the deletion answered. The
    /// answer began when the deletion was done: a fetch that began before may
    /// have read what is gone, and has to lose to it.
    public func erase() async -> (result: FetchResult, begunAt: Date) {
        guard case .available? = try? await database.status() else { return (.failed(), .now) }
        do { try await database.deleteAll() } catch is NoCloudRecords {} catch { return (.failed(), .now) }
        let begunAt = Date.now
        return (await run(), begunAt)
    }
}
