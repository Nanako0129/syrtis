import SwiftUI
import WidgetKit

/// A quota widget in any size. Left on automatic, the small ones are the theme's
/// own drawing; everything the reader chose is laid out the same in all themes.
public struct QuotaWidgetBody: View {
    let content: WidgetContent
    let theme: any MobileTheme
    let size: WidgetSize
    let context: ThemeContext

    public init(_ content: WidgetContent, _ theme: any MobileTheme, _ size: WidgetSize, _ context: ThemeContext) {
        self.content = content
        self.theme = theme
        self.size = size
        self.context = context
    }

    /// The quota a widget with room for one shows.
    private var lead: WindowReading? { content.pressing }

    /// Where a tap that hits no part of its own leads.
    public var link: URL? { content.gap == nil && !context.isDemo ? lead.map { AppLink.quota($0).url } : nil }

    public var body: some View {
        let paint = WidgetPaint(theme, context)
        if let gap = content.gap {
            GapNote(gap: gap, size: size, paint: paint)
        } else if let theme = theme as? any ScenicTheme, let plan = ScenePlan(content, size, context.size) {
            SceneBody(content: content, plan: plan, theme: theme, context: context)
        } else if let lead {
            switch size {
            case .small:
                if isAutomatic || theme is any ScenicTheme { theme.widgetSmall(content.home, context) } else { OneQuota(reading: lead, content: content, paint: paint) }
            case .medium: medium(paint)
            case .large: large(paint, lead)
            case .circular:
                if isAutomatic { theme.accessoryCircular(lead, context) } else { RoundQuota(reading: lead, paint: paint) }
            case .rectangular:
                if isAutomatic {
                    theme.accessoryRectangular(lead, context)
                } else if content.readings.count == 1 {
                    LineQuota(reading: lead, content: content, paint: paint)
                } else {
                    LineRows(content: content, paint: paint)
                }
            case .inline: Text(Copy.inline(lead, now: content.now))
            }
        }
    }

    private var isAutomatic: Bool { content.scope == .automatic }

    @ViewBuilder private func medium(_ paint: WidgetPaint) -> some View {
        let readings = content.readings
        if content.logins.count > 1 {
            LoginRows(content: content, paint: paint)
        } else if content.drawsOwnBackground(.medium) {
            theme.widgetMedium(content.homePerService, context)
        } else if readings.count == 2 {
            Halves(content: content, paint: paint)
        } else {
            Marks(content: content, readings: Self.fitting(readings, 4), paint: paint)
        }
    }

    @ViewBuilder private func large(_ paint: WidgetPaint, _ lead: WindowReading) -> some View {
        if content.logins.count > 1 {
            LoginTable(content: content, paint: paint)
        } else if content.readings.count < 3, !isAutomatic {
            Posters(content: content, paint: paint)
        } else {
            HeadAndRows(content: content, head: lead, paint: paint)
        }
    }

    /// The first `count`, but never leaving out the one in trouble.
    nonisolated static func fitting(_ readings: [WindowReading], _ count: Int) -> [WindowReading] {
        let shown = Array(readings.prefix(count))
        guard readings.count > count, count > 0,
            let worst = WidgetContent.pressing(readings.filter(\.needsAttention)), !shown.contains(where: { $0.id == worst.id })
        else { return shown }
        return shown.dropLast() + [worst]
    }
}

/// One quota on a watch face or in its Smart Stack. Whether it lasts comes first
/// there: the figure is second to it on a glance at the wrist.
public struct WatchCard: View {
    let content: WidgetContent
    let theme: any MobileTheme
    let context: ThemeContext

    public init(_ content: WidgetContent, _ theme: any MobileTheme, _ context: ThemeContext) {
        self.content = content
        self.theme = theme
        self.context = context
    }

