import Foundation
import MobileCore
import Observation
import WatchKit
import WidgetKit

/// What the Watch app shows. It asks iCloud by itself; the phone only says what
/// the reader has chosen to see.
@Observable @MainActor
final class WatchStore {
    static let shared = WatchStore()

    private(set) var summary: CacheSummary?
    /// Everything on screen comes out of this. Nil before the first answer and
    /// when there is nothing.
    private(set) var source: WidgetSource?
    private(set) var theme = WatchSettings.theme(PhoneSync.defaults)
    /// The quota that this Watch puts first by itself.
    private(set) var pinned: String?
    func pin(_ reading: String?) {
        WatchPin.set(reading, PhoneSync.defaults)
        apply()
        WidgetCenter.shared.reloadAllTimelines()
    }
    @ObservationIgnored private var refreshing: Task<Void, Never>?
    /// How many full ones have begun.
    @ObservationIgnored private var refreshes = 0
    @ObservationIgnored private var isSubscribed = false

    /// Why there is nothing to show.
    var reason: SetupReason { summary.map(SetupReason.init) ?? .notStarted }

    /// `isTold` when something has changed for certain: then the answer of a
    /// minute ago is no reason not to ask.
    func refresh(isTold: Bool = false) async {
        while let refreshing {
            await refreshing.value
            if !isTold { return }
        }
        refreshes += 1
        let work = Task {
            await load(isTold)
            refreshing = nil
        }
        refreshing = work
        await work.value
    }

    /// The system ends an app that takes more than a few seconds of its time in
    /// the background. Five leave some for storing and for the widgets. No task
    /// of its own, so that it stops when the system says so.
    private static let brief: TimeInterval = 5

    /// It gives way to a full refresh, which must not wait for it: whatever that
    /// has found is newer, even when it began and ended in between. Nor does it
    /// look which computer the phone shows; that waits for the next full one.
    func refreshBriefly() async {
        guard refreshing == nil, let sync = PhoneSync.shared else { return }
        let before = refreshes
        func isOvertaken() -> Bool { Task.isCancelled || refreshes != before }
        if summary == nil {
            // Nil when the time is up.
            guard let held = await sync.held(), !isOvertaken() else { return }
            take(held)
        }
        guard summary?.isRecent(.now) != true, !isOvertaken() else { return }
        let new = await sync.refresh(timeout: Self.brief)
        guard !isOvertaken() else { return }
        take(new)
    }

    private func load(_ isTold: Bool) async {
        guard let sync = PhoneSync.shared else { return }
        if summary == nil { take(await sync.held()) }
        if isTold || summary?.isRecent(.now) != true { take(await sync.refresh()) }
        await follow()
        // Each time until it works: it can fail by itself, and nobody is told.
        defer { if isSubscribed, !WKApplication.shared().isRegisteredForRemoteNotifications { WKApplication.shared().registerForRemoteNotifications() } }
        guard !isSubscribed, summary?.state == .showing || summary?.state == .nothing else { return }
        isSubscribed = (try? await sync.subscribe()) != nil
    }

    /// The computer that the phone shows.
    private func follow() async {
        guard let wanted = WatchSettings.held(PhoneSync.defaults)?.missing(in: summary) else { return }
        take(await PhoneSync.shared?.show(wanted))
    }

    /// A drawing that was put off: made up for as soon as it is due.
    @ObservationIgnored private var isOwed = false

    private func take(_ new: CacheSummary?) {
        guard let new else { return }
        let cleared = new.notices.filter { if case .cleared = $0 { true } else { false } }
        let isNew = isOwed || summary?.shown != new.shown || summary?.snapshots != new.snapshots
        summary = new
        if !cleared.isEmpty {
            WidgetNames.forget(PhoneSync.defaults)
            // The very first answer clears as well, and what the phone sent before
            // it must outlast that.
            WatchSettings.held(PhoneSync.defaults)?.save(PhoneSync.defaults)
        }
        apply()
        if !cleared.isEmpty {
            Task { _ = await PhoneSync.shared?.acknowledge(cleared) }
        }
        let next = WidgetDrawing(new.shown, others: new.snapshots, at: .now)
        let isInFront = WKApplication.shared().applicationState == .active
        let isDue = isNew && WidgetDrawing.last(PhoneSync.defaults)?.isOutdated(by: next, isFree: isInFront) ?? true
        isOwed = isNew && !isDue && cleared.isEmpty
        guard isDue || !cleared.isEmpty else { return }
        next.save(PhoneSync.defaults)
        WidgetCenter.shared.reloadAllTimelines()
    }

    private func apply() {
        theme = WatchSettings.theme(PhoneSync.defaults)
        source = summary?.shown.map { WidgetSource(.automatic, shown: $0, defaults: PhoneSync.defaults).pinnedOnWatch(PhoneSync.defaults) }
        pinned = WatchPin.held(PhoneSync.defaults)
    }

    /// The phone's settings are already stored. The system hands them over at
    /// every start, mostly unchanged.
    func settingsArrived(areNew: Bool, wasErased: Bool) async {
        await follow()
        apply()
        if areNew { WidgetCenter.shared.reloadAllTimelines() }
        // Only iCloud can say that nothing is there any more.
        if wasErased { await refresh(isTold: true) }
    }

    /// One reading, of whichever computer it is on.
    func source(for reading: String) -> WidgetSource? {
        summary.flatMap { summary in
            summary.shown.map { WidgetSource(.picked([reading]), shown: $0, snapshots: summary.snapshots, defaults: PhoneSync.defaults) }
        }
    }
}
