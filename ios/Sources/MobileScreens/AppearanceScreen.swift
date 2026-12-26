import MobileCore
import SwiftUI

public enum AppearanceChoice: String, CaseIterable, Sendable {
    case automatic, light, dark

    var name: String {
        switch self {
        case .automatic: Copy.automatic
        case .light: Copy.light
        case .dark: Copy.dark
        }
    }
}

public struct AppearanceScreen: View {
    let themes: [any MobileTheme]
    let sample: HomeModel
    let context: ThemeContext
    @Binding var theme: ThemeID
    @Binding var appearance: AppearanceChoice
    @Namespace private var thumbnails
    /// Each thumbnail is the theme's real home screen, drawn small.
    public init(
        themes: [any MobileTheme], sample: HomeModel, _ context: ThemeContext, theme: Binding<ThemeID>,
        appearance: Binding<AppearanceChoice>
    ) {
        self.themes = themes
        self.sample = sample
        self.context = context
        self._theme = theme
        self._appearance = appearance
    }

    private var palette: ThemePalette {
        (themes.first { $0.id == theme } ?? themes.first)?.palette(context.scheme) ?? .contour(context.scheme)
    }
    private var columns: Int { context.prefersList ? 2 : 3 }
    private let gap: CGFloat = 15

    public var body: some View {
        let content = context.size.width - ThemeContext.margin * 2
        let width = (content - gap * CGFloat(columns - 1)) / CGFloat(columns)
        ScreenPage(context: context, palette: palette, top: 20, bottom: 14) {
            VStack(alignment: .leading, spacing: 28) {
                ForEach(Array(stride(from: 0, to: themes.count, by: columns)), id: \.self) { start in
                    HStack(alignment: .top, spacing: gap) {
                        ForEach(themes[start..<min(start + columns, themes.count)], id: \.id) { item in
                            option(item, width)
                        }
                    }
                }
            }
            .overlay { if themes.contains(where: { $0.id == theme }) { selection(width) } }
            appearanceRow.padding(.top, 34)
            Text(Copy.widgetThemeNote).font(context.font(13)).foregroundStyle(palette.secondary)
                .fixedSize(horizontal: false, vertical: true).padding(.top, 18)
        }
    }

    /// One outline for the whole grid, so it travels to the theme that is picked.
    private func selection(_ width: CGFloat) -> some View {
        RoundedRectangle(cornerRadius: Thumbnail.radius(width) + 4.5, style: .continuous)
            .stroke(palette.ink, lineWidth: 1.5).padding(-4.5)
            .matchedGeometryEffect(id: theme, in: thumbnails, isSource: false)
            .allowsHitTesting(false).accessibilityHidden(true)
    }

    private func option(_ item: any MobileTheme, _ width: CGFloat) -> some View {
        let isSelected = item.id == theme
        return VStack(spacing: 11) {
            Thumbnail(
                theme: item, sample: sample, scheme: context.scheme, width: width, isStatic: context.isStatic)
                .matchedGeometryEffect(id: item.id, in: thumbnails)
            HStack(spacing: 5) {
                if isSelected { Image(systemName: "checkmark").font(context.font(12, .medium)).transition(.opacity) }
                Text(Copy.themeName(item.id)).lineLimit(1).minimumScaleFactor(0.8)
            }
            .font(context.font(15)).foregroundStyle(isSelected ? palette.accent : palette.ink)
        }
        .frame(width: width).accessibilityHidden(true)
        // On top, so nothing inside the pictured screen can take the tap.
        .overlay {
            Button { theme = item.id } label: { Color.clear.contentShape(Rectangle()) }
                .buttonStyle(.plain)
                .accessibilityLabel(Copy.themeName(item.id))
                .accessibilityAddTraits(isSelected ? .isSelected : [])
        }
    }

    private var appearanceRow: some View {
        let layout = context.prefersList
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 12)) : AnyLayout(HStackLayout(spacing: 20))
        return layout {
            Text(Copy.appearance).font(context.font(17)).accessibilityHidden(true)
            if context.isStatic {
                segments
            } else {
                Picker(Copy.appearance, selection: $appearance) {
                    ForEach(AppearanceChoice.allCases, id: \.self) { Text($0.name).tag($0) }
                }
                .pickerStyle(.segmented).controlSize(.large).labelsHidden()
            }
        }
        .frame(minHeight: 44)
    }

    /// Stands in for the system control, which does not draw to an image.
    private var segments: some View {
        HStack(spacing: 0) {
            ForEach(AppearanceChoice.allCases, id: \.self) { choice in
                let isOn = choice == appearance
                Text(choice.name).font(context.font(13, isOn ? .medium : .regular))
                    .foregroundStyle(palette.ink).lineLimit(1).minimumScaleFactor(0.7)
                    .frame(maxWidth: .infinity, minHeight: 28)
                    .background { if isOn { Capsule().fill(palette.ink.opacity(0.14)) } }
            }
        }
        .padding(2).background(Capsule().fill(palette.ink.opacity(0.07)))
    }
}

/// A theme's home screen at phone size, scaled down. It is a picture: nothing in
/// it can be tapped or read out, and it is drawn once. Six live screens had to
/// be worked out again for every step of a change of theme.
private struct Thumbnail: View {
    let theme: any MobileTheme
    let sample: HomeModel
    let scheme: ColorScheme
    let width: CGFloat
    let isStatic: Bool

    @Environment(\.displayScale) private var displayScale
    @State private var picture: CGImage?

    private struct Key: Equatable {
        var sample: HomeModel
        var scheme: ColorScheme
        var width: CGFloat
    }

    private static let screen = CGSize(width: 390, height: 844)
    static func radius(_ width: CGFloat) -> CGFloat { width * 0.17 }

    var body: some View {
        let palette = theme.palette(scheme)
        let scale = width / Self.screen.width
        let shape = RoundedRectangle(cornerRadius: Self.radius(width), style: .continuous)
        ZStack {
            palette.background
            if isStatic {
                page.scaleEffect(scale, anchor: .topLeading)
                    .frame(width: width, height: Self.screen.height * scale, alignment: .topLeading)
            } else if let picture {
                Image(decorative: picture, scale: 1).resizable().transition(.opacity)
            }
        }
        .frame(width: width, height: Self.screen.height * scale)
        .clipShape(shape)
        .overlay { shape.strokeBorder(palette.hairline, lineWidth: 0.75) }
        .allowsHitTesting(false)
        .accessibilityHidden(true)
        .task(id: Key(sample: sample, scheme: scheme, width: width)) {
            guard !isStatic else { return }
            // One at a time, with room for a frame between them.
            await Task.yield()
            let renderer = ImageRenderer(content: page)
            renderer.scale = scale * displayScale
            let drawn = renderer.cgImage
            withAnimation(picture == nil ? .easeOut(duration: 0.2) : nil) { picture = drawn }
        }
    }

    private var page: some View {
        let context = ThemeContext(
            size: Self.screen, insets: EdgeInsets(top: 59, leading: 0, bottom: 100, trailing: 0),
            scheme: scheme, now: sample.now, isStatic: true)
        return Color.clear
            .frame(width: Self.screen.width, height: Self.screen.height)
            .overlay(alignment: .top) {
                theme.home(sample, context).fixedSize(horizontal: false, vertical: true)
            }
            .background(theme.palette(scheme).background)
            .environment(\.colorScheme, scheme)
    }
}