    public var body: some View {
        let paint = WidgetPaint(theme, context)
        if content.gap == nil, let reading = content.home.hero, content.logins.count < 2, content.scope == .automatic || content.readings.count == 1 {
            HStack(spacing: 8) {
                VStack(spacing: 1) {
                    paint.glyph(reading, 44, 40)
                    paint.percent(reading, 13, .semibold)
                }
                .fixedSize()
                VStack(alignment: .leading, spacing: 1) {
                    Text("\(Copy.who(reading)) \(Copy.windowName(reading))").font(.system(size: 12)).foregroundStyle(paint.ink)
                        .truncationMode(.middle)
                    Text(Copy.verdict(reading, now: content.now)).font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(paint.tone(reading)).widgetAccentable()
                    if let reset = Copy.resetLine(reading, now: content.now) {
                        Text(reset).font(.system(size: 12)).foregroundStyle(paint.ink)
                    }
                    paint.stamp(content)
                }
            }
            .lineLimit(1).minimumScaleFactor(0.75).frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityElement(children: .ignore).accessibilityLabel(Copy.spoken(reading, now: content.now))
        } else {
            QuotaWidgetBody(content, theme, .rectangular, context)
        }
    }
}

/// The round slot of a face. Smaller than a phone's, so all themes share one
/// layout around their own graphic.
public struct WatchCircle: View {
    let content: WidgetContent
    let theme: any MobileTheme
    let context: ThemeContext
    /// A face with a label of its own beside the slot says the name there.
    let hasLabel: Bool

    public init(_ content: WidgetContent, _ theme: any MobileTheme, _ context: ThemeContext, hasLabel: Bool = false) {
        self.content = content
        self.theme = theme
        self.context = context
        self.hasLabel = hasLabel
    }

    public var body: some View {
        let paint = WidgetPaint(theme, context)
        if content.gap == nil, let reading = lead {
            if hasLabel {
                paint.glyph(reading, context.size.width * 0.8, context.size.height * 0.7)
            } else {
                RoundQuota(reading: reading, paint: paint)
            }
        } else {
            GapNote(gap: content.gap ?? .waiting, size: .circular, paint: paint)
        }
    }
    private var lead: WindowReading? { content.pressing }
}

extension WidgetContent {
    /// The quota a place with room for one shows.
    public var pressing: WindowReading? {
        if case .logins = scope { return Self.pressing(readings) }
        return home.hero
    }
}

/// Why there is no figure, and what to do about it.
struct GapNote: View {
    let gap: WidgetContent.Gap
    let size: WidgetSize
    let paint: WidgetPaint

    var body: some View {
        switch size {
        // A short word in place of the figure; the app has room for the reason.
        case .inline: Text(Copy.gapShort(gap)).font(.system(size: 13)).minimumScaleFactor(0.6)
        case .circular:
            // Several words may stand on two lines; one word gets smaller instead of breaking.
            let word = Copy.gapShort(gap)
            Text(word).font(.system(size: 13)).lineLimit(word.contains(" ") ? 2 : 1).minimumScaleFactor(0.6).multilineTextAlignment(.center)
                .frame(width: min(paint.context.size.width, paint.context.size.height) * 0.78)
        default:
            let (title, hint) = Copy.gap(gap)
            VStack(alignment: .leading, spacing: 4) {
                Text(title).font(.system(size: size == .rectangular ? 13 : 15, weight: .medium)).foregroundStyle(paint.ink)
                if let hint { Text(hint).font(.system(size: 12)).foregroundStyle(paint.secondary) }
            }
            .minimumScaleFactor(0.7).padding(size == .rectangular ? 0 : 16)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
        }
    }
}

// MARK: Home Screen

