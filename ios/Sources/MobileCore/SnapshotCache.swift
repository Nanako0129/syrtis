import CryptoKit
import Foundation
import Synchronization

/// The last good snapshot of each Mac, in a directory the app and its widgets share.
///
/// Between processes: every call holds one file lock from its first read to its
/// last write, so calls happen one after another and none sees half of another.
/// The lock is held for a few small files' worth of work and never across a
/// fetch. It blocks, so call from off the main thread; and since iOS ends a
/// process that is suspended while it holds a lock in a shared container, a
/// call made in the background belongs inside an expiring activity.
///
/// Make one per process: it remembers what it learned but could not store.
public final class SnapshotCache: Sendable {
    /// A Mac's file. It names its account so that it can be matched again if
    /// the index is lost.
    private struct Entry: Codable {
        var account: String
        var record: String
        var payload: Data
    }

    private let folder: URL
    private var index: URL { folder.appending(path: "state.json") }
    private var macs: URL { folder.appending(path: "macs", directoryHint: .isDirectory) }
    /// When the fetch began that proved the stored state wrong but could not
    /// replace it. Until something newer is stored, nothing stored is returned.
    private let disproved = Mutex<Date?>(nil)

    public init(directory: URL) { folder = directory }

    public func summary() -> CacheSummary {
        (locked { stored().flatMap { isTrusted($0, .now) ? $0 : nil } } ?? CacheState()).summary
    }

    /// `begunAt` is taken before the fetch starts, not when it answers: it is
    /// what lets a slow fetch lose to a later one that has already finished.
    public func apply(_ result: FetchResult, begunAt: Date, now: Date = .now) -> CacheSummary {
        locked { apply(result, begunAt, now, to: stored()) } ?? apply(result, begunAt, now, to: nil)
    }

    /// The user's choice of Mac. An id that is not held changes nothing.
    public func show(_ id: String) -> CacheSummary {
        change { state in
            if state.macs.contains(where: { $0.id == id }) { state.shownID = id }
        }
    }

    /// Call once the app has done what the notice asks. A newer notice stays.
    public func acknowledge(_ notice: CacheNotice) -> CacheSummary {
        change { $0.notices.removeAll { $0 == notice } }
    }

    // MARK: Changing

    private func isTrusted(_ state: CacheState, _ now: Date) -> Bool {
        // A time still to come was stored under a wrong clock and proves nothing.
        disproved.withLock { $0.map { state.asOf >= $0 && state.asOf <= max(now, $0) } ?? true }
    }

    /// `disk` is nil when it cannot be read now, as before the first unlock.
    /// It may hold good snapshots, so it is left alone.
    private func apply(_ result: FetchResult, _ begunAt: Date, _ now: Date, to disk: CacheState?) -> CacheSummary {
        var state = disk ?? CacheState()
        let trusted = isTrusted(state, now)
        if let limit = disproved.withLock({ $0 }) { state.asOf = max(state.asOf, limit) }
        let outcome = state.take(result, begunAt: begunAt, now: now, unlisted: unlisted)

        var isPlainFailure = false
        if case .failed = result, outcome == .kept { isPlainFailure = true }
        if !trusted, isPlainFailure || outcome == .late {
            // It says nothing about what is held, and what is stored is wrong.
            return CacheState(hasFailed: isPlainFailure).summary
        }
        if outcome == .late { return state.summary }

        var isSaved = false
        if disk != nil {
            let written = store(state, clearing: outcome == .cleared)
            isSaved = written.index && written.snapshots
            if written.index {
                disproved.withLock { $0 = nil }
            } else if outcome == .cleared {
                disproved.withLock { $0 = begunAt }
            }
        } else if result != .failed(account: nil) {
            // Whose data is stored is unknown, so assume that it is another's.
            disproved.withLock { $0 = begunAt }
        }
        var summary = state.summary
        summary.isSaved = isSaved
        return summary
    }

    private func change(_ edit: (inout CacheState) -> Void) -> CacheSummary {
        let changed = locked { () -> CacheSummary? in
            guard var state = stored(), isTrusted(state, .now) else { return nil }
            let before = state
            edit(&state)
            var summary = state.summary
            if state != before { summary.isSaved = store(state, clearing: false).index }
            return summary
        }
        if let changed { return changed }
        var nothing = CacheState().summary
        nothing.isSaved = false
        return nothing
    }

