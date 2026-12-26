// Unused here. Without it Xcode warns that it cannot look for app intents.
import AppIntents
import MobileCore
import SwiftUI
import TipKit

@main
struct SyrtisApp: App {
    @State private var store = Store()

    init() {
        Copy.zone = .autoupdatingCurrent
        // A debug build opened on a given screen is being tested, not learned.
        if LaunchArguments.value("scenario") == nil { try? Tips.configure() }
    }

    var body: some Scene {
        WindowGroup { RootView().environment(store) }
    }
}