struct OneQuota: View {
    let reading: WindowReading
    let content: WidgetContent
    let paint: WidgetPaint
    /// A long name has a line of its own: beside the figure only its beginning
    /// would be left, which is the same for the week and the session.
    private var isLong: Bool { Copy.windowName(reading).count > 10 }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 5) {
                paint.icon(reading, 16)
                Text(Copy.who(reading)).font(.system(size: 14, weight: .semibold)).foregroundStyle(paint.ink)
            }
            if isLong { WholeName([Copy.windowName(reading)], 12).foregroundStyle(paint.ink) }
            HStack(spacing: 6) {
                Text(Copy.percent(reading)).font(.system(size: 34, weight: .light)).monospacedDigit()
                    .foregroundStyle(reading.isStale ? paint.secondary : paint.ink).fixedSize().widgetAccentable()
                VStack(alignment: .leading, spacing: 0) {
                    if !isLong { Text(Copy.windowName(reading)) }
                    Text(Copy.left)
                }
                .font(.system(size: 11)).foregroundStyle(paint.secondary)
            }
            Text(Copy.verdict(reading, now: content.now)).font(.system(size: 13, weight: .medium))
                .foregroundStyle(paint.tone(reading))
            if let reset = Copy.resetLine(reading, now: content.now) {
                Text(reset).font(.system(size: 12)).foregroundStyle(paint.ink).padding(.top, 1)
            }
            Spacer(minLength: 0)
            paint.stamp(content)
        }
        .lineLimit(1).minimumScaleFactor(0.75).padding(15)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .overlay(alignment: .bottomTrailing) {
            // Smaller under a long name, where the lines beside it stand lower.
            paint.glyph(reading, isLong ? 32 : 52, isLong ? 27 : 46).padding(.trailing, 13).padding(.bottom, 13)
        }
        .accessibilityElement(children: .combine)
    }
}

/// Two quotas, each with a sentence of its own.
struct Halves: View {
    let content: WidgetContent
    let paint: WidgetPaint

