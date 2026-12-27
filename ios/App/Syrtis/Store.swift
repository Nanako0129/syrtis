import Foundation
import MobileCore
import MobileScreens
import SwiftUI
import Observation
import WidgetKit

enum HomeFocus: String, CaseIterable { case quota, usage }

@Observable @MainActor
final class Store {
    static let shared = Store()

    /// What the reader has chosen to see of `everything`, for every page.
    private(set) var snapshot: QuotaSnapshot? { didSet { loads += 1 } }
    /// What the computer sent, for the page where that is chosen.
    private(set) var everything: QuotaSnapshot?
    /// Of the computer on screen. One made on sample data ends with it.
    var choice: QuotaChoice {
        get { chosen }
        set {
            guard newValue != chosen, let everything else { return }
            chosen = newValue
            if !isDemo { newValue.save(PhoneSync.defaults, source: everything.source.id) }
            show(everything, at: .now)
            guard !isDemo else { return }
            WidgetCenter.shared.reloadAllTimelines()
            Task { if let snapshot { await activities.update(snapshot, focus: chosen.focus, now: now) } }
            reminders.update(everything, chosen, marks(everything))
            tellWatch()
        }
    }
    private var chosen = QuotaChoice()
    /// What the reader calls their accounts on widgets, by account.
    var ownMarks: [String: String] = [:] {
        didSet {
            guard ownMarks != oldValue, !isDemo, let everything, marksOf == everything.source.id else { return }
            AccountMarks.save(ownMarks, PhoneSync.defaults, source: everything.source.id)
            draw(at: now)
            WidgetCenter.shared.reloadAllTimelines()
            reminders.update(everything, choice, marks(everything))
            tellWatch()
        }
    }
    /// The computer they belong to, set after them: reading them is no change.
    @ObservationIgnored private var marksOf: String?
    private func marks(_ snapshot: QuotaSnapshot) -> AccountMarks { AccountMarks(snapshot, own: ownMarks) }
    let reminders = Reminders()
    /// The reading of a notice that was tapped.
    var tapped: String?
    /// Counts snapshots, so the redraw schedule restarts with each one.
    private(set) var loads = 0
    /// The moment every screen is drawn for. A view that reads this, or `home`,
    /// is rebuilt every minute.
    private(set) var now = Date.now
    private(set) var home: HomeModel?
    let activities = LiveActivities()

