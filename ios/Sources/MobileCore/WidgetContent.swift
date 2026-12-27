import Foundation

/// What one widget was set to show. By the ids in the snapshots.
public enum WidgetScope: Hashable, Codable, Sendable {
    /// As the app does: the main quota, else the one that runs out first.
    case automatic
    case login(String)
    /// Every login of a service.
    case logins(provider: String)
    /// In the order they were chosen.
    case picked([String])
}

/// Everything a widget draws at one moment, whatever its size.
public struct WidgetContent: Equatable, Sendable {
    /// Why there is nothing to draw. Never another quota in its place: the
    /// reader would take its figure for the one they chose.
    public enum Gap: Equatable, Sendable {
        case waiting
        /// All there is has a balance and no percentage.
        case balanceOnly
        case allHidden
        /// Hidden in the app, which holds for every widget.
        case hidden(name: String?)
        case gone(name: String?)
        case unread(name: String, ReadProblem)
    }
    public struct Login: Equatable, Sendable, Identifiable {
        public var id: String
        public var provider: String
        public var mark: String?
        /// The window that decides whether it can be used now.
        public var lead: WindowReading
        /// By column; nil where the login has no such window.
        public var windows: [WindowReading?]
    }

    public var scope: WidgetScope
    public var home: HomeModel
    /// What is asked for, most important first.
    public var readings: [WindowReading] = []
    /// For every login of a service, always in the same order: a place that is
    /// learned is found faster than one that moves.
    public var logins: [Login] = []
    public var columns: [String] = []
    /// Chosen quotas that no longer exist.
    public var missing = 0
    /// Logins of the service that could not be read, by name.
    public var unread: [String] = []
    public var gap: Gap?

    /// Whether the theme's own drawing is used, which may fill the whole widget.
    public func drawsOwnBackground(_ size: WidgetSize) -> Bool {
        guard gap == nil else { return false }
        switch size {
        case .small: return scope == .automatic
        case .medium: return scope == .automatic || readings.count == 1 && logins.count < 2
        default: return false
        }
    }

    /// The oldest there is: no figure is younger than it says.
    public var readAt: Date? { (logins.map(\.lead) + readings).map(\.readAt).min() }
    public var now: Date { home.now }
    /// The first quota that will not last.
    public var trouble: WindowReading? { Self.pressing(readings.filter(\.needsAttention)) }

    /// What to look at after the first one.
    public var next: WindowReading? { Self.pressing(readings.filter { $0.id != home.hero?.id }) }

    /// The one to worry about: the first to run out, else the emptiest.
    static func pressing(_ readings: [WindowReading]) -> WindowReading? {
        readings.min { urgency($0) < urgency($1) }
    }
    /// Smaller is more pressing. What is used up stops the login now, whatever the
    /// others will do, and of several such the last to come back.
    static func urgency(_ reading: WindowReading) -> (Int, Double) {
        guard let left = reading.remaining, !reading.isStale else { return (3, reading.remaining ?? 100) }
        if reading.shownPercent == 0 { return (-1, -(reading.resetsAt?.timeIntervalSinceReferenceDate ?? .greatestFiniteMagnitude)) }
        if let end = reading.runsOutAt, reading.runsOutEarly { return (0, end.timeIntervalSinceReferenceDate) }
        return (reading.isLow ? 1 : 2, left)
    }
}

/// All a widget needs to know, for as many moments as it is drawn at.
public struct WidgetSource: Equatable, Sendable {
    public var everything: QuotaSnapshot
    public var choice: QuotaChoice
    public var marks: AccountMarks
    public var scope: WidgetScope
    /// What things were called when they still existed.
    public var names: [String: String]

    /// `snapshots` are of every computer: an account belongs to one of them,
    /// which need not be the one the app shows.
    public init(
        _ scope: WidgetScope, shown: QuotaSnapshot, snapshots: [QuotaSnapshot] = [], defaults: UserDefaults? = nil
    ) {
        let ids: [String] = switch scope {
        case .login(let id): [id]
        case .picked(let ids): ids.map(Self.cardID)
        default: []
        }
        var owners: [QuotaSnapshot] = []
        for id in ids {
            guard let owner = ([shown] + snapshots).first(where: { $0.cards.contains { $0.id == id } }),
                !owners.contains(where: { $0.source.id == owner.source.id })
            else { continue }
            owners.append(owner)
        }
        if owners.isEmpty { owners = [shown] }
        func choice(_ owner: QuotaSnapshot) -> QuotaChoice { QuotaChoice(defaults, source: owner.source.id) }
        func marks(_ owner: QuotaSnapshot) -> AccountMarks {
            AccountMarks(owner, own: AccountMarks.own(defaults, source: owner.source.id))
        }
        everything = owners[0]
        self.choice = choice(owners[0])
        self.marks = marks(owners[0])
        // Chosen from several computers.
        for owner in owners.dropFirst() {
            everything.cards += owner.cards
            self.choice.hidden.formUnion(choice(owner).hidden)
            self.marks = self.marks.joined(marks(owner))
        }
        names = WidgetNames.load(defaults)
        self.scope = scope
    }

