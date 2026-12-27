import AppKit
import MobileCore
import SwiftUI

/// Draws screens to PNG on the Mac, with no simulator.
///
///     render-<theme> OUT [--only home,detail] [--state critical,stale] [--scheme dark]
///                        [--lang en] [--type 1.65] [--left 3,48,100]
///
/// Writes one PNG per case and a contact sheet per group.
@MainActor
public enum ThemeRenderer {
    public nonisolated static let screen = CGSize(width: 390, height: 844)
    /// 25 December 2026, 15:20 in Taipei: the moment the designs show.
    public nonisolated static let now = Date(timeIntervalSince1970: 1_798_183_200)
    public nonisolated static let zone = TimeZone(identifier: "Asia/Taipei")!

    public struct Options {
        public var out: URL
        public var only: Set<String>?
        public var states: Set<String>?
        public var schemes: [ColorScheme] = [.light, .dark]
        public var typeScale: CGFloat = 1
        public var left: [Double] = []
        /// How far the reader looks ahead, 0...1; the day of the month under the
        /// finger; the pace tried on the detail page; months back.
        public var ahead: Double?
        public var day: Int?
        public var slow = 0.0
        public var back = 0
        public var unit = UsageUnit.cost
        /// Marks widgets as showing sample data.
        public var isDemo = false
        public func wants(_ group: String) -> Bool { only?.contains(group) ?? true }

        public init() {
            var arguments = Array(CommandLine.arguments.dropFirst())
            guard let path = arguments.first, !path.hasPrefix("--") else {
                FileHandle.standardError.write(Data("usage: render OUT [options]\n".utf8))
                exit(2)
            }
            out = URL(fileURLWithPath: path)
            arguments.removeFirst()
            var language = "zh-Hant"
            while !arguments.isEmpty {
                let flag = arguments.removeFirst()
                if flag == "--demo" {
                    isDemo = true
                    continue
                }
                guard let value = arguments.first else { fatalError("\(flag) needs a value") }
                arguments.removeFirst()
                let list = value.split(separator: ",").map(String.init)
                switch flag {
                case "--only": only = Set(list)
                case "--state": states = Set(list)
                case "--scheme": schemes = list.map { $0 == "dark" ? .dark : .light }
                case "--lang": language = value
                case "--type": typeScale = CGFloat(Double(value)!)
                case "--ahead": ahead = Double(value)
                case "--day": day = Int(value)
                case "--slow": slow = Double(value)!
                case "--back": back = Int(value)!
                case "--unit": unit = UsageUnit(rawValue: value)!
                case "--left": left = list.map { Double($0)! }
                default: fatalError("unknown option \(flag)")
                }
            }
            Copy.language = language
            Copy.zone = ThemeRenderer.zone
            try! FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
        }
    }

    private static func usage(_ source: QuotaSnapshot, _ options: Options) -> UsageModel {
        let latest = DayKey(source.usage.day)!
        let index = latest.year * 12 + latest.month - 1 - options.back
        var model = UsageModel(
            source, now: now, unit: options.unit, month: DayKey(year: index / 12, month: index % 12 + 1, day: 1))
        model.quota = HomeModel(source, now: now)
        return model.selecting(options.day)
    }

