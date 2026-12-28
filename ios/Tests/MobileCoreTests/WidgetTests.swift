import Foundation
import Testing

@testable import MobileCore

struct WidgetTests {
    private let now = Date(timeIntervalSince1970: 1_798_183_200)
    private func minutes(_ count: Double) -> Date { now.addingTimeInterval(count * 60) }

    private func window(_ id: String, _ kind: WindowKind, _ left: Double, resets: Double = 200, out: Double? = nil) -> QuotaWindow {
        QuotaWindow(
            id: id, kind: kind, label: kind == .model ? "Fable" : nil, remaining: left, resetsAt: minutes(resets),
            durationSeconds: 18_000, pace: .init(deltaPercent: 0, runsOutAt: out.map(minutes)))
    }
    private func card(_ id: String, _ provider: String = "claude", _ number: Int? = nil, read: Double = -1, windows: [QuotaWindow]) -> QuotaCard {
        QuotaCard(
            id: id, provider: provider, account: id + "@example.com", folder: ".x", accountNumber: number, readAt: minutes(read),
            windows: windows)
    }
    private func snapshot(_ cards: [QuotaCard], source: String = "mac") -> QuotaSnapshot {
        var value = DemoData.snapshot(now: now, zone: .gmt)
        value.cards = cards
        value.source.id = source
        return value
    }
    /// Three logins of one service and one of another.
    private var several: QuotaSnapshot {
        snapshot([
            card("a", windows: [window("s", .session, 48, resets: 154, out: 135), window("w", .weekly, 93), window("f", .model, 4)]),
            card("c", "claude", 3, windows: [window("s", .session, 9, resets: 70, out: 25)]),
            card("b", "claude", 2, windows: [window("s", .session, 77), window("w", .weekly, 55)]),
            card("d", "codex", windows: [window("s", .session, 81)]),
        ])
    }
    private func id(_ card: String, _ window: String) -> String { card + WindowReading.separator + window }
    private func withDefaults(_ body: (UserDefaults) throws -> Void) throws {
        let name = "test.widgets.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        try body(defaults)
    }

    // MARK: Marks

    @Test func lettersFollowTheLoginsNumber() {
        let marks = AccountMarks(several)
        #expect(marks["a"] == "A" && marks["b"] == "B" && marks["c"] == "C")
        // The only login of its service needs none.
        #expect(marks["d"] == nil)
        // One login left behind keeps its letter, and numbers have gaps.
        let gap = AccountMarks(snapshot([card("a", windows: []), card("c", "claude", 3, windows: [])]))
        #expect(gap["a"] == "A" && gap["c"] == "C")
        // Two that call themselves the first still differ.
        let twice = AccountMarks(snapshot([card("x", windows: []), card("y", windows: []), card("b", "claude", 2, windows: [])]))
        #expect(Set([twice["x"], twice["y"], twice["b"]]).count == 3)
        #expect(AccountMarks.letter(26) == "Z" && AccountMarks.letter(27) == "27")
        // A high number stays when another login goes.
        let high = [card("a", windows: []), card("g", "claude", 67, windows: []), card("h", "claude", 68, windows: [])]
        #expect(AccountMarks(snapshot(high))["g"] == "67" && AccountMarks(snapshot(Array(high.prefix(2))))["g"] == "67")
    }

    @Test func theReadersOwnMarkIsShortAndNoAddress() throws {
        #expect(AccountMarks.clean(" 工作用 ") == "工作" && AccountMarks.clean("me@example.com") == "me")
        #expect(AccountMarks.clean(" @ ") == nil && AccountMarks.clean("👩‍💻👩‍💻👩‍💻")?.count == 2)
        try withDefaults { defaults in
            AccountMarks.save(["a": "工", "b": " ", "d": "X"], defaults, source: "mac")
            let marks = AccountMarks(several, own: AccountMarks.own(defaults, source: "mac"))
            #expect(marks["a"] == "工" && marks["b"] == "B" && marks["d"] == "X")
            #expect(AccountMarks.own(defaults, source: "other").isEmpty)
            WidgetNames.forget(defaults)
            #expect(AccountMarks.own(defaults, source: "mac").isEmpty)
        }
    }

