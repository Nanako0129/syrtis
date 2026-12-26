import ActivityKit
import MobileCore

struct QuotaActivityAttributes: ActivityAttributes {
    typealias ContentState = LiveQuota

    /// Fixed for the life of the activity: the widget process cannot read the
    /// app's settings.
    var theme: ThemeID
    var cardID: String
    var isDemo: Bool
}
