import SwiftUI

/// The layout with no graphic: what a theme that has not been drawn yet shows.
@MainActor
public struct PlainTheme: MobileTheme {
    public nonisolated let id: ThemeID
    public nonisolated var tabSymbol: String { "gauge.with.needle" }
    public nonisolated init(_ id: ThemeID) { self.id = id }

    public func palette(_ scheme: ColorScheme) -> ThemePalette { .contour(scheme) }

    private func page(_ context: ThemeContext, @ViewBuilder _ content: () -> some View) -> AnyView {
        AnyView(
            VStack(alignment: .leading, spacing: 24, content: content)
                .padding(.horizontal, ThemeContext.margin)
                .padding(.top, context.insets.top + 8).padding(.bottom, context.insets.bottom)
                .frame(width: context.size.width, alignment: .topLeading)
                .frame(minHeight: context.size.height, alignment: .top)
                .background(palette(context.scheme).background))
    }

    private func figure(_ reading: WindowReading?, _ context: ThemeContext, _ size: CGFloat) -> some View {
        Text(reading.map(Copy.percent) ?? "—").font(context.font(size, .light))
            .foregroundStyle(palette(context.scheme).ink)
    }

    public func home(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        let p = palette(context.scheme)
        return page(context) {
            HomeHeader(model, context, p)
            figure(model.hero, context, 96)
            StatusLines(model, context, p)
            OtherWindows(model.others, context, p)
            HomeFooter(model, context, p)
        }
    }
    public func detail(_ model: DetailModel, _ context: ThemeContext) -> AnyView {
        let p = palette(context.scheme)
        return page(context) {
            StatusLines(state: model.state, hero: model.hero, source: model.sourceName, now: model.now, context, p, size: 32)
            figure(model.hero, context, 60)
            DetailWindows(model, context, p)
            DetailControls(model, context, p)
        }
    }
    public func usage(_ model: UsageModel, _ context: ThemeContext) -> AnyView {
        let p = palette(context.scheme)
        return page(context) {
            UsageHeader(model, context, p)
            UsageBreakdown(model, context, p)
        }
    }
    private func small(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(
            VStack(alignment: .leading, spacing: 4) {
                figure(model.hero, context, 34)
                Text(Copy.headline(model.state, model.hero, source: model.sourceName, now: model.now))
                if let hero = model.hero { Text(Copy.updatedAt(hero.readAt, now: context.now)) }
            }
            .font(context.font(11)).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading))
    }
    public func widgetSmall(_ model: HomeModel, _ context: ThemeContext) -> AnyView { small(model, context) }
    public func widgetMedium(_ model: HomeModel, _ context: ThemeContext) -> AnyView { small(model, context) }
    public func liveActivity(_ model: HomeModel, _ context: ThemeContext) -> AnyView { small(model, context) }
    public func accessoryCircular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(Text(Copy.percent(reading)))
    }
    public func accessoryRectangular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(Text("\(Copy.percent(reading)) \(Copy.window(reading))"))
    }
    public func widgetBackground(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(palette(context.scheme).surface)
    }
    public func glyph(_ reading: WindowReading, size: CGSize, _ context: ThemeContext) -> AnyView {
        AnyView(Text(Copy.percent(reading)).frame(width: size.width, height: size.height))
    }
}
