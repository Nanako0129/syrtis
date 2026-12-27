import Foundation

/// The one thing the Watch can choose for itself: the quota that comes first on
/// it. Everything else it does as the phone does.
public enum WatchPin {
    private static let key = "settings.watch.pin"

    public static func held(_ defaults: UserDefaults?) -> String? { defaults?.string(forKey: key) }
    /// Nil follows the phone again.
    public static func set(_ reading: String?, _ defaults: UserDefaults?) { defaults?.set(reading, forKey: key) }
}

extension WidgetSource {
    /// Whatever is automatic shows the quota that is pinned on this Watch. One that
    /// is hidden on the phone, gone, or of another computer than the one shown
    /// does not count, and is there again when the quota is.
    public func pinnedOnWatch(_ defaults: UserDefaults?) -> WidgetSource {
        guard scope == .automatic, let pin = WatchPin.held(defaults),
            everything.showing(choice).cards.contains(where: { card in
                card.windows.contains { card.id + WindowReading.separator + $0.id == pin }
            })
        else { return self }
        var source = self
        source.choice.focus = pin
        return source
    }
}