    var body: some View {
        let pair = content.readings
        let isOneLogin = pair[0].cardID == pair[1].cardID
        VStack(spacing: 0) {
            HStack(spacing: 5) {
                if isOneLogin { name(pair[0], 13) }
                Spacer(minLength: 0)
                paint.stamp(content)
            }
            Spacer(minLength: 2)
            HStack(spacing: 14) {
                ForEach(pair) { reading in
                    paint.link(reading) {
                        VStack(alignment: .leading, spacing: 1) {
                            if !isOneLogin { HStack(spacing: 4) { name(reading, 12) } }
                            HStack(alignment: .bottom, spacing: 4) {
                                VStack(alignment: .leading, spacing: 0) {
                                    Text(Copy.windowName(reading)).font(.system(size: 12)).foregroundStyle(paint.secondary)
                                    Text(Copy.percent(reading)).font(.system(size: 30, weight: .light)).monospacedDigit()
                                        .foregroundStyle(reading.isStale ? paint.secondary : paint.ink).fixedSize()
                                }
                                Spacer(minLength: 0)
                                paint.glyph(reading, isOneLogin ? 62 : 52, isOneLogin ? 54 : 45)
                            }
                            Text(Copy.verdict(reading, now: content.now)).font(.system(size: 13, weight: .medium))
                                .foregroundStyle(paint.tone(reading)).padding(.top, 2)
                            Text(Copy.resetLine(reading, now: content.now) ?? " ").font(.system(size: 12))
                                .foregroundStyle(paint.ink)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }
        }
        .lineLimit(1).minimumScaleFactor(0.75).padding(.horizontal, 16).padding(.vertical, 13)
    }

    @ViewBuilder private func name(_ reading: WindowReading, _ size: CGFloat) -> some View {
        paint.icon(reading, size + 3)
        Text(Copy.who(reading)).font(.system(size: size, weight: .semibold)).foregroundStyle(paint.ink)
    }
}

/// Three or four quotas side by side, and a sentence about the one in trouble.
struct Marks: View {
    let content: WidgetContent
    let readings: [WindowReading]
    let paint: WidgetPaint

    var body: some View {
        let isOneLogin = Set(content.readings.map(\.cardID)).count == 1
        let subject = content.trouble ?? readings[0]
        VStack(spacing: 0) {
            HStack(alignment: .top, spacing: 6) {
                ForEach(readings) { reading in
                    paint.link(reading) {
                        VStack(spacing: 2) {
                            paint.glyph(reading, readings.count > 3 ? 58 : 70, 52)
                            HStack(spacing: 3) {
                                if isOneLogin { paint.alert(reading) } else { paint.icon(reading, 14) }
                                paint.percent(reading, 16)
                            }
                            Text(isOneLogin ? Copy.windowName(reading) : Copy.window(reading)).font(.system(size: 11))
                                .foregroundStyle(paint.secondary).truncationMode(.middle)
                        }
                        .frame(maxWidth: .infinity)
                    }
                }
            }
            Spacer(minLength: 0)
            ViewThatFits(in: .horizontal) {
                foot(subject, [Copy.who(subject), isOneLogin ? Copy.windowName(subject) : nil, Copy.verdict(subject, now: content.now)])
                foot(subject, [Copy.who(subject), Copy.verdict(subject, now: content.now)])
                foot(subject, [Copy.who(subject), Copy.shortTime(subject, now: content.now)])
                foot(subject, [Copy.verdict(subject, now: content.now)], hasNote: false)
            }
        }
        .lineLimit(1).minimumScaleFactor(0.75).padding(.horizontal, 14).padding(.vertical, 12)
    }

    private func foot(_ subject: WindowReading, _ words: [String?], hasNote: Bool = true) -> some View {
        HStack(spacing: 4) {
            paint.alert(subject, 11)
            Text(words.compactMap(\.self).joined(separator: " \u{B7} ")).font(.system(size: 12, weight: .medium))
                .foregroundStyle(paint.tone(subject)).fixedSize()
            Spacer(minLength: 6)
            if hasNote, let note = Copy.more(content.readings.count - readings.count, missing: content.missing) {
                Text(note).font(.system(size: 11)).foregroundStyle(paint.secondary).fixedSize()
            }
            paint.stamp(content).fixedSize()
        }
    }
}

/// Which login of a service can be used now, a line for each.
struct LoginRows: View {
    let content: WidgetContent
    let paint: WidgetPaint

    var body: some View {
        let all = content.logins
        let shown = QuotaWidgetBody.fitting(all.map(\.lead), 4)
        VStack(spacing: 0) {
            HStack(spacing: 5) {
                paint.icon(all[0].lead, 16)
                Text(Copy.providerShort(all[0].provider)).font(.system(size: 13, weight: .semibold)).foregroundStyle(paint.ink)
                Spacer(minLength: 0)
                if let note = Copy.unread(content) ?? Copy.more(all.count - shown.count, missing: 0) {
                    Text(note).font(.system(size: 11)).foregroundStyle(paint.secondary)
                }
                paint.stamp(content)
            }
            ForEach(shown) { reading in
                paint.link(reading) {
                    ViewThatFits(in: .horizontal) {
                        line(reading, shown.count > 3, Copy.verdict(reading, now: content.now), isWhole: true)
                        line(reading, shown.count > 3, Copy.shortTime(reading, now: content.now), isWhole: true)
                        line(reading, shown.count > 3, Copy.shortTime(reading, now: content.now), isWhole: false)
                    }
                    .frame(maxHeight: .infinity)
                }
            }
        }
        .lineLimit(1).minimumScaleFactor(0.75).padding(.horizontal, 16).padding(.top, 13).padding(.bottom, 8)
    }

    private func line(_ reading: WindowReading, _ isTight: Bool, _ sentence: String, isWhole: Bool) -> some View {
        HStack(spacing: 8) {
            Text(reading.mark ?? "").font(.system(size: isTight ? 16 : 19, weight: .light))
                .foregroundStyle(paint.ink).frame(minWidth: 16, alignment: .leading)
            paint.glyph(reading, isTight ? 28 : 34, isTight ? 24 : 29)
            paint.percent(reading, isTight ? 15 : 17).frame(width: 44, alignment: .leading)
            Text(Copy.windowName(reading)).font(.system(size: 12)).foregroundStyle(paint.secondary).truncationMode(.middle)
                .fixedSize(horizontal: isWhole, vertical: false)
            Spacer(minLength: 0)
            paint.alert(reading)
            Text(sentence).font(.system(size: 13, weight: .medium)).foregroundStyle(paint.tone(reading))
                .fixedSize(horizontal: isWhole, vertical: false).layoutPriority(1)
        }
    }
}

/// One quota large, then a line for each of the others.
struct HeadAndRows: View {
    let content: WidgetContent
    let head: WindowReading
    let paint: WidgetPaint

    private static let row: CGFloat = 31
    private static let head: CGFloat = 112

    var body: some View {
        let others = content.readings.filter { $0.id != head.id }
        let room = Int((paint.context.size.height - 32 - Self.head - 24) / Self.row)
        let rows = QuotaWidgetBody.fitting(others, max(1, room))
        // Few quotas get larger drawings and not more air.
        let spare = CGFloat(max(0, room - rows.count)) * Self.row
        let height = Self.head + min(spare, 110)
        VStack(alignment: .leading, spacing: 0) {
            paint.link(head) { top(height) }
            Spacer(minLength: 4)
            ForEach(rows) { reading in
                paint.rule
                paint.link(reading) { line(reading) }
            }
            paint.rule
            HStack(spacing: 6) {
                Text(footnote(others.count - rows.count))
                Spacer(minLength: 4)
                paint.stamp(content)
            }
            .font(.system(size: 11)).foregroundStyle(paint.secondary).padding(.top, 6)
        }
        .lineLimit(1).minimumScaleFactor(0.75).padding(16)
    }

    private func top(_ height: CGFloat) -> some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    paint.icon(head, 18)
                    Text(Copy.who(head)).font(.system(size: 14, weight: .semibold)).foregroundStyle(paint.ink)
                    Text(Copy.windowName(head)).font(.system(size: 13)).foregroundStyle(paint.secondary)
                }
                Text(Copy.verdict(head, now: content.now)).font(.system(size: 21, weight: .medium))
                    .foregroundStyle(paint.tone(head)).padding(.top, 5)
                if let reset = Copy.resetLine(head, now: content.now) {
                    Text(reset).font(.system(size: 15)).foregroundStyle(paint.ink)
                }
                Text("\(Copy.left) \(Copy.percent(head))").font(.system(size: 13)).foregroundStyle(paint.secondary).padding(.top, 2)
            }
            .layoutPriority(1)
            Spacer(minLength: 0)
            let side = min(height - 6, paint.context.size.width * 0.42)
            paint.glyph(head, side * 1.12, side)
        }
        .frame(height: height)
    }

    /// Without room the word goes and the moment stays: "Wed 00:20", which can
    /// only be the reset, since running out keeps its word.
    private func line(_ reading: WindowReading) -> some View {
        ViewThatFits(in: .horizontal) {
            line(reading, Copy.shortTime(reading, now: content.now), isWhole: true)
            line(reading, reading.needsAttention ? Copy.shortTime(reading, now: content.now) : Copy.resetMoment(reading, now: content.now), isWhole: true)
            line(reading, Copy.shortTime(reading, now: content.now), isWhole: false)
        }
        .frame(height: Self.row)
    }
    private func line(_ reading: WindowReading, _ time: String, isWhole: Bool) -> some View {
        HStack(spacing: 6) {
            paint.glyph(reading, 28, 25)
            paint.icon(reading, 15)
            Text(Copy.who(reading)).font(.system(size: 13, weight: .medium)).foregroundStyle(paint.ink).layoutPriority(1)
            Text(Copy.windowName(reading)).font(.system(size: 12)).foregroundStyle(paint.secondary).truncationMode(.middle)
                .fixedSize(horizontal: isWhole, vertical: false)
            Spacer(minLength: 4)
            Text(time).font(.system(size: 12, weight: reading.needsAttention ? .medium : .regular))
                .foregroundStyle(reading.needsAttention ? paint.tone(reading) : paint.secondary).layoutPriority(1)
            paint.percent(reading, 16).frame(width: 42, alignment: .trailing)
        }
    }

    private func footnote(_ hidden: Int) -> String { Copy.foot(content, hidden: hidden) }
}

