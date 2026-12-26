import MobileCore
import SwiftUI

/// The frame every screen here shares: side margins, bar insets, the palette's
/// background, and one flexible part that takes the height the rest leaves.
struct ScreenPage<Content: View>: View {
    let context: ThemeContext
    let palette: ThemePalette
    var top: CGFloat = 0
    var bottom: CGFloat = 0
    @ViewBuilder let content: Content

    var body: some View {
        PageLayout(
            height: context.size.height - context.insets.top - context.insets.bottom - top - bottom
        ) { content }
        .padding(.top, context.insets.top + top)
        .padding(.bottom, context.insets.bottom + bottom)
        .padding(.horizontal, ThemeContext.margin)
        .frame(width: context.size.width, alignment: .topLeading)
        .background(palette.background)
        .foregroundStyle(palette.ink)
    }
}

/// The least and most height of the part marked with `fillsPage`.
private struct PageFill: LayoutValueKey {
    static let defaultValue: ClosedRange<CGFloat>? = nil
}

extension View {
    func fillsPage(_ range: ClosedRange<CGFloat>) -> some View { layoutValue(key: PageFill.self, value: range) }
}

/// A leading column at least `height` tall. A `Spacer` cannot do this: the
/// shell scrolls these screens, so they are measured with no height proposed.
struct PageLayout: Layout {
    let height: CGFloat

    private func heights(_ width: CGFloat, _ subviews: Subviews) -> [CGFloat] {
        let fixed = subviews.map { view in
            view[PageFill.self] == nil
                ? view.sizeThatFits(ProposedViewSize(width: width, height: nil)).height : 0
        }
        let left = height - fixed.reduce(0, +)
        return zip(subviews, fixed).map { view, own in
            view[PageFill.self].map { min(max(left, $0.lowerBound), $0.upperBound) } ?? own
        }
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? 0
        return CGSize(width: width, height: max(height, heights(width, subviews).reduce(0, +)))
    }

    func placeSubviews(
        in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()
    ) {
        var y = bounds.minY
        for (view, height) in zip(subviews, heights(bounds.width, subviews)) {
            view.place(
                at: CGPoint(x: bounds.minX, y: y),
                proposal: ProposedViewSize(width: bounds.width, height: height))
            y += height
        }
    }
}

extension ThemeContext {
    /// "61 days" with the number large and the unit small.
    func figure(_ text: String, size: CGFloat, unit: CGFloat = 13) -> AttributedString {
        var result = AttributedString(text)
        result.font = font(unit)
        if let start = text.firstIndex(where: { $0.isNumber || $0 == "$" }),
            let end = text.lastIndex(where: \.isNumber),
            let range = Range(start...end, in: result)
        {
            result[range].font = font(size, .light)
        }
        return result
    }
}

extension AttributedString {
    func colored(_ color: Color) -> AttributedString {
        var copy = self
        copy.foregroundColor = color
        return copy
    }
}

extension Double {
    /// How far a part that starts and ends inside the whole has come, 0...1.
    func part(_ start: Double, _ end: Double) -> Double { min(max((self - start) / (end - start), 0), 1) }
}

extension Path {
    /// The first part of the line, as a pen would have drawn it. All of it is
    /// the path itself, because trimming opens the corner where it closes.
    func drawn(_ share: Double) -> Path {
        share >= 1 ? self : share <= 0 ? Path() : trimmedPath(from: 0, to: share)
    }
}


/// Shades of the theme's line colour, from almost the background to beyond the
/// line, with lightness in proportion to the amount.
///
/// Built in Oklab instead of mixing the palette's colours: a mix with the
/// background or the ink greys out in the middle.
struct Ramp {
    private let ground: Oklab
    private let line: Oklab
    private let last: Double

    init(_ palette: ThemePalette) {
        ground = Oklab(palette.background)
        line = Oklab(palette.line)
        last = line.l + (Oklab(palette.ink).l - line.l) * 0.72
    }

    /// `share` is 0...1 of the largest amount.
    func color(_ share: Double) -> Color {
        let depth = 0.1 + 0.9 * min(max(share, 0), 1)
        let l = ground.l + (last - ground.l) * depth
        // Strongest in the middle and gone at black and white, as in paint.
        let chroma = min(1.35, 2.1 * l, sin(.pi * l) / max(sin(.pi * line.l), 0.2))
        return Oklab(l: l, a: line.a * chroma, b: line.b * chroma).color
    }
}

private struct Oklab {
    var l: Double
    var a: Double
    var b: Double

    init(l: Double, a: Double, b: Double) {
        self.l = l
        self.a = a
        self.b = b
    }

    init(_ color: Color) {
        let c = color.resolve(in: EnvironmentValues())
        let (red, green, blue) = (Double(c.linearRed), Double(c.linearGreen), Double(c.linearBlue))
        let x = cbrt(0.4122214708 * red + 0.5363325363 * green + 0.0514459929 * blue)
        let y = cbrt(0.2119034982 * red + 0.6806995451 * green + 0.1073969566 * blue)
        let z = cbrt(0.0883024619 * red + 0.2817188376 * green + 0.6299787005 * blue)
        l = 0.2104542553 * x + 0.7936177850 * y - 0.0040720468 * z
        a = 1.9779984951 * x - 2.4285922050 * y + 0.4505937099 * z
        b = 0.0259040371 * x + 0.7827717662 * y - 0.8086757660 * z
    }

    var color: Color {
        let x = pow(l + 0.3963377774 * a + 0.2158037573 * b, 3)
        let y = pow(l - 0.1055613458 * a - 0.0638541728 * b, 3)
        let z = pow(l - 0.0894841775 * a - 1.2914855480 * b, 3)
        func unit(_ value: Double) -> Double { min(max(value, 0), 1) }
        return Color(
            .sRGBLinear, red: unit(4.0767416621 * x - 3.3077115913 * y + 0.2309699292 * z),
            green: unit(-1.2684380046 * x + 2.6097574011 * y - 0.3413193965 * z),
            blue: unit(-0.0041960863 * x - 0.7034186147 * y + 1.7076147010 * z))
    }
}
