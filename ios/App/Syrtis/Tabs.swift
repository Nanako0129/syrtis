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
    let openQuotas: @MainActor () -> Void
    @Environment(Store.self) private var store
    @Environment(\.colorScheme) private var scheme
    @Environment(\.scenePhase) private var phase
    @State private var ahead: Double?
    @State private var day: Int?
    /// The month being read, by its first day; nil follows the latest.
    @State private var month: DayKey?
    /// Lifting a finger that held the graphic is not a tap on it. The button
    /// may hear of it before the hold does, or after. A press that neither
    /// moved nor lasted is still a tap.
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
                    if store.focus == .quota {
                        ToolbarItem(placement: .topBarTrailing) { Button(Copy.edit, action: openQuotas) }
                    }
                }
            } else if !store.isLoading {
                Page(theme.palette(scheme), now: store.now) { context in
                    SetupScreen(theme, context, reason: store.setupReason) { Task { await store.showDemo(.runsOutEarly) } }
                }
                .refreshable { await store.refresh() }
                .toolbarVisibility(.hidden, for: .navigationBar)
                .transition(.opacity)
            } else {
                // Setup would flash by.
                theme.palette(scheme).background.ignoresSafeArea()
            }
        }
        .navigationTitle(Copy.homeTab)
        .navigationBarTitleDisplayMode(.inline)
        .countsFrames(while: ahead != nil, "home " + store.pageTheme.rawValue)
        .countsFrames(while: day != nil, "usage " + store.pageTheme.rawValue)
        .sensoryFeedback(.selection, trigger: ahead) { $1 != nil }
        .sensoryFeedback(.selection, trigger: day) { $1 != nil }
        .onChange(of: store.scenario) { month = nil }
        .onChange(of: phase) { if phase != .active { letGo() } }
    }

    /// Whatever a finger was holding when the app went away.
    private func letGo() {
        (ahead, day, isHeld) = (nil, nil, false)
    }

    private var label: String? { store.focus == .quota ? store.quotaLabel : store.label }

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
                    if $0 == nil {
                        if isHeld { heldAt = .now }
                        isHeld = false
                    }
                    follow($0)
                },
                holdCounts: { isHeld = true },
                readDay: { new in
                    guard new != day else { return }
                    withAnimation(.snappy(duration: 0.25)) { day = new }
                },
                turnMonth: { months in
                    withAnimation(.change) {
                        day = nil
                        guard let snapshot = store.snapshot else { return }
                        // From the month on screen, which the record may have limited.
                        let shown = usage(snapshot, nil).month
                        let index = shown.year * 12 + shown.month - 1 + months
                        let next = DayKey(year: index / 12, month: index % 12 + 1, day: 1)
                        let latest = DayKey(snapshot.usage.day)!
                        month = next.year == latest.year && next.month == latest.month ? nil : next
                    }
                },
                unit: Bindable(store).unit.animation(.change), lockScreen: store.lockScreen, comesFirst: store.comesFirst,
                remind: store.remind),
            bannerHeight: PageLabel.height(label),
            moves: [ahead, day, month, store.unit, store.focus, now] as [AnyHashable?]
        ) {
            PageLabel(text: label)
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

    private func usage(_ snapshot: QuotaSnapshot, _ home: HomeModel?) -> UsageModel {
        var model = UsageModel(snapshot, now: store.now, unit: store.unit, month: month)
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
                    bannerHeight: PageLabel.height(store.label), moves: store.unit
                ) {
                    PageLabel(text: store.label)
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
    @State private var asksToDelete = false

    var body: some View {
        let theme = ThemeRegistry.theme(store.pageTheme)
        let palette = theme.palette(scheme)
        Group {
            if let snapshot = store.snapshot {
                Page(
                    palette, now: store.now,
                    bannerHeight: store.isDemo ? Self.bannerHeight : PageLabel.height(store.label)
                ) {
                    if store.isDemo { DemoBanner(palette: palette) } else { PageLabel(text: store.label) }
                } content: {
                    DevicesScreen(
                        model(snapshot), theme, $0, openAppearance: openAppearance,
                        chooseSource: { id in Task { await store.show(source: id) } },
                        deleteAll: store.isDemo ? nil : { asksToDelete = true })
                }
                .refreshable { await store.refresh() }
            } else {
                // What cannot be shown can still be deleted.
                Waiting(
                    symbol: "laptopcomputer", palette: palette, openAppearance: openAppearance,
                    deleteAll: store.summary?.hasRecords == true ? { asksToDelete = true } : nil)
            }
        }
        .navigationTitle(Copy.devicesTab)
        .toolbarVisibility(.hidden, for: .navigationBar)
        .confirmationDialog(Copy.deleteAll, isPresented: $asksToDelete, titleVisibility: .visible) {
            Button(Copy.deleteAllConfirm, role: .destructive) { Task { await store.erase() } }
        } message: {
            Text(Copy.deleteAllDetail)
        }
        .alert(Copy.deleteAllFailed, isPresented: Bindable(store).couldNotErase) {}
    }

    private func model(_ snapshot: QuotaSnapshot) -> DevicesModel {
        var model = DevicesModel(snapshot, now: store.now, isDemo: store.isDemo, unit: store.unit)
        model.sources = store.macs
        return model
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
    var deleteAll: (() -> Void)?

    var body: some View {
        ContentUnavailableView {
            Label(Copy.headline(.empty, nil, source: "", now: .now), systemImage: symbol)
        } actions: {
            if let openAppearance { Button(Copy.themeAndAppearance, action: openAppearance) }
            if let deleteAll { Button(Copy.deleteAll, role: .destructive, action: deleteAll) }
        }
        .background { palette.background.ignoresSafeArea() }
    }
}
