import ImageIO
import SwiftUI
import WidgetKit

/// A provider's mark on a disc, or its first letter when this build has no art.
public struct ProviderIcon: View {
    let provider: String
    let size: CGFloat
    /// Marks on black need an edge against a dark background.
    let edge: Color?

    public init(_ provider: String, size: CGFloat, edge: Color? = nil) {
        self.provider = provider
        self.size = size
        self.edge = edge
    }

    public var body: some View {
        Group {
            if let image = Self.image(provider) {
                // Recoloured as it is, an opaque disc would be plain white.
                Image(decorative: image, scale: 1).resizable().interpolation(.high).widgetAccentedRenderingMode(.desaturated)
            } else {
                Circle().fill(Color(hex: 0x6B7280)).overlay {
                    Text(Copy.provider(provider).prefix(1).uppercased())
                        .font(.system(size: size * 0.5, weight: .semibold)).foregroundStyle(.white)
                }
            }
        }
        .frame(width: size, height: size)
        .clipShape(Circle())
        .overlay { if let edge { Circle().strokeBorder(edge, lineWidth: 0.75) } }
        .accessibilityHidden(true)
    }

    private static let cache = Dictionary(
        uniqueKeysWithValues: ["claude", "codex", "cursor", "grok", "antigravity", "perplexity", "mark"].compactMap {
            name -> (String, CGImage)? in
            guard let url = file(name),
                let source = CGImageSourceCreateWithURL(url as CFURL, nil),
                let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
            else { return nil }
            return (name, image)
        })
    static func image(_ name: String) -> CGImage? { cache[name] }
    /// Nil for a service without a picture.
    public nonisolated static func file(_ name: String) -> URL? { Bundle.module.url(forResource: name, withExtension: "png") }
}

/// The icon, with the letter of the login when a widget has several to tell apart.
public struct LoginIcon: View {
    let reading: WindowReading
    let size: CGFloat
    let edge: Color?
    let color: Color

    public init(_ reading: WindowReading, size: CGFloat, edge: Color? = nil, color: Color) {
        self.reading = reading
        self.size = size
        self.edge = edge
        self.color = color
    }

    public var body: some View {
        HStack(spacing: size * 0.2) {
            if let mark = reading.mark {
                Text(mark).font(.system(size: size * 0.78, weight: .semibold)).foregroundStyle(color).fixedSize()
            }
            ProviderIcon(reading.provider, size: size, edge: edge).grayscale(reading.isStale ? 1 : 0)
        }
    }
}

/// Provider icon, "Claude Code Session" and how old the reading is.
public struct HomeHeader: View {
    let model: HomeModel
    let context: ThemeContext
    let palette: ThemePalette

    public init(_ model: HomeModel, _ context: ThemeContext, _ palette: ThemePalette) {
        self.model = model
        self.context = context
        self.palette = palette
    }

    public var body: some View {
        if let hero = model.hero {
            HStack(spacing: 10) {
                ProviderIcon(hero.provider, size: 28, edge: palette.hairline)
                    .grayscale(model.state == .stale ? 1 : 0)
                VStack(alignment: .leading, spacing: 1) {
                    Text(Copy.title(hero)).font(context.font(15, .medium)).foregroundStyle(palette.ink)
                        .lineLimit(1)
                    Text(subtitle(hero)).font(context.font(12)).foregroundStyle(palette.secondary)
                        .lineLimit(context.prefersList ? 3 : 1)
                }
            }
            .accessibilityElement(children: .combine)
        }
    }

    private func subtitle(_ hero: WindowReading) -> String {
        // A widget is read long after it was drawn, so it never says "ago".
        let age = context.rendering == .app
            ? Copy.updated(hero.readAt, now: model.clock) : context.readingNote(hero.readAt)
        // In large type the account name takes a line of its own: it must not
        // push the age, which is said nowhere else, off the end.
        return [model.accountLabel, age].compactMap(\.self)
            .joined(separator: context.prefersList ? "\n" : " · ")
    }
}

