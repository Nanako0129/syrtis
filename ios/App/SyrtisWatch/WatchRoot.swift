import MobileCore
import MobileThemes
import MobileWatch
import SwiftUI
import WatchKit

struct WatchRoot: View {
    private enum Page: Hashable { case home, usage, quotas }
    private enum Route: Hashable {
        /// A reading, moved through time.
        case ahead(String)
        case models
    }
    @Environment(WatchStore.self) private var store
    @Environment(\.isLuminanceReduced) private var isDimmed
    @State private var page = Page.home
    @State private var path: [Route] = []

    private var look: WatchLook { WatchLook(ThemeRegistry.theme(store.theme), isDimmed: isDimmed) }

    var body: some View {
        NavigationStack(path: $path) {
            // Every minute, also with the wrist down: a clock time that has
            // passed must not stay.
            TimelineView(.everyMinute) { time in
                if let source = store.source { pages(source.content(at: time.date), source) } else { empty }
            }
            .navigationDestination(for: Route.self) { route in
                TimelineView(.everyMinute) { time in
                    if let source = store.source { destination(route, source, time.date) } else { empty }
                }
            }
        }
        .tint(look.palette.accent)
        .onOpenURL { url in
            switch AppLink(url) {
            case .usage: (page, path) = (.usage, [])
            case .some(let link): path = link.readingID.map { [.ahead($0)] } ?? []
            case nil: break
            }
        }
    }

    private func pages(_ content: WidgetContent, _ source: WidgetSource) -> some View {
        TabView(selection: $page) {
            Group {
                if let gap = content.gap {
                    WatchNote(Copy.gapText(gap).title, Copy.gapText(gap).hint, look)
                } else if let first = content.home.hero {
                    Button { path = [.ahead(first.id)] } label: {
                        WatchHome(first, next: content.next, isPinned: store.pinned == first.id, now: content.now, look).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain).ignoresSafeArea()
                }
            }
            .tag(Page.home)
            Button { path = [.models] } label: { WatchUsage(source.everything, now: content.now, look).contentShape(Rectangle()) }
                .buttonStyle(.plain).ignoresSafeArea()
                .tag(Page.usage)
            // Last, for it is longer than the screen.
            List(content.readings) { reading in
                NavigationLink(value: Route.ahead(reading.id)) { WatchRow(reading, now: content.now, look) }
            }
            .navigationTitle(Copy.quotaTab).tag(Page.quotas)
        }
        .tabViewStyle(.verticalPage)
    }

    @ViewBuilder private func destination(_ route: Route, _ source: WidgetSource, _ now: Date) -> some View {
        switch route {
        case .ahead(let id):
            let chosen = store.source(for: id) ?? source
            let content = chosen.content(at: now)
            // Hidden on the phone since, or gone.
            if content.gap == nil, let reading = content.home.hero, reading.id == id {
                AheadPage(model: content.home, card: chosen.everything.cards.first { $0.id == reading.cardID }, look: look)
            } else {
                let reason = Copy.gapText(content.gap ?? .gone(name: nil))
                WatchNote(reason.title, reason.hint, look)
            }
        case .models:
            List { WatchModels(source.everything, now: now, look) }.navigationTitle("Tokens")
        }
    }

    private var empty: some View {
        let reason = store.reason
        return WatchNote(
            store.summary == nil ? "" : reason.title,
            store.summary == nil ? nil : reason.steps.first?.title, look)
    }
}

/// One quota and the crown: turning it moves time.
struct AheadPage: View {
    let model: HomeModel
    let card: QuotaCard?
    let look: WatchLook
    /// The way the crown is turned to scroll down is later, as further down is in
    /// any list. SwiftUI counts that as negative.
    private static let later = -1.0
    /// A figure of the future must never be read by accident.
    private static let returns = Duration.seconds(5)

    @Environment(WatchStore.self) private var store
    @Environment(\.isLuminanceReduced) private var isDimmed
    @State private var turn = 0.0
    @State private var ahead: Double?
    @State private var leaving: Task<Void, Never>?
    @State private var showsFacts = false
    @FocusState private var hasCrown: Bool

    var body: some View {
        let moments = model.actual.flatMap { WatchMoments($0, now: model.clock) }
        WatchAhead(model, look, ahead: $ahead)
            .contentShape(Rectangle())
            .onTapGesture { showsFacts = true }
            .focusable(moments != nil).focused($hasCrown)
            .digitalCrownRotation(
                detent: $turn, from: min(0, Self.later), through: max(0, Self.later), by: moments?.step ?? 1, sensitivity: .medium,
                isContinuous: false, isHapticFeedbackEnabled: true, onIdle: { comeBackSoon() })
            .onChange(of: turn) {
                let new = turn == 0 || moments == nil ? nil : min(1, turn / Self.later)
                // A firmer touch where it runs out.
                if let end = moments?.runsOut, ((ahead ?? 0) < end) != ((new ?? 0) < end) { WKInterfaceDevice.current().play(.directionDown) }
                withAnimation(.snappy(duration: 0.18)) { ahead = new }
            }
            .onChange(of: ahead) {
                // Whatever moved it, it does not stay there.
                leaving?.cancel()
                guard let ahead else { return }
                comeBackSoon()
                // Dragged on the strip.
                if abs(ahead * Self.later - turn) > 0.02 { turn = ahead * Self.later }
            }
            .onChange(of: isDimmed) { if isDimmed { comeBack() } }
            .onAppear { hasCrown = true }
            .onDisappear { leaving?.cancel() }
            .toolbar {
                if let moments {
                    ToolbarItem(placement: .topBarTrailing) {
                        Button {
                            // Through the crown's own value, or its next step would jump.
                            turn = (moments.next(after: ahead) ?? 0) * Self.later
                        } label: {
                            // The system fills the button with the accent and draws the
                            // symbol in the same colour.
                            Image(systemName: "forward.end.fill").foregroundStyle(.black)
                        }
                        .accessibilityLabel(Copy.nextMoment)
                        .handGestureShortcut(.primaryAction)
                    }
                }
            }
            .sheet(isPresented: $showsFacts) { if let actual = model.actual { WatchFacts(actual, card, now: model.clock, look, isPinned: isPinned(actual)) } }
            .navigationTitle(model.actual.map(Copy.who) ?? "")
    }

    private func isPinned(_ reading: WindowReading) -> Binding<Bool> {
        Binding { store.pinned == reading.id } set: { store.pin($0 ? reading.id : nil) }
    }

    private func comeBackSoon() {
        leaving?.cancel()
        leaving = Task {
            try? await Task.sleep(for: Self.returns)
            if !Task.isCancelled { comeBack() }
        }
    }
    private func comeBack() {
        leaving?.cancel()
        turn = 0
        withAnimation(.snappy) { ahead = nil }
    }
}
