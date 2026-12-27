import SwiftUI

/// A theme whose graphic is a place and not an object. Its widgets are one
/// picture from edge to edge, in which every quota has its height, and the words
/// lie on it.
@MainActor
public protocol ScenicTheme: MobileTheme {
    /// Fills `context.size`. In a tinted widget, only the lines.
    func scene(_ bands: [SceneBand], _ context: ThemeContext) -> AnyView
    /// What can be read on the picture around this quota.
    func words(_ reading: WindowReading, _ context: ThemeContext) -> ThemePalette
    /// The same where no quota is meant.
    func plain(_ context: ThemeContext) -> ThemePalette
    /// The days of a month on the same kind of picture.
    func usageScene(_ month: MonthBand, _ context: ThemeContext) -> AnyView
    /// A quota in a line of text, without a frame.
    func mark(_ reading: WindowReading, _ colour: Color, size: CGSize) -> AnyView
}

extension ScenicTheme {
    /// Laid out like every other widget on the picture.
    public func widgetMedium(_ model: HomeModel, _ context: ThemeContext) -> AnyView {
        var content = WidgetContent(scope: .automatic, home: model)
        content.readings = [model.hero].compactMap(\.self) + model.others
        return AnyView(QuotaWidgetBody(content, self, .medium, context))
    }
}

/// One stretch of the picture: full at `crest`, empty at `floor`, and below that
/// room for words down to `bottom`.
public struct SceneBand: Equatable, Sendable {
    public struct Spot: Equatable, Sendable {
        public var reading: WindowReading
        public var x: CGFloat
        /// The view on top puts the service's mark there.
        public var isTaken = false
    }
    public var spots: [Spot]
    public var top: CGFloat
    public var crest: CGFloat
    public var floor: CGFloat
    public var bottom: CGFloat
    public var radius: CGFloat

    public init(spots: [Spot], top: CGFloat, crest: CGFloat, floor: CGFloat, bottom: CGFloat, radius: CGFloat) {
        self.spots = spots
        self.top = top
        self.crest = crest
        self.floor = floor
        self.bottom = bottom
        self.radius = radius
    }
    /// One quota on a whole page.
    public init(_ reading: WindowReading, x: CGFloat, crest: CGFloat, floor: CGFloat, bottom: CGFloat, radius: CGFloat) {
        self.init(spots: [.init(reading: reading, x: x)], top: 0, crest: crest, floor: floor, bottom: bottom, radius: radius)
    }

    /// Nil when nobody knows how much is left.
    public func height(_ reading: WindowReading) -> CGFloat? {
        reading.remaining.map { floor - min(max($0, 0), 100) / 100 * (floor - crest) }
    }
}

/// A month from `left` to `right`: the highest day at `crest`, none at `floor`.
public struct MonthBand: Equatable, Sendable {
    public struct Day: Equatable, Sendable {
        /// Of the highest day; nil for one that has not come.
        public var share: Double?
        public var isLatest: Bool
    }
    public var days: [Day]
    public var left: CGFloat
    public var right: CGFloat
    public var crest: CGFloat
    public var floor: CGFloat
    public var step: CGFloat { (right - left) / CGFloat(max(1, days.count)) }
    public func x(_ index: Int) -> CGFloat { left + step * (CGFloat(index) + 0.5) }
    public func y(_ share: Double) -> CGFloat { floor - share * (floor - crest) }

    public init(_ model: UsageModel, left: CGFloat, right: CGFloat, crest: CGFloat, floor: CGFloat) {
        let top = max(model.days.compactMap(\.value).max() ?? 0, 1e-9)
        days = model.days.map { .init(share: $0.value.map { $0 / top }, isLatest: $0.isLatest) }
        (self.left, self.right, self.crest, self.floor) = (left, right, crest, floor)
    }

    /// Nil for the sizes without a picture.
    init?(_ model: UsageModel, _ size: WidgetSize, _ box: CGSize) {
        self.init(model, left: 15, right: box.width - 15, crest: 0, floor: 0)
        switch size {
        case .small: (crest, floor) = (box.height - 78, box.height - 34)
        case .medium: (left, crest, floor) = (box.width * 0.47, 34, box.height - 38)
        case .large: (crest, floor) = (box.height * 0.33, box.height * 0.54)
        default: return nil
        }
    }
}

