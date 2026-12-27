import Foundation
import Synchronization

/// Every sentence the app shows. Themes and screens never write their own, so
/// the wording is the same in all of them and is translated once.
public enum Copy {
    /// Set once at launch by the renderer and the tests; nil follows the system.
    nonisolated(unsafe) public static var language: String?
    /// The clock and calendar the text uses. Set together with `language`.
    nonisolated(unsafe) public static var zone: TimeZone = .current

    static var resources: Bundle { .module }

    static var bundle: Bundle {
        guard let language, let path = Bundle.module.path(forResource: language, ofType: "lproj"),
            let bundle = Bundle(path: path)
        else { return .module }
        return bundle
    }

    static var locale: Locale {
        Locale(identifier: language ?? Bundle.module.preferredLocalizations.first ?? "en")
    }

    private static let memory = Mutex<[String: String]>([:])

    /// The answer to a question that has the same one for as long as the
    /// language does.
    private static func remembered(_ key: String, _ make: () -> String) -> String {
        let key = (language ?? "") + "|" + key
        if let known = memory.withLock({ $0[key] }) { return known }
        let made = make()
        memory.withLock {
            if $0.count > 2000 { $0.removeAll() }
            $0[key] = made
        }
        return made
    }

    /// Internal on purpose: a string without a name here is a string that only
    /// one theme has.
    static func t(_ key: String, _ arguments: CVarArg...) -> String {
        // Looking a string up reads the file system, and a page says the same
        // things again for every step of a drag.
        let format = remembered("t|" + key) { bundle.localizedString(forKey: key, value: key, table: nil) }
        return arguments.isEmpty ? format : String(format: format, locale: locale, arguments: arguments)
    }

    // MARK: Moments and amounts

    /// "17:35". Always 24-hour: the time is the largest thing on several
    /// screens, and an AM/PM marker does not fit there.
    public static func clock(_ date: Date) -> String {
        let parts = DayKey.calendar(zone).dateComponents([.hour, .minute], from: date)
        return String(format: "%02d:%02d", parts.hour!, parts.minute!)
    }

    /// The clock for today or tonight, a weekday and clock inside a week, and
    /// a date beyond that.
    public static func moment(_ date: Date, now: Date) -> String {
        let span = date.timeIntervalSince(now)
        if abs(span) <= clockSpan || DayKey(date, in: zone) == DayKey(now, in: zone) { return clock(date) }
        if span > 0, span <= weekdaySpan {
            return "\(weekdayShort(DayKey(date, in: zone).weekday))\u{A0}\(clock(date))"
        }
        return date_(DayKey(date, in: zone)).replacingOccurrences(of: " ", with: "\u{A0}")
    }

    private static let clockSpan: TimeInterval = 12 * 3600
    private static let weekdaySpan: TimeInterval = 6.5 * 86_400

    /// When `moment` starts to word `date` another way. A widget needs a new
    /// drawing at each, or yesterday's "15:19" would pass for today's.
    static func rewordings(of date: Date) -> [Date] {
        let midnight = DayKey.calendar(zone).startOfDay(for: date)
        let nextMidnight = DayKey.calendar(zone).date(byAdding: .day, value: 1, to: midnight)
        // The span ends are still inside the old wording, hence the second more.
        return [
            date.addingTimeInterval(-weekdaySpan), min(midnight, date.addingTimeInterval(-clockSpan)),
            max(nextMidnight ?? date, date.addingTimeInterval(clockSpan + 1)),
        ]
    }

    /// Minutes between two moments as `clock` shows them, so that a time and
    /// the wait for it always add up on screen.
    static func span(from start: Date, to end: Date) -> Double {
        func minute(_ date: Date) -> Double { (date.timeIntervalSince1970 / 60).rounded(.down) }
        return max(1, minute(end) - minute(start)) * 60
    }

    /// "2h 34m", "44m", "4d 9h", "12d".
    public static func duration(_ seconds: Double) -> String {
        let minutes = Int((max(0, seconds) / 60).rounded())
        if minutes < 60 { return t("%lld min", minutes) }
        if minutes < 48 * 60 {
            let (h, m) = (minutes / 60, minutes % 60)
            return m == 0 ? t("%lld hr", h) : t("%lld hr %lld min", h, m)
        }
        let hours = Int((Double(minutes) / 60).rounded())
        let (d, h) = (hours / 24, hours % 24)
        return h == 0 ? days(d) : t("%lld days %lld hr", d, h)
    }