    // MARK: Files

    /// Nil when the lock cannot be taken, as before the first unlock.
    private func locked<T>(_ body: () -> T?) -> T? {
        try? FileManager.default.createDirectory(at: macs, withIntermediateDirectories: true)
        let lock = open(folder.appending(path: "lock").path, O_RDONLY | O_CREAT | O_CLOEXEC, 0o600)
        guard lock >= 0 else { return nil }
        defer { close(lock) }
        while flock(lock, LOCK_EX) != 0 {
            guard errno == EINTR else { return nil }
        }
        return body()
    }

    /// Nil when there is a state that cannot be read now. One that is missing
    /// or damaged gives an empty state that knows its index is lost.
    private func stored() -> CacheState? {
        let data: Data
        do { data = try Data(contentsOf: index) } catch CocoaError.fileReadNoSuchFile {
            return CacheState(isIndexLost: true)
        } catch { return nil }
        guard var state = try? JSONDecoder().decode(CacheState.self, from: data) else {
            return CacheState(isIndexLost: true)
        }
        guard let account = state.account else { return state }
        state.macs = state.macs.map { listed in
            guard var read = mac(at: file(account, listed.id), of: account), read.id == listed.id
            else { return listed }
            read.record = listed.record
            return read
        }
        return state
    }

    private func mac(at url: URL, of account: String) -> CacheState.Mac? {
        guard let data = try? Data(contentsOf: url),
            let entry = try? JSONDecoder().decode(Entry.self, from: data), entry.account == account,
            let snapshot = try? QuotaSnapshot.decode(entry.payload)
        else { return nil }
        return .init(
            record: entry.record, content: .init(payload: entry.payload, snapshot: snapshot, isStored: true))
    }

    private func unlisted(_ account: String) -> [CacheState.Mac] {
        // A whole entry that was never put in its place would be shown as
        // stored under a name that the next write takes.
        files().filter { $0.lastPathComponent != Self.incoming }.compactMap { mac(at: $0, of: account) }
    }

    private func files() -> [URL] {
        (try? FileManager.default.contentsOfDirectory(at: macs, includingPropertiesForKeys: nil)) ?? []
    }

    /// Ids are somebody else's text, so a file is named by their hash. The
    /// account is part of it: a file of one account never becomes another's.
    private func file(_ account: String, _ id: String) -> URL {
        let digest = SHA256.hash(data: Data("\(account)\u{0}\(id)".utf8))
        return macs.appending(path: digest.map { String(format: "%02x", $0) }.joined())
    }

    private func store(_ state: CacheState, clearing: Bool) -> (index: Bool, snapshots: Bool) {
        // Removing works on a full disk where writing does not, and without an
        // index no snapshot is returned.
        if clearing { unlink(index.path) }
        var kept: Set<String> = []
        var snapshots = true
        if let account = state.account {
            for mac in state.macs {
                let url = file(account, mac.id)
                kept.insert(url.lastPathComponent)
                guard let content = mac.content, !content.isStored else { continue }
                let entry = Entry(account: account, record: mac.record, payload: content.payload)
                snapshots = replace(url, with: entry) && snapshots
            }
        }
        let isIndexed = replace(index, with: state)
        // An old index that could not be replaced still needs its files.
        if !state.isIndexLost, isIndexed || clearing {
            // Includes what an interrupted write or an earlier failed removal left.
            for url in files() where !kept.contains(url.lastPathComponent) {
                try? FileManager.default.removeItem(at: url)
            }
        }
        return (isIndexed, snapshots)
    }

    private static let incoming = "incoming"

    /// The new file gets its attributes before it takes the old one's place.
    private func replace(_ url: URL, with value: some Encodable) -> Bool {
        var incoming = macs.appending(path: Self.incoming)
        do {
            try JSONEncoder().encode(value).write(
                to: incoming, options: .completeFileProtectionUntilFirstUserAuthentication)
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            try incoming.setResourceValues(values)
        } catch { return false }
        return rename(incoming.path, url.path) == 0
    }
}