/// "Runs out about 17:35" over "Resets 17:54", with countdowns when urgent.
public struct StatusLines: View {
    let state: QuotaState
    let hero: WindowReading?
    let source: String
    let now: Date
    let context: ThemeContext
    let palette: ThemePalette
    let size: CGFloat
    let weight: Font.Weight

    public init(
        _ model: HomeModel, _ context: ThemeContext, _ palette: ThemePalette, size: CGFloat = 24,
        weight: Font.Weight = .regular
    ) {
        self.init(
            state: model.state, hero: model.actual, source: model.sourceName, now: model.clock, context,
            palette, size: size, weight: weight)
    }

    public init(
        state: QuotaState, hero: WindowReading?, source: String, now: Date, _ context: ThemeContext,
        _ palette: ThemePalette, size: CGFloat = 24, weight: Font.Weight = .regular
    ) {
        self.state = state
        self.hero = hero
        self.source = source
        self.now = now
        self.context = context
        self.palette = palette
        self.size = size
        self.weight = weight
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            let headline = HStack(alignment: .firstTextBaseline, spacing: 8) {
                if state.isUrgent {
                    Image(systemName: "exclamationmark.triangle")
                        .font(context.font(size * 0.7)).foregroundStyle(palette.critical)
                        .accessibilityHidden(true)
                }
                Text(Copy.headline(state, hero, source: source, now: now))
                    .font(context.font(size, weight)).foregroundStyle(palette.headline(state))
            }
            together(headline, state.isUrgent ? countdown(hero?.runsOutAt) : nil)
            if let line = Copy.resetLine(hero, now: now) {
                together(
                    Text(line).font(context.font(17)).foregroundStyle(palette.ink),
                    state == .runsOutEarly ? nil : countdown(hero?.resetsAt))
            } else {
                note(Copy.waitingLine(state))
            }
            if state == .stale, Copy.resetLine(hero, now: now) != nil { note(Copy.waitingLine(state)) }
        }
        .accessibilityElement(children: .combine)
    }

    /// The countdown follows its line, or drops below when both do not fit.
    @ViewBuilder private func together(_ line: some View, _ countdown: String?) -> some View {
        if let countdown {
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline, spacing: 8) { line; note(countdown) }.lineLimit(1)
                VStack(alignment: .leading, spacing: 1) { line; note(countdown) }
            }
        } else {
            line
        }
    }

    /// Nil in a widget, which would keep showing the figure it was drawn with.
    private func countdown(_ date: Date?) -> String? {
        context.rendering == .app ? Copy.countdown(to: date, now: now) : nil
    }

    @ViewBuilder private func note(_ text: String?) -> some View {
        if let text { Text(text).font(context.font(13)).foregroundStyle(palette.secondary) }
    }
}

/// Every other window: a row of small columns, or a list when there are more
/// than six or the text is large.
public struct OtherWindows: View {
    let readings: [WindowReading]
    let context: ThemeContext
    let palette: ThemePalette

    public init(_ readings: [WindowReading], _ context: ThemeContext, _ palette: ThemePalette) {
        self.readings = readings
        self.context = context
        self.palette = palette
    }

    /// Whether `body` draws one row of columns, so a theme can reserve height.
    public static func isRow(_ count: Int, _ context: ThemeContext) -> Bool {
        count <= 6 && !context.prefersList
    }

    public var body: some View {
        if Self.isRow(readings.count, context) {
            // Longer languages tighten the gaps, then the type, before a clip.
            ViewThatFits(in: .horizontal) {
                columns(context)
                columns(context.withTypeScale(min(context.typeScale, 0.9)))
            }
        } else {
            VStack(spacing: 0) {
                ForEach(readings) { reading in button(reading) { row(reading) } }
            }
        }
    }

    private func columns(_ context: ThemeContext) -> some View {
        HStack(alignment: .top, spacing: 4) {
            ForEach(readings) { reading in
                button(reading) { column(reading, context) }
                if reading.id != readings.last?.id { Spacer(minLength: 0) }
            }
        }
    }

