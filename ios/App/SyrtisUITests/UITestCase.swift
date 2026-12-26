import XCTest

/// What the app says in English, as in
/// Sources/MobileCore/Resources/en.lproj/Localizable.strings.
enum Label {
    static let home = "Home"
    static let quota = "Quota"
    static let usage = "Usage"
    static let cost = "Cost"
    static let tokens = "Tokens"
    static let devices = "Devices"
    static let statistics = "Statistics"
    static let appearance = "Appearance"
    static let themeAndAppearance = "Theme and appearance"
    static let automatic = "Automatic"
    static let light = "Light"
    static let dark = "Dark"
    static let waiting = "Waiting for your Mac"
    static let tryDemo = "Try it with sample data"
    static let sampleData = "Sample data"
    static let endDemo = "Stop showing sample data"
    static let costByMonth = "Cost by month"
    static let tokensByMonth = "Tokens by month"
    static let today = "Today"
    static let todaysModels = "Today's models"
    static let listPrice = "at API list prices"
    static let tokensADay = "tokens a day"
    static let previousMonth = "Previous month"
    static let nextMonth = "Next month"
    static let since = "Since "
    static let highestDay = "Highest day"
    static let ofAllComputers = "of the use on all computers"
    static let showOnLockScreen = "Show on the Lock Screen"
    static let showDetails = "Show details"
    static let slowDownBy = "Slow down by "
    static let ifSlower = "If you slow down by "
    static let lasts = "Lasts to the reset"
    /// Before a moment, while the reader looks ahead.
    static let leftBy = "Left by "
    /// What the main quota of `runsOutEarly` has left.
    static let heroLeft = "48%"
    static let hero = "Claude Code Session"
    static let codexSession = "Codex Session"
    /// The same in every language.
    static let provider = "Claude Code"
    static let justRead = "Updated 1 min ago"
}

@MainActor
class UITestCase: XCTestCase {
    let app = XCUIApplication()
    let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
    private var shots = 0
    private var systemAppearance = XCUIDevice.Appearance.unspecified

    override func setUp() async throws {
        continueAfterFailure = false
        systemAppearance = XCUIDevice.shared.appearance
    }

    override func tearDown() async throws {
        if XCUIDevice.shared.appearance != systemAppearance {
            XCUIDevice.shared.appearance = systemAppearance
        }
    }

    /// What is not given here, the app takes from what it has saved.
    func launch(
        scenario: String, theme: String? = nil, appearance: String? = nil, focus: String? = nil,
        unit: String? = nil, screen: String? = nil
    ) {
        app.launchArguments = ["-AppleLanguages", "(en)", "-AppleLocale", "en_US", "-scenario", scenario]
        let choices = [
            ("theme", theme), ("appearance", appearance), ("focus", focus), ("unit", unit), ("screen", screen),
        ]
        for case let (name, value?) in choices { app.launchArguments += ["-\(name)", value] }
        app.launch()
    }

    // MARK: Evidence

