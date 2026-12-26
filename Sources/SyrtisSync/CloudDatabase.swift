import CloudKit
import CryptoKit
import PhoneSyncCore
import SyrtisSnapshot

/// The names below cannot be taken back once they are in production.
struct CloudDatabase: SnapshotDatabase {
    private static let container = CKContainer(identifier: "iCloud.com.nyanako.syrtis")
    private static let zone = CKRecordZone(zoneName: "Snapshots")
    private static let type = "Snapshot"

    let record: UUID

    private var id: CKRecord.ID { CKRecord.ID(recordName: record.uuidString, zoneID: Self.zone.zoneID) }
    private var database: CKDatabase { Self.container.privateCloudDatabase }

    func account() async throws(SyncCode) -> String {
        do {
            switch try await Self.container.accountStatus() {
            case .available: break
            case .noAccount: throw SyncCode.noAccount
            case .restricted: throw SyncCode.denied
            default: throw SyncCode.later
            }
            let user = try await Self.container.userRecordID().recordName
            return SHA256.hash(data: Data("syrtis\u{0}\(user)".utf8)).prefix(16)
                .map { String(format: "%02x", $0) }.joined()
        } catch { throw Self.code(error) }
    }

    func read() async throws(SyncCode) -> StoredSnapshot<CKRecord> {
        do {
            let found = try await database.record(for: id)
            return .found(payload: found.encryptedValues["payload"] as? Data, found)
        } catch {
            guard let missing = Self.missing(error) else { throw Self.code(error) }
            return missing
        }
    }

    func createZone(replacing: Bool) async throws(SyncCode) {
        if replacing {
            do {
                let result = try await database.modifyRecordZones(saving: [], deleting: [Self.zone.zoneID])
                for (_, deleted) in result.deleteResults { try deleted.get() }
            } catch {
                guard Self.missing(error) != nil else { throw Self.code(error) }
            }
        }
        do {
            let result = try await database.modifyRecordZones(saving: [Self.zone], deleting: [])
            for (_, saved) in result.saveResults { _ = try saved.get() }
        } catch { throw Self.code(error) }
    }

    func save(_ payload: Data, over version: CKRecord?) async throws(SyncCode) -> SaveResult {
        let item = version ?? CKRecord(recordType: Self.type, recordID: id)
        item["format"] = 1
        item.encryptedValues["payload"] = payload
        do {
            let result = try await database.modifyRecords(
                saving: [item], deleting: [], savePolicy: .ifServerRecordUnchanged)
            for (_, saved) in result.saveResults { _ = try saved.get() }
            return .saved
        } catch {
            if Self.cause(error)?.code == .serverRecordChanged { return .conflict }
            guard Self.missing(error) != nil else { throw Self.code(error) }
            return .gone
        }
    }

    func delete() async throws(SyncCode) {
        do {
            let result = try await database.modifyRecords(saving: [], deleting: [id])
            for (_, deleted) in result.deleteResults { try deleted.get() }
        } catch {
            guard Self.missing(error) != nil else { throw Self.code(error) }
        }
    }

    // MARK: Errors

    /// The error of the one item, where CloudKit wraps it in one for the request.
    private static func cause(_ error: Error) -> CKError? {
        guard let error = error as? CKError else { return nil }
        let inner = error.partialErrorsByItemID?.values.lazy.compactMap { $0 as? CKError }
            .first { $0.code != .batchRequestFailed }
        return inner ?? error
    }

    private static func missing(_ error: Error) -> StoredSnapshot<CKRecord>? {
        guard let error = cause(error) else { return nil }
        return switch error.code {
        case .unknownItem: .noRecord
        case .userDeletedZone: .noZone(keysWereReset: false)
        case .zoneNotFound: .noZone(keysWereReset: error.userInfo[CKErrorUserDidResetEncryptedDataKey] as? Bool == true)
        default: nil
        }
    }

    /// Never the system's own text, which can name the record and the account.
    private static func code(_ error: Error) -> SyncCode {
        if let code = error as? SyncCode { return code }
        return switch cause(error)?.code {
        case .notAuthenticated: .noAccount
        case .networkUnavailable, .networkFailure: .offline
        case .quotaExceeded: .full
        case .permissionFailure, .managedAccountRestricted: .denied
        case .badContainer, .missingEntitlement: .misconfigured
        case .serviceUnavailable, .requestRateLimited, .zoneBusy, .accountTemporarilyUnavailable: .later
        default: .failed
        }
    }
}