    public static func date_(_ day: DayKey) -> String {
        formatted(day, template: "MMMd")
    }

    /// "12 月", "December".
    public static func month(_ day: DayKey) -> String { formatted(day, template: "MMMM") }
    /// "7月", "Jul".
    public static func monthShort(_ day: DayKey) -> String { formatted(day, template: "MMM") }

    /// 0 = Monday. "週三", "Wed".
    public static func weekdayShort(_ index: Int) -> String {
        formatted(DayKey(year: 2024, month: 1, day: 1 + index), template: "EEE")
    }
    /// One character for a chart's axis: "三", "W".
    public static func weekdayNarrow(_ index: Int) -> String {
        formatted(DayKey(year: 2024, month: 1, day: 1 + index), template: "EEEEE")
    }

    private static func formatted(_ day: DayKey, template: String) -> String {
        remembered("d|\(template)|\(day.text)") {
            let formatter = DateFormatter()
            formatter.locale = locale
            formatter.timeZone = .gmt
            formatter.setLocalizedDateFormatFromTemplate(template)
            return formatter.string(from: day.noonUTC!)
        }
    }

    /// "$6,218.40".
    public static func usd(_ amount: Double) -> String {
        "$" + amount.formatted(
            .number.precision(.fractionLength(2)).grouping(.automatic).locale(Locale(identifier: "en_US")))
    }
    /// "$400", for axes.
    public static func usdRound(_ amount: Double) -> String {
        "$" + amount.formatted(
            .number.precision(.fractionLength(0...1)).grouping(.automatic).locale(Locale(identifier: "en_US")))
    }
    /// "1.2B", for a figure whose unit is said elsewhere.
    public static func count(_ value: Double) -> String { compact(Int64(value.rounded())) }
    /// "1.2B tokens".
    public static func tokens(_ count: Int64) -> String { t("%@ tokens", compact(count)) }

    /// The desktop app's rounding: tiers change where the digits would, so
    /// 999,500,000 is "1B" and never "1000M".
    public static func compact(_ count: Int64) -> String {
        let value = Double(count)
        let (scaled, suffix): (Double, String) =
            switch value {
            case 999_500_000...: (value / 1_000_000_000, "B")
            case 999_500...: (value / 1_000_000, "M")
            case 1_000...: (value / 1_000, "K")
            default: (value, "")
            }
        if suffix.isEmpty { return String(count) }
        var text = String(format: scaled >= 100 ? "%.0f" : "%.1f", scaled)
        if text.hasSuffix(".0") { text.removeLast(2) }
        return text + suffix
    }

    /// "48%", or a dash for a window that has reset.
    public static func percent(_ reading: WindowReading) -> String {
        reading.shownPercent.map { "\($0)%" } ?? "—"
    }

    // MARK: Windows

    public static func provider(_ id: String) -> String {
        providerNames[id] ?? id
    }
    /// For narrow columns, where the product name does not fit.
    public static func providerShort(_ id: String) -> String {
        switch id {
        case "claude": "Claude"
        case "grok": "Grok"
        default: provider(id)
        }
    }
    private static let providerNames = [
        "claude": "Claude Code", "codex": "Codex", "cursor": "Cursor", "grok": "Grok Build",
        "antigravity": "Antigravity", "copilot": "Copilot", "gemini": "Gemini CLI", "kiro": "Kiro",
        "opencode": "OpenCode", "perplexity": "Perplexity",
    ]

    /// "4,000 credits left": a balance, so never shortened to "4K".
    public static func credits(_ left: Int64) -> String { t("%@ credits left", left.formatted(.number.locale(Locale(identifier: "en_US")))) }

