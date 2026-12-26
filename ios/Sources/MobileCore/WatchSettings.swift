import Foundation

/// What the Watch does as the phone does. Sent whole each time, so it does not
/// matter which of them got lost. It holds opaque ids and the reader's own marks,
/// no figure and no address: those come from iCloud alone, and so the two can
/// never disagree.
public struct WatchSettings: Codable, Equatable, Sendable {
    public static let current = 1
    public var version = WatchSettings.current
    public var theme: ThemeID
    /// The computer the app shows.
    public var shown: String?
    /// By computer.
    public var choices: [String: QuotaChoice]
    public var marks: [String: [String: String]]
    /// When everything was last deleted: the Watch then looks for itself.
    public var erasedAt: Date?

    public init(
        theme: ThemeID, shown: String?, choices: [String: QuotaChoice], marks: [String: [String: String]], erasedAt: Date? = nil
    ) {
        self.theme = theme
        self.shown = shown
        self.choices = choices
        self.marks = marks
        self.erasedAt = erasedAt
    }

    /// As the phone has them stored.
    public init(theme: ThemeID, shown: String?, computers: [String], erasedAt: Date?, _ defaults: UserDefaults?) {
        self.init(
            theme: theme, shown: shown,
            choices: Dictionary(uniqueKeysWithValues: Set(computers).map { ($0, QuotaChoice(defaults, source: $0)) }),
            marks: Dictionary(uniqueKeysWithValues: Set(computers).map { ($0, AccountMarks.own(defaults, source: $0)) }),
            erasedAt: erasedAt)
    }

    // MARK: On the way

    private static let key = "settings"
    /// The Watch asks for them. That starts the phone's app, which sends nothing by
    /// itself while it is not running: not even when the Watch app was just installed.
    public static var question: [String: Any] { ["ask": key] }
    public static func isQuestion(_ message: [String: Any]) -> Bool { message["ask"] as? String == key }
    public var message: [String: Any] { (try? JSONEncoder().encode(self)).map { [Self.key: $0] } ?? [:] }
    /// Nil for what a later version sends in another form.
    public init?(_ message: [String: Any]) {
        guard let data = message[Self.key] as? Data, let new = try? JSONDecoder().decode(Self.self, from: data),
            new.version == Self.current
        else { return nil }
        self = new
    }

    // MARK: On the Watch

    private static let heldKey = "settings.phone"
    private static let themeKey = "settings.theme"

    /// Where the app and its complications look for them, under the names that
    /// the phone uses, and once whole to apply them again.
    public func save(_ defaults: UserDefaults?) {
        defaults?.set(try? JSONEncoder().encode(self), forKey: Self.heldKey)
        defaults?.set(theme.rawValue, forKey: Self.themeKey)
        // Marks the phone no longer has are gone here too.
        AccountMarks.forget(defaults)
        for (source, choice) in choices { choice.save(defaults, source: source) }
        for (source, own) in marks { AccountMarks.save(own, defaults, source: source) }
    }
    public static func theme(_ defaults: UserDefaults?) -> ThemeID {
        defaults?.string(forKey: themeKey).flatMap(ThemeID.init) ?? .contour
    }
    /// The last ones received.
    public static func held(_ defaults: UserDefaults?) -> WatchSettings? {
        defaults?.data(forKey: heldKey).flatMap { WatchSettings([key: $0]) }
    }
    /// The computer the phone shows, while the Watch shows another one and could
    /// show it. It may arrive before that computer's snapshot does.
    public func missing(in summary: CacheSummary?) -> String? {
        guard let shown, let summary, summary.shown?.source.id != shown, summary.macs.contains(where: { $0.id == shown }) else { return nil }
        return shown
    }
}