    /// Milliseconds to lay out and draw one step of each page's reveal, and of
    /// looking ahead. For comparing builds, not for judging a phone.
    private static func bench(_ theme: any MobileTheme) {
        let source = DemoData.snapshot(.runsOutEarly, now: now, zone: zone)
        let home = HomeModel(source, now: now)
        let detail = DetailModel(source, cardID: home.hero!.cardID, now: now)!
        let usage = UsageModel(source, now: now)
        let canvas = CGContext(
            data: nil, width: 390, height: 844, bitsPerComponent: 8, bytesPerRow: 0,
            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        func measure(_ name: String, _ page: (Double) -> AnyView) {
            // One page kept and moved on, as an animation does. The first steps
            // build it.
            let steps = CommandLine.arguments.contains("--long") ? 600 : 60
            let renderer = ImageRenderer(content: page(0))
            var update: [Double] = []
            var whole: [Double] = []
            for step in 0..<steps {
                let start = CFAbsoluteTimeGetCurrent()
                renderer.content = page(Double(step % 60) / 60)
                renderer.render { _, draw in
                    update.append((CFAbsoluteTimeGetCurrent() - start) * 1000)
                    draw(canvas)
                }
                whole.append((CFAbsoluteTimeGetCurrent() - start) * 1000)
            }
            func middle(_ times: [Double]) -> Double { times.dropFirst(5).sorted()[(times.count - 5) / 2] }
            print(theme.id.rawValue, name, String(format: "%.1f/%.1f", middle(update), middle(whole)))
        }
        func context(_ reveal: Double) -> ThemeContext {
            ThemeContext(
                size: screen, insets: EdgeInsets(top: 103, leading: 0, bottom: 100, trailing: 0), scheme: .dark,
                now: now, isStatic: true, motion: Motion(reveal: reveal))
        }
        measure("home") { theme.home(home, context($0)) }
        measure("ahead") { theme.home(home.lookingAhead($0), context(1)) }
        measure("detail") { theme.detail(detail, context($0)) }
        measure("usage") { theme.usage(usage, context($0)) }
    }

    public static func run(_ theme: any MobileTheme) {
        if CommandLine.arguments.contains("--bench") { return bench(theme) }
        let options = Options()
        var sheets: [String: [CGImage]] = [:]
        func add(_ group: String, _ name: String, _ size: CGSize, _ view: some View) {
            let image = write(view.frame(width: size.width, height: size.height), name, options)
            sheets[group, default: []].append(image)
        }

        for scheme in options.schemes {
            let suffix = scheme == .dark ? "dark" : "light"
            let palette = theme.palette(scheme)
            func page(top: CGFloat = 103, bottom: CGFloat = 100, motion: Motion = .still) -> ThemeContext {
                ThemeContext(
                    size: screen, insets: EdgeInsets(top: top, leading: 0, bottom: bottom, trailing: 0),
                    scheme: scheme, now: now, typeScale: options.typeScale, isStatic: true,
                    actions: ThemeActions(unit: .constant(options.unit), slowdown: .constant(options.slow), remind: { ($0.resetsAt ?? now) > now ? .constant(true) : nil }), motion: motion)
            }
            // Pages the reader scrolls are drawn whole, without a tab bar.
            func whole(_ name: String, _ content: AnyView) {
                write(
                    content.fixedSize(horizontal: false, vertical: true).frame(width: screen.width)
                        .background(palette.background).environment(\.colorScheme, scheme),
                    name, options)
            }
            func framed(_ content: AnyView, tab: Int?, focus: Int? = nil) -> some View {
                // The top of a tall page is what a phone would show.
                Color.clear.overlay(alignment: .top) { content.fixedSize(horizontal: false, vertical: true) }
                    .clipped().background(palette.background)
                    .overlay(alignment: .bottom) {
                        if let tab { TabBarMock(selected: tab, theme: theme, palette: palette) }
                    }
                    .overlay(alignment: .top) { if let focus { FocusMock(selected: focus, palette: palette) } }
                    .environment(\.colorScheme, scheme)
            }

            // Frames of a page drawing itself in, then of its slow motion.
            if options.only?.contains("motion") ?? false {
                let source = DemoData.snapshot(options.states?.first.flatMap(DemoScenario.init) ?? .runsOutEarly, now: now, zone: zone)
                let frames = [0, 0.15, 0.3, 0.45, 0.6, 0.8, 1].map { Motion(reveal: $0) }
                    + [2, 4].map { Motion(restingPhase: $0) }
                for (index, motion) in frames.enumerated() {
                    let home = HomeModel(source, now: now)
                    add("motion-home-\(suffix)", "motion-home-\(suffix)-\(index)", screen,
                        framed(theme.home(home, page(motion: motion)), tab: 0, focus: 0))
                    if let model = DetailModel(source, cardID: "c1", now: now) {
                        add("motion-detail-\(suffix)", "motion-detail-\(suffix)-\(index)", screen,
                            framed(theme.detail(model, page(top: 111, bottom: 124, motion: motion)), tab: 0)
                                .overlay(alignment: .top) { TitleBarMock(model: model, palette: palette) })
                    }
                    add("motion-usage-\(suffix)", "motion-usage-\(suffix)-\(index)", screen,
                        framed(theme.usage(usage(source, options), page(motion: motion)), tab: 0, focus: 1))
                }
            }
            if options.wants("home") {
                for scenario in DemoScenario.allCases
                where options.states?.contains(scenario.rawValue) ?? true {
                    let model = HomeModel(DemoData.snapshot(scenario, now: now, zone: zone), now: now)
                    let name = "home-\(scenario.rawValue)-\(suffix)"
                    add("home-\(suffix)", name, screen,
                        framed(theme.home(model.lookingAhead(options.ahead), page()), tab: 0, focus: 0))
                    if scenario == .crowded || options.typeScale > 1.25 {
                        whole("whole-\(name)", theme.home(model.lookingAhead(options.ahead), page()))
                    }
                }
                for left in options.left {
                    let model = HomeModel(snapshot(left: left), now: now)
                    add("left-\(suffix)", "home-left\(Int(left))-\(suffix)", screen,
                        framed(theme.home(model.lookingAhead(options.ahead), page()), tab: 0, focus: 0))
                }
            }
            if options.wants("detail") {
                // The crowded one shows the account with a balance.
                for scenario in [DemoScenario.runsOutEarly, .plenty, .critical, .likelyEmpty, .stale, .reset, .crowded]
                where options.states?.contains(scenario.rawValue) ?? true {
                    let source = DemoData.snapshot(scenario, now: now, zone: zone)
                    guard let model = DetailModel(source, cardID: scenario == .crowded ? "c8" : "c1", now: now) else { continue }
                    if options.typeScale > 1.25 {
                        whole("whole-detail-\(scenario.rawValue)-\(suffix)", theme.detail(model.slowed(by: options.slow).lookingAhead(options.ahead), page(top: 111, bottom: 124)))
                    }
                    add("detail-\(suffix)", "detail-\(scenario.rawValue)-\(suffix)", screen,
                        framed(theme.detail(model.slowed(by: options.slow).lookingAhead(options.ahead), page(top: 111, bottom: 124)), tab: 0)
                            .overlay(alignment: .top) { TitleBarMock(model: model, palette: palette) })
                }
            }
            if options.wants("usage") {
                let model = usage(DemoData.snapshot(now: now, zone: zone), options)
                add("usage-\(suffix)", "usage-\(suffix)", screen, framed(theme.usage(model, page()), tab: 0, focus: 1))
                whole("whole-usage-\(suffix)", theme.usage(model, page()))
            }
            if options.wants("widgets") {
                for scenario in [DemoScenario.runsOutEarly, .critical, .likelyEmpty, .plenty, .stale, .reset]
                where options.states?.contains(scenario.rawValue) ?? true {
                    let model = HomeModel(DemoData.snapshot(scenario, now: now, zone: zone), now: now)
                    let name = scenario.rawValue
                    let board = WidgetBoard(
                        theme: theme, model: model, scheme: scheme,
                        isDemo: options.isDemo)
                    add("widgets-\(suffix)", "widgets-\(name)-\(suffix)", WidgetBoard.size, board)
                }
            }
        }
        for (name, images) in sheets where images.count > 1 { sheet(images, "sheet-\(name)", options) }
    }

    /// The main scenario with a chosen figure left and a pace that agrees.
    static func snapshot(left: Double) -> QuotaSnapshot {
        var value = DemoData.snapshot(.runsOutEarly, now: now, zone: zone)
        var window = value.cards[0].windows[0]
        window.remaining = left
        let elapsed = 146.0
        let minutes = left >= 100 ? .infinity : left / ((100 - left) / elapsed)
        window.pace = .init(
            deltaPercent: left - 154.0 / 300 * 100,
            runsOutAt: minutes < 154 ? now.addingTimeInterval(minutes * 60) : nil)
        value.cards[0].windows[0] = window
        // Keeps this window the main one whatever it reads.
        value.cards[1].windows[0].remaining = 100
        return value
    }

    @discardableResult
    public static func write(_ view: some View, _ name: String, _ options: Options) -> CGImage {
        let renderer = ImageRenderer(content: view)
        renderer.scale = 2
        guard let image = renderer.cgImage else { fatalError("could not render \(name)") }
        save(image, name, options)
        return image
    }

    static func sheet(_ images: [CGImage], _ name: String, _ options: Options) {
        let content = HStack(alignment: .top, spacing: 16) {
            ForEach(images.indices, id: \.self) { index in
                Image(decorative: images[index], scale: 4)
            }
        }
        .padding(16).background(Color(white: 0.45))
        write(content, name, options)
    }

    private static func save(_ image: CGImage, _ name: String, _ options: Options) {
        let url = options.out.appendingPathComponent(name + ".png")
        guard let data = NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:])
        else { fatalError("could not encode \(name)") }
        try! data.write(to: url)
    }
}