    // MARK: Content

    @Test func automaticIsWhatTheAppShowsThenWhatIsInTrouble() {
        let content = WidgetSource(.automatic, shown: several).content(at: now)
        #expect(content.home.hero?.id == HomeModel(several, now: now).hero?.id)
        #expect(content.readings.map(\.id).prefix(3) == [id("c", "s"), id("a", "s"), id("a", "f")])
        #expect(content.readings.count == 7 && content.gap == nil)
        #expect(content.readings.map { Copy.who($0) }.prefix(2) == ["Claude C", "Claude A"])
    }

    @Test func aLoginShowsItsOwnQuotasAndNoOthers() {
        let content = WidgetSource(.login("b"), shown: several).content(at: now)
        #expect(content.readings.map(\.id) == [id("b", "s"), id("b", "w")])
        // Its letter comes from all the logins, not from the one that is left.
        #expect(content.readings.allSatisfy { $0.mark == "B" && $0.account == nil })
        #expect(content.home.hero?.id == id("b", "s"))
    }

    @Test func allLoginsKeepTheirPlacesAndAreJudgedByWhatStopsThem() {
        let content = WidgetSource(.logins(provider: "claude"), shown: several).content(at: now)
        #expect(content.logins.map(\.mark) == ["A", "B", "C"])
        // A model that is nearly used up does not stop the login; a week does.
        #expect(content.logins.map(\.lead.windowID) == ["s", "w", "s"])
        #expect(content.columns.count == 3 && content.logins[2].windows.map { $0?.windowID } == ["s", nil, nil])
        #expect(content.trouble?.id == id("c", "s"))
    }

    @Test func chosenQuotasKeepTheirOrderAndNothingTakesTheirPlace() {
        let ids = [id("d", "s"), id("b", "w"), id("a", "s"), id("zz", "s")]
        let content = WidgetSource(.picked(ids), shown: several).content(at: now)
        #expect(content.readings.map(\.id) == Array(ids.prefix(3)) && content.missing == 1)
        #expect(content.home.hero?.id == ids[0] && content.home.others.count == 2)
        #expect(content.trouble?.id == ids[2])
    }

    @Test func hiddenInTheAppIsHiddenHereAndSaysSo() throws {
        try withDefaults { defaults in
            QuotaChoice(hidden: ["b", id("d", "s")]).save(defaults, source: "mac")
            func content(_ scope: WidgetScope) -> WidgetContent {
                WidgetSource(scope, shown: several, defaults: defaults).content(at: now)
            }
            #expect(content(.login("b")).gap == .hidden(name: "Claude B"))
            #expect(content(.picked([id("d", "s")])).gap == .hidden(name: nil))
            #expect(content(.picked([id("d", "s"), id("a", "s")])).readings.map(\.id) == [id("a", "s")])
            #expect(content(.picked([id("d", "s"), id("a", "s")])).missing == 0)
            #expect(content(.logins(provider: "claude")).logins.map(\.mark) == ["A", "C"])
            #expect(!content(.automatic).readings.contains { $0.cardID == "b" })
        }
    }

    @Test func aWidgetSaysWhyItIsEmpty() throws {
        try withDefaults { defaults in
            WidgetSource(.automatic, shown: several).remember(defaults)
            func gap(_ scope: WidgetScope, _ shown: QuotaSnapshot) -> WidgetContent.Gap? {
                WidgetSource(scope, shown: shown, defaults: defaults).content(at: now).gap
            }
            var without = several
            without.cards.removeAll { $0.id == "b" }
            #expect(gap(.login("b"), without) == .gone(name: "Claude B"))
            #expect(gap(.picked([id("b", "s")]), without) == .gone(name: "Claude B"))
            #expect(gap(.logins(provider: "codex"), snapshot([card("a", windows: [window("s", .session, 1)])])) == .gone(name: "Codex"))
            // No account at all, and usage: that computer has answered.
            #expect(gap(.automatic, snapshot([])) == .balanceOnly && gap(.automatic, .waiting(now: now)) == .waiting)
            var out = several
            out.cards[2].windows = []
            out.cards[2].problem = .signedOut
            #expect(gap(.login("b"), out) == .unread(name: "Claude B", .signedOut))
            // Everything hidden is not waiting, though one account has nothing to hide.
            QuotaChoice(hidden: ["a", "c", "d"]).save(defaults, source: "mac")
            #expect(gap(.automatic, out) == .allHidden)
            // Nor is a balance something that was hidden.
            var balance = card("p", windows: [])
            balance.credits = 12
            #expect(gap(.automatic, snapshot([balance])) == .balanceOnly && gap(.login("p"), snapshot([balance])) == .balanceOnly)
            #expect(gap(.logins(provider: balance.provider), snapshot([balance])) == .balanceOnly)
            #expect(gap(.automatic, snapshot([card("p", windows: [])])) == .waiting)
        }
    }

