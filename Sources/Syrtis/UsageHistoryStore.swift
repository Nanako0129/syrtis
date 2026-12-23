import Foundation
import TokenBarCore

/// Keeps `UsageHistoryLedger` on disk and applies it to finished graphs.
///
/// Opt-in and additive: with the preference off no file is read or written and
/// graphs pass through untouched. It never feeds the scanner or its cache.
///
/// Unlike `SnapshotStore` this is not a disposable cache, because the usage in
/// it may exist nowhere else. So a file that is there but cannot be read is
/// left exactly as it is, and the ledger stays out of the way. Contents this
/// build does not understand rule it out until the next launch; a failed read
/// is tried again by the next scan.
final class UsageHistoryStore: @unchecked Sendable {
    static let enabledKey = "tokenbar.history.keepDeleted"
    static let shared = UsageHistoryStore(
        directory: defaultDirectory(),
        // Same rule as the snapshot: only the shipping app, never `swift run`,
        // `--selftest`, `--smoke` or `--demo`.
        build: BuildIdentity.shipping().map { "\($0.shortVersion) (\($0.buildNumber))" },
        isEnabled: { UserDefaults.standard.bool(forKey: enabledKey) })

    private enum Loaded {
        case notYet
        case ready(UsageHistoryLedger?)
        /// Not a ledger this build can read.
        case unreadable
    }

    private let directory: URL?
    private let build: String?
    private let isEnabled: @Sendable () -> Bool
    private let lock = NSLock()
    private var loaded = Loaded.notYet
    private var needsWrite = false

    init(directory: URL?, build: String?, isEnabled: @escaping @Sendable () -> Bool) {
        self.directory = directory
        self.build = build
        self.isEnabled = isEnabled
    }

    static let fileName = "usage-history.json"

    static func defaultDirectory() -> URL? {
        FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first?
            .appendingPathComponent("com.nyanako.syrtis.usage-history", isDirectory: true)
    }

    /// Saves what `payload` adds to the ledger, then returns `payload` with the
    /// days the scan has lost put back.
    func apply(
        to payload: UsagePayload, year: String?, now: Date = Date(), timeZone: TimeZone = .current
    ) -> UsagePayload {
        guard isEnabled(), let directory, let build else { return payload }
        lock.lock()
        defer { lock.unlock() }
        let file = directory.appendingPathComponent(Self.fileName)
        if case .notYet = loaded { loaded = Self.load(file) }
        guard case .ready(let saved) = loaded else { return payload }

        let zone = timeZone.identifier
        var ledger = saved ?? UsageHistoryLedger(timeZone: zone)
        ledger.observe(
            payload, build: build, today: Format.todayKey(now: now, timeZone: timeZone),
            timeZone: zone)
        // Kept in memory even if the write fails: the files behind it may be
        // gone by the next scan, which then tries the write again.
        if ledger != saved {
            loaded = .ready(ledger)
            needsWrite = true
        }
        if needsWrite { needsWrite = !Self.write(ledger, to: file) }
        return ledger.restoring(into: payload, year: year, timeZone: zone)
    }

    private static func load(_ file: URL) -> Loaded {
        let data: Data
        do {
            data = try Data(contentsOf: file)
        } catch CocoaError.fileReadNoSuchFile {
            return .ready(nil)
        } catch {
            return .notYet
        }
        guard let ledger = try? JSONDecoder().decode(UsageHistoryLedger.self, from: data),
              ledger.schema == UsageHistoryLedger.schemaVersion
        else { return .unreadable }
        return .ready(ledger)
    }

    private static func write(_ ledger: UsageHistoryLedger, to file: URL) -> Bool {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        do {
            try FileManager.default.createDirectory(
                at: file.deletingLastPathComponent(), withIntermediateDirectories: true,
                attributes: [.posixPermissions: 0o700])
            try encoder.encode(ledger).write(to: file, options: .atomic)
            return true
        } catch {
            return false
        }
    }
}
