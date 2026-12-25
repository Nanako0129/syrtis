import Foundation
import MobileCore
import MobileScreens
import SwiftUI
import Observation

enum HomeFocus: String, CaseIterable { case quota, usage }

@Observable @MainActor
final class Store {
    private(set) var snapshot: QuotaSnapshot? { didSet { loads += 1 } }
    /// Counts snapshots, so the redraw schedule restarts with each one.
    private(set) var loads = 0
    /// The moment every screen is drawn for. A view that reads this, or `home`,
    /// is rebuilt every minute.
    private(set) var now = Date.now
    private(set) var home: HomeModel?
    private(set) var source: (any SnapshotSource)?
    let activities = LiveActivities()

    /// Nil when there is no sample data, and so no data at all for now.
    private(set) var scenario: DemoScenario?
    /// The reader's choice. `pageTheme` follows a moment later.
    var theme: ThemeID {
        didSet {
            save(theme.rawValue, .theme)
            settling?.cancel()
            settling = Task { [weak self] in
                try? await Task.sleep(for: .milliseconds(700))
                if !Task.isCancelled { self?.settleTheme() }
            }
        }
    }
    /// What the three tabs are drawn in. Built anew in another theme they took
    /// the first frames of the animation the choice is shown with, though none
    /// of them is on screen where it is made.
    private(set) var pageTheme: ThemeID
    @ObservationIgnored private var settling: Task<Void, Never>?
    var appearance: AppearanceChoice { didSet { save(appearance.rawValue, .appearance) } }
    /// What the first page puts first.
    var focus: HomeFocus { didSet { save(focus.rawValue, .focus) } }
    var unit: UsageUnit { didSet { save(unit.rawValue, .unit) } }

    init() {
        let saved = UserDefaults.standard
        func value<T: RawRepresentable>(_ key: Key) -> T? where T.RawValue == String {
            (LaunchArguments.value(key.rawValue) ?? saved.string(forKey: key.stored)).flatMap {
                T(rawValue: $0)
            }
        }
        let chosen: ThemeID = value(.theme) ?? .contour
        theme = chosen
        pageTheme = chosen
        appearance = value(.appearance) ?? .automatic
        focus = value(.focus) ?? .quota
        unit = value(.unit) ?? .cost
        scenario = value(.scenario)
        source = scenario.map(DemoSource.init)
    }

    var isDemo: Bool { source?.isDemo ?? false }

    // MARK: Data

    func showDemo(_ scenario: DemoScenario) async {
        self.scenario = scenario
        save(scenario.rawValue, .scenario)
        source = DemoSource(scenario: scenario)
        // What is on screen stays until its replacement is loaded, so the one
        // turns into the other.
        await refresh()
    }

    func endDemo() async {
        scenario = nil
        save(nil, .scenario)
        source = nil
        show(nil, at: .now)
        await activities.stopAll()
    }

    /// Keeps the last good snapshot when the source fails.
    func refresh() async {
        guard let source else { return }
        let asked = scenario
        let loaded = try? await source.load(now: .now)
        // The answer to a source that has since been replaced is not shown.
        guard asked == scenario, self.source != nil else { return }
        show(loaded ?? snapshot, at: .now)
        if let snapshot { await activities.update(snapshot, now: now) }
    }

    /// Runs while the app is in front: redraws every minute and at each moment
    /// the snapshot starts to read differently.
    func keepTime() async {
        while !Task.isCancelled {
            let next = nextRedraw(after: .now)
            do { try await Task.sleep(for: .seconds(next.timeIntervalSinceNow)) } catch { return }
            // Waking a hair early must not land before the transition.
            draw(at: max(.now, next))
        }
    }

    private func show(_ new: QuotaSnapshot?, at date: Date) {
        snapshot = new
        draw(at: date)
    }

    private func draw(at date: Date) {
        withAnimation(.change) {
            now = date
            home = snapshot.map { HomeModel($0, now: date) }
        }
    }

    private func nextRedraw(after date: Date) -> Date {
        let minute = Date(
            timeIntervalSinceReferenceDate: (date.timeIntervalSinceReferenceDate / 60).rounded(.down) * 60 + 60)
        return min(minute, snapshot?.transitionDates(after: date).first ?? minute)
    }

    /// Before a tab is shown, and once a choice has stood for a while.
    func settleTheme() {
        settling?.cancel()
        if pageTheme != theme { pageTheme = theme }
    }

    /// Whether a card is on the Lock Screen, and the way to change it. Nil when
    /// the reader has turned Live Activities off for the app.
    func lockScreen(_ cardID: String) -> Binding<Bool>? {
        guard activities.isAllowed || activities.cards.contains(cardID) else { return nil }
        return Binding {
            self.activities.cards.contains(cardID)
        } set: { isOn in
            if !isOn {
                Task { await self.activities.stop(cardID: cardID) }
            } else if let snapshot = self.snapshot {
                self.activities.start(
                    snapshot, cardID: cardID, theme: self.theme, isDemo: self.isDemo, now: .now)
            }
        }
    }

    // MARK: Settings

    private enum Key: String {
        case theme, appearance, scenario, focus, unit
        var stored: String { "settings." + rawValue }
    }

    private func save(_ value: Any?, _ key: Key) {
        UserDefaults.standard.set(value, forKey: key.stored)
    }
}

/// `-theme sky -appearance dark -scenario critical -focus usage -unit tokens -tab statistics`,
/// for opening a debug build on a given screen. They are never saved.
enum LaunchArguments {
    static func value(_ name: String) -> String? {
        #if DEBUG
            UserDefaults.standard.volatileDomain(forName: UserDefaults.argumentDomain)[name] as? String
        #else
            nil
        #endif
    }
}
