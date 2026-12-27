import Foundation

/// A tap on a widget's figure counts it in the other unit. What the widget was
/// set to stays as it is. The system does not tell widgets apart, so a tap
/// counts for all of a kind that are set to the same unit, until the next tap.
public enum UnitSwap {
    private static func key(_ kind: String, _ unit: UsageUnit) -> String { "widgets.swapped.\(kind).\(unit.rawValue)" }

    public static func shown(_ unit: UsageUnit, kind: String, _ defaults: UserDefaults?) -> UsageUnit {
        defaults?.bool(forKey: key(kind, unit)) == true ? (unit == .cost ? .tokens : .cost) : unit
    }
    public static func swap(_ unit: UsageUnit, kind: String, _ defaults: UserDefaults?) {
        let key = key(kind, unit)
        defaults?.set(defaults?.bool(forKey: key) != true, forKey: key)
    }
}