/// Where everything lies. The picture and the words are separate views, and the
/// system can leave the picture out.
enum ScenePlan: Equatable {
    /// One quota beside its words.
    case wide(WindowReading)
    case columns([WindowReading])
    /// One quota above a line for each of the others.
    case head(WindowReading, rows: [WindowReading])
    case table([WidgetContent.Login], columns: [Int])
    /// Quotas side by side above today's use.
    case overview([WindowReading])

    /// Of the widget that has both.
    init?(overview content: WidgetContent) {
        guard content.gap == nil, !content.readings.isEmpty else { return nil }
        self = .overview(Self.side(content))
    }
    static func side(_ content: WidgetContent) -> [WindowReading] {
        QuotaWidgetBody.fitting(content.scope == .automatic ? content.onePerService : content.readings, 4)
    }

    static let row: CGFloat = 28

    init?(_ content: WidgetContent, _ size: WidgetSize, _ box: CGSize) {
        guard content.gap == nil, let lead = content.pressing else { return nil }
        let readings = content.readings
        switch size {
        case .medium:
            self = readings.count == 1 ? .wide(lead) : .columns(Self.side(content))
        case .large:
            if content.logins.count > 1 {
                let kept = Set(QuotaWidgetBody.fitting(content.logins.map(\.lead), 5).map(\.cardID))
                self = .table(content.logins.filter { kept.contains($0.id) }, columns: Array(content.columns.indices.prefix(content.columns.count > 3 ? 4 : 3)))
            } else if readings.count < 3, content.scope != .automatic {
                self = readings.count == 1 ? .wide(lead) : .columns(readings)
            } else {
                let room = Int((box.height - Self.headFloor(box) - 44) / Self.row)
                self = .head(lead, rows: QuotaWidgetBody.fitting(readings.filter { $0.id != lead.id }, max(1, room)))
            }
        default: return nil
        }
    }

    private static func headFloor(_ box: CGSize) -> CGFloat { box.height * 0.395 }

    /// `hasIcons`: the service's mark stands where the quota is.
    var hasIcons: Bool {
        switch self {
        case .columns(let readings), .overview(let readings): Set(readings.map(\.provider)).count > 1
        default: false
        }
    }

    func bands(_ box: CGSize) -> [SceneBand] {
        let isTall = box.height > box.width * 0.7
        switch self {
        case .wide(let reading):
            return [
                SceneBand(
                    spots: [.init(reading: reading, x: box.width * (isTall ? 0.66 : 0.79))], top: 0, crest: isTall ? 76 : 36,
                    floor: box.height * (isTall ? 0.63 : 0.7), bottom: box.height, radius: isTall ? 24 : 14)
            ]
        case .columns(let readings):
            let width = (box.width - 24) / CGFloat(readings.count)
            return [
                SceneBand(
                    spots: readings.enumerated().map { .init(reading: $1, x: 12 + width * (CGFloat($0) + 0.5), isTaken: hasIcons) },
                    top: 0, crest: isTall ? 68 : 44, floor: box.height * (isTall ? 0.53 : 0.585), bottom: box.height,
                    radius: isTall ? 17 : 8.5)
            ]
        case .overview(let readings):
            let width = (box.width - 24) / CGFloat(readings.count)
            return [
                SceneBand(
                    spots: readings.enumerated().map { .init(reading: $1, x: 12 + width * (CGFloat($0) + 0.5), isTaken: hasIcons) },
                    top: 0, crest: isTall ? 48 : 20, floor: isTall ? 118 : 58, bottom: box.height, radius: isTall ? 11 : 7.5)
            ]
        case .head(let reading, _):
            return [
                SceneBand(
                    spots: [.init(reading: reading, x: box.width * 0.79)], top: 0, crest: 42, floor: Self.headFloor(box), bottom: box.height,
                    radius: 16)
            ]
        case .table(let logins, let columns):
            let (first, last) = (CGFloat(40), box.height - 34)
            let height = (last - first) / CGFloat(logins.count)
            let width = (box.width - 32 - 46) / CGFloat(columns.count)
            return logins.enumerated().map { index, login in
                let top = first + height * CGFloat(index)
                return SceneBand(
                    spots: columns.enumerated().compactMap { place, column in
                        login.windows[column].map { .init(reading: $0, x: 62 + width * (CGFloat(place) + 0.5)) }
                    },
                    top: index == 0 ? 0 : top, crest: top + (index == 0 ? 13 : 17), floor: top + height * 0.57,
                    bottom: index == logins.count - 1 ? box.height : top + height, radius: logins.count > 3 ? 5 : 7)
            }
        }
    }
}