/// Stands in for the system tab bar, which does not draw outside an app.
public struct TabBarMock: View {
    let selected: Int
    let theme: any MobileTheme
    let palette: ThemePalette
    public init(selected: Int, theme: any MobileTheme, palette: ThemePalette) {
        self.selected = selected
        self.theme = theme
        self.palette = palette
    }
    public var body: some View {
        HStack(spacing: 0) {
            ForEach(0..<3) { index in
                VStack(spacing: 3) {
                    Image(systemName: [theme.tabSymbol, "chart.bar", "laptopcomputer"][index])
                        .font(.system(size: 19)).frame(height: 24)
                    Text([Copy.homeTab, Copy.statistics, Copy.devicesTab][index])
                        .font(.system(size: 11, weight: .medium))
                }
                .foregroundStyle(index == selected ? palette.accent : palette.ink)
                .frame(width: 88, height: 52)
                .background(Capsule().fill(index == selected ? palette.ink.opacity(0.1) : .clear))
            }
        }
        .padding(4)
        .background(Capsule().fill(palette.surface.opacity(0.85)))
        .overlay(Capsule().strokeBorder(palette.hairline, lineWidth: 0.5))
        .padding(.bottom, 22)
    }
}

/// Stands in for the choice between quota and usage in the navigation bar.
struct FocusMock: View {
    let selected: Int
    let palette: ThemePalette
    var body: some View {
        HStack(spacing: 0) {
            ForEach(0..<2) { index in
                Text([Copy.quotaTab, Copy.usageTab][index]).font(.system(size: 13, weight: .medium))
                    .foregroundStyle(palette.ink).frame(width: 64, height: 28)
                    .background { if index == selected { Capsule().fill(palette.ink.opacity(0.14)) } }
            }
        }
        .padding(2).background(Capsule().fill(palette.ink.opacity(0.07))).padding(.top, 65)
    }
}