    @Test func whatIsUsedUpStopsALoginWhateverElseItHas() {
        var used = several
        used.cards[0].windows[0].remaining = 0
        used.cards[0].windows[0].pace?.runsOutAt = now
        used.cards[0].windows[1].pace?.runsOutAt = minutes(150)
        #expect(WidgetSource(.logins(provider: "claude"), shown: used).content(at: now).logins[0].lead.windowID == "s")
        // Both used up: the one that comes back last.
        used.cards[0].windows[1].remaining = 0
        used.cards[0].windows[1].resetsAt = minutes(5000)
        #expect(WidgetSource(.logins(provider: "claude"), shown: used).content(at: now).logins[0].lead.windowID == "w")
    }

    @Test func whatCouldNotBeReadIsNeitherGoneNorHidden() {
        var out = several
        for index in [0, 1, 2] { (out.cards[index].windows, out.cards[index].problem) = ([], .signedOut) }
        func content(_ scope: WidgetScope) -> WidgetContent { WidgetSource(scope, shown: out).content(at: now) }
        #expect(content(.picked([id("b", "s")])).gap == .unread(name: "Claude B", .signedOut))
        #expect(content(.logins(provider: "claude")).gap == .unread(name: "Claude", .signedOut))
        let mixed = content(.picked([id("b", "s"), id("d", "s")]))
        #expect(mixed.readings.map(\.id) == [id("d", "s")] && mixed.missing == 0)
        // One login of three: the others are drawn and it is named.
        var one = several
        (one.cards[2].windows, one.cards[2].problem) = ([], .other)
        let rest = WidgetSource(.logins(provider: "claude"), shown: one).content(at: now)
        #expect(rest.logins.map(\.mark) == ["A", "C"] && rest.unread == ["Claude B"])
        #expect(content(.automatic).gap == nil)
    }

    @Test func quotasOfTwoMacsStandSideBySide() throws {
        try withDefaults { defaults in
            let other = snapshot([card("z", "grok", windows: [window("w", .weekly, 64), window("m", .monthly, 5)])], source: "other")
            AccountMarks.save(["z": "工"], defaults, source: "other")
            QuotaChoice(hidden: [id("z", "m")]).save(defaults, source: "other")
            let source = WidgetSource(.picked([id("a", "s"), id("z", "w"), id("z", "m")]), shown: several, snapshots: [several, other], defaults: defaults)
            let content = source.content(at: now)
            #expect(content.readings.map(\.id) == [id("a", "s"), id("z", "w")] && content.missing == 0)
            #expect(content.readings.map(\.mark) == ["A", "工"])
        }
    }

    @Test func anAccountOfAnotherMacIsFound() {
        let other = snapshot([card("z", "grok", windows: [window("w", .weekly, 64)])], source: "other")
        let source = WidgetSource(.login("z"), shown: several, snapshots: [several, other])
        #expect(source.everything.source.id == "other" && source.content(at: now).gap == nil)
        #expect(WidgetSource(.automatic, shown: several, snapshots: [several, other]).everything.source.id == "mac")
    }

    @Test func noWidgetCarriesAnAddress() {
        for scope in [WidgetScope.automatic, .login("a"), .logins(provider: "claude"), .picked([id("a", "s")])] {
            let text = String(describing: WidgetSource(scope, shown: several).content(at: now))
            #expect(!text.contains("example.com") && !text.contains(".x"))
        }
    }

