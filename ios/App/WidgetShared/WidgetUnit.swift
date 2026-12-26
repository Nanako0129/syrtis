import AppIntents
import MobileCore

enum WidgetUnit: String, AppEnum {
    case tokens, cost
    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Count in"
    static let caseDisplayRepresentations: [WidgetUnit: DisplayRepresentation] = [.tokens: "Tokens", .cost: "Cost"]

    var unit: UsageUnit { self == .cost ? .cost : .tokens }
}
