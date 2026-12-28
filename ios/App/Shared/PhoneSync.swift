import Foundation
import MobileCore
import Synchronization

/// Reads iCloud into the cache that the app and its widgets share.
struct PhoneSync: Sendable {
    private static let group = "group.com.nyanako.syrtis"
    /// Settings that the widgets follow too.
    static var defaults: UserDefaults? { UserDefaults(suiteName: group) }
    /// Nil in a build without the App Group. Such a build has no iCloud either,
    /// and asking CloudKit for a container then ends the process.
    static let shared: PhoneSync? = FileManager.default
        .containerURL(forSecurityApplicationGroupIdentifier: group)
        .map { PhoneSync(cache: SnapshotCache(directory: $0.appending(path: "Sync", directoryHint: .isDirectory))) }

    private let cache: SnapshotCache

    func held() async -> CacheSummary? { await use { $0.summary() } }

    /// What is held when iCloud was asked just now, else what it has.
    func recent(timeout: TimeInterval) async -> CacheSummary? {
        if let held = await held(), held.isRecent(.now) { return held }
        return await refresh(timeout: timeout)
    }

    #if os(watchOS)
        /// For a widget, which must not stay blank: see `WidgetPatience`. The
        /// second is how soon to ask again, when this is not the last word.
        func answer(_ kind: String, timeout: TimeInterval) async -> (summary: CacheSummary?, again: TimeInterval?) {
            let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? ""
            defer { WidgetPatience.answered(kind, build: build, Self.defaults) }
            let held = await held()
            if let held, held.isRecent(.now) { return (held, nil) }
            if let held, held.shown != nil, !WidgetPatience.mayWait(kind, build: build, Self.defaults) {
                return (held, WidgetPatience.soon)
            }
            return (await refresh(timeout: timeout) ?? held, nil)
        }
    #endif

    /// Nil when the system would not let the cache be touched.
    func refresh(timeout: TimeInterval = 30) async -> CacheSummary? {
        let begun = Date.now
        let result = await CloudFetch(CloudKitDatabase(timeout: timeout)).run(within: .seconds(timeout))
        #if DEBUG
            CloudLog.add("fetch " + String(describing: result).prefix(24))
        #endif
        return await use { $0.apply(result, begunAt: begun) }
    }

    /// True only when a look afterwards found nothing, and nothing is left here.
    func erase() async -> (isGone: Bool, summary: CacheSummary?) {
        let (result, begunAt) = await CloudFetch(CloudKitDatabase(timeout: 30)).erase()
        let summary = await use { $0.apply(result, begunAt: begunAt) }
        guard case .empty = result, let summary else { return (false, summary) }
        return (summary.isSaved && summary.macs.isEmpty, summary)
    }

    func show(_ id: String) async -> CacheSummary? { await use { $0.show(id) } }

    func acknowledge(_ notices: [CacheNotice]) async -> CacheSummary? {
        await use { cache in notices.reduce(nil) { _, notice in cache.acknowledge(notice) } ?? cache.summary() }
    }

    func subscribe() async throws { try await CloudKitDatabase(timeout: 30).subscribe() }

    /// Off the main thread, and never while the system suspends the process: it
    /// ends one that sleeps while holding a lock in a shared container.
    private func use(_ body: @escaping @Sendable (SnapshotCache) -> CacheSummary) async -> CacheSummary? {
        await withCheckedContinuation { continuation in
            // Called again, with `true`, if time runs out while it works.
            let answered = Mutex(false)
            ProcessInfo.processInfo.performExpiringActivity(withReason: "Reading the snapshot") { isExpired in
                let isFirst = answered.withLock { done in
                    defer { done = true }
                    return !done
                }
                if isFirst { continuation.resume(returning: isExpired ? nil : body(cache)) }
            }
        }
    }
}