extension WidgetContent {
    /// For the themes' own drawings, which take the first ones they find.
    var homePerService: HomeModel {
        var home = home
        let order = onePerService.map(\.id)
        home.others.sort { (order.firstIndex(of: $0.id) ?? .max) < (order.firstIndex(of: $1.id) ?? .max) }
        return home
    }

    /// The main quota, then the most pressing one of every service, then the rest.
    /// A service must never look better than its worst quota, and that holds for
    /// the main quota's service too.
    var onePerService: [WindowReading] {
        guard let first = home.hero else { return readings }
        var out = [first]
        for reading in readings.sorted(by: { Self.urgency($0) < Self.urgency($1) }) {
            let isWorse = reading.provider != first.provider || Self.urgency(reading) < Self.urgency(first)
            if isWorse, !out.dropFirst().contains(where: { $0.provider == reading.provider }) { out.append(reading) }
        }
        return out + readings.filter { reading in !out.contains { $0.id == reading.id } }
    }
}

/// The words on the picture.
struct SceneBody: View {
    let content: WidgetContent
    let plan: ScenePlan
    let theme: any ScenicTheme
    let context: ThemeContext

    private var box: CGSize { context.size }
    private var isTall: Bool { box.height > box.width * 0.7 }

    private func paint(_ reading: WindowReading) -> WidgetPaint { WidgetPaint(theme, context, palette: theme.words(reading, context)) }

    var body: some View {
        let bands = plan.bands(box)
        ZStack(alignment: .topLeading) {
            switch plan {
            case .wide(let reading): wide(reading, bands[0])
            case .columns(let readings): columns(readings, bands[0])
            case .head(let reading, let rows): head(reading, rows, bands[0])
            case .table(let logins, let columns): table(logins, columns, bands)
            // Drawn by a view of its own.
            case .overview: EmptyView()
            }
        }
        .lineLimit(1).minimumScaleFactor(0.75)
        .frame(width: box.width, height: box.height, alignment: .topLeading)
        .background {
            // The system drops the picture, so its lines go with the words.
            if context.rendering == .tintedWidget { theme.scene(bands, context) }
        }
    }

    private func name(_ reading: WindowReading, hasWindow: Bool = true) -> some View {
        let paint = paint(reading)
        return HStack(spacing: 6) {
            paint.icon(reading, 17)
            Text(Copy.who(reading)).font(.system(size: 14, weight: .semibold)).foregroundStyle(paint.ink)
            if hasWindow { Text(Copy.windowName(reading)).font(.system(size: 13)).foregroundStyle(paint.ink) }
        }
    }
    private func stamp(_ reading: WindowReading) -> some View { paint(reading).stamp(content) }

    // MARK: One

