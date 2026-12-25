// Unused here. Without it Xcode warns that it cannot look for app intents.
import AppIntents
import XCTest

final class SyrtisUITests: UITestCase {
    func testWalkthrough() {
        XCUIDevice.shared.appearance = .light
        launch(scenario: "none", theme: "contour", appearance: "automatic", focus: "quota", unit: "cost")

        let tryDemo = app.buttons[Label.tryDemo]
        expect(tryDemo, "first-time setup")
        shot("setup")
        tap(tryDemo, "try the sample data")

        let sampleData = app.staticTexts[Label.sampleData]
        expect(sampleData, "sample data label")
        expect(mainQuota, "main quota")
        expectSegment(Label.quota)
        for name in [Label.home, Label.statistics, Label.devices] {
            XCTAssertTrue(app.tabBars.buttons[name].exists, "No \(name) tab")
        }
        XCTAssertFalse(app.tabBars.buttons[Label.usage].exists, "Usage still has a tab of its own")
        shot("home")

        visitDetails()
        openDetailsFromMenu()
        pullToRefresh()
        visitUsage()
        visitStatistics()
        visitDevices()
        visitAppearance()

        goBack()
        tap(app.buttons[Label.endDemo], "end of the sample data")
        expect(any(app, containing: Label.waiting), "waiting page")
        XCTAssertFalse(app.buttons[Label.endDemo].exists)
        shot("devices-waiting")
        tap(app.buttons[Label.themeAndAppearance], "appearance button without data")
        expect(app.navigationBars[Label.themeAndAppearance], "appearance title")
        shot("appearance-waiting")
        goBack()
        openTab(Label.statistics)
        expect(any(app, containing: Label.waiting), "waiting page")
        shot("statistics-waiting")
        openTab(Label.home)
        expect(tryDemo, "first-time setup")
        XCTAssertFalse(sampleData.exists, "Still labelled as sample data")
        XCTAssertFalse(app.segmentedControls.firstMatch.exists, "Setup offers quota or usage")
        shot("setup-again")
    }