    private func button(_ reading: WindowReading, @ViewBuilder _ label: () -> some View) -> some View {
        Button { context.actions.openCard(reading) } label: { label() }
            .buttonStyle(.plain)
            .zoomSource(reading, context)
            .windowMenu(reading, context)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(
                ([Copy.title(reading), reading.account].compactMap(\.self) + [
                    "\(Copy.percent(reading)) \(Copy.remainingLabel(reading, now: context.now))"
                ]).joined(separator: ", "))
            .accessibilityAddTraits(.isButton)
    }

    private func column(_ reading: WindowReading, _ context: ThemeContext) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            ProviderIcon(reading.provider, size: 22, edge: palette.hairline)
                .grayscale(reading.isStale ? 1 : 0).padding(.bottom, 4)
            Text(Copy.percent(reading)).font(context.font(15)).foregroundStyle(ink(reading))
                .rolling(reading.remaining)
            Text(Copy.windowOrReset(reading)).font(context.font(11)).foregroundStyle(palette.secondary)
        }
        .monospacedDigit().lineLimit(1).fixedSize()
        .frame(minHeight: 58, alignment: .top).contentShape(Rectangle())
    }

    private func row(_ reading: WindowReading) -> some View {
        HStack(spacing: 10) {
            ProviderIcon(reading.provider, size: 22, edge: palette.hairline)
                .grayscale(reading.isStale ? 1 : 0)
            WindowRowName(reading, context, palette)
            Spacer(minLength: 8)
            Text(Copy.percent(reading)).font(context.font(17)).monospacedDigit().rolling(reading.remaining)
                .foregroundStyle(ink(reading))
        }
        .frame(minHeight: 44).contentShape(Rectangle())
    }

    private func ink(_ reading: WindowReading) -> Color {
        reading.isStale || reading.hasReset ? palette.secondary : palette.ink
    }
}

/// "Codex Weekly" on one line. With an account to tell apart or a long name,
/// the quota takes a second line, or a row would cut off what it is about.
public struct WindowRowName: View {
    let reading: WindowReading
    let context: ThemeContext
    let palette: ThemePalette

    public init(_ reading: WindowReading, _ context: ThemeContext, _ palette: ThemePalette) {
        self.reading = reading
        self.context = context
        self.palette = palette
    }

    public var body: some View {
        let provider = Text(Copy.providerShort(reading.provider)).foregroundStyle(palette.ink)
        let window = Copy.windowOrReset(reading)
        if reading.account != nil || window.count > 16 {
            VStack(alignment: .leading, spacing: 0) {
                Text("\(provider) \(small(reading.account ?? ""))").font(context.font(15)).lineLimit(1)
                small(window).lineLimit(1).minimumScaleFactor(0.85)
            }
        } else {
            Text("\(provider) \(small(window))").font(context.font(15)).lineLimit(context.prefersList ? 2 : 1)
        }
    }

    private func small(_ text: String) -> Text {
        Text(text).font(context.font(13)).foregroundStyle(palette.secondary)
    }
}

/// "Other quotas last to their reset" and today's cost, on one line.
public struct HomeFooter: View {
    let model: HomeModel
    let context: ThemeContext
    let palette: ThemePalette

    public init(_ model: HomeModel, _ context: ThemeContext, _ palette: ThemePalette) {
        self.model = model
        self.context = context
        self.palette = palette
    }

    public var body: some View {
        let layout = context.prefersList
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 6)) : AnyLayout(HStackLayout(spacing: 12))
        layout {
            if let line = Copy.others(model.othersSummary, now: model.clock) {
                Text(line).foregroundStyle(palette.secondary)
            }
            if !context.prefersList { Spacer(minLength: 0) }
            Button { context.actions.openUsage() } label: {
                let label = Text(Copy.today(model.today)).foregroundStyle(palette.secondary)
                Text("\(label) \(Text(Copy.usd(model.today.usd)).foregroundStyle(palette.ink))")
                    .monospacedDigit().rolling(model.today.usd).frame(minHeight: 44).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
        .font(context.font(13)).lineLimit(1).minimumScaleFactor(0.85)
    }
}

/// The weekly and model windows on the detail screen.
public struct DetailWindows: View {
    let model: DetailModel
    let context: ThemeContext
    let palette: ThemePalette
    let showsMeter: Bool

