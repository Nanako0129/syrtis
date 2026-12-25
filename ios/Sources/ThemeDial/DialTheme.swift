import MobileCore
import SwiftUI

/// A real 12-hour dial: the window lies on the clock at the hours it covers.
@MainActor
public struct DialTheme: MobileTheme {
    public nonisolated let id = ThemeID.dial
    public nonisolated var tabSymbol: String { "clock" }
    public nonisolated init() {}

    public func palette(_ scheme: ColorScheme) -> ThemePalette { .dial(scheme) }
    public func home(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(DialHome(model: model, context: context))
    }
    public func detail(_ model: DetailModel, _ context: ThemeContext) -> AnyView {
        AnyView(DialDetail(model: model, context: context))
    }
    public func usage(_ model: UsageModel, _ context: ThemeContext) -> AnyView {
        AnyView(DialUsage(model: model, context: context))
    }
    public func widgetSmall(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(DialWidgetSmall(model: model, context: context))
    }
    public func widgetMedium(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(DialWidgetMedium(model: model, context: context))
    }
    public func accessoryCircular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(DialCircular(reading: reading, context: context))
    }
    public func accessoryRectangular(_ reading: WindowReading, _ context: ThemeContext) -> AnyView {
        AnyView(DialRectangular(reading: reading, context: context))
    }
    public func liveActivity(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(DialLiveActivity(model: model, context: context))
    }
    public func widgetBackground(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        AnyView(ThemePalette.dial(context).surface)
    }
    public func glyph(_ reading: WindowReading, size: CGSize, _ context: ThemeContext) -> AnyView {
        AnyView(DialGlyph(reading: reading, context: context).frame(width: size.width, height: size.height))
    }
}

/// The dial without words.
struct DialGlyph: View {
    let reading: WindowReading
    let context: ThemeContext

    var body: some View {
        GeometryReader { proxy in
            let side = min(proxy.size.width, proxy.size.height)
            let weight = 1 + side * 0.02
            DialFace(
                plan: DialPlan(reading, now: context.now),
                ink: DialInk(context, urgent: reading.isNearlyGone), radius: side / 2 - weight * 1.6 - 1,
                weight: weight, ticks: side < 60 ? .none : .sparse, handFrom: 0.55)
        }
    }
}