    /// The whole display, so the island and the system's own screens are in it.
    func shot(_ name: String, of screen: XCUIScreenshot? = nil) {
        shots += 1
        let attachment = XCTAttachment(screenshot: screen ?? XCUIScreen.main.screenshot())
        attachment.name = String(format: "%02d-%@", shots, name)
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    /// For the system's screens, whose element names no document lists.
    func attachSpringboardTree(_ name: String) {
        let attachment = XCTAttachment(string: springboard.debugDescription)
        attachment.name = name
        attachment.lifetime = .keepAlways
        add(attachment)
    }

    // MARK: Finding and touching

    func any(_ root: XCUIApplication, containing text: String) -> XCUIElement {
        root.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
    }

    /// Some buttons also read out a chevron or a figure after their name.
    func button(startingWith text: String) -> XCUIElement {
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", text)).firstMatch
    }

    func expect(
        _ element: XCUIElement, _ what: String, timeout: TimeInterval = 10, file: StaticString = #filePath,
        line: UInt = #line
    ) {
        XCTAssertTrue(element.waitForExistence(timeout: timeout), "Not on screen: \(what)", file: file, line: line)
    }

    /// Scrolls until the element is clear of the bars.
    func reveal(
        _ element: XCUIElement, _ what: String, file: StaticString = #filePath, line: UInt = #line
    ) {
        expect(element, what, file: file, line: line)
        for _ in 0..<6 where !element.isHittable {
            // It may have been left above, further up the page.
            if element.frame.midY < app.frame.midY {
                app.swipeDown(velocity: .slow)
            } else {
                app.swipeUp(velocity: .slow)
            }
        }
        XCTAssertTrue(element.isHittable, "Cannot be touched: \(what)", file: file, line: line)
    }

    func tap(_ element: XCUIElement, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        reveal(element, what, file: file, line: line)
        element.tap()
    }

    func openTab(_ name: String, file: StaticString = #filePath, line: UInt = #line) {
        let tab = app.tabBars.buttons[name]
        tap(tab, "tab \(name)", file: file, line: line)
        XCTAssertTrue(tab.wait(for: \.isSelected, toEqual: true, timeout: 5), file: file, line: line)
    }

    func goBack(file: StaticString = #filePath, line: UInt = #line) {
        let back = app.navigationBars.buttons["BackButton"]
        tap(back, "back button", file: file, line: line)
        XCTAssertTrue(back.waitForNonExistence(timeout: 5), "Still on the pushed page", file: file, line: line)
    }

    /// The bar stays on pushed pages too.
    func expectTabBar(file: StaticString = #filePath, line: UInt = #line) {
        let tab = app.tabBars.buttons[Label.home]
        expect(tab, "tab bar", file: file, line: line)
        XCTAssertTrue(tab.isHittable, "The tab bar cannot be touched", file: file, line: line)
    }

    func dismissPopover(file: StaticString = #filePath, line: UInt = #line) {
        let outside = app.otherElements["PopoverDismissRegion"].firstMatch
        expect(outside, "popover", file: file, line: line)
        outside.tap()
        XCTAssertTrue(outside.waitForNonExistence(timeout: 5), "The popover did not close", file: file, line: line)
    }

    // MARK: Holding

    /// What a timer finds while a finger is down.
    @MainActor private final class Watch {
        /// The screen as it was when `look` first held.
        var seen: XCUIScreenshot?
        var isLooking = false
        let look: @MainActor () -> Bool
        init(_ look: @escaping @MainActor () -> Bool) { self.look = look }
    }

    /// Presses, drags and keeps the finger down, and says whether `look` was
    /// true at some moment before the call returned. The gesture blocks the
    /// test, but the main run loop keeps turning while it waits, so a timer
    /// gets in. `look` must be false beforehand, or this proves nothing.
    func hold(
        from start: XCUICoordinate, dragTo end: XCUICoordinate, shot name: String,
        until look: @escaping @MainActor () -> Bool
    ) -> Bool {
        let watch = Watch(look)
        let timer = Timer(timeInterval: 0.5, repeats: true) { _ in
            MainActor.assumeIsolated {
                // A look turns the run loop too, which may fire the timer again.
                guard watch.seen == nil, !watch.isLooking else { return }
                watch.isLooking = true
                defer { watch.isLooking = false }
                if watch.look() { watch.seen = XCUIScreen.main.screenshot() }
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        defer { timer.invalidate() }
        start.press(forDuration: 0.6, thenDragTo: end, withVelocity: .slow, thenHoldForDuration: 5)
        if let seen = watch.seen { shot(name, of: seen) }
        return watch.seen != nil
    }

    // MARK: The appearance page

    static let themes = ["Contour", "Sky", "Tide", "Dial", "Hours", "Cards"]

    func pickTheme(_ name: String, file: StaticString = #filePath, line: UInt = #line) {
        tap(app.buttons[name], "theme \(name)", file: file, line: line)
        expectTheme(name, file: file, line: line)
    }

    func expectTheme(_ name: String, file: StaticString = #filePath, line: UInt = #line) {
        expect(app.buttons[name], "theme \(name)", file: file, line: line)
        XCTAssertTrue(
            app.buttons[name].wait(for: \.isSelected, toEqual: true, timeout: 5), "\(name) is not selected",
            file: file, line: line)
        let selected = Self.themes.filter { app.buttons[$0].isSelected }
        XCTAssertEqual(selected, [name], file: file, line: line)
    }

    // MARK: Segmented controls

    /// Quota or usage, cost or tokens, and the appearance.
    func pickSegment(_ name: String, file: StaticString = #filePath, line: UInt = #line) {
        tap(app.segmentedControls.buttons[name], "segment \(name)", file: file, line: line)
        expectSegment(name, file: file, line: line)
    }

    func expectSegment(_ name: String, file: StaticString = #filePath, line: UInt = #line) {
        let choice = app.segmentedControls.buttons[name]
        expect(choice, "segment \(name)", file: file, line: line)
        XCTAssertTrue(
            choice.wait(for: \.isSelected, toEqual: true, timeout: 5), "\(name) is not selected", file: file,
            line: line)
    }

    /// Looks at the pixels: a control can say "Dark" on a page that is not.
    func expectScreen(isDark: Bool, file: StaticString = #filePath, line: UInt = #line) {
        let deadline = Date.now.addingTimeInterval(5)
        var light = brightness()
        while (light < 0.5) != isDark, Date.now < deadline { light = brightness() }
        XCTAssertEqual(light < 0.5, isDark, "Mean brightness is \(light)", file: file, line: line)
    }

    /// 0 for black, 1 for white.
    private func brightness() -> Double {
        let (width, height) = (32, 64)
        var pixels = [UInt8](repeating: 0, count: width * height)
        pixels.withUnsafeMutableBytes { bytes in
            guard let image = XCUIScreen.main.screenshot().image.cgImage,
                let canvas = CGContext(
                    data: bytes.baseAddress, width: width, height: height, bitsPerComponent: 8,
                    bytesPerRow: width, space: CGColorSpaceCreateDeviceGray(),
                    bitmapInfo: CGImageAlphaInfo.none.rawValue)
            else { return XCTFail("No screenshot to measure") }
            canvas.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        }
        return Double(pixels.reduce(0) { $0 + Int($1) }) / Double(pixels.count) / 255
    }
}