    @Test func aWidgetsReadingAgesLater() {
        let old = snapshot([card("a", read: -40, windows: [window("s", .session, 48)])])
        #expect(HomeModel(old, now: now).state == .stale)
        let source = WidgetSource(.login("a"), shown: old)
        #expect(source.content(at: now).readings[0].isStale == false && source.content(at: minutes(6)).readings[0].isStale)
        #expect(source.dates(from: now).contains(minutes(5).addingTimeInterval(1)))
        // Only the accounts it draws.
        #expect(WidgetSource(.login("d"), shown: several).dates(from: now).count < several.transitionDates(after: now).count)
    }

    // MARK: Choosing and opening

    @Test func whatCanBeChosenIsWhatWouldBeShown() throws {
        try withDefaults { defaults in
            QuotaChoice(hidden: ["c", id("b", "w")]).save(defaults, source: "mac")
            AccountMarks.save(["b": "工"], defaults, source: "mac")
            let other = snapshot([card("z", "grok", windows: [window("w", .weekly, 64)])], source: "other")
            let options = WidgetOptions([several, other], defaults: defaults)
            #expect(options.computers.map { $0.accounts.map(\.id) } == [["a", "b", "d"], ["z"]])
            #expect(options.account("b")?.name == "Claude 工" && options.account("b")?.detail == "b@example.com")
            #expect(options.account("b")?.quotas.map(\.id) == [id("b", "s")] && options.quota(id("z", "w"))?.provider == "grok")
            #expect(options.shared == ["claude"])
            // What is stored on disk for a widget holds no address either.
            WidgetSource(.automatic, shown: several, defaults: defaults).remember(defaults)
            #expect(WidgetOptions([], defaults: defaults).formerName(id("b", "s")) == "Claude 工")
        }
    }

    @Test func aLinkLeadsBackToItsReading() throws {
        let reading = try #require(several.readings(now: now).first)
        let link = AppLink.quota(reading)
        #expect(AppLink(link.url) == link && link.readingID == reading.id && AppLink.reading(reading.id) == link)
        #expect(AppLink(AppLink.usage.url) == .usage)
        // Ids are opaque, so any sign may be in one.
        let odd = AppLink.quota(cardID: "a&b=c d/?#+%", windowID: "é·")
        #expect(AppLink(odd.url) == odd)
        for bad in ["https://quota?card=a&window=b", "syrtis://quota?card=a", "syrtis://other", "syrtis:"] {
            #expect(AppLink(URL(string: bad)!) == nil, "\(bad)")
        }
    }

    // MARK: Told when it resets

    @Test func aReminderFollowsTheQuotaAndEndsWhenItIsBack() throws {
        let marks = AccountMarks(several)
        let choice = QuotaChoice()
        let weekly = try #require(several.named(choice, marks, now: now).first { $0.id == id("b", "w") })
        let asked = try #require(ResetReminder(weekly, now: now))
        #expect(asked.at == minutes(200) && asked.name.hasPrefix("Claude B ") && !asked.name.contains("@"))
        func kept(_ snapshot: QuotaSnapshot, _ choice: QuotaChoice = .init(), at: Date? = nil) -> [ResetReminder] {
            ResetReminder.kept([asked], in: snapshot, choice, marks, now: at ?? now)
        }
        // Not the name: another test may change the language of `Copy` meanwhile.
        func isAsAsked(_ all: [ResetReminder]) -> Bool { all.map(\.id) == [asked.id] && all.map(\.at) == [asked.at] }
        #expect(isAsAsked(kept(several)) && kept(several).first?.name.hasPrefix("Claude B ") == true)
        var moved = several
        moved.cards[2].windows[1].resetsAt = minutes(260)
        #expect(kept(moved).first?.at == minutes(260))
        // Given back early.
        moved.cards[2].windows[1].remaining = 100
        #expect(kept(moved).isEmpty)
        // Hidden, gone or over; but not when it only could not be read.
        #expect(kept(several, QuotaChoice(hidden: ["b"])).isEmpty)
        var out = several
        out.cards[2].windows = []
        #expect(isAsAsked(kept(out)))
        // Hidden while it could not be read, as an account or by itself.
        #expect(kept(out, QuotaChoice(hidden: ["b"])).isEmpty && kept(out, QuotaChoice(hidden: [asked.id])).isEmpty)
        out.cards.remove(at: 2)
        #expect(kept(out).isEmpty && kept(several, at: minutes(201)).isEmpty)
    }

