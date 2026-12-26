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
    @ObservationIgnored private var refreshing: Task<Void, Never>?
    @ObservationIgnored private var isSubscribed = false

    /// Why there is nothing to show.
    var reason: SetupReason { summary.map(SetupReason.init) ?? .notStarted }

    func refresh() async {
        if let refreshing { return await refreshing.value }
        let work = Task { await load() }
        refreshing = work
        await work.value
        refreshing = nil
    }

    private func load() async {
        guard let sync = PhoneSync.shared else { return }
        if summary == nil { take(await sync.held()) }
        if summary?.isRecent(.now) != true { take(await sync.refresh()) }
        guard !isSubscribed, summary?.state == .showing || summary?.state == .nothing else { return }
        isSubscribed = (try? await sync.subscribe()) != nil
        if isSubscribed { WKApplication.shared().registerForRemoteNotifications() }
    }

    private func take(_ new: CacheSummary?) {
        guard let new else { return }
        let cleared = new.notices.filter { if case .cleared = $0 { true } else { false } }
        let isNew = summary?.shown != new.shown
        summary = new
        apply()
        if !cleared.isEmpty {
            WidgetNames.forget(PhoneSync.defaults)
            Task { _ = await PhoneSync.shared?.acknowledge(cleared) }
        }
        let next = WidgetDrawing(new.shown, at: .now)
        let isInFront = WKApplication.shared().applicationState == .active
        let isDue = isNew && WidgetDrawing.last(PhoneSync.defaults)?.isOutdated(by: next, isFree: isInFront) ?? true
        guard isDue || !cleared.isEmpty else { return }
        next.save(PhoneSync.defaults)
        WidgetCenter.shared.reloadAllTimelines()
    }

    private func apply() {
        theme = WatchSettings.theme(PhoneSync.defaults)
        source = summary?.shown.map { WidgetSource(.automatic, shown: $0, defaults: PhoneSync.defaults) }
    }

    /// The phone's settings are already stored.
    func settingsChanged(_ new: WatchSettings, wasErased: Bool) async {
        if let shown = new.shown, let sync = PhoneSync.shared, let answer = await sync.show(shown) { take(answer) }
        apply()
        WidgetCenter.shared.reloadAllTimelines()
        // Only iCloud can say that nothing is there any more.
        if wasErased, let sync = PhoneSync.shared { take(await sync.refresh()) }
    }
}