    /// `showsMeter` draws the remaining share along the divider.
    public init(
        _ model: DetailModel, _ context: ThemeContext, _ palette: ThemePalette, showsMeter: Bool = true
    ) {
        self.model = model
        self.context = context
        self.palette = palette
        self.showsMeter = showsMeter
    }

    public var body: some View {
        VStack(spacing: 0) {
            ForEach(model.others) { reading in
                HStack(alignment: .center, spacing: 12) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(Copy.window(reading)).font(context.font(17)).foregroundStyle(palette.ink)
                        Group {
                            if context.prefersList, let pace = Copy.pace(reading) {
                                Text(pace)
                                if let reset = Copy.resetLine(reading, now: model.clock) { Text(reset) }
                            } else {
                                Text(Copy.paceAndReset(reading, now: model.clock))
                            }
                        }
                        .font(context.font(13)).foregroundStyle(palette.secondary)
                    }
                    Spacer(minLength: 0)
                    Text(Copy.percent(reading)).font(context.font(22, .light)).monospacedDigit()
                        .rolling(reading.remaining)
                        .foregroundStyle(palette.ink)
                }
                .padding(.vertical, 9)
                .overlay(alignment: .bottom) {
                    ZStack(alignment: .leading) {
                        palette.hairline
                        if showsMeter, let left = reading.remaining {
                            GeometryReader { proxy in
                                palette.line.frame(width: proxy.size.width * left / 100 * context.motion.reveal)
                            }
                        }
                    }
                    .frame(height: 1)
                }
                .accessibilityElement(children: .combine)
            }
        }
    }
}

/// What the reader can do with a quota: try a slower pace, keep it on the Lock
/// Screen, and be told when it is back.
public struct DetailControls: View {
    let model: DetailModel
    let context: ThemeContext
    let palette: ThemePalette

    public init(_ model: DetailModel, _ context: ThemeContext, _ palette: ThemePalette) {
        self.model = model
        self.context = context
        self.palette = palette
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let needed = model.slowdownNeeded { pace(needed) }
            if let isShown = context.actions.lockScreen(model.actual.cardID) {
                toggle(Copy.showOnLockScreen, Copy.lockScreenDetail, isShown)
            }
            if let isAsked = context.actions.remind(model.actual), let reset = model.actual.resetsAt {
                toggle(Copy.remindReset, Copy.remindDetail(reset, now: model.clock), isAsked)
            }
        }
    }

    private func toggle(_ title: String, _ detail: String, _ isOn: Binding<Bool>) -> some View {
        Toggle(isOn: isOn) {
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(context.font(17)).foregroundStyle(palette.ink)
                Text(detail).font(context.font(13)).foregroundStyle(palette.secondary)
            }
        }
        .toggleStyle(PaletteSwitch(palette: palette, isStatic: context.isStatic))
        .frame(minHeight: 48)
    }

    private func pace(_ needed: Double) -> some View {
        let slowdown = context.actions.slowdown
        let share = slowdown.wrappedValue
        let lasts = model.hero.runsOutAt == nil
        return VStack(alignment: .leading, spacing: 2) {
            Text(share == 0 ? Copy.slowDownToLast(needed) : Copy.ifSlower(share))
                .font(context.font(17)).foregroundStyle(palette.ink).monospacedDigit()
            Text(
                share == 0
                    ? Copy.atThisPaceRunsOut(model.actual.runsOutAt!, now: model.clock)
                    : lasts ? Copy.lasts : Copy.runsOut(model.hero.runsOutAt, now: model.clock)
            )
            .font(context.font(13)).monospacedDigit()
            .foregroundStyle(share > 0 && lasts ? palette.ink : palette.secondary)
            // Up to a little past what is needed, so that both outcomes show.
            let top = min(0.95, max(0.3, needed * 1.6))
            if context.isStatic {
                ZStack(alignment: .leading) {
                    Capsule().fill(palette.hairline).frame(height: 4)
                    GeometryReader { proxy in
                        Capsule().fill(palette.line).frame(width: proxy.size.width * share / top, height: 4)
                            .frame(maxHeight: .infinity)
                        Circle().fill(.white).overlay(Circle().stroke(palette.hairline))
                            .frame(width: 24, height: 24).frame(maxHeight: .infinity)
                            .offset(x: (proxy.size.width - 24) * share / top)
                    }
                }
                .frame(height: 34)
            } else {
                Slider(value: slowdown, in: 0...top, step: 0.01) { Text(Copy.ifSlower(share)) }
                    .tint(palette.line)
            }
        }
    }
}

