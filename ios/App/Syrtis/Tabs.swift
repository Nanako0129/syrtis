import MobileCore
import MobileScreens
import MobileThemes
import SwiftUI
import TipKit

/// The first page: the quota or the usage, whichever the reader put first.
struct HomeTab: View, Equatable {
    /// It takes nothing that changes, only the way to open a card, so the root
    /// may be drawn again without it.
    nonisolated static func == (_: Self, _: Self) -> Bool { true }

    let openCard: @MainActor (WindowReading) -> Void
    @Environment(Store.self) private var store
    @Environment(\.colorScheme) private var scheme
    @State private var ahead: Double?
    @State private var day: Int?
    /// Months back from the latest.
    @State private var monthsBack = 0
    /// Lifting a finger that held the graphic is not a tap on it. The button
    /// may hear of it before the hold does, or after.
    @State private var isHeld = false
    @State private var heldAt = Date.distantPast

    var body: some View {
        @Bindable var store = store
        let theme = ThemeRegistry.theme(store.pageTheme)
        Group {
            if let home = store.home, let snapshot = store.snapshot {
                Group {
                    switch store.focus {
                    case .quota:
                        page(theme, now: home.now) { theme.home(home.lookingAhead(ahead), $0) }
                    case .usage:
                        page(theme, now: home.now) { theme.usage(usage(snapshot, home), $0) }
                    }
                }
                // Another theme draws itself in the next time it is seen.
                .id(store.pageTheme)
                .transition(.opacity)
                .toolbar {
                    ToolbarItem(placement: .principal) {
                        Picker(Copy.homeTab, selection: $store.focus.animation(.change)) {
                            Text(Copy.quotaTab).tag(HomeFocus.quota)
                            Text(Copy.usageTab).tag(HomeFocus.usage)
                        }
                        .pickerStyle(.segmented).fixedSize()
                    }
                }
            } else if store.source == nil {
                Page(theme.palette(scheme), now: store.now) { context in
                    SetupScreen(theme, context) { Task { await store.showDemo(.runsOutEarly) } }
                }
                .toolbarVisibility(.hidden, for: .navigationBar)
                .transition(.opacity)
            } else {
                // A source is loading: setup would flash by.
                theme.palette(scheme).background.ignoresSafeArea()
            }
        }
        .navigationTitle(Copy.homeTab)
        .navigationBarTitleDisplayMode(.inline)
        .followsFinger(ahead != nil || day != nil)
        .sensoryFeedback(.selection, trigger: ahead) { $1 != nil }
        .sensoryFeedback(.selection, trigger: day) { $1 != nil }
        .onChange(of: store.scenario) { monthsBack = 0 }
    }

    private func page(
        _ theme: any MobileTheme, now: Date, @ViewBuilder content: @escaping (ThemeContext) -> some View
    ) -> some View {
        let follow = $ahead.following()
        return Page(
            theme.palette(scheme), now: now,
            actions: ThemeActions(
                openCard: { if !isHeld, Date.now.timeIntervalSince(heldAt) > 0.35 { openCard($0) } },
                openUsage: { withAnimation(.change) { store.focus = .usage } },
                lookAhead: {
                    if isHeld != ($0 != nil) { isHeld = $0 != nil }
                    if $0 == nil { heldAt = .now }
                    follow($0)
                },
                readDay: { new in
                    guard new != day else { return }
                    withAnimation(.snappy(duration: 0.18)) { day = new }
                },
                turnMonth: { months in
                    withAnimation(.change) {
                        day = nil
                        monthsBack = max(0, monthsBack - months)
                    }
                },
                unit: Bindable(store).unit.animation(.change), lockScreen: store.lockScreen),
            bannerHeight: store.isDemo ? DemoLabel.height : 0,
            moves: [ahead, day, monthsBack, store.unit, store.focus, now] as [AnyHashable?]
        ) {
            DemoLabel(isShown: store.isDemo)
        } content: {
            content($0)
        }
        .refreshable { await store.refresh() }
        .overlay {
            // Something for the one-time hint to point at.
            Color.clear.frame(width: 1, height: 1).popoverTip(HoldTip(), arrowEdge: .bottom)
                .allowsHitTesting(false)
        }
    }