    // MARK: Answering

    @Test func aWatchWidgetThatWasEndedAnswersAtOnceTheNextTime() throws {
        try withDefaults { defaults in
            func mayWait(_ build: String = "1", _ kind: String = "watch.quota") -> Bool {
                WidgetPatience.mayWait(kind, build: build, holds: true, defaults)
            }
            func answered(_ build: String = "1") { WidgetPatience.answered("watch.quota", build: build, defaults) }
            // The first answer of a build.
            #expect(!mayWait())
            answered()
            #expect(mayWait())
            answered()
            #expect(mayWait() && !mayWait("1", "watch.usage"))
            // Ended while it waited: nobody said `answered`.
            #expect(!mayWait())
            answered()
            #expect(mayWait())
            answered()
            // An update.
            #expect(!mayWait("2"))
            answered("2")
            #expect(mayWait("2"))
        }
        #expect(!WidgetPatience.mayWait("watch.quota", build: "1", holds: true, nil))
    }

    /// Just installed, and the app never opened: only iCloud has something.
    @Test func aWatchWidgetWithNothingAsksFirstButNotTwiceInVain() throws {
        try withDefaults { defaults in
            func mayWait(_ holds: Bool = false, _ build: String = "1") -> Bool {
                WidgetPatience.mayWait("watch.quota", build: build, holds: holds, defaults)
            }
            #expect(mayWait())
            // Ended while it waited, and then it says that it has nothing.
            #expect(!mayWait())
            WidgetPatience.answered("watch.quota", build: "1", defaults)
            #expect(mayWait())
            // An update in between: that build has not tried yet.
            #expect(mayWait(false, "2"))
            // The app was opened meanwhile.
            #expect(!mayWait(true, "2"))
        }
    }

    // MARK: Redrawing

    @Test func aWriteThatSaysNothingNewIsNotWorthADrawing() {
        let first = WidgetDrawing(several, at: now)
        func isDue(_ edit: (inout QuotaSnapshot) -> Void, after wait: Double, isFree: Bool = false) -> Bool {
            var new = several
            edit(&new)
            return first.isOutdated(by: WidgetDrawing(new, at: minutes(wait)), isFree: isFree)
        }
        let readAgain: (inout QuotaSnapshot) -> Void = { new in
            new.generatedAt = minutes(15)
            for index in new.cards.indices { new.cards[index].readAt = minutes(15) }
        }
        #expect(!isDue(readAgain, after: 15) && isDue(readAgain, after: 30))
        #expect(isDue(readAgain, after: 1, isFree: true))
        // Another figure waits a while; something that will not last does not.
        #expect(!isDue({ $0.cards[2].windows[0].remaining = 70 }, after: 15))
        #expect(isDue({ $0.cards[2].windows[0].remaining = 70 }, after: 20))
        #expect(isDue({ $0.cards[2].windows[0].remaining = 10 }, after: 5))
        #expect(isDue({ $0.cards[2].windows[0].pace?.runsOutAt = minutes(100) }, after: 5))
        #expect(!isDue({ $0.cards[2].windows[0].remaining = 10 }, after: 4))
        #expect(isDue({ $0.cards.removeLast() }, after: 5) && isDue({ $0.cards[0].problem = .signedOut }, after: 5))
        // Gone, or not read, too soon to draw. This once ended the app.
        #expect(!isDue({ $0.cards.removeLast() }, after: 4) && !isDue({ $0.cards[0].windows = [] }, after: 4))
        // The phone's clock was set back.
        #expect(isDue({ _ in }, after: -60))
        // A widget may show an account of a computer that is not on screen.
        func other(_ left: Double) -> QuotaSnapshot { snapshot([card("z", windows: [window("s", .session, left)])], source: "other") }
        let both = WidgetDrawing(several, others: [several, other(60)], at: now)
        #expect(both.isOutdated(by: WidgetDrawing(several, others: [several, other(5)], at: minutes(5)), isFree: false))
        #expect(!both.isOutdated(by: WidgetDrawing(several, others: [several, other(60)], at: minutes(5)), isFree: false))
        // A dollar more here and one less there is a change.
        var (here, there) = (several, other(60))
        here.usage.usd += 1
        there.usage.usd -= 1
        #expect(both.isOutdated(by: WidgetDrawing(here, others: [here, there], at: minutes(20)), isFree: false))
        #expect(!both.isOutdated(by: WidgetDrawing(several, others: [several, other(60)], at: minutes(20)), isFree: false))
    }

