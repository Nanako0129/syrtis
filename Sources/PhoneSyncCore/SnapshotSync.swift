import Foundation
import SyrtisSnapshot

/// The one record of this Mac in the user's private database.
public protocol SnapshotDatabase: Sendable {
    /// Whatever a later save needs to notice that somebody else saved first.
    associatedtype Version: Sendable

    /// Tells one iCloud account from another without naming it.
    func account() async throws(SyncCode) -> String
    func read() async throws(SyncCode) -> StoredSnapshot<Version>
    /// `replacing`: whatever is left of the old one goes first.
    func createZone(replacing: Bool) async throws(SyncCode)
    /// Only over `version`; nil only where there is no record.
    func save(_ payload: Data, over version: Version?) async throws(SyncCode) -> SaveResult
    /// Nothing to delete is a success.
    func delete() async throws(SyncCode)
}

public enum StoredSnapshot<Version: Sendable>: Sendable {
    /// `payload` is nil when it cannot be decrypted.
    case found(payload: Data?, Version)
    case noRecord
    case noZone(keysWereReset: Bool)
}

public enum SaveResult: Sendable {
    case saved
    /// The record changed since it was read.
    case conflict
    /// The record or the zone went since it was read.
    case gone
}

/// Everything the helper decides, apart from CloudKit.
public struct SnapshotSync<Database: SnapshotDatabase>: Sendable {
    /// A stored time further ahead than this comes from a clock that was wrong.
    /// Obeying it would keep every later reading out until that time.
    public static var clockTolerance: TimeInterval { 300 }

    let database: Database
    let now: Date

    public init(_ database: Database, now: Date) {
        self.database = database
        self.now = now
    }

    public func run(_ command: SyncCommand, input: Data) async -> SyncAnswer {
        var account: String?
        do throws(SyncCode) {
            switch command {
            case .write(_, let writtenIn):
                // Before iCloud is asked anything.
                guard let snapshot = try? QuotaSnapshot.decode(input) else { throw .invalid }
                let current = try await database.account()
                account = current
                return .init(try await write(input, snapshot, wasWritten: writtenIn.contains(current)), account: account)
            case .delete:
                account = try await database.account()
                try await database.delete()
                // "Deleted" is said of what was looked for, not of what was asked.
                if case .found = try await database.read() { return .init(.present, account: account) }
                return .init(.absent, account: account)
            }
        } catch {
            return .init(error, account: account)
        }
    }

    private func write(_ payload: Data, _ snapshot: QuotaSnapshot, wasWritten: Bool) async throws(SyncCode) -> SyncCode {
        var wasThere = wasWritten
        // Once more after a conflict, comparing again with what is there now.
        for _ in 1...2 {
            var version: Database.Version?
            var isNewZone = false
            switch try await database.read() {
            case .found(let stored, let found):
                if let stored = stored.flatMap({ try? QuotaSnapshot.decode($0) })?.generatedAt,
                    stored > snapshot.generatedAt, stored <= now.addingTimeInterval(Self.clockTolerance)
                { return .older }
                version = found
            case .noZone(keysWereReset: true):
                // Not the user's deletion: what was stored can no longer be read by anyone.
                try await database.createZone(replacing: true)
                isNewZone = true
            case .noZone:
                if wasThere { return .removed }
                try await database.createZone(replacing: false)
                isNewZone = true
            case .noRecord:
                if wasThere { return .removed }
            }
            switch try await database.save(payload, over: version) {
            case .saved: return .written
            case .conflict: wasThere = true
            case .gone:
                // A zone made a moment ago that is not known everywhere yet was not deleted.
                if isNewZone { throw .later }
                return .removed
            }
        }
        throw .later
    }
}
