import MobileCore
import MobileScreens
import MobileThemes
import SwiftUI

struct DetailPage: View {
    let cardID: String
    /// The reading to lead with, when a widget that shows it was tapped.
    var leading: String?
    @Environment(Store.self) private var store
    @Environment(\.colorScheme) private var scheme
    @State private var ahead: Double?
    /// Not kept: a pace the reader tries is gone when the page is.
    @State private var slowdown = 0.0

    var body: some View {
        let theme = ThemeRegistry.theme(store.pageTheme)
        if let snapshot = store.snapshot,
            let model = DetailModel(snapshot, cardID: cardID, now: store.now, focus: leading ?? store.choice.focus)
        {
            let palette = theme.palette(scheme)
            Page(
                palette, now: model.now,
                actions: ThemeActions(
                    lookAhead: $ahead.following(), slowdown: $slowdown.animation(.snappy(duration: 0.2)),
                    lockScreen: store.lockScreen, remind: store.remind),
                bannerHeight: PageLabel.height(store.label), revealDelay: .milliseconds(260),
                moves: [ahead, slowdown]
            ) {
                PageLabel(text: store.label)
            } content: {
                theme.detail(model.slowed(by: slowdown).lookingAhead(ahead), $0)
            }
            .countsFrames(while: ahead != nil, "detail " + store.pageTheme.rawValue)
            .sensoryFeedback(.selection, trigger: ahead) { $1 != nil }
            .navigationTitle(Copy.title(model.hero))
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .principal) { DetailTitle(model, palette) } }
            // This card's state may not be the one the tab bar is tinted for.
            .tint(palette.accent)
        } else {
            // A widget or a notice may lead to what is hidden or gone.
            let palette = theme.palette(scheme)
            ZStack {
                palette.background.ignoresSafeArea()
                if let reason = store.reason(cardID) {
                    VStack(spacing: 6) {
                        Text(reason.title).font(.headline).foregroundStyle(palette.ink)
                        if let hint = reason.hint { Text(hint).font(.subheadline).foregroundStyle(palette.secondary) }
                    }
                    .multilineTextAlignment(.center).padding(32)
                }
            }
        }
    }
}

extension Binding where Value == Double? {
    /// Follows a finger in sixtieths, so that each step can be felt, and goes
    /// back smoothly when it is lifted.
    func following() -> @MainActor (Double?) -> Void {
        { fraction in
            let step = fraction.map { ($0 * 60).rounded() / 60 }
            guard step != wrappedValue else { return }
            withAnimation(step == nil ? .change : .snappy(duration: 0.18)) { wrappedValue = step }
        }
    }
}

struct AppearancePage: View {
    @Environment(Store.self) private var store
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        @Bindable var store = store
        let palette = ThemeRegistry.theme(store.theme).palette(scheme)
        // The thumbnails need figures even before there are any.
        let sample = store.home ?? HomeModel(DemoData.snapshot(now: store.now), now: store.now)
        Page(palette, now: sample.now, moves: [store.theme.rawValue, store.appearance.rawValue], name: "theme") {
            AppearanceScreen(
                themes: ThemeRegistry.all, sample: sample, $0, theme: $store.theme.animation(.change),
                appearance: $store.appearance)
        }
        .navigationTitle(Copy.themeAndAppearance)
        .navigationBarTitleDisplayMode(.inline)
    }
}

struct QuotasPage: View {
    @Environment(Store.self) private var store
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        @Bindable var store = store
        let palette = ThemeRegistry.theme(store.pageTheme).palette(scheme)
        Group {
            if let everything = store.everything {
                Page(palette, now: store.now, moves: store.choice) {
                    QuotasScreen(everything, palette, $0, choice: $store.choice, marks: $store.ownMarks)
                }
            } else {
                palette.background.ignoresSafeArea()
            }
        }
        .navigationTitle(Copy.quotasShown)
        .navigationBarTitleDisplayMode(.inline)
        .tint(palette.accent)
    }
}