/// One quota with the room its drawing deserves, or two of them.
struct Posters: View {
    let content: WidgetContent
    let paint: WidgetPaint

    var body: some View {
        let isAlone = content.readings.count == 1
        VStack(alignment: .leading, spacing: 0) {
            ForEach(content.readings) { reading in
                if reading.id != content.readings[0].id { paint.rule.padding(.vertical, 10) }
                paint.link(reading) { isAlone ? AnyView(tall(reading)) : AnyView(wide(reading)) }.frame(maxHeight: .infinity)
            }
            HStack(spacing: 6) {
                Text(Copy.foot(content, hidden: 0)).font(.system(size: 11)).foregroundStyle(paint.secondary)
                Spacer(minLength: 4)
                paint.stamp(content)
            }
            .padding(.top, 8)
        }
        .lineLimit(1).minimumScaleFactor(0.75).padding(16)
    }

    private func name(_ reading: WindowReading) -> some View {
        HStack(spacing: 6) {
            paint.icon(reading, 18)
            Text(Copy.who(reading)).font(.system(size: 14, weight: .semibold)).foregroundStyle(paint.ink)
            Text(Copy.windowName(reading)).font(.system(size: 13)).foregroundStyle(paint.secondary)
        }
    }
    private func figure(_ reading: WindowReading, _ size: CGFloat) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 5) {
            Text(Copy.percent(reading)).font(.system(size: size, weight: .light)).monospacedDigit()
                .foregroundStyle(reading.isStale ? paint.secondary : paint.ink).widgetAccentable()
            Text(Copy.left).font(.system(size: 12)).foregroundStyle(paint.secondary)
        }
    }
    private func sentences(_ reading: WindowReading, _ size: CGFloat) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(Copy.verdict(reading, now: content.now)).font(.system(size: size, weight: .medium)).foregroundStyle(paint.tone(reading))
            Text([Copy.resetLine(reading, now: content.now), Copy.pace(reading)].compactMap(\.self).joined(separator: " \u{B7} "))
                .font(.system(size: size * 0.68)).foregroundStyle(paint.ink)
        }
    }

    private func tall(_ reading: WindowReading) -> some View {
        let height = paint.context.size.height - 32 - 150
        return VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top) {
                name(reading)
                Spacer(minLength: 0)
            }
            paint.glyph(reading, height * 1.12, height).frame(maxWidth: .infinity)
            Spacer(minLength: 0)
            HStack(alignment: .bottom) {
                sentences(reading, 22)
                Spacer(minLength: 6)
                figure(reading, 40)
            }
        }
    }
    private func wide(_ reading: WindowReading) -> some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                name(reading)
                figure(reading, 36)
                sentences(reading, 18)
            }
            .layoutPriority(1)
            Spacer(minLength: 0)
            paint.glyph(reading, 112, 100)
        }
    }
}