    /// "Session", "Weekly", or the provider's own label.
    /// The window alone, where the login stands somewhere else.
    public static func windowName(_ reading: WindowReading) -> String {
        window(kind: reading.kind, label: reading.label)
    }
    /// "B Weekly" where several logins would look the same.
    public static func window(_ reading: WindowReading) -> String {
        let name = windowName(reading)
        return reading.mark.map { $0 + " " + name } ?? name
    }
    /// "Claude B".
    public static func who(_ reading: WindowReading) -> String {
        [providerShort(reading.provider), reading.mark].compactMap(\.self).joined(separator: " ")
    }
    /// "AGY A", for a circle on a Watch, where a long name would be cut.
    static func whoBriefly(_ reading: WindowReading) -> String {
        let name = ["antigravity": "AGY", "opencode": "Open"][reading.provider] ?? providerShort(reading.provider)
        return [name, reading.mark].compactMap(\.self).joined(separator: " ")
    }
    public static func window(kind: WindowKind, label: String?) -> String {
        switch kind {
        case .session: t("Session")
        case .weekly: t("Weekly")
        case .monthly: t("Monthly")
        case .model, .other: label.map(shortened) ?? t("Quota")
        }
    }
    /// "Gemini Models · Weekly Limit Remaining" says what matters last, where a
    /// row cuts it off. It becomes "Gemini · Weekly", which fits a Watch.
    private static func shortened(_ label: String) -> String {
        for (ending, name) in [(" Weekly Limit Remaining", "Weekly"), (" Five Hour Limit Remaining", "Session")]
        where label.hasSuffix(ending) {
            var models = String(label.dropLast(ending.count))
            for word in [" Models", " models"] { models = models.replacingOccurrences(of: word, with: "") }
            return models.replacingOccurrences(of: " and ", with: "/") + " " + t(name)
        }
        return label
    }
    /// "Reset" for a window whose figure is gone, its name otherwise.
    public static func windowOrReset(_ reading: WindowReading) -> String {
        reading.hasReset ? t("Has reset") : window(reading)
    }

    /// "Claude Code Session".
    public static func title(_ reading: WindowReading) -> String {
        t("%@ %@", provider(reading.provider), window(reading))
    }

    // MARK: The two sentences

    /// The main sentence for a home or detail screen.
    public static func headline(
        _ state: QuotaState, _ hero: WindowReading?, source: String, now: Date
    ) -> String {
        switch state {
        case .runsOutEarly, .critical, .likelyEmpty:
            if hero?.shownPercent == 0 { return t("Used up") }
            if state == .likelyEmpty { return t("Probably used up") }
            if let end = hero?.runsOutAt { return t("Runs out about %@", moment(end, now: now)) }
            return t("Nearly used up")
        case .normal, .plenty:
            if let risk = hero?.runOutRisk { return t("%lld%% chance of running out", risk) }
            return hero?.paceDelta == nil ? t("%@ left", percentText(hero)) : t("Lasts to the reset")
        // A widget does not know that: the reading may only be late.
        case .stale: return source.isEmpty ? noNewerReading : t("%@ is offline", source)
        case .reset: return t("Quota has reset")
        case .empty: return t("Waiting for your Mac")
        case .hidden: return allHiddenShort
        case .balanceOnly: return balanceOnly
        }
    }
    private static func percentText(_ hero: WindowReading?) -> String { hero.map(percent) ?? "—" }

    /// "17:54 reset". Nil when the reset time is unknown or already past.
    public static func resetLine(_ hero: WindowReading?, now: Date) -> String? {
        guard let reset = hero?.resetsAt, reset > now else { return nil }
        return t("Resets %@", moment(reset, now: now))
    }
    /// "In 25 min" for the run-out or the reset; nil when there is none ahead.
    public static func countdown(to date: Date?, now: Date) -> String? {
        guard let date, date > now else { return nil }
        return t("in %@", duration(span(from: now, to: date)))
    }
    /// For a stale or reset home: what will happen next.
    public static func waitingLine(_ state: QuotaState) -> String? {
        switch state {
        case .stale: t("Updates once it is back online")
        case .reset: t("Waiting for a new reading")
        default: nil
        }
    }

