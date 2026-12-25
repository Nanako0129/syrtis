import MobileCore
import ThemeCards
import ThemeContour
import ThemeDial
import ThemeHours
import ThemeSky
import ThemeTide

/// The only place that knows every theme.
@MainActor
public enum ThemeRegistry {
    public static let all: [any MobileTheme] = [
        ContourTheme(), SkyTheme(), TideTheme(), DialTheme(), HoursTheme(), CardsTheme(),
    ]
    public static func theme(_ id: ThemeID) -> any MobileTheme { all.first { $0.id == id } ?? all[0] }
}
