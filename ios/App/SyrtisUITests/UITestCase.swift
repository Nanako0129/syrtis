import XCTest

/// What the app says in English, as in
/// Sources/MobileCore/Resources/en.lproj/Localizable.strings.
enum Label {
    static let quota = "Quota"
    static let usage = "Usage"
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
    static let remindBeforeEmpty = "Remind me before it runs out"
    static let remindersNotReady = "Reminders are not available in this preview"
    static let costByMonth = "Cost by month"
    static let today = "Today"
    static let startActivity = "Show on the Lock Screen"
    static let stopActivity = "Stop showing on the Lock Screen"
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

    /// Without `theme` and `appearance` the app uses what it has saved.
    func launch(scenario: String, theme: String? = nil, appearance: String? = nil) {
        app.launchArguments = ["-AppleLanguages", "(en)", "-AppleLocale", "en_US", "-scenario", scenario]
        if let theme { app.launchArguments += ["-theme", theme] }
        if let appearance { app.launchArguments += ["-appearance", appearance] }
        app.launch()
    }

    // MARK: Evidence

    /// The whole display, so the island and the system's own screens are in it.
    func shot(_ name: String) {
        shots += 1
        let attachment = XCTAttachment(screenshot: XCUIScreen.main.screenshot())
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
        for _ in 0..<6 where !element.isHittable { app.swipeUp(velocity: .slow) }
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
        let named = app.navigationBars.buttons["BackButton"]
        let back = named.waitForExistence(timeout: 3) ? named : app.navigationBars.buttons.firstMatch
        tap(back, "back button", file: file, line: line)
        expect(app.tabBars.firstMatch, "tab bar", file: file, line: line)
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

    func pickAppearance(_ name: String, file: StaticString = #filePath, line: UInt = #line) {
        tap(app.segmentedControls.buttons[name], "appearance \(name)", file: file, line: line)
        expectAppearance(name, file: file, line: line)
    }

    func expectAppearance(_ name: String, file: StaticString = #filePath, line: UInt = #line) {
        let choice = app.segmentedControls.buttons[name]
        expect(choice, "appearance \(name)", file: file, line: line)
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