    /// The word above or beside the big figure: "Left", or "13:05 reading".
    public static func remainingLabel(_ reading: WindowReading, now: Date) -> String {
        if reading.hasReset { return t("Has reset") }
        if let date = reading.projectedAt { return t("Left by %@", moment(date, now: now)) }
        guard reading.isStale else { return t("Left") }
        let read = moment(reading.readAt, now: now)
        // English needs "on" before a date and "at" before a time.
        return read == clock(reading.readAt) ? t("Left at %@", read) : t("Left on %@", read)
    }

    public static func account(_ number: Int) -> String { t("Account %@", String(number)) }
    /// A computer's name, or a word for one that was given none.
    public static func computer(_ name: String, _ number: Int? = nil) -> String {
        name.isEmpty ? number.map { t("Computer %@", String($0)) } ?? "Mac" : name
    }
    public static func caveat(incomplete: Bool, twice: Bool) -> String? {
        incomplete ? t("Some figures are missing, the real total may be higher")
            : twice ? t("Synced histories may be counted twice") : nil
    }
    public static var deleteAll: String { t("Delete all Syrtis data in iCloud") }
    public static var deleteAllConfirm: String { t("Delete") }
    public static var deleteAllDetail: String { t("Only the copies in iCloud and on this iPhone are deleted. Nothing on your Macs is touched, except that syncing turns itself off there.") }
    public static var deleteAllFailed: String { t("Could not confirm that it is deleted. Try again") }
    public static func showing(_ source: String) -> String { t("Showing %@", source) }
    public static var otherModels: String { t("Other models") }

    /// "1 min ago", for the header.
    public static func updated(_ readAt: Date?, now: Date, _ state: DeviceState = .current) -> String {
        if state == .unread { return t("Not read yet") }
        guard let readAt else { return t("Update time unknown") }
        let age = now.timeIntervalSince(readAt)
        return age < 60 ? t("Updated just now") : t("Updated %@ ago", duration(age))
    }
    /// "15:19 update", for widgets, which are read long after they are drawn.
    public static func updatedAt(_ readAt: Date, now: Date) -> String { t("Updated %@", moment(readAt, now: now)) }

    /// "3% ahead of pace" or "30% in reserve"; nil without a pace.
    public static func pace(_ reading: WindowReading) -> String? {
        // Once the predicted moment has passed, a pace would argue with it.
        guard let delta = reading.paceDelta, !reading.isPastRunOut else { return nil }
        if abs(delta) < 1 { return t("On pace") }
        let points = Int(delta.rounded(.toNearestOrEven))
        return points < 0 ? t("%lld%% ahead of pace", -points) : t("%lld%% in reserve", points)
    }
    /// "19 min gap".
    public static func gap(_ reading: WindowReading) -> String? {
        guard reading.gapSeconds != nil, let end = reading.runsOutAt, let reset = reading.resetsAt else { return nil }
        return gap(from: end, to: reset)
    }
    /// The same for a chart that starts its gap elsewhere, such as at now.
    public static func gap(from start: Date, to end: Date) -> String { t("%@ gap", duration(span(from: start, to: end))) }
    /// "30% in reserve, resets Wed 00:20".
    public static func paceAndReset(_ reading: WindowReading, now: Date) -> String {
        let reset = reading.resetsAt.flatMap { $0 > now ? t("resets %@", moment($0, now: now)) : nil }
        // Alone, the reset starts the line and keeps its capital.
        guard let pace = pace(reading) else { return resetLine(reading, now: now) ?? "" }
        return [pace, reset].compactMap(\.self).joined(separator: t(", "))
    }

    public static func others(_ summary: OthersSummary, now: Date) -> String? {
        switch summary {
        case .none: nil
        case .runOutEarly(let count): t("%lld more will run out early", count)
        case .nearlyGone(let count): t("%lld more at 10%% or less", count)
        case .readAt(let date): t("Quotas as of %@", moment(date, now: now))
        case .allLast: t("Other quotas last to their reset")
        }
    }

    public static func today(_ figure: TodayFigure) -> String {
        switch figure.label {
        case .today: t("Today")
        case .todayUntil(let date): t("Today (to %@)", clock(date))
        case .day(let day): date_(day)
        }
    }

    // MARK: Widgets

