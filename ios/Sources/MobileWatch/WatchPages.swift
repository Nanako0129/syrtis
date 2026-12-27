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
    /// Of the screen's height, where the words below the figure begin.
    static let floor: CGFloat = 0.55
    var scenic: (any ScenicTheme)? { theme as? any ScenicTheme }

    /// The colours of words on the picture.
    func words(_ reading: WindowReading) -> ThemePalette {
        guard let scenic, !isDimmed else { return palette }
        return scenic.words(reading, context(.zero, reading.readAt))
    }
    /// The whole screen as one picture, in the themes that have one.
    @ViewBuilder func scene(_ reading: WindowReading, floor: CGFloat, _ size: CGSize, _ now: Date) -> some View {
        if let scenic {
            scenic.scene([SceneBand(reading, x: size.width * 0.76, crest: 60, floor: floor, bottom: size.height, radius: 13)], context(size, now))
                .frame(width: size.width, height: size.height).opacity(isDimmed ? 0.7 : 1)
        }
    }

    func glyph(_ reading: WindowReading, _ side: CGFloat, _ now: Date) -> some View {
        let size = CGSize(width: side * 1.06, height: side)
        let glyph = if let scenic { scenic.mark(reading, tone(reading), size: size) } else { theme.glyph(reading, size: size, context(size, now)) }
        return glyph.frame(width: size.width, height: size.height)
            .opacity(isDimmed ? 0.75 : 1).accessibilityHidden(true)
    }
    func tone(_ reading: WindowReading) -> Color { palette.tone(reading) }
}

/// The first quota: whether it lasts, how much is left, when it is back. Below,
/// the next one to look at. Fills the whole screen, for the picture does.
public struct WatchHome: View {
    let reading: WindowReading
    let next: WindowReading?
    /// By the wearer, on this Watch.
    let isPinned: Bool
    let now: Date
    let look: WatchLook

    public init(_ reading: WindowReading, next: WindowReading? = nil, isPinned: Bool = false, now: Date, _ look: WatchLook) {
        self.isPinned = isPinned
        self.reading = reading
        self.next = next
        self.now = now
        self.look = look
    }