    /// Nil when the reader has not asked for sample data.
    private(set) var scenario: DemoScenario?
    /// The reader's choice. `pageTheme` follows a moment later.
    var theme: ThemeID {
        didSet {
            save(theme.rawValue, .theme)
            tellWatch()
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
    }

    var isDemo: Bool { scenario != nil }

    // MARK: Data

    /// Nil until the cache has been read once.
    private(set) var summary: CacheSummary?
    /// Setup would flash by while what is held is being read.
    var isLoading: Bool { !isDemo && summary == nil && PhoneSync.shared != nil }
    var setupReason: SetupReason { summary.map(SetupReason.init) ?? .notStarted }
    /// The line above every page.
    var label: String? {
        guard !isDemo, var summary else { return isDemo ? Copy.demoNotice : nil }
        // A hidden account is not one to report on.
        summary.shown = summary.shown?.showing(choice)
        return PageNotice(summary)?.text
    }
    /// On the page with the button it speaks of.
    var quotaLabel: String? {
        snapshot?.cards.isEmpty == true && everything?.cards.isEmpty == false ? Copy.allHidden : label
    }
    var macs: [KnownMac] { isDemo ? [] : summary?.macs ?? [] }
    /// The last try to delete everything did not get that far.
    var couldNotErase = false
    @ObservationIgnored private var isSubscribed = false

    func showDemo(_ scenario: DemoScenario) async {
        self.scenario = scenario
        save(scenario.rawValue, .scenario)
        // What is on screen stays until this replaces it, so the one turns
        // into the other.
        // Not `refresh`, which may still be waiting for iCloud.
        await load()
    }

    func endDemo() async {
        scenario = nil
        save(nil, .scenario)
        show(summary?.shown, at: .now)
        await activities.stopAll()
        await refresh()
    }

    @ObservationIgnored private var refreshing: Task<Void, Never>?

    /// On its own: a view that asks is often rebuilt by the first answer, which
    /// cancels its task and would pass for a failed fetch.
    func refresh() async {
        if let refreshing { return await refreshing.value }
        let work = Task { await load() }
        refreshing = work
        await work.value
        refreshing = nil
    }

    /// Shows what is held at once, then what iCloud has. A failed fetch keeps
    /// the last good snapshot.
    private func load() async {
        if let scenario {
            let now = Date.now
            let sample = DemoData.snapshot(scenario, now: now)
            show(sample, at: now)
            if let snapshot { await activities.update(snapshot, focus: chosen.focus, now: now) }
            return
        }
        guard let sync = PhoneSync.shared else { return }
        if let summary {
            // It has been on screen since the last time.
            let seen = summary.notices.filter { if case .replaced = $0 { true } else { false } }
            if !seen.isEmpty { await take(sync.acknowledge(seen)) }
        } else {
            await take(sync.held())
        }
        await take(sync.refresh())
        // Each time until it works: it can fail by itself, and nobody is told.
        defer { if isSubscribed, !UIApplication.shared.isRegisteredForRemoteNotifications { UIApplication.shared.registerForRemoteNotifications() } }
        guard !isSubscribed, summary?.state == .showing || summary?.state == .nothing else { return }
        isSubscribed = (try? await sync.subscribe()) != nil
        #if DEBUG
            CloudLog.add("subscribed \(isSubscribed)")
        #endif
    }

    /// For a widget of another computer's account: that computer comes on screen.
    func bring(_ cardID: String) async {
        // A tap may be what started the app, before anything was read.
        if !isDemo, summary == nil { await take(PhoneSync.shared?.held()) }
        guard !isDemo, everything?.cards.contains(where: { $0.id == cardID }) != true,
            let owner = summary?.snapshots.first(where: { $0.cards.contains { $0.id == cardID } })
        else { return }
        await show(source: owner.source.id)
    }

    /// Why an account that was asked for is not on its page.
    func reason(_ cardID: String, _ reading: String?) -> (title: String, hint: String?)? {
        guard !isLoading else { return nil }
        guard !isDemo else { return (Copy.demoNotice, nil) }
        guard let everything else { return (Copy.headline(.empty, nil, source: "", now: now), nil) }
        func gap(_ scope: WidgetScope) -> WidgetContent.Gap? {
            WidgetSource(scope, shown: everything, snapshots: summary?.snapshots ?? [], defaults: PhoneSync.defaults).content(at: now).gap
        }
        // The account by its name, else the one quota of it that was asked for.
        return (gap(.login(cardID)) ?? reading.flatMap { gap(.picked([$0])) }).map(Copy.gapText)
    }

    func show(source id: String) async { await take(PhoneSync.shared?.show(id)) }

    /// Deletes what every Mac wrote to iCloud, and with it what is held here.
    func erase() async {
        guard let answer = await PhoneSync.shared?.erase() else { return }
        couldNotErase = !answer.isGone
        if answer.isGone { UserDefaults.standard.set(Date.now, forKey: Self.erasedKey) }
        await take(answer.summary)
    }

    private func take(_ new: CacheSummary?) async {
        guard let new else { return }
        let before = summary?.snapshots
        summary = new
        // Sample data stays on screen until the reader ends it.
        guard !isDemo else { return }
        let old = everything
        show(new.shown, at: .now)
        #if DEBUG
            if let hero = home?.hero {
                CloudLog.add(
                    "main \(hero.kind) pinned=\(choice.focus == hero.id) pace=\(hero.paceDelta != nil) reset=\(hero.resetsAt != nil) length=\(hero.durationSeconds != nil) stale=\(hero.isStale) movable=\(hero.canLookAhead(from: now))")
            }
        #endif
        let cleared = new.notices.filter { if case .cleared = $0 { true } else { false } }
        if !cleared.isEmpty {
            await activities.stopAll()
            // Of data that is no longer here.
            reminders.removeAll()
            WidgetNames.forget(PhoneSync.defaults)
        }
        if let shown = new.shown {
            // Only with every computer's snapshot at hand can an account be gone.
            let all = new.snapshots.count == new.macs.count ? Set(new.snapshots.flatMap(\.cards).map(\.id)) : nil
            reminders.update(shown, choice, marks(shown), all: all)
        }
        if let snapshot { await activities.update(snapshot, focus: chosen.focus, now: now) }
        drawWidgets(new, isNew: old != new.shown || before != new.snapshots, isCleared: !cleared.isEmpty)
        if !cleared.isEmpty { summary = await PhoneSync.shared?.acknowledge(cleared) ?? summary }
        tellWatch()
    }

    private static let erasedKey = "settings.erasedAt"
    let watch = WatchLink()
    /// The Watch does as the phone does. Sample data stays here.
    private func tellWatch() {
        guard !isDemo, let summary else { return }
        watch.send(settingsForWatch(summary))
    }
    /// Also right after a start in the background, when nothing is loaded yet.
    func settingsForWatch() async -> WatchSettings? {
        if let summary { return settingsForWatch(summary) }
        return await PhoneSync.shared?.held().map(settingsForWatch)
    }
    private func settingsForWatch(_ summary: CacheSummary) -> WatchSettings {
        WatchSettings(
            theme: theme, shown: summary.shown?.source.id, computers: summary.macs.map(\.id),
            erasedAt: UserDefaults.standard.object(forKey: Self.erasedKey) as? Date, PhoneSync.defaults)
    }

    @ObservationIgnored private var isOwed = false
    private func drawWidgets(_ held: CacheSummary, isNew: Bool, isCleared: Bool) {
        let next = WidgetDrawing(held.shown, others: held.snapshots, at: .now)
        let isInFront = UIApplication.shared.applicationState == .active
        // One that was put off is made up for as soon as it is due or free.
        let isNew = isNew || isOwed
        let isDue = isNew && WidgetDrawing.last(PhoneSync.defaults)?.isOutdated(by: next, isFree: isInFront) ?? true
        #if DEBUG
            CloudLog.add("widgets drawn=\(isDue || isCleared) front=\(isInFront)")
        #endif
        isOwed = isNew && !isDue && !isCleared
        guard isDue || isCleared else { return }
        next.save(PhoneSync.defaults)
        WidgetCenter.shared.reloadAllTimelines()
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

    @ObservationIgnored private var wasDemo = false

    private func show(_ new: QuotaSnapshot?, at date: Date) {
        if let new, new.source.id != everything?.source.id || isDemo != wasDemo {
            chosen = isDemo ? QuotaChoice() : QuotaChoice(PhoneSync.defaults, source: new.source.id)
            marksOf = nil
            ownMarks = isDemo ? [:] : AccountMarks.own(PhoneSync.defaults, source: new.source.id)
            marksOf = new.source.id
            wasDemo = isDemo
        }
        everything = new
        snapshot = new?.showing(choice)
        draw(at: date)
    }

    private func draw(at date: Date) {
        withAnimation(.change) {
            now = date
            home = snapshot.map { HomeModel($0, now: date, focus: choice.focus).lettered(marks(everything ?? $0)) }
            // Not the same as waiting for the computer.
            if home?.hero == nil, everything?.isAllHidden(by: choice) == true { home?.state = .hidden }
        }
    }

    private func nextRedraw(after date: Date) -> Date {
        let minute = Date(
            timeIntervalSinceReferenceDate: (date.timeIntervalSinceReferenceDate / 60).rounded(.down) * 60 + 60)
        return min(minute, snapshot?.transitionDates(after: date).first ?? minute)
    }

    /// Nil as well when `leading`, which a widget or a notice asked for, is not to
    /// be seen: another quota in its place would pass for it.
    func detail(_ cardID: String, leading: String?) -> DetailModel? {
        guard let snapshot, let model = DetailModel(snapshot, cardID: cardID, now: now, focus: leading ?? choice.focus),
            leading == nil || leading == model.actual.id
        else { return nil }
        return model.lettered(marks(everything ?? snapshot))
    }
    /// Before a tab is shown, and once a choice has stood for a while.
    func settleTheme() {
        settling?.cancel()
        if pageTheme != theme { pageTheme = theme }
    }

    /// Whether a reading was chosen to come first, and the way to change it.
    func comesFirst(_ reading: WindowReading) -> Binding<Bool>? {
        Binding { self.choice.focus == reading.id } set: { isOn in
            withAnimation(.change) { self.choice.focus = isOn ? reading.id : nil }
        }
    }

    /// Whether a notice was asked for, and the way to ask. Sample data has no
    /// reset to wait for.
    func remind(_ reading: WindowReading) -> Binding<Bool>? {
        guard !isDemo, let at = reading.resetsAt, at > now else { return nil }
        return Binding { self.reminders.contains(reading.id) } set: { isOn in
            guard isOn else { return self.reminders.remove(reading.id) }
            guard let everything = self.everything else { return }
            let named = everything.named(self.choice, self.marks(everything), now: .now).first { $0.id == reading.id }
            Task { await self.reminders.add(named ?? reading) }
        }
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
                    snapshot, cardID: cardID, focus: self.chosen.focus, theme: self.theme, isDemo: self.isDemo, now: .now)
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
