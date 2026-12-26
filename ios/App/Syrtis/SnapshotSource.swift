import Foundation
import MobileCore

/// Where the app's data comes from.
protocol SnapshotSource: Sendable {
    /// The app labels everything on screen as sample data while this is true.
    var isDemo: Bool { get }
    func load(now: Date) async throws -> QuotaSnapshot
}

struct DemoSource: SnapshotSource {
    let scenario: DemoScenario
    let isDemo = true
    func load(now: Date) async throws -> QuotaSnapshot { DemoData.snapshot(scenario, now: now) }
}