    public var body: some View {
        GeometryReader { proxy in
            let floor = proxy.size.height * WatchLook.floor
            let ink = look.words(reading)
            ZStack(alignment: .topLeading) {
                look.scene(reading, floor: floor, proxy.size, now)
                VStack(alignment: .leading, spacing: 0) {
                    WatchTitle(Copy.who(reading), look, isPinned: isPinned)
                    Figure(reading: reading, label: Copy.windowName(reading), now: now, look: look, width: proxy.size.width - 28)
                        .frame(height: floor - WatchTitle.height)
                    Text(Copy.verdict(reading, now: now)).font(.system(size: 19, weight: .semibold)).foregroundStyle(ink.tone(reading)).padding(.top, 5)
                    HStack {
                        Text(Copy.resetLine(reading, now: now) ?? "").foregroundStyle(ink.ink)
                        Spacer(minLength: 4)
                        Text(Copy.updatedAt(reading.readAt, now: now)).foregroundStyle(ink.secondary)
                    }
                    .font(.system(size: 13))
                    if let next {
                        Rectangle().fill(ink.hairline).frame(height: 0.5).padding(.top, 6).padding(.bottom, 4)
                        let own = look.words(next)
                        HStack(spacing: 6) {
                            // The icon says which service, and leaves the room to say when.
                            ProviderIcon(next.provider, size: 16, edge: ink.hairline).grayscale(next.isStale ? 1 : 0)
                            let detail = Text(next.needsAttention ? Copy.shortTime(next, now: now) : Copy.windowName(next)).font(.system(size: 12))
                                .foregroundStyle(next.needsAttention ? own.tone(next) : ink.secondary)
                            ViewThatFits(in: .horizontal) {
                                HStack(spacing: 6) {
                                    Text(Copy.who(next)).font(.system(size: 14, weight: .medium)).foregroundStyle(ink.ink)
                                    detail
                                }
                                HStack(spacing: 6) {
                                    if let mark = next.mark { Text(mark).font(.system(size: 14, weight: .medium)).foregroundStyle(ink.ink) }
                                    detail
                                }
                            }
                            Spacer(minLength: 0)
                            Text(Copy.percent(next)).font(.system(size: 15, weight: .medium)).monospacedDigit()
                                .foregroundStyle(next.needsAttention ? own.tone(next) : ink.ink).fixedSize()
                        }
                    }
                }
                .lineLimit(1).minimumScaleFactor(0.7).padding(.horizontal, 14)
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(([reading] + [next].compactMap(\.self)).map { Copy.spoken($0, now: now) }.joined(separator: ". "))
    }
}

/// Beside the system's clock, which leaves the left half of its line free.
struct WatchTitle: View {
    static let height: CGFloat = 40
    let text: String
    let look: WatchLook
    let isPinned: Bool
    init(_ text: String, _ look: WatchLook, isPinned: Bool = false) {
        self.text = text
        self.look = look
        self.isPinned = isPinned
    }
    var body: some View {
        HStack(spacing: 4) {
            Text(text)
            if isPinned { Image(systemName: "pin.fill").font(.system(size: 9)) }
        }
            .font(.system(size: 15, weight: .semibold)).foregroundStyle(look.palette.accent)
            .frame(maxWidth: 104, alignment: .leading).padding(.leading, 3).padding(.top, 14).frame(height: Self.height)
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
                Text(label).font(.system(size: 13)).foregroundStyle(isAhead ? look.palette.accent : look.scenic == nil ? look.palette.secondary : look.words(reading).ink)
                Text(Copy.percent(reading)).font(.system(size: 40, weight: .light)).monospacedDigit().foregroundStyle(look.words(reading).ink)
                    .contentTransition(.numericText(value: reading.remaining ?? 0)).fixedSize()
            }
            Spacer(minLength: 0)
            // In a picture of the whole screen it has its place already.
            if look.scenic == nil { look.glyph(reading, min(76, width * 0.44), now) }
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
    let usage: UsageSummary
    let look: WatchLook

    /// Counted in tokens; the cost stands below.
    public init(_ snapshot: QuotaSnapshot, now: Date, _ look: WatchLook) {
        model = UsageModel(snapshot, now: now, unit: .tokens)
        usage = snapshot.usage
        self.look = look
    }

    public var body: some View {
        let palette = look.scenic.map { $0.plain(look.context(.zero, model.now)) } ?? look.palette
        GeometryReader { proxy in
            let size = proxy.size
            let floor = size.height * 0.79
            ZStack(alignment: .topLeading) {
                if let scenic = look.scenic {
                    scenic.usageScene(MonthBand(model, left: 14, right: size.width - 14, crest: size.height * 0.55, floor: floor), look.context(size, model.now))
                        .frame(width: size.width, height: size.height).opacity(look.isDimmed ? 0.7 : 1)
                }
                VStack(alignment: .leading, spacing: 0) {
                    WatchTitle(Copy.usageTab, look)
                    Text([Copy.today(model.today), Copy.ofUsual(model)].compactMap(\.self).joined(separator: " \u{B7} ")).font(.system(size: 13))
                        .foregroundStyle(palette.secondary)
                    HStack(alignment: .firstTextBaseline, spacing: 4) {
                        Text(usage.atLeast(Copy.compact(model.today.tokens))).font(.system(size: 36, weight: .light)).monospacedDigit().foregroundStyle(palette.ink)
                            .wholeFigure()
                        Text("tokens").font(.system(size: 13)).foregroundStyle(palette.secondary)
                    }
                    // On a line of its own: beside the tokens it cut their figure.
                    Text(usage.atLeast(Copy.usd(model.today.usd))).font(.system(size: 13)).monospacedDigit().foregroundStyle(palette.secondary)
                        .privacySensitive().padding(.top, -3)
                    if look.scenic == nil {
                        UsageBars(model, look.theme, look.context(size, model.now)).padding(.top, 8)
                    } else {
                        Spacer(minLength: 0)
                    }
                }
                .frame(height: floor)
                .padding(.horizontal, 14)
                HStack {
                    Text("\(Copy.month(model.month)) \(Copy.count(model.total))").foregroundStyle(palette.ink)
                    Spacer(minLength: 4)
                    Text(Copy.average(Copy.count(model.average))).foregroundStyle(palette.secondary)
                }
                .font(.system(size: 13)).padding(.horizontal, 16).offset(y: floor + 6)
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