    static func cardID(_ readingID: String) -> String {
        readingID.components(separatedBy: WindowReading.separator)[0]
    }

    /// Without the accounts this widget does not draw, for fewer drawings.
    private var relevant: QuotaSnapshot {
        var snapshot = everything.showing(choice)
        switch scope {
        case .automatic: break
        case .login(let id): snapshot.cards.removeAll { $0.id != id }
        case .logins(let provider): snapshot.cards.removeAll { $0.provider != provider }
        case .picked(let ids):
            for index in snapshot.cards.indices {
                let card = snapshot.cards[index].id
                snapshot.cards[index].windows.removeAll { !ids.contains(card + WindowReading.separator + $0.id) }
            }
            snapshot.cards.removeAll { $0.windows.isEmpty }
        }
        return snapshot
    }

    /// Now, then each moment at which it reads differently.
    public func dates(from now: Date) -> [Date] {
        // A drawing takes memory, and what lies this far ahead is replaced long
        // before it comes.
        [now] + relevant.transitionDates(after: now, freshFor: Freshness.widgetLimit).prefix(60)
    }

    /// How soon a widget asks by itself. The app usually has it drawn before
    /// that, and each of these requests counts against the same daily number.
    public static let refresh: TimeInterval = 40 * 60
    /// On the Watch no app has them drawn, so they ask more often. Together with
    /// the Mac's fifteen minutes it stays below `Freshness.widgetLimit`.
    public static let watchRefresh: TimeInterval = 25 * 60
    public static func reload(_ dates: [Date], now: Date, every wait: TimeInterval = refresh) -> Date {
        min(dates.last ?? .distantFuture, now.addingTimeInterval(wait))
    }

    public func content(at now: Date) -> WidgetContent {
        let snapshot = relevant.withoutAccountNames
        var home = HomeModel(
            snapshot, now: now, focus: scope == .automatic ? choice.focus : nil, freshFor: Freshness.widgetLimit
        ).marked(marks)
        let all = snapshot.readings(now: now, freshFor: Freshness.widgetLimit).map { $0.settled.marked(marks) }
        home.sourceName = ""
        var content = WidgetContent(scope: scope, home: home)
        content.gap = gap(all)
        guard content.gap == nil else { return content }

        switch scope {
        case .automatic:
            let others = all.filter { $0.id != home.hero?.id }
            let urgent = others.filter(\.needsAttention)
                .sorted { WidgetContent.urgency($0) < WidgetContent.urgency($1) }
            content.readings = [home.hero].compactMap(\.self) + urgent + others.filter { !$0.needsAttention }
        case .login:
            content.readings = all
        case .logins:
            fill(&content, snapshot, all)
            // A place with room for one shows the login in trouble.
            home = HomeModel(snapshot, now: now, focus: WidgetContent.pressing(content.readings)?.id, freshFor: Freshness.widgetLimit)
                .marked(marks)
            home.sourceName = ""
            content.home = home
        case .picked(let ids):
            content.readings = ids.compactMap { id in all.first { $0.id == id } }
            content.missing = ids.filter { !exists($0) }.count
            // The first one chosen, not the most pressing.
            home = HomeModel(snapshot, now: now, focus: content.readings.first?.id, freshFor: Freshness.widgetLimit)
                .marked(marks)
            home.sourceName = ""
            content.home = home
        }
        return content
    }

