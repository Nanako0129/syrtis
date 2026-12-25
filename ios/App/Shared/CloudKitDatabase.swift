import CloudKit
import CryptoKit
import MobileCore

/// The user's own private database. Syrtis has no server and cannot read it.
struct CloudKitDatabase: CloudDatabase {
    /// Names that cannot be taken back once the app is out.
    private static let container = "iCloud.com.nyanako.syrtis"
    private static let zone = CKRecordZone.ID(zoneName: "Snapshots")
    private static let subscription = "snapshots"

    let timeout: TimeInterval
    private var container: CKContainer { CKContainer(identifier: Self.container) }

    private func ask<T: Sendable>(_ body: @Sendable (CKDatabase) async throws -> T) async throws -> T {
        let limits = CKOperation.Configuration()
        limits.timeoutIntervalForRequest = timeout
        limits.timeoutIntervalForResource = timeout
        limits.qualityOfService = .userInitiated
        do {
            return try await container.privateCloudDatabase.configuredWith(configuration: limits, body: body)
        } catch let error as CKError {
            switch error.code {
            case .zoneNotFound, .userDeletedZone: throw NoCloudRecords()
            case .partialFailure
            where error.partialErrorsByItemID?.values.allSatisfy({ ($0 as? CKError)?.code == .zoneNotFound }) == true:
                throw NoCloudRecords()
            default: throw error
            }
        }
    }

    func status() async throws -> CloudStatus {
        switch try await container.accountStatus() {
        case .available: .available
        case .noAccount: .signedOut
        default: .unknown
        }
    }

    func account() async throws -> String {
        let name = try await container.userRecordID().recordName
        return SHA256.hash(data: Data("syrtis\u{0}\(name)".utf8)).prefix(16).map { String(format: "%02x", $0) }
            .joined()
    }

    func page(after cursor: CKServerChangeToken?) async throws -> CloudPage<CKServerChangeToken> {
        try await ask { database in
            let page = try await database.recordZoneChanges(inZoneWith: Self.zone, since: cursor)
            let records = try page.modificationResultsByID.map { id, result in
                let record = try result.get().record
                return SnapshotRecord(
                    name: id.recordName, payload: record.encryptedValues["payload"] as? Data ?? Data())
            }
            return CloudPage(
                records: records, deleted: page.deletions.map(\.recordID.recordName),
                next: page.moreComing ? page.changeToken : nil)
        }
    }

    func deleteAll() async throws {
        try await ask { database in
            let result = try await database.modifyRecordZones(saving: [], deleting: [Self.zone])
            for (_, deleted) in result.deleteResults { try deleted.get() }
        }
    }

    /// Asks iCloud to wake the app after a change. The notice carries nothing,
    /// and iCloud may leave it out: every other way to refresh stays in place.
    func subscribe() async throws {
        try await ask { database in
            let changes = CKDatabaseSubscription(subscriptionID: Self.subscription)
            let info = CKSubscription.NotificationInfo()
            info.shouldSendContentAvailable = true
            changes.notificationInfo = info
            let result = try await database.modifySubscriptions(saving: [changes], deleting: [])
            for (_, saved) in result.saveResults { _ = try saved.get() }
        }
    }
}
