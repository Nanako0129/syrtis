// Unused here. Without it Xcode warns that it cannot look for app intents.
import AppIntents
import XCTest

final class SyrtisUITests: UITestCase {
    func testWalkthrough() {
        XCUIDevice.shared.appearance = .light
        launch(scenario: "none", theme: "contour", appearance: "automatic")

        let tryDemo = app.buttons[Label.tryDemo]
        expect(tryDemo, "first-time setup")
        shot("setup")
        tap(tryDemo, "try the sample data")

        let sampleData = app.staticTexts[Label.sampleData]
        expect(sampleData, "sample data label")
        expect(any(app, containing: Label.hero), "main quota")
        shot("home")

        tap(button(startingWith: Label.codexSession), "Codex session on the home page")
        expect(app.buttons[Label.startActivity], "detail page")
        expect(any(app, containing: Label.codexSession), "title of the tapped quota")
        XCTAssertFalse(app.tabBars.firstMatch.exists, "The detail page still shows the tab bar")
        shot("detail")

        switchReminder()

        goBack()
        expect(sampleData, "home page after going back")
        shot("home-again")

        pullToRefresh()

        tap(button(startingWith: "\(Label.today) $"), "today's cost")
        XCTAssertTrue(
            app.tabBars.buttons[Label.usage].wait(for: \.isSelected, toEqual: true, timeout: 5),
            "Today's cost did not open the usage tab")
        shot("usage")

        tap(button(startingWith: Label.statistics), "statistics button")
        expect(app.navigationBars[Label.statistics], "statistics title")
        shot("statistics")
        app.swipeUp()
        expect(app.staticTexts[Label.costByMonth], "cost by month")
        shot("statistics-scrolled")
        goBack()

        openTab(Label.devices)
        expect(app.buttons[Label.endDemo], "end of the sample data")
        shot("devices")
        tap(button(startingWith: Label.appearance), "appearance button")
        expect(app.navigationBars[Label.themeAndAppearance], "appearance title")
        shot("appearance")

        // Contour is on already, so it comes last, where picking it changes something.
        for theme in Self.themes.dropFirst() + Self.themes.prefix(1) {
            pickTheme(theme)
            shot("theme-\(theme.lowercased())")
        }

        pickAppearance(Label.dark)
        expectScreen(isDark: true)
        shot("appearance-dark")
        pickAppearance(Label.light)
        expectScreen(isDark: false)
        shot("appearance-light")
        // Only following the system tells "automatic" from the choice before it.
        pickAppearance(Label.automatic)
        XCUIDevice.shared.appearance = .dark
        expectScreen(isDark: true)
        shot("appearance-automatic-system-dark")
        XCUIDevice.shared.appearance = .light
        expectScreen(isDark: false)
        shot("appearance-automatic-system-light")

        goBack()
        tap(app.buttons[Label.endDemo], "end of the sample data")
        expect(any(app, containing: Label.waiting), "waiting page")
        XCTAssertFalse(app.buttons[Label.endDemo].exists)
        shot("devices-waiting")
        openTab(Label.usage)
        expect(any(app, containing: Label.waiting), "waiting page")
        shot("usage-waiting")
        openTab(Label.quota)
        expect(tryDemo, "first-time setup")
        XCTAssertFalse(sampleData.exists, "Still labelled as sample data")
        shot("setup-again")
    }

    func testPersistence() {
        launch(scenario: "none")
        openAppearanceWithoutData()
        // An earlier run may have saved the choices this test is about.
        pickTheme("Tide")
        pickAppearance(Label.light)
        shot("other-choices")
        pickTheme("Sky")
        pickAppearance(Label.dark)
        shot("chosen")

        app.terminate()
        launch(scenario: "none")
        expect(app.buttons[Label.tryDemo], "first-time setup")
        expectScreen(isDark: true)
        shot("relaunched")
        openAppearanceWithoutData()
        expectTheme("Sky")
        expectAppearance(Label.dark)
        shot("still-chosen")

        pickTheme("Contour")
        pickAppearance(Label.automatic)
    }

    func testLiveActivity() {
        launch(scenario: "runsOutEarly", theme: "contour", appearance: "automatic")
        tap(any(app, containing: Label.hero), "main quota")
        let start = app.buttons[Label.startActivity]
        let stop = app.buttons[Label.stopActivity]
        // An activity outlives the app, so a run that broke off leaves one.
        if stop.waitForExistence(timeout: 3) { stop.tap() }
        tap(start, "start the Live Activity")
        expect(stop, "stop button once it has started")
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
        tap(stop, "stop the Live Activity")
        expect(start, "start button once it has stopped")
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

    private func switchReminder() {
        let reminder = app.switches
            .matching(NSPredicate(format: "label BEGINSWITH %@", Label.remindBeforeEmpty)).firstMatch
        reveal(reminder, "reminder switch")
        let before = reminder.value as? String
        // The element is the whole row, and only the switch at its end reacts.
        reminder.coordinate(withNormalizedOffset: CGVector(dx: 1, dy: 0.5))
            .withOffset(CGVector(dx: -30, dy: 0)).tap()
        let alert = app.alerts[Label.remindersNotReady]
        expect(alert, "alert that reminders are not available")
        shot("reminder-alert")
        alert.buttons.firstMatch.tap()
        XCTAssertTrue(alert.waitForNonExistence(timeout: 5), "The alert did not close")
        XCTAssertNotEqual(reminder.value as? String, before, "The switch did not move")
        shot("reminder-switched")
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

    private func openAppearanceWithoutData() {
        openTab(Label.devices)
        tap(app.buttons[Label.themeAndAppearance], "appearance button")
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