/// The system switch in the app, and a drawing of it in still images.
struct PaletteSwitch: ToggleStyle {
    let palette: ThemePalette
    let isStatic: Bool

    func makeBody(configuration: Configuration) -> some View {
        if isStatic {
            HStack {
                configuration.label
                Spacer(minLength: 8)
                Capsule().fill(configuration.isOn ? palette.switchOn : palette.switchOff)
                    .frame(width: 51, height: 31)
                    .overlay(alignment: configuration.isOn ? .trailing : .leading) {
                        Circle().fill(.white).padding(2)
                    }
            }
        } else {
            Toggle(isOn: configuration.$isOn) { configuration.label }
                .toggleStyle(.switch).tint(palette.switchOn)
        }
    }
}

/// The month with its neighbours, the choice of unit, and the big figure.
public struct UsageHeader: View {
    let model: UsageModel
    let context: ThemeContext
    let palette: ThemePalette
    let showsTotal: Bool

    /// `showsTotal` is false for a theme that puts the total in its chart.
    public init(
        _ model: UsageModel, _ context: ThemeContext, _ palette: ThemePalette, showsTotal: Bool = true
    ) {
        self.model = model
        self.context = context
        self.palette = palette
        self.showsTotal = showsTotal
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 0) {
                turn("chevron.left", Copy.previousMonth, by: -1, isOn: model.hasEarlier).padding(.leading, -16)
                Text(Copy.month(model.month)).font(context.font(17, .medium)).foregroundStyle(palette.ink)
                    .contentTransition(.numericText())
                turn("chevron.right", Copy.nextMonth, by: 1, isOn: !model.isCurrentMonth)
                Spacer(minLength: 8)
                UnitPicker(context, palette)
            }
            .frame(minHeight: 44)
            if showsTotal {
                Text(model.figureText).font(context.font(44, .light)).tracking(-1.2)
                    .foregroundStyle(palette.ink).lineLimit(1).minimumScaleFactor(0.6).rolling(model.figure)
                Text(model.figureNote).contentTransition(.numericText()).font(context.font(13)).foregroundStyle(palette.secondary)
            }
        }
    }

    private func turn(_ symbol: String, _ name: String, by months: Int, isOn: Bool) -> some View {
        Button { context.actions.turnMonth(months) } label: {
            Image(systemName: symbol).font(context.font(13, .medium))
                .foregroundStyle(isOn ? palette.accent : palette.dim.opacity(0.5))
                .frame(width: 44, height: 44).contentShape(Rectangle())
        }
        .buttonStyle(.plain).disabled(!isOn).accessibilityLabel(name)
    }
}

/// Cost or tokens.
public struct UnitPicker: View {
    let context: ThemeContext
    let palette: ThemePalette

    public init(_ context: ThemeContext, _ palette: ThemePalette) {
        self.context = context
        self.palette = palette
    }

    public var body: some View {
        if context.isStatic {
            HStack(spacing: 0) {
                ForEach(UsageUnit.allCases, id: \.self) { unit in
                    Text(Copy.unitName(unit)).font(context.font(13, .medium)).foregroundStyle(palette.ink)
                        .padding(.horizontal, 12).frame(height: 28)
                        .background { if unit == context.actions.unit.wrappedValue { Capsule().fill(palette.ink.opacity(0.14)) } }
                }
            }
            .padding(2).background(Capsule().fill(palette.ink.opacity(0.07)))
        } else {
            Picker(Copy.usageTab, selection: context.actions.unit) {
                ForEach(UsageUnit.allCases, id: \.self) { Text(Copy.unitName($0)).tag($0) }
            }
            #if !os(watchOS)
                .pickerStyle(.segmented)
            #endif
            .fixedSize()
        }
    }
}

