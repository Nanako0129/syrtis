import AppIntents
import MobileCore
import WidgetKit

/// The titles are literals because the system reads them from the built file.
/// They match Copy's names for the same things.
struct QuotaWidgetIntent: WidgetConfigurationIntent {
    static let title: LocalizedStringResource = "Quota"

    @Parameter(title: "Theme", default: .contour)
    var theme: WidgetTheme
}

enum WidgetTheme: String, AppEnum {
    case contour, sky, tide, dial, hours, cards

    static let typeDisplayRepresentation: TypeDisplayRepresentation = "Theme"
    static let caseDisplayRepresentations: [WidgetTheme: DisplayRepresentation] = [
        .contour: "Contour", .sky: "Sky", .tide: "Tide", .dial: "Dial", .hours: "Hours",
        .cards: "Cards",
    ]

    var id: ThemeID {
        switch self {
        case .contour: .contour
        case .sky: .sky
        case .tide: .tide
        case .dial: .dial
        case .hours: .hours
        case .cards: .cards
        }
    }
}