    func testHoldLooksAhead() {
        launch(scenario: "runsOutEarly", theme: "contour", appearance: "automatic", focus: "quota")
        expect(mainQuota, "main quota")
        let ahead = any(app, containing: Label.leftBy)
        let left = any(app, containing: Label.heroLeft)
        expect(left, "what the main quota has left")
        XCTAssertFalse(ahead.exists, "Looking ahead before being touched")
        shot("before-hold")

        // On the graphic, and to the right, which is forward in time.
        let changed = hold(
            from: mainQuota.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.45)),
            dragTo: mainQuota.coordinate(withNormalizedOffset: CGVector(dx: 0.65, dy: 0.45)),
            shot: "held"
        ) { ahead.exists && !left.exists }
        XCTAssertTrue(changed, "The figure did not change while the quota was held and dragged")

        XCTAssertTrue(ahead.waitForNonExistence(timeout: 5), "Still looking ahead after letting go")
        expect(left, "the present figure after letting go")
        XCTAssertFalse(
            lockScreenSwitch.waitForExistence(timeout: 3), "Letting go of the held quota opened its details")
        shot("released")

        // The control: a plain tap does open them.
        tap(mainQuota, "main quota")
        expect(lockScreenSwitch, "details after a plain tap")
        shot("tapped")
    }

    /// On Tide, whose two terms are buttons of their own. Contour reads its
    /// headline, terms included, as one element.
    func testExplanations() {
        launch(scenario: "runsOutEarly", theme: "tide", appearance: "automatic", screen: "detail")
        expect(lockScreenSwitch, "details opened at launch")
        expectTabBar()
        explain(endingWith: " gap", saying: "nothing left to use", shot: "gap")
        explain(endingWith: " of pace", saying: "using it evenly", shot: "pace")
    }

    func testPersistence() {
        launch(scenario: "runsOutEarly")
        // An earlier run may have saved the choices this test is about.
        openTab(Label.home)
        pickSegment(Label.usage)
        pickSegment(Label.cost)
        pickSegment(Label.quota)
        openAppearance()
        pickTheme("Tide")
        pickSegment(Label.light)
        shot("other-choices")
        pickTheme("Sky")
        pickSegment(Label.dark)
        shot("chosen")
        openTab(Label.home)
        pickSegment(Label.usage)
        pickSegment(Label.tokens)
        shot("chosen-usage")

        app.terminate()
        launch(scenario: "runsOutEarly")
        expectSegment(Label.usage)
        expectSegment(Label.tokens)
        expectScreen(isDark: true)
        shot("relaunched")
        openAppearance()
        expectTheme("Sky")
        expectSegment(Label.dark)
        shot("still-chosen")

        pickTheme("Contour")
        pickSegment(Label.automatic)
        openTab(Label.home)
        pickSegment(Label.cost)
        pickSegment(Label.quota)
    }

    func testLiveActivity() {
        launch(scenario: "runsOutEarly", theme: "contour", appearance: "automatic", focus: "quota")
        tap(mainQuota, "main quota")
        expect(lockScreenSwitch, "Lock Screen switch")
        // An activity outlives the app, so a run that broke off leaves one.
        if lockScreenSwitch(isOn: true).exists { flip(lockScreenSwitch) }
        expect(lockScreenSwitch(isOn: false), "switch off before the start")
        flip(lockScreenSwitch)
        expect(lockScreenSwitch(isOn: true), "switch on once it has started")
        shot("started")

        XCUIDevice.shared.press(.home)
        var isOnIsland = any(springboard, containing: Label.provider).waitForExistence(timeout: 10)
        shot("dynamic-island")
        attachSpringboardTree("home-screen-tree")

        // Left of the island, where the pull opens Notification Center.
        let top = springboard.coordinate(withNormalizedOffset: CGVector(dx: 0.12, dy: 0.002))
        let bottom = springboard.coordinate(withNormalizedOffset: CGVector(dx: 0.12, dy: 0.85))
        top.press(forDuration: 0.05, thenDragTo: bottom, withVelocity: .default, thenHoldForDuration: 0.1)
        // The widget process speaks the simulator's language, so this looks for
        // the name and a time. The island shows no time.
        let isOnLockScreen = springboard.descendants(matching: .any)
            .matching(NSPredicate(format: "label MATCHES %@", "(?s).*\(Label.provider).*[0-9]{2}:[0-9]{2}.*"))
            .firstMatch.waitForExistence(timeout: 10)
        shot("lock-screen")
        attachSpringboardTree("lock-screen-tree")
        // The system asks once, below the first activity.
        let allow = springboard.buttons.matching(NSPredicate(format: "label IN %@", ["Allow", "允許"])).firstMatch
        if allow.waitForExistence(timeout: 2) {
            allow.tap()
            shot("lock-screen-allowed")
        }

        XCUIDevice.shared.press(.home)
        // The island may stay empty until the system's question is answered.
        if !isOnIsland {
            isOnIsland = any(springboard, containing: Label.provider).waitForExistence(timeout: 5)
            shot("dynamic-island-allowed")
        }
        app.activate()
        expect(lockScreenSwitch(isOn: true), "switch still on after coming back")
        flip(lockScreenSwitch)
        expect(lockScreenSwitch(isOn: false), "switch off once it has stopped")
        shot("stopped")

        // Checked last, so that a failure leaves no activity running.
        XCTAssertTrue(isOnIsland, "The island is not in the element tree; compare 02-dynamic-island")
        XCTAssertTrue(isOnLockScreen, "The activity is not in the element tree; compare 03-lock-screen")
    }

    /// Drives the system's widget gallery, which differs between iOS versions:
    /// a step that is not found skips the test instead of failing it.
    func testWidgets() throws {
        launch(scenario: "none", theme: "contour", appearance: "automatic")
        expect(app.buttons[Label.tryDemo], "first-time setup")
        XCUIDevice.shared.press(.home)
        _ = springboard.wait(for: .runningForeground, timeout: 5)

        let widgets = springboard.descendants(matching: .any)
            .matching(NSPredicate(format: "label BEGINSWITH 'Syrtis'"))
        let before = widgets.count
        try addWidget("small", pagesToTurn: 0)
        try addWidget("medium", pagesToTurn: 1)
        // A widget starts as grey bars; its figure says the timeline was read.
        let isDrawn = any(springboard, containing: "48%").waitForExistence(timeout: 30)
        shot("home-screen-settled")
        attachSpringboardTree("home-screen-settled-tree")
        guard widgets.count > before else {
            attachSpringboardTree("home-screen-tree")
            throw XCTSkip("The steps ran, but no new Syrtis element is on the home screen. See the screenshots.")
        }
        XCTAssertTrue(isDrawn, "The widgets are still placeholders; compare home-screen-settled")
    }

    // MARK: Steps

    /// The main quota on the home page, which opens its details.
    private var mainQuota: XCUIElement {
        app.buttons.matching(NSPredicate(format: "label CONTAINS %@", Label.hero)).firstMatch
    }

    private var lockScreenSwitch: XCUIElement {
        app.switches.matching(NSPredicate(format: "label BEGINSWITH %@", Label.showOnLockScreen)).firstMatch
    }

    private func lockScreenSwitch(isOn: Bool) -> XCUIElement {
        app.switches.matching(
            NSPredicate(format: "label BEGINSWITH %@ AND value == %@", Label.showOnLockScreen, isOn ? "1" : "0")
        ).firstMatch
    }

    /// The element is the whole row, and only the switch at its end reacts.
    private func flip(_ toggle: XCUIElement) {
        reveal(toggle, "switch")
        toggle.coordinate(withNormalizedOffset: CGVector(dx: 1, dy: 0.5))
            .withOffset(CGVector(dx: -30, dy: 0)).tap()
    }

    /// The name in a pushed page's navigation bar.
    private func title(_ text: String) -> XCUIElement {
        app.navigationBars.descendants(matching: .any)
            .matching(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
    }

    private func visitDetails() {
        tap(mainQuota, "main quota")
        expect(lockScreenSwitch, "details page")
        expect(title(Label.hero), "title of the tapped quota")
        expectTabBar()
        shot("detail")

        let advice = any(app, containing: Label.slowDownBy)
        expect(advice, "how much slower would last")
        let slider = app.sliders.firstMatch
        reveal(slider, "slower pace")
        slider.adjust(toNormalizedSliderPosition: 1)
        expect(any(app, containing: Label.ifSlower), "the pace being tried")
        expect(any(app, containing: Label.lasts), "that the slower pace lasts")
        XCTAssertFalse(advice.exists, "Still advising after the slider moved")
        shot("detail-slower")

        goBack()
        expect(mainQuota, "home page after going back")
        shot("home-again")
    }

    private func openDetailsFromMenu() {
        let other = button(startingWith: Label.codexSession)
        reveal(other, "Codex session on the home page")
        other.press(forDuration: 1.2)
        let details = app.buttons[Label.showDetails]
        expect(details, "menu of the quota")
        XCTAssertTrue(app.buttons[Label.showOnLockScreen].exists, "The menu has no Lock Screen item")
        shot("menu")
        details.tap()
        expect(title(Label.codexSession), "title of the chosen quota")
        expectTabBar()
        shot("detail-from-menu")
        goBack()
    }

    private func visitUsage() {
        tap(button(startingWith: "\(Label.today) $"), "today's cost")
        expectSegment(Label.usage)
        expectSegment(Label.cost)
        let models = app.staticTexts[Label.todaysModels]
        expect(models, "today's models")
        expect(any(app, containing: Label.listPrice), "note under a cost")
        shot("usage")

        pickSegment(Label.tokens)
        expect(any(app, containing: Label.tokensADay), "average in tokens")
        XCTAssertFalse(any(app, containing: Label.listPrice).exists, "Tokens are still priced")
        shot("usage-tokens")
        pickSegment(Label.cost)
        expect(any(app, containing: Label.listPrice), "note under a cost")

        let next = app.buttons[Label.nextMonth]
        expect(app.staticTexts[monthName(back: 0)], "this month")
        XCTAssertFalse(next.isEnabled, "There is a month after this one")
        tap(app.buttons[Label.previousMonth], "previous month")
        expect(app.staticTexts[monthName(back: 1)], "last month")
        XCTAssertTrue(models.waitForNonExistence(timeout: 5), "Last month shows today's models")
        XCTAssertTrue(next.isEnabled, "No way back to this month")
        shot("usage-last-month")
        tap(next, "next month")
        expect(app.staticTexts[monthName(back: 0)], "this month again")
        expect(models, "today's models again")

        pickSegment(Label.quota)
        expect(mainQuota, "quota after the switch")
        XCTAssertFalse(app.buttons[Label.previousMonth].exists, "Usage is still on screen")
        pickSegment(Label.usage)
        expect(models, "usage after the switch")
        pickSegment(Label.quota)
        shot("quota-again")
    }

    private func monthName(back: Int) -> String {
        let format = DateFormatter()
        format.locale = Locale(identifier: "en_US")
        format.dateFormat = "MMMM"
        // Sample data is read a minute before it is loaded.
        let read = Date.now.addingTimeInterval(-60)
        return format.string(from: Calendar(identifier: .gregorian).date(byAdding: .month, value: -back, to: read)!)
    }

    private func visitStatistics() {
        openTab(Label.statistics)
        expect(app.navigationBars[Label.statistics], "statistics title")
        // The first such text is over the total; the heat map may have one too.
        let since = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", Label.since)).firstMatch
        expect(since, "span of the total")
        let span = app.staticTexts[since.label]
        shot("statistics")

        // The map is only a drawing to the system, so it is found from the
        // legend under it: the middle of the grid is about 58 points higher.
        let legend = any(app, containing: Label.highestDay)
        reveal(legend, "legend of the heat map")
        let grid = legend.coordinate(withNormalizedOffset: .zero)
            .withOffset(CGVector(dx: legend.frame.width / 2, dy: -58))
        let isRead = hold(from: grid, dragTo: grid.withOffset(CGVector(dx: 30, dy: 0)), shot: "statistics-held") {
            !span.exists
        }
        XCTAssertTrue(isRead, "Holding the heat map did not name a day")
        expect(span, "the whole span after letting go")

        expect(app.staticTexts[Label.costByMonth], "cost by month")
        let name = monthName(back: 1)
        let month = app.descendants(matching: .any)
            .matching(NSPredicate(format: "label BEGINSWITH %@", "\(name), ")).firstMatch
        reveal(month, "last month's stack")
        // "November, $1,234.56", or with the days it covers between the two.
        let amount = month.label.components(separatedBy: ", ").last ?? ""
        month.tap()
        expect(app.staticTexts[name], "the chosen month over the total")
        expect(app.staticTexts[amount], "the chosen month's amount")
        XCTAssertFalse(span.exists, "The total still covers everything")
        shot("statistics-month")
        month.tap()
        expect(span, "the whole span after choosing the month again")

        pickSegment(Label.tokens)
        expect(app.staticTexts[Label.tokensByMonth], "tokens by month")
        shot("statistics-tokens")
        openTab(Label.home)
        pickSegment(Label.usage)
        // The unit is one choice for every page.
        expectSegment(Label.tokens)
        pickSegment(Label.cost)
        pickSegment(Label.quota)
    }

    private func visitDevices() {
        openTab(Label.devices)
        expect(app.buttons[Label.endDemo], "end of the sample data")
        let share = any(app, containing: Label.ofAllComputers)
        XCTAssertFalse(share.exists, "A computer's details show before a tap")
        shot("devices")
        tap(
            app.buttons.matching(NSPredicate(format: "label CONTAINS %@", "Windows PC")).firstMatch,
            "a computer")
        expect(share, "its share of the use")
        shot("device-popover")
        dismissPopover()
        XCTAssertTrue(share.waitForNonExistence(timeout: 5), "A computer's details did not close")
    }

    private func visitAppearance() {
        openAppearance()
        shot("appearance")

        // Contour is on already, so it comes last, where picking it changes something.
        for theme in Self.themes.dropFirst() + Self.themes.prefix(1) {
            pickTheme(theme)
            shot("theme-\(theme.lowercased())")
            openTab(Label.home)
            expect(button(startingWith: "\(Label.today) $"), "home page in \(theme)")
            shot("home-\(theme.lowercased())")
            openTab(Label.devices)
            expectTheme(theme)
        }

        pickSegment(Label.dark)
        expectScreen(isDark: true)
        shot("appearance-dark")
        pickSegment(Label.light)
        expectScreen(isDark: false)
        shot("appearance-light")
        // Only following the system tells "automatic" from the choice before it.
        pickSegment(Label.automatic)
        XCUIDevice.shared.appearance = .dark
        expectScreen(isDark: true)
        shot("appearance-automatic-system-dark")
        XCUIDevice.shared.appearance = .light
        expectScreen(isDark: false)
        shot("appearance-automatic-system-light")
    }

    private func explain(endingWith end: String, saying words: String, shot name: String) {
        let explanation = any(app, containing: words)
        XCTAssertFalse(explanation.exists, "Explained before being asked")
        tap(app.buttons.matching(NSPredicate(format: "label ENDSWITH %@", end)).firstMatch, "term\(end)")
        expect(explanation, "explanation of\(end)")
        shot("explanation-\(name)")
        dismissPopover()
        XCTAssertTrue(explanation.waitForNonExistence(timeout: 5), "The explanation did not close")
    }

    /// Sample data is always a minute old when it is loaded, so a refresh only
    /// shows once the page has aged past that. This takes up to 90 seconds.
    private func pullToRefresh() {
        let justRead = any(app, containing: Label.justRead)
        XCTAssertTrue(justRead.waitForNonExistence(timeout: 120), "The age of the reading never changed")
        shot("home-aged")
        let top = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.25))
        let bottom = app.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.85))
        top.press(forDuration: 0.05, thenDragTo: bottom)
        expect(justRead, "a new reading after pulling down")
        shot("home-refreshed")
    }

    private func openAppearance() {
        openTab(Label.devices)
        tap(button(startingWith: Label.appearance), "appearance button")
        expect(app.navigationBars[Label.themeAndAppearance], "appearance title")
    }

    /// The simulator's own language names these buttons, not the app's.
    private func addWidget(_ size: String, pagesToTurn: Int) throws {
        // Above the dock, where a new simulator has no icons.
        springboard.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.72)).press(forDuration: 1.5)
        let edit = systemButton(["Edit", "編輯"])
        if !edit.waitForExistence(timeout: 3) {
            // The press landed on an icon and opened its menu.
            try systemTap(systemButton(["Edit Home Screen", "編輯主畫面"]), "Edit Home Screen")
        }
        try systemTap(edit, "Edit")
        try systemTap(systemButton(["Add Widget", "加入小工具"]), "Add Widget in the Edit menu")

        let search = springboard.searchFields.firstMatch
        try systemTap(search, "widget search field")
        search.typeText("Syrtis")
        shot("\(size)-search")
        try systemTap(
            springboard.cells.matching(NSPredicate(format: "label BEGINSWITH 'Syrtis'")).firstMatch,
            "Syrtis in the widget list")

        let add = springboard.buttons
            .matching(NSPredicate(format: "label CONTAINS 'Add Widget' OR label CONTAINS '加入小工具'")).firstMatch
        guard add.waitForExistence(timeout: 5) else { try skip("Add Widget below the preview") }
        for _ in 0..<pagesToTurn { springboard.swipeLeft() }
        shot("\(size)-gallery")
        try systemTap(add, "Add Widget below the preview")
        guard add.waitForNonExistence(timeout: 5) else { try skip("the home screen after adding") }
        XCUIDevice.shared.press(.home)
        _ = edit.waitForNonExistence(timeout: 5)
        shot("\(size)-on-home-screen")
    }

    private func systemButton(_ labels: [String]) -> XCUIElement {
        springboard.buttons.matching(NSPredicate(format: "label IN %@", labels)).firstMatch
    }

    private func systemTap(_ element: XCUIElement, _ what: String) throws {
        guard element.waitForExistence(timeout: 5), element.isHittable else { try skip(what) }
        element.tap()
    }

    private func skip(_ what: String) throws -> Never {
        shot("stopped-here")
        attachSpringboardTree("home-screen-tree")
        XCUIDevice.shared.press(.home)
        XCUIDevice.shared.press(.home)
        throw XCTSkip("The system's widget gallery did not show: \(what)")
    }
}
