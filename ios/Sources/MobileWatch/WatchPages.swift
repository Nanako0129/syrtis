import MobileCore
import SwiftUI

/// What every page of the Watch app is drawn with. Always dark: the system has
/// no light appearance there.
@MainActor
public struct WatchLook {
    public let theme: any MobileTheme
    /// The wrist is down: less light, and no colour that fills.
    public let isDimmed: Bool
    let isStatic: Bool

    public init(_ theme: any MobileTheme, isDimmed: Bool = false, isStatic: Bool = false) {
        self.theme = theme
        self.isDimmed = isDimmed
        self.isStatic = isStatic
    }

    public var palette: ThemePalette { theme.palette(.dark) }

    func context(_ size: CGSize, _ now: Date) -> ThemeContext {
        ThemeContext(size: size, scheme: .dark, now: now, rendering: isDimmed ? .tintedWidget : .widget, isStatic: isStatic)
    }
    func glyph(_ reading: WindowReading, _ side: CGFloat, _ now: Date) -> some View {
        let size = CGSize(width: side * 1.06, height: side)
        return theme.glyph(reading, size: size, context(size, now)).frame(width: size.width, height: size.height)
            .opacity(isDimmed ? 0.75 : 1).accessibilityHidden(true)
    }
    func tone(_ reading: WindowReading) -> Color { palette.tone(reading) }
}

/// The first quota: whether it lasts, how much is left, when it is back.
public struct WatchHome: View {
    let reading: WindowReading
    let now: Date
    let look: WatchLook

    public init(_ reading: WindowReading, now: Date, _ look: WatchLook) {
        self.reading = reading
        self.now = now
        self.look = look
    }

    public var body: some View {
        GeometryReader { proxy in
            VStack(alignment: .leading, spacing: 0) {
                Figure(reading: reading, label: Copy.windowName(reading), now: now, look: look, width: proxy.size.width)
                Spacer(minLength: 2)
                Text(Copy.verdict(reading, now: now)).font(.system(size: 20, weight: .semibold)).foregroundStyle(look.tone(reading))
                HStack {
                    Text(Copy.resetLine(reading, now: now) ?? "").foregroundStyle(look.palette.ink)
                    Spacer(minLength: 4)
                    Text(Copy.updatedAt(reading.readAt, now: now)).foregroundStyle(look.palette.secondary)
                }
                .font(.system(size: 13))
            }
            .lineLimit(1).minimumScaleFactor(0.7)
        }
        .accessibilityElement(children: .ignore).accessibilityLabel(Copy.spoken(reading, now: now))
    }
}

/// The figure beside the theme's graphic.
struct Figure: View {
    let reading: WindowReading
    let label: String
    let now: Date
    let look: WatchLook
    let width: CGFloat
    var isAhead = false

    var body: some View {
        HStack(alignment: .center, spacing: 0) {
            VStack(alignment: .leading, spacing: 0) {
                Text(label).font(.system(size: 13)).foregroundStyle(isAhead ? look.palette.accent : look.palette.secondary)
                Text(Copy.percent(reading)).font(.system(size: 40, weight: .light)).monospacedDigit().foregroundStyle(look.palette.ink)
                    .contentTransition(.numericText(value: reading.remaining ?? 0)).fixedSize()
            }
            Spacer(minLength: 0)
            look.glyph(reading, min(96, width * 0.42), now)
        }
        .lineLimit(1).minimumScaleFactor(0.75)
    }
}

/// One line of the list of all quotas.
public struct WatchRow: View {
    let reading: WindowReading
    let now: Date
    let look: WatchLook

    public init(_ reading: WindowReading, now: Date, _ look: WatchLook) {
        self.reading = reading
        self.now = now
        self.look = look
    }

    public var body: some View {
        HStack(spacing: 7) {
            look.glyph(reading, 26, now)
            VStack(alignment: .leading, spacing: 0) {
                Text(Copy.who(reading)).font(.system(size: 15, weight: .semibold)).foregroundStyle(look.palette.ink)
                Text(reading.needsAttention ? Copy.shortTime(reading, now: now) : Copy.windowName(reading)).font(.system(size: 12))
                    .foregroundStyle(reading.needsAttention ? look.tone(reading) : look.palette.secondary).truncationMode(.middle)
            }
            Spacer(minLength: 0)
            Text(Copy.percent(reading)).font(.system(size: 17, weight: .medium)).monospacedDigit().foregroundStyle(look.tone(reading))
                .fixedSize()
        }
        .lineLimit(1).minimumScaleFactor(0.8)
        .accessibilityElement(children: .ignore).accessibilityLabel(Copy.spoken(reading, now: now))
    }
}

/// Today's tokens and the month so far.
public struct WatchUsage: View {
    let model: UsageModel
    let look: WatchLook

    /// Counted in tokens; the cost stands below.
    public init(_ snapshot: QuotaSnapshot, now: Date, _ look: WatchLook) {
        model = UsageModel(snapshot, now: now, unit: .tokens)
        self.look = look
    }

    public var body: some View {
        let palette = look.palette
        GeometryReader { proxy in
            VStack(alignment: .leading, spacing: 0) {
                Text(Copy.today(model.today)).font(.system(size: 13)).foregroundStyle(palette.secondary)
                HStack(alignment: .firstTextBaseline, spacing: 4) {
                    Text(Copy.compact(model.today.tokens)).font(.system(size: 38, weight: .light)).monospacedDigit().foregroundStyle(palette.ink)
                    Text("tokens").font(.system(size: 13)).foregroundStyle(palette.secondary)
                }
                Text(Copy.usd(model.today.usd)).font(.system(size: 13)).foregroundStyle(palette.secondary).privacySensitive()
                UsageBars(model, look.theme, look.context(proxy.size, model.now)).padding(.vertical, 6)
                HStack {
                    Text("\(Copy.month(model.month)) \(Copy.count(model.total))").foregroundStyle(palette.ink)
                    Spacer(minLength: 4)
                    Text(Copy.average(Copy.count(model.average))).foregroundStyle(palette.secondary)
                }
                .font(.system(size: 13))
            }
            .lineLimit(1).minimumScaleFactor(0.7)
        }
        .accessibilityElement(children: .combine)
    }
}

/// What today's tokens went to.
public struct WatchModels: View {
    let model: UsageModel
    let look: WatchLook

    public init(_ snapshot: QuotaSnapshot, now: Date, _ look: WatchLook) {
        model = UsageModel(snapshot, now: now, unit: .tokens)
        self.look = look
    }

    public var body: some View {
        ForEach(model.models.sorted { $0.value > $1.value }) { item in
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text(item.name).font(.system(size: 14)).truncationMode(.middle)
                    Spacer(minLength: 4)
                    Text(Copy.count(item.value)).font(.system(size: 14, weight: .medium)).monospacedDigit().fixedSize()
                }
                Capsule().fill(look.palette.dim.opacity(0.4)).frame(height: 3).overlay(alignment: .leading) {
                    GeometryReader { proxy in Capsule().fill(look.palette.line).frame(width: max(3, proxy.size.width * item.share)) }
                }
            }
            .foregroundStyle(look.palette.ink).lineLimit(1)
        }
    }
}
