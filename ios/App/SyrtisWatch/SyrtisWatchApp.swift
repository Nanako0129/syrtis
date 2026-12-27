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
    }
}

final class WatchDelegate: NSObject, WKApplicationDelegate {
    func applicationDidFinishLaunching() { PhoneLink.shared.start() }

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