    /// How one quota stands, for a place that shows several. The same words as
    /// `headline` where both apply.
    public static func verdict(_ reading: WindowReading, now: Date) -> String {
        if reading.hasReset { return t("Quota has reset") }
        if reading.isStale { return noNewerReading }
        if reading.shownPercent == 0 { return t("Used up") }
        if reading.isPastRunOut { return t("Probably used up") }
        if let end = reading.runsOutAt, reading.runsOutEarly { return t("Runs out about %@", moment(end, now: now)) }
        if reading.isLow { return t("Nearly used up") }
        if let risk = reading.runOutRisk { return t("%lld%% chance of running out", risk) }
        return reading.paceDelta == nil ? t("%@ left", percent(reading)) : lasts
    }
    /// "17:35 out" while it will not last, else "17:54 reset".
    public static func shortTime(_ reading: WindowReading, now: Date) -> String {
        if reading.hasReset { return t("Has reset") }
        if let end = reading.runsOutAt, reading.runsOutEarly, end > now { return t("Out %@", moment(end, now: now)) }
        return resetLine(reading, now: now) ?? ""
    }
    /// The moment alone, under a heading that says what it is.
    static func resetMoment(_ reading: WindowReading, now: Date) -> String {
        reading.resetsAt.map { $0 > now ? moment($0, now: now) : t("Has reset") } ?? ""
    }
    /// What did not fit, or no longer exists. Nil when that is nothing.
    static func more(_ count: Int, missing: Int) -> String? {
        if missing > 0 { return t("%lld chosen are gone", missing) }
        return count > 0 ? t("%lld more", count) : nil
    }
    /// Beside the logins that are drawn.
    static func unread(_ content: WidgetContent) -> String? {
        switch content.unread.count {
        case 0: nil
        case 1: t("%@ could not be read", content.unread[0])
        default: t("%lld accounts could not be read", content.unread.count)
        }
    }
    /// "9 more, today $480.41" under a large widget.
    static func foot(_ content: WidgetContent, hidden: Int) -> String {
        let figure = content.home.today
        let rest = more(hidden, missing: content.missing)
        return [rest, "\(today(figure)) \(usd(figure.usd))", rest == nil ? tokens(figure.tokens) : nil]
            .compactMap(\.self).joined(separator: " \u{B7} ")
    }
    /// One line above the clock.
    public static func inline(_ reading: WindowReading, now: Date) -> String {
        let name = who(reading) + " " + percent(reading)
        if reading.hasReset { return who(reading) + " \u{B7} " + t("Has reset") }
        if reading.isStale { return name + " \u{B7} " + moment(reading.readAt, now: now) }
        return reading.needsAttention ? name + " \u{B7} " + shortTime(reading, now: now) : name + " " + left
    }
    /// The whole of it, for a reader who hears it.
    public static func spoken(_ reading: WindowReading, now: Date) -> String {
        [
            who(reading) + " " + windowName(reading), percent(reading) + " " + remainingLabel(reading, now: now),
            verdict(reading, now: now), resetLine(reading, now: now), updatedAt(reading.readAt, now: now),
        ].compactMap(\.self).joined(separator: t(", "))
    }
    public static func gapText(_ reason: WidgetContent.Gap) -> (title: String, hint: String?) { gap(reason) }
    public static var nextMoment: String { t("Next moment") }
    static func gapShort(_ gap: WidgetContent.Gap) -> String {
        switch gap {
        case .hidden, .allHidden: t("Hidden")
        case .gone: t("Not found")
        case .waiting, .balanceOnly, .unread: "\u{2014}"
        }
    }
    static func gap(_ gap: WidgetContent.Gap) -> (title: String, hint: String?) {
        switch gap {
        case .waiting: (t("Waiting for your Mac"), nil)
        case .balanceOnly: (balanceOnly, nil)
        case .allHidden: (allHiddenShort, t("Turn some on under Edit in the app"))
        case .hidden(let name):
            (name.map { t("%@ is hidden", $0) } ?? t("What you chose is hidden"), t("Turn it on under Edit in the app"))
        case .gone(let name):
            (name.map { t("%@ is no longer on your Mac", $0) } ?? t("What you chose is no longer on your Mac"), t("Touch and hold to choose again"))
        case .unread(let name, .signedOut): (t("%@ is signed out", name), t("Sign in again on your Mac"))
        case .unread(let name, _): (t("%@ could not be read", name), nil)
        }
    }
    public static func allAccounts(_ provider: String) -> String { t("All %@ accounts", providerShort(provider)) }
    public static var wholeService: String { t("Every account of a service") }
    public static var singleAccount: String { t("One account") }
    public static var ownMark: String { t("Mark on widgets") }
    public static var ownMarkNote: String { t("One or two characters. Widgets never show the address.") }