/// The main quota in one line, on the page that puts usage first.
public struct QuotaLine: View {
    let model: UsageModel
    let context: ThemeContext
    let palette: ThemePalette

    public init(_ model: UsageModel, _ context: ThemeContext, _ palette: ThemePalette) {
        self.model = model
        self.context = context
        self.palette = palette
    }

    public var body: some View {
        if let quota = model.quota, let hero = quota.actual {
            Button { context.actions.openCard(hero) } label: {
                HStack(spacing: 10) {
                    ProviderIcon(hero.provider, size: 22, edge: palette.hairline)
                        .grayscale(quota.state == .stale ? 1 : 0)
                    Text(Copy.headline(quota.state, hero, source: quota.sourceName, now: quota.clock))
                        .foregroundStyle(palette.headline(quota.state))
                        .lineLimit(context.prefersList ? 3 : 1).minimumScaleFactor(0.8)
                        .multilineTextAlignment(.leading)
                    Spacer(minLength: 8)
                    Text(Copy.percent(hero)).foregroundStyle(palette.ink).rolling(hero.remaining)
                    Image(systemName: "chevron.right").font(context.font(11, .medium))
                        .foregroundStyle(palette.secondary)
                }
                .font(context.font(15)).monospacedDigit()
                .frame(minHeight: 44).contentShape(Rectangle())
            }
            .buttonStyle(.plain).zoomSource(hero, context)
        }
    }
}

/// The quota in a line, then today's use by model and device.
public struct UsageBreakdown: View {
    let model: UsageModel
    let context: ThemeContext
    let palette: ThemePalette
    let showsMeter: Bool

    public init(
        _ model: UsageModel, _ context: ThemeContext, _ palette: ThemePalette, showsMeter: Bool = true
    ) {
        self.model = model
        self.context = context
        self.palette = palette
        self.showsMeter = showsMeter
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            QuotaLine(model, context, palette).padding(.bottom, 14)
            if model.isCurrentMonth { breakdown }
        }
    }

    @ViewBuilder private var breakdown: some View {
        HStack(alignment: .firstTextBaseline) {
            Text(Copy.today(model.today) + " " + model.todayText).font(context.font(17))
                .foregroundStyle(palette.ink)
            Spacer()
            Text(model.todayOtherText).font(context.font(13)).foregroundStyle(palette.secondary)
        }
        .padding(.bottom, 14)
        caption(Copy.models(model.today))
        ForEach(model.models) { item in
            line(item.name, "\(Int((item.share * 100).rounded()))%", item.value).padding(.vertical, 7)
                .overlay(alignment: .bottom) {
                    if showsMeter {
                        ZStack(alignment: .leading) {
                            palette.hairline
                            GeometryReader { proxy in
                                palette.line.frame(width: proxy.size.width * item.share)
                            }
                        }
                        .frame(height: 1)
                    }
                }
                .accessibilityElement(children: .combine)
        }
        caption(Copy.devices(model.today)).padding(.top, 18)
        ForEach(model.devices) { device in
            line(
                device.name, Copy.updated(device.updatedAt, now: model.now, device.state),
                device.state == .unread ? nil : device.value
            )
            .padding(.vertical, 6).accessibilityElement(children: .combine)
        }
        if let caveat = model.caveat {
            Text(caveat).font(context.font(13)).foregroundStyle(palette.secondary).padding(.top, 12)
        }
    }

    /// Name, detail and amount; the detail drops below the name in large type.
    private func line(_ name: String, _ detail: String, _ value: Double?) -> some View {
        let names = context.prefersList
            ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2))
            : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 8))
        return HStack(alignment: .firstTextBaseline, spacing: 8) {
            names {
                Text(name).foregroundStyle(palette.ink).lineLimit(context.prefersList ? 2 : 1)
                Text(detail).font(context.font(13)).foregroundStyle(palette.secondary)
            }
            Spacer(minLength: 8)
            Text(value.map(model.text) ?? "\u{2013}").foregroundStyle(palette.ink).lineLimit(1).fixedSize()
                .rolling(value)
        }
        .font(context.font(15)).monospacedDigit()
    }

    private func caption(_ text: String) -> some View {
        Text(text).font(context.font(13)).foregroundStyle(palette.secondary).padding(.bottom, 2)
            .accessibilityAddTraits(.isHeader)
    }
}