/// Every login of a service against its quotas.
struct LoginTable: View {
    let content: WidgetContent
    let paint: WidgetPaint

    var body: some View {
        let kept = Set(QuotaWidgetBody.fitting(content.logins.map(\.lead), 5).map(\.cardID))
        let logins = content.logins.filter { kept.contains($0.id) }
        let columns = Array(content.columns.prefix(content.columns.count > 3 ? 4 : 3))
        let width = (paint.context.size.width - 32 - 58) / CGFloat(columns.count)
        let isTight = logins.count > 3
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                paint.icon(content.logins[0].lead, 18)
                Spacer(minLength: 0)
                ForEach(columns, id: \.self) {
                    Text($0).font(.system(size: 12)).foregroundStyle(paint.secondary).truncationMode(.middle).frame(width: width - 6)
                }
            }
            .overlay(alignment: .leading) {
                if columns.count < 4 {
                    Text(Copy.providerShort(content.logins[0].provider)).font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(paint.ink).padding(.leading, 23).frame(width: 76, alignment: .leading)
                }
            }
            .padding(.bottom, 6)
            ForEach(logins) { login in
                paint.rule
                HStack(spacing: 0) {
                    Text(login.mark ?? "").font(.system(size: isTight ? 20 : 26, weight: .light)).foregroundStyle(paint.ink)
                        .frame(width: 58, alignment: .leading)
                    ForEach(columns.indices, id: \.self) { index in
                        // No such quota: left empty, for a dash means one that has reset.
                        Group {
                            if let reading = login.windows[index] {
                                paint.link(reading) { isTight ? AnyView(tight(reading)) : AnyView(tall(reading)) }
                            } else {
                                Color.clear
                            }
                        }
                        .frame(width: width)
                    }
                }
                .frame(maxHeight: .infinity)
            }
            paint.rule
            HStack(spacing: 4) {
                if let trouble = content.trouble {
                    paint.alert(trouble, 11)
                    Text([trouble.mark, Copy.verdict(trouble, now: content.now)].compactMap(\.self).joined(separator: " "))
                        .font(.system(size: 12, weight: .medium)).foregroundStyle(paint.tone(trouble))
                } else {
                    Text("\(Copy.today(content.home.today)) \(Copy.usd(content.home.today.usd))").font(.system(size: 11))
                        .foregroundStyle(paint.secondary)
                }
                Spacer(minLength: 4)
                if let note = Copy.unread(content) ?? Copy.more(content.logins.count - logins.count, missing: 0) {
                    Text(note).font(.system(size: 11)).foregroundStyle(paint.secondary)
                }
                paint.stamp(content)
            }
            .padding(.top, 8)
        }
        .lineLimit(1).minimumScaleFactor(0.75).padding(16)
    }

    private func tall(_ reading: WindowReading) -> some View {
        VStack(spacing: 1) {
            paint.glyph(reading, 48, 41)
            paint.percent(reading, 15)
            time(reading)
        }
    }
    private func tight(_ reading: WindowReading) -> some View {
        VStack(spacing: 1) {
            HStack(spacing: 3) {
                paint.glyph(reading, 24, 21)
                paint.percent(reading, 14)
            }
            time(reading)
        }
    }
    private func time(_ reading: WindowReading) -> some View {
        Text(reading.needsAttention ? Copy.shortTime(reading, now: content.now) : Copy.resetMoment(reading, now: content.now))
            .font(.system(size: 11)).foregroundStyle(reading.needsAttention ? paint.tone(reading) : paint.secondary)
    }
}

