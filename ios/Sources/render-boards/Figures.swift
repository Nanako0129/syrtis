import MobileCore
import MobileWatch
import SwiftUI

/// The widest figures that occur, in every place that shows use: none may be cut.
struct FiguresBoard: View {
    let theme: any MobileTheme
    static let snapshot: QuotaSnapshot = {
        var value = Sample.snapshot
        // Five signs in tokens; seven in dollars, and a month in the ten thousands.
        value.usage.tokens = 88_800_000
        value.usage.usd = 888.88
        value.usage.isIncomplete = true
        for index in value.usage.days.indices {
            value.usage.days[index].usd = 1288.88
            value.usage.days[index].tokens = 2_880_000_000
        }
        value.usage.days[value.usage.days.count - 1].usd = 888.88
        value.usage.days[value.usage.days.count - 1].tokens = 88_800_000
        for index in value.usage.models.indices {
            value.usage.models[index].usd = 2888.88
            value.usage.models[index].tokens = 88_800_000
        }
        return value
    }()

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack(alignment: .top, spacing: 18) {
                Screen("", theme, inset: 0, isWhole: true) { WatchUsage(Self.snapshot, now: Sample.now, WatchLook(theme, isStatic: true)) }
                usage(.rectangular, .tokens)
                usage(.rectangular, .cost)
                usage(.circular, .tokens)
                usage(.circular, .cost)
            }
            ForEach([UsageUnit.tokens, .cost], id: \.self) { unit in
                HStack(alignment: .top, spacing: 18) {
                    usage(.small, unit)
                    usage(.medium, unit)
                    usage(.large, unit)
                    overview(.medium, unit)
                    overview(.large, unit)
                }
            }
        }
        .padding(20).background(Color(hex: 0x24282C)).environment(\.colorScheme, .dark)
    }

    private func context(_ size: WidgetSize) -> ThemeContext {
        ThemeContext(size: Board.box(size), scheme: .dark, now: Sample.now, rendering: .widget, isStatic: true)
    }
    private func usage(_ size: WidgetSize, _ unit: UsageUnit) -> some View {
        UsageWidgetBody(Self.snapshot, unit: unit, theme, size, context(size), swap: [.circular, .rectangular].contains(size) ? nil : { $0 })
            .frame(width: Board.box(size).width, height: Board.box(size).height)
            .background { UsageWidgetBackground(Self.snapshot, unit: unit, theme, size, context(size)) }
            .clipShape(RoundedRectangle(cornerRadius: [.circular, .rectangular].contains(size) ? 0 : 24, style: .continuous))
    }
    private func overview(_ size: WidgetSize, _ unit: UsageUnit) -> some View {
        let content = Sample.source(.automatic).content(at: Sample.now)
        return OverviewWidgetBody(content, Self.snapshot, unit: unit, theme, size, context(size), swap: { $0 })
            .frame(width: Board.box(size).width, height: Board.box(size).height)
            .background { OverviewWidgetBackground(content, theme, context(size)) }
            .clipShape(RoundedRectangle(cornerRadius: 24, style: .continuous))
    }
}
