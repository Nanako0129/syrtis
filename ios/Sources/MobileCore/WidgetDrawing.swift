import Foundation

/// What the placed widgets were last asked to draw.
///
/// The system draws each of them some 40 to 70 times a day while the app is not
/// in front, and then stops for the day. A Mac writes 96 to 288 times, mostly
/// to say that nothing changed, so not every write is worth one.
public struct WidgetDrawing: Codable, Equatable, Sendable {
    private struct Window: Codable, Equatable {
        var percent: Int
        var resetsAt: Date?
        var runsOutEarly: Bool
        var isLow: Bool
    }
    /// By reading id, and the accounts that could not be read.
    private var windows: [String: Window] = [:]
    private var problems: [String: ReadProblem] = [:]
    private var source: String?
    /// By computer: one may go up by what another goes down.
    private var usd: [String: Int] = [:]
    public var at: Date

    /// Never sooner than this, however urgent.
    static let least: TimeInterval = 5 * 60
    /// For another figure.
    static let changed: TimeInterval = 20 * 60
    /// For the same figures read again. Well before they would pass for old.
    static let same: TimeInterval = 28 * 60

    /// `others` as well, since a widget may be set to an account of another
    /// computer than the one shown.
    public init(_ snapshot: QuotaSnapshot?, others: [QuotaSnapshot] = [], at date: Date) {
        at = date
        guard let snapshot else { return }
        source = snapshot.source.id
        let all = [snapshot] + others.filter { $0.source.id != snapshot.source.id }
        for one in all { usd[one.source.id] = Int(one.usage.usd.rounded()) }
        for card in all.flatMap(\.cards) {
            problems[card.id] = card.problem
            for window in card.windows {
                let early = window.pace?.runsOutAt.map { end in window.resetsAt.map { end < $0 } ?? true } ?? false
                let percent = Int(window.remaining.rounded())
                windows[card.id + WindowReading.separator + window.id] = Window(
                    percent: percent, resetsAt: window.resetsAt, runsOutEarly: early, isLow: percent <= 10)
            }
        }
    }

    /// Whether `new` is worth a drawing. In front of the reader they are free.
    public func isOutdated(by new: WidgetDrawing, isFree: Bool) -> Bool {
        let wait = new.at.timeIntervalSince(at)
        // A clock that was set back says nothing about how long it has been.
        if isFree || wait < 0 || isAnotherStory(than: new) && wait >= Self.least { return true }
        return wait >= (hasOtherFigures(than: new) ? Self.changed : Self.same)
    }

    /// Something appeared, went away, or now needs attention or no longer does.
    private func isAnotherStory(than new: WidgetDrawing) -> Bool {
        guard source == new.source, problems == new.problems, windows.keys == new.windows.keys else { return true }
        return windows.contains { id, old in
            guard let now = new.windows[id] else { return true }
            return old.runsOutEarly != now.runsOutEarly || old.isLow != now.isLow
        }
    }

    private func hasOtherFigures(than new: WidgetDrawing) -> Bool {
        usd != new.usd || windows.contains { id, old in
            // Another story, but too soon after the last one.
            guard let now = new.windows[id] else { return true }
            let moved = switch (old.resetsAt, now.resetsAt) {
            case (let a?, let b?): abs(a.timeIntervalSince(b)) > 60
            case (nil, nil): false
            default: true
            }
            return old.percent != now.percent || moved
        }
    }

    // MARK: Kept where the app and the widgets can read it

    private static let key = "widgets.drawn"
    public static func last(_ defaults: UserDefaults?) -> WidgetDrawing? {
        defaults?.data(forKey: key).flatMap { try? JSONDecoder().decode(Self.self, from: $0) }
    }
    public func save(_ defaults: UserDefaults?) {
        defaults?.set(try? JSONEncoder().encode(self), forKey: Self.key)
    }
}

/// Whether a widget on the Watch may wait for iCloud before it answers.
///
/// The system shows a blank card until the first answer of a new build has
/// come, and may end a widget that takes too long without telling anybody. One
/// that begins with iCloud each time could so stay blank until the app was
/// opened. So the first answer of a build is what is held, and whatever there
/// is, be it nothing, follows an attempt that never came to its end.
public enum WidgetPatience {
    private static func key(_ kind: String) -> String { "widget.answered." + kind }
    private static func waiting(_ build: String) -> String { "waiting " + build }

    /// `holds` says whether there are figures to show without iCloud. Call
    /// `answered` when the answer is ready, waited for or not.
    public static func mayWait(_ kind: String, build: String, holds: Bool, _ defaults: UserDefaults?) -> Bool {
        let last = defaults?.string(forKey: key(kind))
        guard holds ? last == build : last != waiting(build) else { return false }
        // Stays if the widget is ended before it has answered.
        defaults?.set(waiting(build), forKey: key(kind))
        return true
    }
    public static func answered(_ kind: String, build: String, _ defaults: UserDefaults?) {
        defaults?.set(build, forKey: key(kind))
    }

    /// How soon to ask again after an answer that asked nobody. The least time
    /// between two that the system grants.
    public static let soon: TimeInterval = 5 * 60
}