    @ViewBuilder private func wide(_ reading: WindowReading, _ band: SceneBand) -> some View {
        let paint = paint(reading)
        let reset = Copy.resetLine(reading, now: content.now)
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                name(reading)
                Spacer(minLength: 0)
                if isTall { stamp(reading) }
            }
            if isTall {
                Spacer(minLength: 0)
            } else {
                figure(reading, 46).padding(.top, 3)
                Spacer(minLength: 0)
            }
        }
        .padding(.horizontal, 16).padding(.top, 14).frame(width: box.width, height: band.floor, alignment: .topLeading)
        .accessibilityElement(children: .combine)
        Group {
            if isTall {
                VStack(alignment: .leading, spacing: 0) {
                    HStack(alignment: .firstTextBaseline) {
                        Text(Copy.verdict(reading, now: content.now)).font(.system(size: 24, weight: .medium)).foregroundStyle(paint.tone(reading))
                        Spacer(minLength: 8)
                        figure(reading, 44)
                    }
                    Text([reset, Copy.pace(reading)].compactMap(\.self).joined(separator: " \u{B7} ")).font(.system(size: 15)).foregroundStyle(paint.ink)
                    Spacer(minLength: 0)
                    Text(Copy.foot(content, hidden: 0)).font(.system(size: 11)).foregroundStyle(paint.secondary)
                }
                .padding(.top, 20)
            } else {
                let verdict = Text(Copy.verdict(reading, now: content.now)).font(.system(size: 14, weight: .medium)).foregroundStyle(paint.tone(reading))
                let back = reset.map { Text($0).font(.system(size: 12)).foregroundStyle(paint.ink) }
                // Two lines where one would cut the moment it runs out.
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        verdict
                        back
                        Spacer(minLength: 4)
                        stamp(reading)
                    }
                    VStack(alignment: .leading, spacing: 1) {
                        verdict
                        HStack(alignment: .firstTextBaseline) {
                            back
                            Spacer(minLength: 4)
                            stamp(reading)
                        }
                    }
                }
                .frame(maxHeight: .infinity)
            }
        }
        .padding(.horizontal, 16).padding(.bottom, isTall ? 14 : 0)
        .frame(width: box.width, height: box.height - band.floor, alignment: .topLeading).offset(y: band.floor)
        .accessibilityElement(children: .combine)
    }

    private func figure(_ reading: WindowReading, _ size: CGFloat) -> some View {
        let paint = paint(reading)
        return HStack(alignment: .firstTextBaseline, spacing: 5) {
            Text(Copy.percent(reading)).font(.system(size: size, weight: .thin)).tracking(-size * 0.03).monospacedDigit().foregroundStyle(paint.ink)
                .widgetAccentable()
            Text(Copy.left).font(.system(size: 12)).foregroundStyle(paint.ink)
        }
        .fixedSize()
    }

    // MARK: Side by side

    @ViewBuilder private func columns(_ readings: [WindowReading], _ band: SceneBand) -> some View {
        let isOneLogin = Set(readings.map(\.cardID)).count == 1
        let isOneService = Set(readings.map(\.provider)).count == 1
        let width = (box.width - 24) / CGFloat(readings.count)
        HStack(spacing: 6) {
            if isOneLogin {
                name(readings[0], hasWindow: false)
            } else if isOneService {
                paint(readings[0]).icon(readings[0], 17)
                Text(Copy.providerShort(readings[0].provider)).font(.system(size: 14, weight: .semibold)).foregroundStyle(paint(readings[0]).ink)
            }
            Spacer(minLength: 0)
            if let last = readings.last {
                if let note = Copy.unread(content) ?? Copy.more(isTall ? 0 : hidden(readings), missing: content.missing) {
                    Text(note).font(.system(size: 11)).foregroundStyle(paint(last).secondary)
                }
                stamp(last)
            }
        }
        .padding(.horizontal, 16).padding(.top, isTall ? 14 : 11)
        ForEach(band.spots, id: \.reading.id) { spot in
            let reading = spot.reading
            let paint = paint(reading)
            if spot.isTaken, let y = band.height(reading) {
                paint.icon(reading, band.radius * 2.6).position(x: spot.x, y: min(y, band.floor - band.radius * 1.3)).accessibilityHidden(true)
            }
            paint.link(reading) {
                VStack(spacing: isTall ? 2 : 0) {
                    HStack(alignment: .firstTextBaseline, spacing: 4) {
                        if !isOneLogin, let mark = reading.mark {
                            Text(mark).font(.system(size: isTall ? 20 : 13, weight: .medium)).foregroundStyle(paint.ink)
                        }
                        Text(Copy.percent(reading)).font(.system(size: isTall ? 38 : 20, weight: isTall ? .thin : .regular)).monospacedDigit()
                            .foregroundStyle(paint.ink).widgetAccentable()
                    }
                    Text(Copy.windowName(reading)).font(.system(size: isTall ? 14 : 11)).foregroundStyle(paint.ink).truncationMode(.middle)
                        // A long name gets smaller, and the lines around it stay in line.
                        .frame(height: isTall ? 17 : 14)
                    if isTall {
                        Text(Copy.verdict(reading, now: content.now)).font(.system(size: 16, weight: .medium)).foregroundStyle(paint.tone(reading)).padding(.top, 6)
                        Text(Copy.resetLine(reading, now: content.now) ?? " ").font(.system(size: 13)).foregroundStyle(paint.ink)
                    } else {
                        time(reading, 11)
                    }
                }
                .padding(.horizontal, 2).frame(width: width)
            }
            .position(x: spot.x, y: band.floor + (isTall ? 70 : 30))
        }
        if isTall {
            Text(Copy.foot(content, hidden: 0)).font(.system(size: 11)).foregroundStyle(paint(readings[0]).secondary)
                .padding(.horizontal, 16).frame(width: box.width, alignment: .leading).offset(y: box.height - 27)
        }
    }
    private func hidden(_ shown: [WindowReading]) -> Int { content.scope == .automatic ? 0 : content.readings.count - shown.count }

    private func time(_ reading: WindowReading, _ size: CGFloat) -> some View {
        let paint = paint(reading)
        return Text(reading.needsAttention ? Copy.shortTime(reading, now: content.now) : Copy.resetMoment(reading, now: content.now))
            .font(.system(size: size, weight: reading.needsAttention ? .semibold : .regular)).foregroundStyle(reading.needsAttention ? paint.tone(reading) : paint.secondary)
    }

    // MARK: One, and the others in lines

    @ViewBuilder private func head(_ reading: WindowReading, _ rows: [WindowReading], _ band: SceneBand) -> some View {
        let paint = paint(reading)
        paint.link(reading) {
            VStack(alignment: .leading, spacing: 2) {
                name(reading)
                Text(Copy.verdict(reading, now: content.now)).font(.system(size: 22, weight: .medium)).foregroundStyle(paint.tone(reading)).padding(.top, 7)
                if let reset = Copy.resetLine(reading, now: content.now) { Text(reset).font(.system(size: 15)).foregroundStyle(paint.ink) }
                Text("\(Copy.left) \(Copy.percent(reading))").font(.system(size: 13)).foregroundStyle(paint.ink).padding(.top, 1)
            }
            .padding(.horizontal, 16).padding(.top, 15).frame(width: box.width * 0.7, height: band.floor, alignment: .topLeading).contentShape(Rectangle())
        }
        VStack(spacing: 0) {
            ForEach(rows) { row in
                paint.link(row) {
                    ViewThatFits(in: .horizontal) {
                        line(row, on: reading, isWhole: true)
                        line(row, on: reading, isWhole: false)
                    }
                    .frame(height: ScenePlan.row)
                }
                paint.rule
            }
            Spacer(minLength: 0)
            HStack(spacing: 6) {
                Text(Copy.foot(content, hidden: content.readings.count - 1 - rows.count))
                Spacer(minLength: 4)
                paint.stamp(content)
            }
            .font(.system(size: 11)).foregroundStyle(paint.secondary)
        }
        .padding(.horizontal, 16).padding(.top, 5).padding(.bottom, 13)
        .frame(width: box.width, height: box.height - band.floor, alignment: .top).offset(y: band.floor)
    }

    /// Its own colour of alarm, but the ink of the water it lies on.
    private func line(_ reading: WindowReading, on head: WindowReading, isWhole: Bool) -> some View {
        let (paint, own) = (paint(head), paint(reading))
        return HStack(spacing: 7) {
            theme.mark(reading, paint.ink, size: CGSize(width: 24, height: 17)).widgetAccentable().accessibilityHidden(true)
            paint.icon(reading, 15)
            Text(Copy.who(reading)).font(.system(size: 13, weight: .medium)).foregroundStyle(paint.ink).layoutPriority(1)
            Text(Copy.windowName(reading)).font(.system(size: 12)).foregroundStyle(paint.secondary).truncationMode(.middle)
                .fixedSize(horizontal: isWhole, vertical: false)
            Spacer(minLength: 4)
            Text(Copy.shortTime(reading, now: content.now)).font(.system(size: 12, weight: reading.needsAttention ? .medium : .regular))
                .foregroundStyle(reading.needsAttention ? own.tone(reading) : paint.secondary).layoutPriority(1)
            Text(Copy.percent(reading)).font(.system(size: 16, weight: .medium)).monospacedDigit()
                .foregroundStyle(reading.needsAttention ? own.tone(reading) : paint.ink).frame(width: 44, alignment: .trailing)
        }
    }

    // MARK: Logins against quotas

    @ViewBuilder private func table(_ logins: [WidgetContent.Login], _ columns: [Int], _ bands: [SceneBand]) -> some View {
        let width = (box.width - 32 - 46) / CGFloat(columns.count)
        let top = paint(logins[0].lead)
        HStack(spacing: 0) {
            HStack(spacing: 6) { top.icon(logins[0].lead, 18) }.frame(width: 46, alignment: .leading)
            ForEach(columns, id: \.self) {
                Text(content.columns[$0]).font(.system(size: 12)).foregroundStyle(top.ink).truncationMode(.middle).frame(width: width)
            }
        }
        .padding(.horizontal, 16).padding(.top, 14)
        ForEach(Array(zip(logins, bands)), id: \.0.id) { login, band in
            Text(login.mark ?? "").font(.system(size: logins.count > 3 ? 18 : 24, weight: .light)).foregroundStyle(paint(login.lead).ink)
                .frame(width: 40, alignment: .leading).position(x: 36, y: band.floor - (logins.count > 3 ? 11 : 16))
            ForEach(band.spots, id: \.reading.id) { spot in
                paint(spot.reading).link(spot.reading) {
                    VStack(spacing: 0) {
                        Text(Copy.percent(spot.reading)).font(.system(size: logins.count > 3 ? 13 : 16, weight: .medium)).monospacedDigit()
                            .foregroundStyle(paint(spot.reading).tone(spot.reading)).widgetAccentable()
                        time(spot.reading, logins.count > 3 ? 10 : 11)
                    }
                    .frame(width: width)
                }
                .position(x: spot.x, y: band.floor + (logins.count > 3 ? 15 : 20))
            }
        }
        if let last = logins.last?.lead {
            let paint = paint(last)
            HStack(spacing: 4) {
                if let trouble = content.trouble {
                    let own = self.paint(trouble)
                    own.alert(trouble, 11)
                    Text([trouble.mark, Copy.verdict(trouble, now: content.now)].compactMap(\.self).joined(separator: " "))
                        .font(.system(size: 12, weight: .medium)).foregroundStyle(own.tone(trouble))
                } else {
                    Text("\(Copy.today(content.home.today)) \(Copy.usd(content.home.today.usd))").font(.system(size: 11)).foregroundStyle(paint.secondary)
                }
                Spacer(minLength: 4)
                if let note = Copy.unread(content) ?? Copy.more(content.logins.count - logins.count, missing: 0) {
                    Text(note).font(.system(size: 11)).foregroundStyle(paint.secondary)
                }
                paint.stamp(content)
            }
            .padding(.horizontal, 16).frame(width: box.width).offset(y: box.height - 29)
        }
    }
}

/// What lies behind a quota widget's words.
public struct QuotaWidgetBackground: View {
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

    public var body: some View {
        if let theme = theme as? any ScenicTheme, let plan = ScenePlan(content, size, context.size) {
            theme.scene(plan.bands(context.size), context)
        } else if content.drawsOwnBackground(size) || theme is any ScenicTheme && size == .small && content.gap == nil {
            theme.widgetBackground(content.home, context)
        } else {
            theme.palette(context.scheme).surface
        }
    }
}
