import AppIntents
import MobileCore
import SwiftUI

/// The button on a widget's figure. The system draws the widget again when it is
/// done, which does not count against the widget's daily number.
struct SwapUnitIntent: AppIntent {
    static let title: LocalizedStringResource = "Count in"
    static let isDiscoverable = false

    @Parameter(title: "Usage") var kind: String
    /// What the widget was set to.
    @Parameter(title: "Count in") var unit: WidgetUnit

    init() {}
    init(kind: String, unit: UsageUnit) {
        self.kind = kind
        self.unit = unit == .cost ? .cost : .tokens
    }

    func perform() async throws -> some IntentResult {
        UnitSwap.swap(unit.unit, kind: kind, PhoneSync.defaults)
        return .result()
    }

    /// Around the figure of a widget of this kind.
    @MainActor static func button(_ kind: String, _ unit: UsageUnit) -> (AnyView) -> AnyView {
        { label in AnyView(Button(intent: SwapUnitIntent(kind: kind, unit: unit)) { label }.buttonStyle(.plain)) }
    }
}