/// Stands in for the system back button and title.
public struct TitleBarMock: View {
    let model: DetailModel
    let palette: ThemePalette
    public var body: some View {
        ZStack {
            HStack {
                Image(systemName: "chevron.left").font(.system(size: 18, weight: .medium))
                    .frame(width: 44, height: 44).background(Circle().fill(palette.ink.opacity(0.08)))
                Spacer()
            }
            // As the navigation bar does: clear of the button, on both sides.
            DetailTitle(model, palette).padding(.horizontal, 52)
        }
        .foregroundStyle(palette.ink).padding(.horizontal, 16).padding(.top, 59)
    }
}

/// Every widget and the Live Activity on one board. The right column repeats
/// two of them the way a tinted Home Screen draws them.
struct WidgetBoard: View {
    nonisolated static let size = CGSize(width: 760, height: 560)
    let theme: any MobileTheme
    let model: HomeModel
    let scheme: ColorScheme
    let isDemo: Bool

    var body: some View {
        let other = model.others.first ?? model.hero!
        VStack(alignment: .leading, spacing: 20) {
            HStack(spacing: 20) {
                lock(CGSize(width: 76, height: 76)) { theme.accessoryCircular(other, $0) }
                lock(CGSize(width: 172, height: 76)) { theme.accessoryRectangular(other, $0) }
                lock(CGSize(width: 76, height: 76)) { theme.accessoryCircular(model.hero!, $0) }
                lock(CGSize(width: 172, height: 76)) { theme.accessoryRectangular(model.hero!, $0) }
            }
            HStack(spacing: 20) {
                card(CGSize(width: 371, height: 160), 24, .widget) { theme.liveActivity(model, $0) }
                card(CGSize(width: 158, height: 158), 24, .tintedWidget) { theme.widgetSmall(model, $0) }
            }
            HStack(spacing: 20) {
                card(CGSize(width: 158, height: 158), 24, .widget) { theme.widgetSmall(model, $0) }
                card(CGSize(width: 338, height: 158), 24, .widget) { theme.widgetMedium(model, $0) }
            }
        }
        .padding(24)
        .frame(width: Self.size.width, height: Self.size.height, alignment: .topLeading)
        .background(scheme == .dark ? Color(hex: 0x24282C) : Color(hex: 0xD5DADD))
        .environment(\.colorScheme, scheme)
    }

    /// The Lock Screen draws accessories in white on the wallpaper.
    private func lock(_ size: CGSize, _ view: (ThemeContext) -> AnyView) -> some View {
        view(ThemeContext(size: size, scheme: .dark, now: ThemeRenderer.now, rendering: .tintedWidget, isStatic: true, isDemo: isDemo))
            .frame(width: size.width, height: size.height).environment(\.colorScheme, .dark)
            .foregroundStyle(.white).background(Color(hex: 0x3C4A52))
    }

    private func card(
        _ size: CGSize, _ radius: CGFloat, _ rendering: ThemeContext.Rendering,
        _ view: (ThemeContext) -> AnyView
    ) -> some View {
        let tinted = rendering == .tintedWidget
        let context = ThemeContext(
            size: size, scheme: tinted ? .dark : scheme, now: ThemeRenderer.now, rendering: rendering, isStatic: true, isDemo: isDemo)
        return view(context)
            .frame(width: size.width, height: size.height)
            .background {
                if tinted { Color(hex: 0x1C2A33) } else { theme.widgetBackground(model, context) }
            }
            .clipShape(RoundedRectangle(cornerRadius: radius, style: .continuous))
            .environment(\.colorScheme, tinted ? .dark : scheme)
    }
}
