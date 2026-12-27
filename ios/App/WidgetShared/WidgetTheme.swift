import AppIntents
import MobileCore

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