// MARK: Lock Screen

struct RoundQuota: View {
    let reading: WindowReading
    let paint: WidgetPaint
    /// Where each row's middle stands, from the top of the circle. The system cuts
    /// the slot to a circle, so the name stands above its narrow end.
    private static let rows = (glyph: 0.215, figure: 0.485, name: 0.725)
    /// How wide the circle still is where the name's letters end.
    private static let nameWidth = 0.8

    var body: some View {
        let side = min(paint.context.size.width, paint.context.size.height)
        ZStack {
            paint.glyph(reading, side * 0.42, side * 0.29).position(x: side / 2, y: side * Self.rows.glyph)
            HStack(spacing: 2) {
                paint.alert(reading, side * 0.12)
                paint.percent(reading, side * 0.22, .semibold)
            }
            .minimumScaleFactor(0.7).frame(width: side * 0.88).position(x: side / 2, y: side * Self.rows.figure)
            name(max(9, side * 0.145)).foregroundStyle(paint.secondary)
                .frame(width: side * Self.nameWidth).position(x: side / 2, y: side * Self.rows.name)
        }
        .lineLimit(1).frame(width: side, height: side)
        .accessibilityElement(children: .ignore).accessibilityLabel(Copy.spoken(reading, now: paint.context.now))
    }

    /// Whole, then a little smaller, then by the service's short name.
    private func name(_ size: CGFloat) -> some View {
        let isOld = reading.isStale
        let full = isOld ? Copy.moment(reading.readAt, now: paint.context.now) : Copy.who(reading)
        return ViewThatFits(in: .horizontal) {
            Text(full).font(.system(size: size, weight: .medium))
            Text(full).font(.system(size: size * 0.9, weight: .medium))
            Text(full).font(.system(size: size * 0.82, weight: .medium))
            Text(isOld ? full : Copy.whoBriefly(reading)).font(.system(size: size, weight: .medium)).minimumScaleFactor(0.6)
        }
    }
}