    private func usage(_ snapshot: QuotaSnapshot, _ home: HomeModel) -> UsageModel {
        let latest = DayKey(snapshot.usage.day)!
        // The first of the month, however many months back.
        let index = latest.year * 12 + latest.month - 1 - monthsBack
        let month = monthsBack == 0 ? nil : DayKey(year: index / 12, month: index % 12 + 1, day: 1)
        var model = UsageModel(snapshot, now: home.now, unit: store.unit, month: month)
        model.quota = home
        return model.selecting(day)
    }
}

/// Said once, the first time a chart is on screen.
private struct HoldTip: Tip {
    var title: Text { Text(Copy.holdTip) }
    var message: Text? { Text(Copy.holdTipDetail) }
    var image: Image? { Image(systemName: "hand.draw") }
    var options: [any TipOption] { [Tips.MaxDisplayCount(1)] }
}

struct StatisticsTab: View {
    @Environment(Store.self) private var store
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        let theme = ThemeRegistry.theme(store.pageTheme)
        let palette = theme.palette(scheme)
        Group {
            if let snapshot = store.snapshot {
                // The year does not change by the minute, so this does not read `store.now`.
                Page(
                    palette, now: snapshot.generatedAt,
                    actions: ThemeActions(unit: Bindable(store).unit.animation(.change)),
                    bannerHeight: store.isDemo ? DemoLabel.height : 0, moves: store.unit
                ) {
                    DemoLabel(isShown: store.isDemo)
                } content: {
                    StatisticsScreen(StatsModel(snapshot, unit: store.unit), theme, $0)
                }
                .refreshable { await store.refresh() }
                .id(store.pageTheme)
            } else {
                Waiting(symbol: "chart.bar", palette: palette)
            }
        }
        .navigationTitle(Copy.statistics)
        .navigationBarTitleDisplayMode(.inline)
    }
}

struct DevicesTab: View, Equatable {
    nonisolated static func == (_: Self, _: Self) -> Bool { true }

    let openAppearance: @MainActor () -> Void
    @Environment(Store.self) private var store
    @Environment(\.colorScheme) private var scheme
    private static let bannerHeight: CGFloat = 44

    var body: some View {
        let theme = ThemeRegistry.theme(store.pageTheme)
        let palette = theme.palette(scheme)
        Group {
            if let snapshot = store.snapshot {
                Page(palette, now: store.now, bannerHeight: store.isDemo ? Self.bannerHeight : 0) {
                    if store.isDemo { DemoBanner(palette: palette) }
                } content: {
                    DevicesScreen(
                        DevicesModel(
                            snapshot, now: store.now, isDemo: store.isDemo, unit: store.unit), theme, $0,
                        openAppearance: openAppearance)
                }
                .refreshable { await store.refresh() }
            } else {
                Waiting(symbol: "laptopcomputer", palette: palette, openAppearance: openAppearance)
            }
        }
        .navigationTitle(Copy.devicesTab)
        .toolbarVisibility(.hidden, for: .navigationBar)
    }
}

/// "Sample data" and the way out of it.
private struct DemoBanner: View {
    let palette: ThemePalette
    @Environment(Store.self) private var store

    var body: some View {
        HStack {
            #if DEBUG
                Menu {
                    ForEach(DemoScenario.allCases, id: \.self) { scenario in
                        Button(scenario.rawValue) { Task { await store.showDemo(scenario) } }
                    }
                } label: {
                    HStack(spacing: 4) {
                        Text(Copy.demoNotice)
                        Image(systemName: "chevron.up.chevron.down").imageScale(.small)
                    }
                    .frame(minHeight: 44).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            #else
                Text(Copy.demoNotice)
            #endif
            Spacer(minLength: 12)
            Button { Task { await store.endDemo() } } label: {
                Text(Copy.endDemo).foregroundStyle(palette.accent)
                    .frame(minHeight: 44).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
        .lineLimit(1).minimumScaleFactor(0.6)
    }
}

/// A tab with nothing to show until a computer has been heard from.
private struct Waiting: View {
    let symbol: String
    let palette: ThemePalette
    var openAppearance: (@MainActor () -> Void)?

    var body: some View {
        ContentUnavailableView {
            Label(Copy.headline(.empty, nil, source: "", now: .now), systemImage: symbol)
        } actions: {
            if let openAppearance { Button(Copy.themeAndAppearance, action: openAppearance) }
        }
        .background { palette.background.ignoresSafeArea() }
    }
}