    private func fill(_ content: inout WidgetContent, _ snapshot: QuotaSnapshot, _ all: [WindowReading]) {
        var columns: [String] = []
        for reading in all {
            let name = Copy.window(kind: reading.kind, label: reading.label)
            if !columns.contains(name) { columns.append(name) }
        }
        content.columns = columns
        let cards = snapshot.cards.sorted { ($0.accountNumber ?? 1) < ($1.accountNumber ?? 1) }
        content.logins = cards.compactMap { card in
            let own = all.filter { $0.cardID == card.id }
            // One model used up does not stop the rest.
            let general = own.filter { $0.kind != .model }
            guard let lead = WidgetContent.pressing(general.isEmpty ? own : general) else { return nil }
            return .init(
                id: card.id, provider: card.provider, mark: marks[card.id], lead: lead,
                windows: columns.map { name in own.first { Copy.window(kind: $0.kind, label: $0.label) == name } })
        }
        content.readings = content.logins.map(\.lead)
        let drawn = Set(content.logins.map(\.id))
        content.unread = cards.filter { !drawn.contains($0.id) && $0.problem != nil }.map(name)
    }

    /// Compares quotas and not accounts: one that could not be read has none, and
    /// would pass for something to show.
    private func gap(_ shown: [WindowReading]) -> WidgetContent.Gap? {
        guard shown.isEmpty else { return nil }
        // One that is not hidden and could not be read is the reason, whatever
        // else is hidden.
        func unread(_ cards: [QuotaCard]) -> WidgetContent.Gap? {
            for card in cards where card.windows.isEmpty && !choice.hidden.contains(card.id) {
                if let problem = card.problem { return .unread(name: name(card), problem) }
            }
            return nil
        }
        switch scope {
        case .automatic:
            if everything.cards.contains(where: { !$0.windows.isEmpty }) { return .allHidden }
            if let reason = unread(everything.cards) { return reason }
            if everything.isAllHidden(by: choice) { return .allHidden }
            return everything.hasOnlyBalances ? .balanceOnly : .waiting
        case .logins(let provider):
            let cards = everything.cards.filter { $0.provider == provider }
            let service = Copy.providerShort(provider)
            guard !cards.isEmpty else { return everything.cards.isEmpty ? .waiting : .gone(name: service) }
            if case .unread(_, let problem) = unread(cards) { return .unread(name: service, problem) }
            if cards.contains(where: { $0.credits != nil && !choice.hidden.contains($0.id) }), cards.allSatisfy(\.windows.isEmpty) {
                return .balanceOnly
            }
            return .hidden(name: service)
        case .login(let id):
            guard let card = everything.cards.first(where: { $0.id == id }) else { return .gone(name: names[id]) }
            if choice.hidden.contains(id) { return .hidden(name: name(card)) }
            if let problem = card.problem, card.windows.isEmpty { return .unread(name: name(card), problem) }
            guard card.windows.isEmpty else { return .hidden(name: name(card)) }
            return card.credits == nil ? .waiting : .balanceOnly
        case .picked(let ids):
            let chosen = Set(ids.map(Self.cardID))
            if let reason = unread(everything.cards.filter { chosen.contains($0.id) }) { return reason }
            if ids.contains(where: exists) { return .hidden(name: nil) }
            return .gone(name: ids.first.flatMap { names[Self.cardID($0)] })
        }
    }

    /// An account that could not be read has no quotas for now. That is no reason
    /// to call them gone.
    private func exists(_ id: String) -> Bool {
        everything.cards.contains { card in
            card.id == Self.cardID(id)
                && (card.windows.isEmpty || card.windows.contains { card.id + WindowReading.separator + $0.id == id })
        }
    }

    public func name(_ card: QuotaCard) -> String {
        [Copy.providerShort(card.provider), marks[card.id]].compactMap(\.self).joined(separator: " ")
    }

    /// Keeps the names of what is drawn, for the day it is gone.
    public func remember(_ defaults: UserDefaults?) {
        WidgetNames.add(Dictionary(everything.cards.map { ($0.id, name($0)) }) { first, _ in first }, defaults)
    }
}

/// "Claude B" by account id. No address is kept here.
public enum WidgetNames {
    private static let key = "widgets.names"
    static func load(_ defaults: UserDefaults?) -> [String: String] {
        defaults?.dictionary(forKey: key) as? [String: String] ?? [:]
    }
    static func add(_ names: [String: String], _ defaults: UserDefaults?) {
        let old = load(defaults)
        let all = old.merging(names) { $1 }
        // Accounts do not come and go by the hundred, unless something is wrong.
        if all != old { defaults?.set(all.count > 200 ? names : all, forKey: key) }
    }
    /// With the data they are about.
    public static func forget(_ defaults: UserDefaults?) {
        defaults?.removeObject(forKey: key)
        AccountMarks.forget(defaults)
    }
}

extension WindowReading {
    /// Will not last, or hardly anything is left. The figure is not enough to
    /// see it by.
    public var needsAttention: Bool { !isStale && !hasReset && (runsOutEarly || isLow) }
}
