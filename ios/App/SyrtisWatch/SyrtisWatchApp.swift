import MobileCore
import SwiftUI
import WatchKit

@main
struct SyrtisWatchApp: App {
    @WKApplicationDelegateAdaptor private var delegate: WatchDelegate
    @Environment(\.scenePhase) private var phase

    init() { Copy.zone = .autoupdatingCurrent }

    var body: some Scene {
        WindowGroup { WatchRoot().environment(WatchStore.shared) }
            .onChange(of: phase, initial: true) {
                guard phase == .active else { return }
                PhoneLink.shared.ask()
                Task { await WatchStore.shared.refresh() }
            }
            .backgroundTask(.appRefresh(WatchRefresh.name)) {
                await WatchRefresh.ask()
                #if DEBUG
                    CloudLog.add("background refresh")
                #endif
                await WatchStore.shared.refreshBriefly()
            }
    }
}

/// Now and then, so that the widgets find something new without asking iCloud
/// themselves. The system decides when, and may not at all.
enum WatchRefresh {
    static let name = "refresh"
    @MainActor static func ask() {
        WKApplication.shared().scheduleBackgroundRefresh(
            withPreferredDate: .now.addingTimeInterval(WidgetSource.watchRefresh), userInfo: name as NSString) { _ in }
    }
}

final class WatchDelegate: NSObject, WKApplicationDelegate {
    func applicationDidFinishLaunching() {
        PhoneLink.shared.start()
        WatchRefresh.ask()
    }

    /// iCloud says that something changed.
    func didReceiveRemoteNotification(_ userInfo: [AnyHashable: Any]) async -> WKBackgroundFetchResult {
        #if DEBUG
            CloudLog.add("push")
        #endif
        let old = WatchStore.shared.source
        await WatchStore.shared.refresh(isTold: true)
        return WatchStore.shared.source == old ? .noData : .newData
    }
}