    @Test func aDayOfWritesStaysWithinWhatTheSystemAllows() {
        // Eight hours of work, written every five minutes with other figures,
        // then a quiet Mac that writes every fifteen.
        var drawn = WidgetDrawing(several, at: now)
        var count = 0
        var oldest = 0.0
        for step in 1...(24 * 12) where step <= 96 || step.isMultiple(of: 3) {
            var new = several
            if step <= 96 { new.cards[2].windows[0].remaining = 77 - Double(step) * 0.6 }
            let next = WidgetDrawing(new, at: minutes(Double(step) * 5))
            oldest = max(oldest, next.at.timeIntervalSince(drawn.at))
            if drawn.isOutdated(by: next, isFree: false) {
                count += 1
                drawn = next
            }
        }
        #expect(count <= 60, "\(count)")
        #expect(oldest < Freshness.widgetLimit)
    }

    @Test func whatWasJustFetchedIsNotFetchedAgain() {
        func summary(_ state: CacheSummary.State, _ checked: Date?) -> CacheSummary {
            CacheSummary(state: state, macs: [], shown: nil, problems: [], notices: [], checkedAt: checked)
        }
        #expect(summary(.showing, minutes(-4)).isRecent(now) && !summary(.showing, minutes(-5)).isRecent(now))
        #expect(!summary(.failed, minutes(-1)).isRecent(now) && !summary(.showing, nil).isRecent(now))
        #expect(!summary(.showing, minutes(3)).isRecent(now))
    }

    // MARK: Side by side

    @Test func oneOfEveryServiceIsItsWorst() {
        var value = several
        value.cards.append(card("e", "codex", 2, windows: [window("s", .session, 34), window("w", .weekly, 61)]))
        let content = WidgetSource(.automatic, shown: value).content(at: now)
        let picked = content.onePerService
        #expect(Array(picked.prefix(2)).map(\.id) == [content.home.hero!.id, id("e", "s")])
        #expect(Set(picked.map(\.id)) == Set(content.readings.map(\.id)) && picked.count == content.readings.count)
        // Whichever theme draws it takes the first ones it finds.
        #expect(content.homePerService.others.first?.id == id("e", "s"))
        #expect(content.homePerService.others.count == content.home.others.count)
        // The main quota's own service is no exception: its week is nearly gone.
        func bare(_ id: String, _ kind: WindowKind, _ left: Double) -> QuotaWindow {
            var window = window(id, kind, left)
            window.pace = nil
            return window
        }
        let crowded = snapshot([
            card("a", windows: [bare("s", .session, 60), bare("w", .weekly, 20)]), card("d", "codex", windows: [bare("s", .session, 70)]),
            card("e", "cursor", windows: [bare("s", .session, 80)]), card("f", "gemini", windows: [bare("s", .session, 90)]),
        ])
        let order = WidgetSource(.automatic, shown: crowded).content(at: now).onePerService.map(\.id)
        #expect(order == [id("a", "s"), id("a", "w"), id("d", "s"), id("e", "s"), id("f", "s")])
        // With nothing else in trouble the next one is the emptiest, not the next in the list.
        let calm = snapshot([
            card("a", windows: [window("s", .session, 48, resets: 154, out: 135), window("w", .weekly, 93)]),
            card("d", "codex", windows: [window("s", .session, 81), window("w", .weekly, 60)]),
        ])
        #expect(WidgetSource(.automatic, shown: calm).content(at: now).next?.id == id("d", "w"))
    }

