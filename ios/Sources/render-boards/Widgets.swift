import MobileCore
import SwiftUI

struct Look {
    let theme: any MobileTheme
    let scheme: ColorScheme
    var tinted = false
    @MainActor var palette: ThemePalette { theme.palette(scheme) }
    func context(_ size: CGSize) -> ThemeContext {
        ThemeContext(size: size, scheme: scheme, now: Sample.now, rendering: tinted ? .tintedWidget : .widget, isStatic: true)
    }
    @MainActor func tone(_ reading: WindowReading) -> Color {
        if tinted { return .white }
        return Sample.isLow(reading) ? palette.critical : reading.gapSeconds != nil ? palette.warn : palette.ink
    }
    @MainActor func glyph(_ reading: WindowReading, _ width: CGFloat, _ height: CGFloat) -> some View {
        let size = CGSize(width: width, height: height)
        return theme.glyph(reading, size: size, context(size)).frame(width: width, height: height)
    }
}
