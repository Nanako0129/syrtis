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
    public var message: [String: Any] { (try? JSONEncoder().encode(self)).map { [Self.key: $0] } ?? [:] }
    /// Nil for what a later version sends in another form.
    public init?(_ message: [String: Any]) {
        guard let data = message[Self.key] as? Data, let new = try? JSONDecoder().decode(Self.self, from: data),
            new.version == Self.current
        else { return nil }
        self = new
    }

    // MARK: On the Watch

    private static let themeKey = "settings.theme"
    private static let erasedKey = "settings.erasedAt"

    /// Where the app and its complications look for them, under the names that
    /// the phone uses.
    public func save(_ defaults: UserDefaults?) {
        defaults?.set(theme.rawValue, forKey: Self.themeKey)
        defaults?.set(erasedAt, forKey: Self.erasedKey)
        for (source, choice) in choices { choice.save(defaults, source: source) }
        for (source, own) in marks { AccountMarks.save(own, defaults, source: source) }
    }
    public static func theme(_ defaults: UserDefaults?) -> ThemeID {
        defaults?.string(forKey: themeKey).flatMap(ThemeID.init) ?? .contour
    }
    public static func erasedAt(_ defaults: UserDefaults?) -> Date? { defaults?.object(forKey: erasedKey) as? Date }
}