/// The two-line title in the detail screen's navigation bar.
public struct DetailTitle: View {
    let model: DetailModel
    let palette: ThemePalette
    public init(_ model: DetailModel, _ palette: ThemePalette) {
        self.model = model
        self.palette = palette
    }
    public var body: some View {
        HStack(spacing: 10) {
            ProviderIcon(model.hero.provider, size: 28, edge: palette.hairline)
                .grayscale(model.state == .stale ? 1 : 0)
            VStack(alignment: .leading, spacing: 0) {
                Text(Copy.title(model.hero)).font(.system(size: 16, weight: .medium))
                    .foregroundStyle(palette.ink)
                // Without room the address is shortened, never a figure.
                HStack(spacing: 0) {
                    if let who = model.accountLabel ?? model.plan { Text(who) }
                    Text(figures).layoutPriority(1)
                }
                .font(.system(size: 12)).foregroundStyle(palette.secondary)
            }
            .lineLimit(1)
        }
        .accessibilityElement(children: .combine)
    }
    private var figures: String {
        let who = model.accountLabel ?? model.plan
        return [who.map { _ in "" }, model.credits.map(Copy.credits), Copy.updated(model.hero.readAt, now: model.clock)]
            .compactMap(\.self).joined(separator: " \u{B7} ")
    }
}

extension View {
    /// The system's menu on a window that has no graphic of its own to hold.
    @ViewBuilder public func windowMenu(_ reading: WindowReading, _ context: ThemeContext) -> some View {
        #if os(watchOS)
            self
        #else
            contextMenu {
                Button(Copy.openDetails, systemImage: "chart.xyaxis.line") { context.actions.openCard(reading) }
                if let isFirst = context.actions.comesFirst(reading) {
                    Toggle(Copy.comesFirst, systemImage: "star", isOn: isFirst)
                }
                if let isShown = context.actions.lockScreen(reading.cardID) {
                    Toggle(Copy.showOnLockScreen, systemImage: "platter.filled.bottom.iphone", isOn: isShown)
                }
                if let isAsked = context.actions.remind(reading) {
                    Toggle(Copy.remindReset, systemImage: "bell", isOn: isAsked)
                }
            }
        #endif
    }
}

/// A name that is never cut: the end of "Claude/GPT · Weekly" is what tells it
/// from "Claude/GPT · Session". Each name whole and a little smaller, the
/// longest first, and then the last one on two lines.
public struct WholeName: View {
    private let names: [String]
    private let size: CGFloat
    private let font: (CGFloat) -> Font

    public init(_ names: [String], _ size: CGFloat, font: @escaping (CGFloat) -> Font = { .system(size: $0) }) {
        self.names = names
        self.size = size
        self.font = font
    }

    public var body: some View {
        let last = names.last ?? ""
        ViewThatFits(in: .horizontal) {
            // One flat range: `ViewThatFits` traps on repeated ids.
            ForEach(0..<names.count * 2, id: \.self) { index in
                Text(names[index / 2]).font(font(index.isMultiple(of: 2) ? size : size * 0.9)).lineLimit(1)
            }
            // At its own height: a row that is lower would cut the second line.
            ForEach([0.85, 0.75], id: \.self) { scale in
                Text(last.replacingOccurrences(of: " \u{B7} ", with: "\n")).font(font(size * scale)).lineLimit(2).fixedSize(horizontal: false, vertical: true)
            }
            Text(last).font(font(size * 0.75)).lineLimit(2).minimumScaleFactor(0.6)
        }
    }
}

extension View {
    /// A figure cut short is a wrong figure. It takes the room it needs before the
    /// words around it do, and gets smaller only when it is alone too wide.
    public func wholeFigure() -> some View { lineLimit(1).minimumScaleFactor(0.5).layoutPriority(2) }
}
