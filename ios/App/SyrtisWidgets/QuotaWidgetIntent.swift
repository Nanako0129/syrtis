import AppIntents
import MobileCore
import WidgetKit

/// The titles are literals because the system reads them from the built file.
/// They match Copy's names for the same things.
///
/// A placed widget is matched by the names of these types and parameters: none
/// of them may ever be renamed.
struct QuotaWidgetIntent: WidgetConfigurationIntent {
    static let title: LocalizedStringResource = "Quota"
    static let isDiscoverable = false

    @Parameter(title: "Show", default: .automatic)
    var scope: WidgetShows
    @Parameter(title: "Account")
    var account: AccountEntity?
    @Parameter(
        title: "Quotas",
        description: "In the order you tick them. Small shows the first, medium 4, large 7, and the Lock Screen up to 3.")
    var quotas: [QuotaEntity]?
    @Parameter(title: "Theme", default: .contour)
    var theme: WidgetTheme

    /// Only the row that the first one asks for, so that nothing on the sheet is
    /// without effect.
    static var parameterSummary: some ParameterSummary {
        Switch(\.$scope) {
            Case(.account) { Summary { \.$scope; \.$account; \.$theme } }
            Case(.quotas) { Summary { \.$scope; \.$quotas; \.$theme } }
            DefaultCase { Summary { \.$scope; \.$theme } }
        }
    }

    var chosen: WidgetScope { WidgetShows.scope(scope, account, quotas) }
}

enum WidgetShows: String, AppEnum {
    case automatic, account, quotas

    /// Half a setting is none: the widget stays automatic until it is complete.
    static func scope(_ shows: WidgetShows, _ account: AccountEntity?, _ quotas: [QuotaEntity]?) -> WidgetScope {
        switch shows {
        case .automatic: .automatic
        case .account: account?.scope ?? .automatic
        case .quotas: quotas.flatMap { $0.isEmpty ? nil : .picked($0.map(\.id)) } ?? .automatic
        }
    }

    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Show"
    static let caseDisplayRepresentations: [WidgetShows: DisplayRepresentation] = [
        .automatic: "Automatic", .account: "One account", .quotas: "Chosen quotas",
    ]
}
