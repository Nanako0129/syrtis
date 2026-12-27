import ActivityKit
import MobileCore
import MobileThemes
import SwiftUI
import WidgetKit

struct QuotaActivityWidget: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: QuotaActivityAttributes.self) { activity in
            LockScreenActivity(activity: activity)
        } dynamicIsland: { activity in
            let theme = ThemeRegistry.theme(activity.attributes.theme)
            // The island is black in either appearance.
            let palette = theme.palette(.dark)
            let model = activity.state.model(isStale: activity.isStale, at: .now)
            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    if let hero = model.hero {
                        ProviderIcon(hero.provider, size: 32).grayscale(hero.isStale ? 1 : 0)
                            .padding(.leading, 4)
                    }
                }
                DynamicIslandExpandedRegion(.trailing) {
                    IslandFigure(model: model, palette: palette, size: 26, isDemo: activity.attributes.isDemo)
                        .padding(.trailing, 4)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    IslandStatus(model: model, palette: palette, isDemo: activity.attributes.isDemo)
                }
            } compactLeading: {
                if let hero = model.hero {
                    ProviderIcon(hero.provider, size: 22).grayscale(hero.isStale ? 1 : 0)
                }
            } compactTrailing: {
                IslandFigure(model: model, palette: palette, size: 15, isDemo: activity.attributes.isDemo)
            } minimal: {
                IslandFigure(model: model, palette: palette, size: 11, isDemo: activity.attributes.isDemo)
            }
            .keylineTint(palette.line)
        }
    }
}

private struct LockScreenActivity: View {
    let activity: ActivityViewContext<QuotaActivityAttributes>
    @Environment(\.colorScheme) private var scheme
    /// The tallest the system allows, and the height themes are drawn at.
    private static let height: CGFloat = 160

    var body: some View {
        let theme = ThemeRegistry.theme(activity.attributes.theme)
        let model = activity.state.model(isStale: activity.isStale, at: .now)
        GeometryReader { proxy in
            let context = ThemeContext(size: proxy.size, scheme: scheme, now: model.now, rendering: .widget,
                isDemo: activity.attributes.isDemo)
            theme.liveActivity(model, context)
                .frame(width: proxy.size.width, height: proxy.size.height)
                .background { theme.widgetBackground(model, context) }
        }
        .frame(height: Self.height)
        .activityBackgroundTint(theme.palette(scheme).surface)
        .activitySystemActionForegroundColor(theme.palette(scheme).ink)
    }
}

private struct IslandFigure: View {
    let model: HomeModel
    let palette: ThemePalette
    let size: CGFloat
    let isDemo: Bool

    var body: some View {
        if let hero = model.hero {
            Text(Copy.percent(hero))
                .font(.system(size: size, weight: size > 20 ? .light : .medium)).monospacedDigit()
                .foregroundStyle(hero.isStale ? palette.secondary : palette.headline(model.state))
                .lineLimit(1).minimumScaleFactor(0.7)
                .accessibilityLabel(
                    "\(Copy.title(hero)), \(Copy.percent(hero)) \(Copy.remainingLabel(hero, now: model.now))"
                        + (isDemo ? ", " + Copy.demoNotice : ""))
        }
    }
}

/// No countdowns: the island is not redrawn as they run.
private struct IslandStatus: View {
    let model: HomeModel
    let palette: ThemePalette
    let isDemo: Bool

    var body: some View {
        if let hero = model.hero {
            VStack(alignment: .leading, spacing: 3) {
                Text(Copy.title(hero)).font(.system(size: 13)).foregroundStyle(palette.secondary)
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    if model.state.isUrgent {
                        Image(systemName: "exclamationmark.triangle").font(.system(size: 14))
                            .accessibilityHidden(true)
                    }
                    // No news is not proof that the computer is offline.
                    Text(
                        model.state == .stale
                            ? Copy.noNewerReading
                            : Copy.headline(model.state, hero, source: model.sourceName, now: model.now))
                        .font(.system(size: 20))
                }
                .foregroundStyle(palette.headline(model.state))
                HStack(spacing: 8) {
                    if let reset = Copy.resetLine(hero, now: model.now) {
                        Text(reset).foregroundStyle(palette.ink)
                    }
                    Text(isDemo ? Copy.demoNotice : Copy.updatedAt(hero.readAt, now: model.now)).foregroundStyle(palette.secondary)
                }
                .font(.system(size: 13))
            }
            .lineLimit(1).minimumScaleFactor(0.8)
            .frame(maxWidth: .infinity, alignment: .leading).padding(.horizontal, 4)
            .accessibilityElement(children: .combine)
        }
    }
}