struct LineQuota: View {
    let reading: WindowReading
    let content: WidgetContent
    let paint: WidgetPaint

    var body: some View {
        HStack(spacing: 6) {
            paint.glyph(reading, 40, 40)
            VStack(alignment: .leading, spacing: 0) {
                HStack(alignment: .firstTextBaseline, spacing: 4) {
                    paint.percent(reading, 17, .semibold).fixedSize()
                    Text(Copy.shortTime(reading, now: content.now)).font(.system(size: 12, weight: .medium)).foregroundStyle(paint.ink)
                }
                Text("\(Copy.who(reading)) \(Copy.windowName(reading))").font(.system(size: 12)).foregroundStyle(paint.ink)
                paint.stamp(content)
            }
        }
        .lineLimit(1).minimumScaleFactor(0.75).frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .ignore).accessibilityLabel(Copy.spoken(reading, now: content.now))
    }
}

/// Up to three quotas. What they have in common is said once, below.
struct LineRows: View {
    let content: WidgetContent
    let paint: WidgetPaint

    var body: some View {
        let readings = QuotaWidgetBody.fitting(content.readings, 3)
        let isOneLogin = Set(readings.map(\.cardID)).count == 1
        let isOneService = Set(readings.map(\.provider)).count == 1 && readings.allSatisfy { $0.mark != nil }
        let isOneWindow = Set(readings.map(Copy.windowName)).count == 1
        VStack(alignment: .leading, spacing: 0) {
            ForEach(readings) { reading in
                paint.link(reading) {
                    HStack(spacing: 5) {
                        Text(isOneLogin ? Copy.windowName(reading) : isOneService ? reading.mark ?? "" : Copy.who(reading))
                            .font(.system(size: 13, weight: .semibold)).foregroundStyle(paint.ink).truncationMode(.middle)
                        paint.percent(reading, 14, .semibold).fixedSize().layoutPriority(2)
                        Spacer(minLength: 0)
                        if reading.needsAttention, reading.runsOutAt == nil { paint.alert(reading, 9) }
                        Text(note(reading, isOneLogin, isOneWindow))
                            .font(.system(size: 12)).foregroundStyle(reading.needsAttention ? paint.ink : paint.secondary).layoutPriority(1)
                    }
                }
            }
            Text(foot(readings, isOneLogin, isOneService, isOneWindow)).font(.system(size: 11)).foregroundStyle(paint.secondary)
                .padding(.top, 1)
        }
        .lineLimit(1).minimumScaleFactor(0.75)
    }

    /// A time only where it matters: beside three names there is no room for all.
    private func note(_ reading: WindowReading, _ isOneLogin: Bool, _ isOneWindow: Bool) -> String {
        if reading.needsAttention || isOneWindow && !isOneLogin { return Copy.shortTime(reading, now: content.now) }
        return isOneLogin ? "" : Copy.windowName(reading)
    }
    private func foot(_ readings: [WindowReading], _ isOneLogin: Bool, _ isOneService: Bool, _ isOneWindow: Bool) -> String {
        [
            isOneLogin ? Copy.who(readings[0]) : isOneService ? Copy.providerShort(readings[0].provider) : nil,
            !isOneLogin && isOneWindow ? Copy.windowName(readings[0]) : nil,
            paint.context.readingNote(content.readAt ?? content.now),
        ].compactMap(\.self).joined(separator: " \u{B7} ")
    }
}