    @Test func onePlaceForAllLoginsShowsTheOneInTrouble() {
        let content = WidgetSource(.logins(provider: "claude"), shown: several).content(at: now)
        #expect(content.home.hero?.id == content.pressing?.id && content.pressing?.id == id("c", "s"))
    }

    @Test func thePictureHasEveryQuotaAtItsHeight() throws {
        let box = CGSize(width: 338, height: 158)
        let content = WidgetSource(.login("a"), shown: several).content(at: now)
        let band = try #require(ScenePlan(content, .medium, box)?.bands(box).first)
        #expect(band.spots.count == 3)
        for spot in band.spots {
            let y = try #require(band.height(spot.reading))
            #expect(abs((band.floor - y) / (band.floor - band.crest) - spot.reading.remaining! / 100) < 0.0001)
            #expect((0...box.width).contains(spot.x))
        }
        // The rows of a table follow each other without a hole.
        let large = CGSize(width: 338, height: 354)
        let table = try #require(ScenePlan(WidgetSource(.logins(provider: "claude"), shown: several).content(at: now), .large, large)).bands(large)
        #expect(table.count == 3 && table[0].top == 0 && table[2].bottom == large.height)
        #expect(zip(table, table.dropFirst()).allSatisfy { abs($0.bottom - $1.top) < 0.001 && $0.crest < $0.floor && $0.floor < $0.bottom })
        // Four fit, and the one in trouble is among them.
        #expect(ScenePlan(WidgetSource(.automatic, shown: several).content(at: now), .medium, box).map { $0.bands(box)[0].spots.count } == 4)
        #expect(ScenePlan(WidgetSource(.login("gone"), shown: several).content(at: now), .medium, box) == nil)
    }

    // MARK: Usage

    private func usage(_ earlier: [Double], today: Double) -> QuotaSnapshot {
        var value = several
        let day = DayKey(value.usage.day)!
        value.usage.days = earlier.enumerated().map { .init(day: day.adding(days: $0 - earlier.count).text, usd: $1, tokens: Int64($1 * 1000)) }
            + [.init(day: day.text, usd: today, tokens: Int64(today * 1000))]
        value.usage.usd = today
        value.usage.tokens = Int64(today * 1000)
        return value
    }

    @Test func aUsualDayIsTheMiddleOneOfThoseWithAnyUse() {
        // A weekend off and one wild day move nothing.
        let model = UsageModel(usage([10, 0, 0, 10, 10, 10, 20, 20, 900], today: 5), now: now, unit: .cost)
        #expect(model.usual == 10 && model.ofUsual == 0.5)
        #expect(UsageModel(usage([10, 0, 0, 10, 10, 10, 20, 20, 900], today: 5), now: now, unit: .tokens).ofUsual == 0.5)
        // Too few days to call anything usual.
        #expect(UsageModel(usage([10, 0, 0, 10, 10, 10, 20, 20], today: 5), now: now).usual == nil)
        // Older than four weeks counts no more.
        #expect(UsageModel(usage(Array(repeating: 500, count: 10) + Array(repeating: 10, count: 28), today: 5), now: now).usual == 10)
    }

    @Test func aTapCountsInTheOtherUnitUntilTheNext() throws {
        try withDefaults { defaults in
            func shown(_ unit: UsageUnit, _ kind: String = "usage") -> UsageUnit { UnitSwap.shown(unit, kind: kind, defaults) }
            #expect(shown(.tokens) == .tokens)
            UnitSwap.swap(.tokens, kind: "usage", defaults)
            #expect(shown(.tokens) == .cost && shown(.tokens, "overview") == .tokens)
            // Set to the other one since: that is what the reader wants now.
            #expect(shown(.cost) == .cost)
            UnitSwap.swap(.tokens, kind: "usage", defaults)
            #expect(shown(.tokens) == .tokens)
        }
    }
}