    /// Without the hour, which the time of the reading says as well.
    static func todayShort(_ figure: TodayFigure) -> String {
        if case .day(let day) = figure.label { date_(day) } else { t("Today") }
    }

    // MARK: Fixed labels

    public static var left: String { t("Left") }
    public static var now: String { t("Now") }
    public static var evenPace: String { t("Even pace") }
    public static var quotaTab: String { t("Quota") }
    public static var usageTab: String { t("Usage") }
    public static var devicesTab: String { t("Devices") }
    public static var statistics: String { t("Statistics") }
    public static var appearance: String { t("Appearance") }
    public static var themeAndAppearance: String { t("Theme and appearance") }
    public static var automatic: String { t("Automatic") }
    public static var light: String { t("Light") }
    public static var dark: String { t("Dark") }
    /// "Today's models", or "Models" when the figures are another day's.
    public static func models(_ figure: TodayFigure) -> String {
        if case .day = figure.label { t("Models") } else { t("Today's models") }
    }
    public static func devices(_ figure: TodayFigure) -> String {
        if case .day = figure.label { t("Devices") } else { t("Today's devices") }
    }
    public static var listPrice: String { t("at API list prices") }
    public static func average(_ amount: String) -> String { t("%@ a day", amount) }
    /// "192% of a usual day". Nil when it is not known, or beyond a sensible figure.
    public static func ofUsual(_ model: UsageModel) -> String? {
        model.ofUsual.flatMap { $0.isFinite && $0 < 100 ? t("%@ of a usual day", "\(percent(of: $0))%") : nil }
    }
    public static func averageAndListPrice(_ usd: Double) -> String {
        [average(Copy.usd(usd)), listPrice].joined(separator: t(", "))
    }
    public static var estimateNote: String { t("Estimated from the current pace") }
    /// Names the year when `last` is in another one.
    public static func since(_ day: DayKey, to last: DayKey) -> String {
        t("Since %@", formatted(day, template: day.year == last.year ? "MMMd" : "yMMMd"))
    }
    public static var activeDays: String { t("Active") }
    public static var activeAverage: String { t("Active day average") }
    public static var currentStreak: String { t("Current streak") }
    public static var longestStreak: String { t("Longest streak") }
    public static var isLongest: String { t("longest yet") }
    public static func days(_ count: Int) -> String { count == 1 ? t("1 day") : t("%lld days", count) }
    public static var highestDay: String { t("Highest day") }
    public static func byMonth(_ unit: UsageUnit) -> String { unit == .cost ? t("Cost by month") : t("Tokens by month") }
    /// "71% of today on all computers".
    public static func ofAllComputers(_ share: Double) -> String {
        t("%lld%% of the use on all computers", percent(of: share))
    }
    public static var iCloudSynced: String { t("Synced with iCloud") }
    public static var demoNotice: String { t("Sample data") }
    public static var endDemo: String { t("Stop showing sample data") }
    public static var showOnLockScreen: String { t("Show on the Lock Screen") }
    public static var lockScreenDetail: String { t("And in the Dynamic Island") }
    public static var remindReset: String { t("Tell me when it resets") }
    public static func remindDetail(_ date: Date, now: Date) -> String { t("Once, %@", moment(date, now: now)) }
    public static var remindRefused: String { t("Notifications are off for Syrtis") }
    public static var remindRefusedDetail: String { t("Turn them on in Settings to be told when a quota resets.") }
    public static var openSettings: String { t("Open Settings") }
    public static var cancel: String { t("Cancel") }
    public static var done: String { t("Done") }
    public static var comesFirst: String { t("Main quota on Home") }
    public static var mostPressing: String { t("Automatic, the first to run out") }
    public static var backToAutomatic: String { t("Use automatic") }
    public static var pinOnWatch: String { t("Keep first on the Watch") }
    public static var pinnedOnWatch: String { t("Only on this Watch") }
    public static var followsPhone: String { t("Now as on the iPhone") }
    public static var starHint: String { t("Tap a star to keep one quota there") }
    public static var quotasShown: String { t("Quotas shown") }
    public static var edit: String { t("Edit") }
    public static var quotasShownNote: String { t("Widgets follow this too, and what is hidden here is hidden there. New accounts appear by themselves.") }
    public static var allHidden: String { t("Every quota is hidden. Tap Edit to show one") }
    /// For a widget, which has no such button.
    public static var allHiddenShort: String { t("Every quota is hidden") }
    static var balanceOnly: String { t("No percentage quotas to show") }
    public static var show: String { t("Show") }
    public static var openDetails: String { t("Show details") }
    public static var homeTab: String { t("Home") }
    public static func unitName(_ unit: UsageUnit) -> String { unit == .cost ? t("Cost") : t("Tokens") }
    public static var previousMonth: String { t("Previous month") }
    public static var nextMonth: String { t("Next month") }
    public static var holdTip: String { t("Hold a chart and move") }
    public static var holdTipDetail: String { t("The figure follows your finger. On your quota, it looks ahead.") }
    /// "If you slow down by 12%", over the slider.
    public static func ifSlower(_ share: Double) -> String { t("If you slow down by %lld%%", percent(of: share)) }
    static var lasts: String { t("Lasts to the reset") }
    static func runsOut(_ date: Date?, now: Date) -> String {
        date.map { t("Runs out about %@", moment($0, now: now)) } ?? lasts
    }
    public static func atThisPaceRunsOut(_ date: Date, now: Date) -> String {
        t("At the present pace it runs out about %@", moment(date, now: now))
    }
    /// "Slow down by 13% to last to the reset".
    public static func slowDownToLast(_ share: Double) -> String {
        // Rounded up: a point too little would not last.
        t("Slow down by %lld%% to last to the reset", Int((share * 100).rounded(.up)))
    }
    private static func percent(of share: Double) -> Int { Int((share * 100).rounded()) }
    public static func explanation(_ term: TermText.Term) -> String {
        switch term {
        case .gap: t("The time between running out and the reset, when there is nothing left to use.")
        case .pace: t("Compares what you have used with using it evenly until the reset. Ahead of pace: faster than even, so it may run out early. In reserve: slower than even.")
        }
    }
    /// For a Live Activity past its last update. It says only what the phone
    /// knows: the computer may be on, and the reading may be minutes old.
    public static var noNewerReading: String { t("No newer reading") }
    /// A chart legend: "$50 a line".
    public static func perLine(_ amount: String) -> String { t("%@ a line", amount) }
    public static var tryDemo: String { t("Try it with sample data") }
    public static var deviceSource: String { t("Sync source, quota and usage") }
    public static func deviceVia(_ source: String) -> String { t("Usage, through %@", source) }
    public static func onlySource(_ source: String) -> String {
        t("Everything here was written by %@ to your own iCloud", source)
    }
    public static var setupTitle: String { t("AI quota and usage, away from your Mac") }
    public static var setupStepSync: String { t("Turn on \u{201C}Sync to iPhone\u{201D} on your Mac") }
    public static var setupStepSyncDetail: String { t("Syrtis \u{2192} Settings \u{2192} Devices. It is off by default.") }
    public static var setupStepAccount: String { t("Use the same Apple Account on both") }
    public static var setupStepAccountDetail: String { t("Your data appears by itself") }
    public static var setupPrivacy: String { t("Your data stays in your own iCloud. Syrtis has no server.") }
    public static var quotaAndUsage: String { t("Quota and usage") }
    public static var widgetThemeNote: String { t("Pick a widget's theme in the widget's own settings") }
    public static func themeName(_ id: ThemeID) -> String {
        switch id {
        case .contour: t("Contour")
        case .sky: t("Sky")
        case .tide: t("Tide")
        case .dial: t("Dial")
        case .hours: t("Hours")
        case .cards: t("Cards")
        }
    }
}
