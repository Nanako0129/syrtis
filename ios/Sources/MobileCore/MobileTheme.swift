import SwiftUI

public enum ThemeID: String, CaseIterable, Codable, Sendable, Identifiable {
    case contour, sky, tide, dial, hours, cards
    public var id: String { rawValue }
}

/// Everything a theme may colour. Text colours meet 4.5:1 on `background`.
public struct ThemePalette: Sendable {
    public var background: Color
    public var ink: Color
    public var secondary: Color
    /// Tappable text and the selected tab.
    public var accent: Color
    /// The graphic's own colour. Never used for text.
    public var line: Color
    /// Parts of the graphic that are spent or past.
    public var dim: Color
    public var warn: Color
    /// 10% or less. The only place a theme may turn red.
    public var critical: Color
    public var hairline: Color
    /// Panels, cards and widgets.
    public var surface: Color
    public var switchOn: Color
    public var switchOff: Color

    public init(
        background: Color, ink: Color, secondary: Color, accent: Color, line: Color, dim: Color,
        warn: Color, critical: Color, hairline: Color, surface: Color, switchOn: Color,
        switchOff: Color
    ) {
        self.background = background
        self.ink = ink
        self.secondary = secondary
        self.accent = accent
        self.line = line
        self.dim = dim
        self.warn = warn
        self.critical = critical
        self.hairline = hairline
        self.surface = surface
        self.switchOn = switchOn
        self.switchOff = switchOff
    }

    /// The colour of the main sentence.
    public func headline(_ state: QuotaState) -> Color {
        if state.isUrgent { return critical }
        return state == .runsOutEarly ? warn : ink
    }
}

extension Color {
    /// 0xRRGGBB in sRGB.
    public init(hex: UInt32, opacity: Double = 1) {
        self.init(
            .sRGB, red: Double(hex >> 16 & 0xFF) / 255, green: Double(hex >> 8 & 0xFF) / 255,
            blue: Double(hex & 0xFF) / 255, opacity: opacity)
    }
}

/// What the shell lets a screen do.
public struct ThemeActions {
    /// Opens the details of the reading's card, zooming out of that reading.
    public var openCard: @MainActor (WindowReading) -> Void
    public var openUsage: @MainActor () -> Void
    /// 0...1 of the way from now to the reset, or nil to return to now.
    public var lookAhead: @MainActor (Double?) -> Void
    /// A held finger has moved, or has been down for long: letting go is not a tap.
    public var holdCounts: @MainActor () -> Void
    /// The day of the month under the finger, or nil.
    public var readDay: @MainActor (Int?) -> Void
    /// Moves the usage page by a number of months.
    public var turnMonth: @MainActor (Int) -> Void
    public var unit: Binding<UsageUnit>
    /// How much more slowly the quota is assumed to be used, 0...1.
    public var slowdown: Binding<Double>
    /// Whether a card is on the Lock Screen. Nil where that is not allowed.
    public var lockScreen: @MainActor (String) -> Binding<Bool>?
    /// Whether a notice was asked for when a reading's window resets. Nil without
    /// a moment to wait for.
    public var remind: @MainActor (WindowReading) -> Binding<Bool>?
    /// Whether a reading was chosen to come first. Nil where that is not offered.
    public var comesFirst: @MainActor (WindowReading) -> Binding<Bool>?

    public init(
        openCard: @escaping @MainActor (WindowReading) -> Void = { _ in },
        openUsage: @escaping @MainActor () -> Void = {},
        lookAhead: @escaping @MainActor (Double?) -> Void = { _ in },
        holdCounts: @escaping @MainActor () -> Void = {},
        readDay: @escaping @MainActor (Int?) -> Void = { _ in },
        turnMonth: @escaping @MainActor (Int) -> Void = { _ in },
        unit: Binding<UsageUnit> = .constant(.cost),
        slowdown: Binding<Double> = .constant(0),
        lockScreen: @escaping @MainActor (String) -> Binding<Bool>? = { _ in .constant(false) },
        comesFirst: @escaping @MainActor (WindowReading) -> Binding<Bool>? = { _ in nil },
        remind: @escaping @MainActor (WindowReading) -> Binding<Bool>? = { _ in nil }
    ) {
        self.openCard = openCard
        self.openUsage = openUsage
        self.lookAhead = lookAhead
        self.holdCounts = holdCounts
        self.readDay = readDay
        self.turnMonth = turnMonth
        self.unit = unit
        self.slowdown = slowdown
        self.lockScreen = lockScreen
        self.comesFirst = comesFirst
        self.remind = remind
    }
}

