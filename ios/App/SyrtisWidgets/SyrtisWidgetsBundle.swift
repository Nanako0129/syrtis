import MobileCore
import SwiftUI
import WidgetKit

@main
struct SyrtisWidgetsBundle: WidgetBundle {
    init() { Copy.zone = .autoupdatingCurrent }

    var body: some Widget {
        QuotaWidget()
        UsageWidget()
        OverviewWidget()
        QuotaActivityWidget()
    }
}
