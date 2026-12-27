import Foundation
import MobileCore
import Testing

struct QuotaChoiceTests {
    private let now = Date(timeIntervalSince1970: 1_798_183_200)
    private var snapshot: QuotaSnapshot { DemoData.snapshot(.crowded, now: now, zone: .gmt) }
    private func reading(_ card: String, _ kind: WindowKind) throws -> WindowReading {
        try #require(snapshot.readings(now: now).first { $0.cardID == card && $0.kind == kind })
    }

    @Test func aChosenQuotaComesFirstWhateverTheOthersDo() throws {
        let calm = try reading("c5", .weekly)
        let home = HomeModel(snapshot, now: now, focus: calm.id)
        #expect(home.hero?.id == calm.id && home.state == .plenty && home.accountLabel == "work@example.com")
        // The one that runs out early is still spoken of.
        #expect(home.othersSummary == .runOutEarly(1))
        #expect(HomeModel(snapshot, now: now).state == .runsOutEarly)
        #expect(HomeModel(snapshot, now: now, focus: "gone").state == .runsOutEarly)
    }

    @Test func hidingTakesAwayAWindowOrAWholeAccount() throws {
        var choice = QuotaChoice()
        let weekly = try reading("c1", .weekly)
        choice.toggle(weekly.id)
        choice.toggle("c3")
        let shown = snapshot.showing(choice)
        #expect(shown.cards.map(\.id) == ["c1", "c2", "c4", "c5", "c6", "c61", "c62", "c8", "c7"])
        #expect(shown.cards[0].windows.count == 2 && !shown.readings(now: now).contains { $0.id == weekly.id })
        choice.toggle("c3")
        choice.toggle(weekly.id)
        #expect(snapshot.showing(choice) == snapshot)
    }

    @Test func aBalanceIsShownWholeAndNeedsNoWindow() throws {
        let model = try #require(DetailModel(snapshot, cardID: "c8", now: now))
        #expect(model.credits == 4_000 && Copy.credits(1_234_567).contains("1,234,567"))
        var source = snapshot
        source.cards = [QuotaCard(id: "p", provider: "perplexity", readAt: now, windows: [], credits: 12)]
        #expect(source.showing(QuotaChoice()).cards.count == 1 && HomeModel(source, now: now).state == .balanceOnly)
    }

    @Test func anAccountWithEveryWindowHiddenIsGoneAndOneNeverReadStays() throws {
        var source = snapshot
        source.cards.append(QuotaCard(id: "out", provider: "kimi", readAt: now, windows: [], problem: .signedOut))
        let grok = try reading("c3", .weekly)
        let shown = source.showing(QuotaChoice(hidden: [grok.id]))
        #expect(!shown.cards.contains { $0.id == "c3" } && shown.cards.contains { $0.id == "out" })
    }

    @Test func onlyWhatTheReaderHidIsCalledHidden() throws {
        var source = snapshot
        source.cards = [
            snapshot.cards[0], QuotaCard(id: "balance", provider: "perplexity", readAt: now, windows: [], problem: nil),
        ]
        #expect(!source.isAllHidden(by: QuotaChoice()))
        #expect(source.isAllHidden(by: QuotaChoice(hidden: [source.cards[0].id])))
        source.cards.removeFirst()
        #expect(!source.isAllHidden(by: QuotaChoice(hidden: ["gone"])))
        #expect(source.isAllHidden(by: QuotaChoice(hidden: ["balance"])))
        // Of two balances one is left.
        source.cards = ["one", "two"].map { QuotaCard(id: $0, provider: "perplexity", readAt: now, windows: [], credits: 12) }
        #expect(!source.isAllHidden(by: QuotaChoice(hidden: ["one"])) && source.isAllHidden(by: QuotaChoice(hidden: ["one", "two"])))
        source.cards = []
        #expect(!source.isAllHidden(by: QuotaChoice()))
    }

    @Test func hidingTheLastQuotaHidesTheAccount() throws {
        var choice = QuotaChoice()
        let card = try #require(snapshot.cards.first { $0.id == "c2" })
        choice.toggle(try reading("c2", .session), of: card)
        #expect(!choice.hidden.contains("c2"))
        choice.toggle(try reading("c2", .weekly), of: card)
        #expect(choice.hidden == ["c2"])
        // It fails later, and that is no news to someone who hid it.
        var failed = snapshot
        failed.cards[1].windows = []
        failed.cards[1].problem = .signedOut
        #expect(!failed.showing(choice).cards.contains { $0.id == "c2" })
        choice.toggle("c2")
        #expect(choice == QuotaChoice())
    }

    @Test func hidingTheFirstOneGivesUpItsPlace() throws {
        let weekly = try reading("c1", .weekly)
        var one = QuotaChoice(focus: weekly.id)
        one.toggle("c2")
        #expect(one.focus == weekly.id)
        one.toggle(weekly.id)
        #expect(one.focus == nil)
        var all = QuotaChoice(focus: weekly.id)
        all.toggle("c1")
        #expect(all.focus == nil)
    }

    @Test func aStarShowsWhatWasHiddenAndComesOffAgain() throws {
        let grok = try reading("c3", .weekly)
        var choice = QuotaChoice(hidden: ["c3", grok.id, "c2"])
        choice.star(grok)
        #expect(choice == QuotaChoice(hidden: ["c2"], focus: grok.id))
        choice.star(grok)
        #expect(choice.focus == nil && choice.shows(grok))
    }

    @Test func aLongNameKeepsItsEnd() {
        let name = Copy.window(kind: .model, label: "Gemini Models · Weekly Limit Remaining")
        #expect(name.hasPrefix("Gemini \u{B7} ") && !name.contains("Limit") && name.count < 20)
        // The weekly and the five-hour one stay apart, and so do the two families.
        let other = Copy.window(kind: .model, label: "Claude and GPT models \u{B7} Five Hour Limit Remaining")
        #expect(other.hasPrefix("Claude/GPT \u{B7} ") && !other.contains("Limit"))
        #expect(other != Copy.window(kind: .model, label: "Claude and GPT models \u{B7} Weekly Limit Remaining"))
        #expect(Copy.window(kind: .model, label: "Fable") == "Fable")
    }

    @Test func itIsKept() throws {
        let name = "test.quotas.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let choice = QuotaChoice(hidden: ["c3"], focus: "c1")
        choice.save(defaults, source: "mac")
        #expect(QuotaChoice(defaults, source: "mac") == choice && QuotaChoice(defaults, source: "other") == QuotaChoice())
    }

    @Test func namesFallBackAndLeaveForWidgets() {
        func name(_ account: String?, _ folder: String?, _ number: Int?) -> String? {
            QuotaCard(id: "a", provider: "claude", account: account, folder: folder, accountNumber: number, readAt: now, windows: [])
                .accountName
        }
        #expect(name("a@b.co", ".work", 2) == "a@b.co" && name(nil, ".work", 2) == ".work")
        #expect(name(nil, nil, 2)?.hasSuffix(" 2") == true && name(nil, nil, nil) == nil)
        let bare = snapshot.withoutAccountNames
        #expect(bare.cards.allSatisfy { $0.account == nil && $0.folder == nil } && bare.cards[4].accountNumber == 2)
    }
}
