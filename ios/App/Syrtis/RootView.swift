import MobileCore
import MobileScreens
import MobileThemes
import SwiftUI

enum AppTab: String { case home, statistics, devices }

enum Route: Hashable {
    /// `source` is the reading the details zoom out of.
    case detail(cardID: String, source: String, isLed: Bool = false)
    case appearance, quotas
}

struct RootView: View {
    private struct Clock: Equatable {
        var isRunning: Bool
        var loads: Int
    }

    @Environment(Store.self) private var store
    @Environment(\.scenePhase) private var phase
    @Environment(\.colorScheme) private var scheme
    @State private var tab = AppTab.home
    @State private var homePath: [Route] = []
    @State private var devicesPath: [Route] = []
    @State private var openedLaunchScreen = false
    @Namespace private var zoom

    var body: some View {
        let theme = ThemeRegistry.theme(store.theme)
        TabView(selection: $tab) {
            Tab(Copy.homeTab, systemImage: theme.tabSymbol, value: AppTab.home) {
                stack($homePath) { HomeTab(openCard: openCard) { homePath.append(.quotas) }.equatable() }
            }
            Tab(Copy.statistics, systemImage: "chart.bar", value: AppTab.statistics) {
                NavigationStack { StatisticsTab() }
            }
            Tab(Copy.devicesTab, systemImage: "laptopcomputer", value: AppTab.devices) {
                stack($devicesPath) { DevicesTab { devicesPath.append(.appearance) }.equatable() }
            }
        }
        .environment(\.zoomSpace, zoom)
        .tint(theme.palette(scheme).accent)
        .preferredColorScheme(store.appearance.colorScheme)
        .task(id: phase) {
            guard phase == .active else { return }
            await store.refresh()
        }
        .task(id: Clock(isRunning: phase == .active, loads: store.loads)) {
            guard phase == .active else { return }
            await store.keepTime()
        }
        .onOpenURL { if let link = AppLink($0) { open(link) } }
        .onChange(of: store.tapped) { if let id = store.tapped { open(.reading(id)) } }
        .alert(Copy.remindRefused, isPresented: Bindable(store.reminders).isRefused) {
            Button(Copy.openSettings) {
                if let url = URL(string: UIApplication.openNotificationSettingsURLString) { UIApplication.shared.open(url) }
            }
            Button(Copy.cancel, role: .cancel) {}
        } message: { Text(Copy.remindRefusedDetail) }
        .onChange(of: tab) { store.settleTheme() }
        .onChange(of: devicesPath) { store.settleTheme() }
        .onChange(of: store.scenario) {
            // A card that was open may not exist in the new data.
            homePath = []
        }
        .onChange(of: store.snapshot == nil, initial: true) { openLaunchScreen() }
    }

    /// From a widget or a notice. What is not there any more, or hidden, or on
    /// another computer, leaves the reader on the page that says so.
    private func open(_ link: AppLink) {
        store.tapped = nil
        tab = .home
        guard case .quota(let cardID, _) = link, let id = link.readingID else {
            homePath = []
            store.focus = .usage
            return
        }
        store.focus = .quota
        Task { await store.bring(cardID) }
        homePath = [.detail(cardID: cardID, source: id, isLed: true)]
    }

    private func openCard(_ reading: WindowReading) {
        homePath.append(.detail(cardID: reading.cardID, source: reading.id))
    }

    private func stack(_ path: Binding<[Route]>, @ViewBuilder root: () -> some View) -> some View {
        NavigationStack(path: path) {
            root().environment(\.isCoveredByPush, !path.wrappedValue.isEmpty)
                .navigationDestination(for: Route.self) { route in
                Group {
                    switch route {
                    case .detail(let cardID, let source, let isLed):
                        DetailPage(cardID: cardID, leading: isLed ? source : nil).navigationTransition(.zoom(sourceID: source, in: zoom))
                    case .appearance: AppearancePage()
                    case .quotas: QuotasPage()
                    }
                }
            }
        }
    }

    /// Applies `-tab` and `-screen` once; the detail has to wait for a card.
    private func openLaunchScreen() {
        guard !openedLaunchScreen else { return }
        if let start = LaunchArguments.value("tab").flatMap(AppTab.init) { tab = start }
        switch LaunchArguments.value("screen") {
        case "detail":
            guard let hero = store.home?.hero else { return }
            tab = .home
            homePath = [.detail(cardID: hero.cardID, source: hero.id)]
        case "appearance":
            tab = .devices
            devicesPath = [.appearance]
        default: break
        }
        openedLaunchScreen = true
    }
}

extension AppearanceChoice {
    /// Nil follows the system.
    var colorScheme: ColorScheme? {
        switch self {
        case .automatic: nil
        case .light: .light
        case .dark: .dark
        }
    }
}
