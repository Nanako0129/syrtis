// Unused here. Without it Xcode warns that it cannot look for app intents.
import AppIntents
import BackgroundTasks
import MobileCore
import SwiftUI
import TipKit
import UserNotifications

@main
struct SyrtisApp: App {
    @UIApplicationDelegateAdaptor private var delegate: AppDelegate
    @State private var store = Store.shared
    @Environment(\.scenePhase) private var phase

    init() {
        Copy.zone = .autoupdatingCurrent
        // A debug build opened on a given screen is being tested, not learned.
        if LaunchArguments.value("scenario") == nil { try? Tips.configure() }
    }

    var body: some Scene {
        WindowGroup {
            RootView().environment(store)
        }
        .onChange(of: phase) { if phase == .background { BackgroundRefresh.ask() } }
        .backgroundTask(.appRefresh(BackgroundRefresh.name)) {
            await BackgroundRefresh.ask()
            #if DEBUG
                CloudLog.add("background refresh")
            #endif
            await store.refresh()
        }
    }
}

/// Now and then, when the system finds it worth while. Nothing relies on it.
enum BackgroundRefresh {
    static let name = "com.nyanako.syrtis.mobile.refresh"
    @MainActor static func ask() {
        let request = BGAppRefreshTaskRequest(identifier: name)
        request.earliestBeginDate = .now.addingTimeInterval(15 * 60)
        try? BGTaskScheduler.shared.submit(request)
    }
}

/// For the app switcher the system pictures an app that has just gone away once
/// in light and once in dark. The pages take their colours from `colorScheme`
/// when their bodies run, which these pictures do not wait for: one came out
/// with a light page between dark bars, and no chart. A window that keeps the
/// appearance it had has nothing to draw again.
@MainActor final class SwitcherPicture {
    static let shared = SwitcherPicture()
    /// Only windows that followed the system.
    private let held = NSHashTable<UIWindow>.weakObjects()

    func start() {
        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(hold), name: UIScene.didEnterBackgroundNotification, object: nil)
        center.addObserver(self, selector: #selector(letGo), name: UIScene.willEnterForegroundNotification, object: nil)
    }

    @objc private func hold(_ note: Notification) {
        for window in (note.object as? UIWindowScene)?.windows ?? [] where window.overrideUserInterfaceStyle == .unspecified {
            window.overrideUserInterfaceStyle = window.traitCollection.userInterfaceStyle
            held.add(window)
        }
    }

    @objc private func letGo(_ note: Notification) {
        for window in held.allObjects where window.windowScene === note.object as? UIScene {
            window.overrideUserInterfaceStyle = .unspecified
            held.remove(window)
        }
    }
}

final class AppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    func application(
        _ application: UIApplication, didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        UNUserNotificationCenter.current().delegate = self
        Store.shared.watch.start()
        SwitcherPicture.shared.start()
        return true
    }

    // With completion handlers: the async forms may answer off the main thread,
    // which UIKit does not forgive.

    /// With the app in front too: it was asked for.
    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification,
        withCompletionHandler done: @escaping (UNNotificationPresentationOptions) -> Void
    ) { done([.banner, .sound, .list]) }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse, withCompletionHandler done: @escaping () -> Void
    ) {
        let id = response.notification.request.content.userInfo["reading"] as? String
        Task { @MainActor in Store.shared.tapped = id }
        done()
    }

    /// iCloud says that something changed. The notice is only a hint. It can
    /// start the app in the background, where no view is ever built.
    func application(
        _ application: UIApplication, didReceiveRemoteNotification userInfo: [AnyHashable: Any]
    ) async -> UIBackgroundFetchResult {
        #if DEBUG
            CloudLog.add("push, state \(application.applicationState.rawValue)")
        #endif
        let old = Store.shared.snapshot
        await Store.shared.refresh()
        return Store.shared.snapshot == old ? .noData : .newData
    }
}