/// Where and how a theme is drawing.
public struct ThemeContext {
    public enum Rendering: Sendable {
        case app
        case widget
        /// A widget the system recolours: only opacity survives, so a state may
        /// not be told by colour.
        case tintedWidget
    }

    /// The full area, including what the bars cover.
    public var size: CGSize
    /// Space the status bar, navigation bar and tab bar take.
    public var insets: EdgeInsets
    public var scheme: ColorScheme
    /// The moment being shown, for views that are given only a reading.
    public var now: Date
    public var rendering: Rendering
    /// 1 at the default text size.
    public var typeScale: CGFloat
    /// True when drawn to an image: materials, scroll views and system
    /// controls do not render there, so views use a plain fill instead.
    public var isStatic: Bool
    /// The figures are made up, and whatever leaves the app has to say so.
    public var isDemo: Bool
    public var actions: ThemeActions
    public var motion: Motion

    public init(
        size: CGSize, insets: EdgeInsets = .init(), scheme: ColorScheme, now: Date, rendering: Rendering = .app,
        typeScale: CGFloat = 1, isStatic: Bool = false, isDemo: Bool = false,
        actions: ThemeActions = .init(), motion: Motion = .still
    ) {
        self.size = size
        self.insets = insets
        self.scheme = scheme
        self.now = now
        self.rendering = rendering
        self.typeScale = typeScale
        self.isStatic = isStatic
        self.isDemo = isDemo
        self.actions = actions
        self.motion = motion
    }

    /// "Updated 15:19" for a widget, or that the reading is a sample.
    public func readingNote(_ readAt: Date) -> String {
        isDemo ? Copy.demoNotice : Copy.updatedAt(readAt, now: now)
    }
    /// For what is spoken of a figure with no room for a visible note.
    public var spokenSample: String { isDemo ? ", " + Copy.demoNotice : "" }
    public var isDark: Bool { scheme == .dark }
    /// The side margin every screen uses.
    public static let margin: CGFloat = 24

    /// Small text follows the reader's text size fully; a figure that is
    /// already large grows by at most a fifth.
    public func scaled(_ size: CGFloat) -> CGFloat {
        // Never below what 20-point text becomes, so a headline stays the
        // largest line beside its notes.
        size <= 20 ? size * typeScale : max(size * min(typeScale, 1.2), 20 * typeScale)
    }
    public func font(_ size: CGFloat, _ weight: Font.Weight = .regular) -> Font {
        .system(size: scaled(size), weight: weight)
    }
    public func withTypeScale(_ scale: CGFloat) -> ThemeContext {
        var copy = self
        copy.typeScale = scale
        return copy
    }
    /// Text has outgrown fixed columns; use a list instead.
    public var prefersList: Bool { typeScale > 1.25 }
}

/// A look for the app. Themes choose graphics, colours and layout inside a
/// screen; the wording, the order of information and what can be tapped are
/// the same in all of them.
///
/// `home`, `detail` and `usage` fill `context.size` edge to edge, keep their
/// text inside `context.insets`, may be taller than the screen, and never
/// scroll by themselves. `detail` has a system title above it.
@MainActor
public protocol MobileTheme: Sendable {
    nonisolated var id: ThemeID { get }
    func palette(_ scheme: ColorScheme) -> ThemePalette
    func home(_ model: HomeModel, _ context: ThemeContext) -> AnyView
    func detail(_ model: DetailModel, _ context: ThemeContext) -> AnyView
    func usage(_ model: UsageModel, _ context: ThemeContext) -> AnyView
    /// Widgets draw no background of their own; see `widgetBackground`.
    func widgetSmall(_ model: HomeModel, _ context: ThemeContext) -> AnyView
    func widgetMedium(_ model: HomeModel, _ context: ThemeContext) -> AnyView
    func accessoryCircular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView
    func accessoryRectangular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView
    /// `model.state` is `.stale` once the system marks the activity stale.
    func liveActivity(_ model: HomeModel, _ context: ThemeContext) -> AnyView
    func widgetBackground(_ model: HomeModel, _ context: ThemeContext) -> AnyView
    /// The theme's graphic alone, for lists and the quota tab.
    func glyph(_ reading: WindowReading, size: CGSize, _ context: ThemeContext) -> AnyView
    /// SF Symbol for the quota tab.
    nonisolated var tabSymbol: String { get }
}
