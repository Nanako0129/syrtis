import SwiftUI
import WidgetKit

/// The sizes a widget comes in, without WidgetKit's names so that they can be
/// drawn to a picture as well.
public enum WidgetSize: String, CaseIterable, Sendable { case small, medium, large, circular, rectangular, inline }

/// Colours, graphics and words for the layouts that all themes share. What is
/// each theme's own is its graphic and its palette.
@MainActor
struct WidgetPaint {
    let theme: any MobileTheme
    let context: ThemeContext
    let palette: ThemePalette

    init(_ theme: any MobileTheme, _ context: ThemeContext) {
        self.theme = theme
        self.context = context
        palette = theme.palette(context.scheme)
    }
    /// On a picture, whose colours the words have to go with.
    init(_ theme: any MobileTheme, _ context: ThemeContext, palette: ThemePalette) {
        self.theme = theme
        self.context = context
        self.palette = palette
    }

    /// The system recolours these: only opacity tells things apart.
    var isTinted: Bool { context.rendering == .tintedWidget }
    var ink: Color { isTinted ? .white : palette.ink }
    var secondary: Color { isTinted ? .white.opacity(0.7) : palette.secondary }
    var hairline: Color { isTinted ? .white.opacity(0.25) : palette.hairline }

    /// Never the only sign: the words or a triangle say it too.
    func tone(_ reading: WindowReading) -> Color {
        isTinted ? (reading.isStale || reading.hasReset ? secondary : ink) : palette.tone(reading)
    }

    func glyph(_ reading: WindowReading, _ width: CGFloat, _ height: CGFloat) -> some View {
        var context = context
        context.size = CGSize(width: width, height: height)
        // A place has no frame, however small.
        let glyph = if let scenic = theme as? any ScenicTheme { scenic.mark(reading, tone(reading), size: context.size) } else { theme.glyph(reading, size: context.size, context) }
        return glyph.frame(width: width, height: height)
            .opacity(reading.isStale ? 0.6 : 1).widgetAccentable().accessibilityHidden(true)
    }

    func percent(_ reading: WindowReading, _ size: CGFloat, _ weight: Font.Weight = .medium) -> some View {
        Text(Copy.percent(reading)).font(.system(size: size, weight: weight)).monospacedDigit()
            .foregroundStyle(tone(reading)).widgetAccentable()
    }

    @ViewBuilder func alert(_ reading: WindowReading, _ size: CGFloat = 10) -> some View {
        if reading.needsAttention {
            Image(systemName: "exclamationmark.triangle.fill").font(.system(size: size)).foregroundStyle(tone(reading))
                .accessibilityHidden(true)
        }
    }

    func icon(_ reading: WindowReading, _ size: CGFloat) -> some View {
        ProviderIcon(reading.provider, size: size, edge: isTinted ? nil : palette.hairline)
            .grayscale(reading.isStale ? 1 : 0)
    }

    func stamp(_ content: WidgetContent) -> some View {
        Text(context.readingNote(content.readAt ?? content.now)).font(.system(size: 11)).foregroundStyle(secondary)
            .lineLimit(1)
    }

    var rule: some View { Rectangle().fill(hairline).frame(height: 0.5) }

    /// Opens the reading's page in the app. The system allows a link of its own
    /// for each part of a widget.
    @ViewBuilder func link(_ reading: WindowReading, @ViewBuilder _ label: () -> some View) -> some View {
        let label = label().accessibilityElement(children: .ignore)
            .accessibilityLabel(Copy.spoken(reading, now: context.now))
        // Sample data has no page to open.
        if context.isStatic || context.isDemo { label } else { Link(destination: AppLink.quota(reading).url) { label } }
    }
}

extension ThemePalette {
    /// The colour of a reading's figure and sentence.
    public func tone(_ reading: WindowReading) -> Color {
        if reading.isStale || reading.hasReset { return secondary }
        return reading.isLow || reading.isPastRunOut ? critical : reading.runsOutEarly ? warn : ink
    }
}

/// A page of the app, as widgets and complications ask for it.
public enum AppLink: Equatable, Sendable {
    case quota(cardID: String, windowID: String)
    case usage

    public static let scheme = "syrtis"
    public static func quota(_ reading: WindowReading) -> AppLink { .quota(cardID: reading.cardID, windowID: reading.windowID) }

    public var url: URL {
        var parts = URLComponents()
        parts.scheme = Self.scheme
        switch self {
        case .quota(let card, let window):
            parts.host = "quota"
            parts.queryItems = [.init(name: "card", value: card), .init(name: "window", value: window)]
        case .usage: parts.host = "usage"
        }
        return parts.url!
    }

    /// Nil for anything else: any app and any page can open such an address.
    public init?(_ url: URL) {
        guard url.scheme == Self.scheme, let parts = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return nil }
        func value(_ name: String) -> String? { parts.queryItems?.first { $0.name == name }?.value }
        switch parts.host {
        case "usage": self = .usage
        case "quota":
            guard let card = value("card"), let window = value("window") else { return nil }
            self = .quota(cardID: card, windowID: window)
        default: return nil
        }
    }
    public static func reading(_ id: String) -> AppLink {
        let parts = id.components(separatedBy: WindowReading.separator)
        return .quota(cardID: parts[0], windowID: parts.dropFirst().joined(separator: WindowReading.separator))
    }
    public var readingID: String? {
        if case .quota(let card, let window) = self { card + WindowReading.separator + window } else { nil }
    }
}
