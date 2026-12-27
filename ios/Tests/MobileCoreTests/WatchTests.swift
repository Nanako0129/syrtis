import Foundation
import MobileWatch
import Testing

@testable import MobileCore

struct WatchTests {
    private let now = Date(timeIntervalSince1970: 1_798_183_200)
    private func hero(_ scenario: DemoScenario) throws -> WindowReading {
        try #require(HomeModel(DemoData.snapshot(scenario, now: now, zone: .gmt), now: now).actual)
    }

    @Test func theCrownMovesInRoundStepsAndTheButtonStopsWhereSomethingHappens() throws {
        // 154 minutes to the reset, runs out after 135.
        let early = try #require(WatchMoments(try hero(.runsOutEarly), now: now))
        #expect(abs(early.step * 154 - 5) < 0.001 && abs((early.runsOut ?? 0) - 135.0 / 154) < 0.001)
        #expect(early.next(after: nil) == early.runsOut && early.next(after: early.runsOut) == 1 && early.next(after: 1) == nil)
        #expect(early.next(after: 0.3) == early.runsOut)
        // In a month's window it may run out half an hour before the reset.
        var month = try hero(.runsOutEarly)
        month.resetsAt = now.addingTimeInterval(30 * 86_400)
        month.runsOutAt = now.addingTimeInterval(30 * 86_400 - 1800)
        month.durationSeconds = 31 * 86_400
        let long = try #require(WatchMoments(month, now: now))
        #expect(long.next(after: nil) == long.runsOut && long.next(after: long.runsOut) == 1 && long.next(after: 1) == nil)
        // It lasts: now and the reset are all there is.
        let calm = try #require(WatchMoments(try hero(.plenty), now: now))
        #expect(calm.runsOut == nil && calm.next(after: nil) == 1 && calm.next(after: 1) == nil)
        // An old reading gives nothing to go by.
        let (old, over) = (try hero(.stale), try hero(.reset))
        #expect(WatchMoments(old, now: now) == nil && WatchMoments(over, now: now) == nil)
    }

    @Test func everyStepIsShortEnoughForAnyWindow() throws {
        for minutes in [1.0, 7, 60, 300, 1440, 10_080, 43_200] {
            var reading = try hero(.plenty)
            reading.resetsAt = now.addingTimeInterval(minutes * 60)
            reading.durationSeconds = minutes * 120
            reading.remaining = 80
            reading.readAt = now
            let step = try #require(WatchMoments(reading, now: now)).step
            #expect(step > 0 && step <= 1 && (minutes < 60 || (20...61).contains((1 / step).rounded())), "\(minutes): \(1 / step)")
        }
    }

    @Test func settingsArriveWholeAndWithoutAnAddress() throws {
        let names = ["test.phone", "test.watch"].map { $0 + UUID().uuidString }
        let (phone, watch) = (try #require(UserDefaults(suiteName: names[0])), try #require(UserDefaults(suiteName: names[1])))
        defer { for name in names { UserDefaults().removePersistentDomain(forName: name) } }
        QuotaChoice(hidden: ["c3"], focus: "c1").save(phone, source: "mac")
        AccountMarks.save(["c1": "工"], phone, source: "mac")
        let sent = WatchSettings(theme: .tide, shown: "mac", computers: ["mac", "mac", "other"], erasedAt: now, phone)
        let got = try #require(WatchSettings(sent.message))
        #expect(got == sent)
        got.save(watch)
        #expect(QuotaChoice(watch, source: "mac") == QuotaChoice(hidden: ["c3"], focus: "c1"))
        #expect(AccountMarks.own(watch, source: "mac") == ["c1": "工"] && WatchSettings.theme(watch) == .tide)
        #expect(WatchSettings.held(watch) == got && WatchSettings.held(phone) == nil)
        // The first answer of iCloud clears what was there, not what was just sent.
        WidgetNames.forget(watch)
        #expect(AccountMarks.own(watch, source: "mac").isEmpty)
        WatchSettings.held(watch)?.save(watch)
        #expect(AccountMarks.own(watch, source: "mac") == ["c1": "工"])
        // Everything was deleted on the phone.
        WatchSettings(theme: .tide, shown: nil, choices: [:], marks: [:], erasedAt: now).save(watch)
        #expect(AccountMarks.own(watch, source: "mac").isEmpty)
        // What is shown again on the phone is shown again on the wrist.
        QuotaChoice().save(phone, source: "mac")
        WatchSettings(theme: .sky, shown: nil, computers: ["mac"], erasedAt: nil, phone).save(watch)
        #expect(QuotaChoice(watch, source: "mac") == QuotaChoice() && WatchSettings.theme(watch) == .sky)
    }

    @Test func theWatchFollowsToTheComputerThePhoneShows() {
        let (one, two) = (DemoData.snapshot(now: now), DemoData.snapshot(now: now))
        var other = two
        other.source.id = "other"
        let settings = WatchSettings(theme: .tide, shown: "other", choices: [:], marks: [:])
        func summary(_ macs: [QuotaSnapshot]) -> CacheSummary {
            CacheSummary(
                state: .showing,
                macs: macs.map { KnownMac(id: $0.source.id, name: $0.source.name, writtenAt: now) }, shown: one, problems: [], notices: [])
        }
        #expect(settings.missing(in: nil) == nil && settings.missing(in: summary([one])) == nil)
        #expect(settings.missing(in: summary([one, other])) == "other")
        var there = summary([one, other])
        there.shown = other
        #expect(settings.missing(in: there) == nil)
    }

    @Test func whatALaterVersionSendsIsLeftAlone() throws {
        var later = WatchSettings(theme: .dial, shown: nil, choices: [:], marks: [:])
        later.version = 2
        #expect(WatchSettings(later.message) == nil && WatchSettings([:]) == nil && WatchSettings(["settings": Data("x".utf8)]) == nil)
    }

    @Test func aFaceAsksBeforeItsReadingIsOld() {
        // The Mac writes at least every fifteen minutes.
        #expect(WidgetSource.watchRefresh + 15 * 60 < Freshness.widgetLimit)
        #expect(WidgetSource.reload([], now: now, every: WidgetSource.watchRefresh) == now.addingTimeInterval(1500))
        #expect(86_400 / WidgetSource.watchRefresh <= 60)
    }

    @Test func aQuestionIsToldFromSettings() {
        let settings = WatchSettings(theme: .sky, shown: "mac", choices: ["mac": QuotaChoice(focus: "a|w")], marks: [:])
        #expect(WatchSettings.isQuestion(WatchSettings.question) && WatchSettings(WatchSettings.question) == nil)
        #expect(!WatchSettings.isQuestion(settings.message) && WatchSettings(settings.message) == settings)
        // The phone has nothing yet: that must not wipe what the Watch holds.
        #expect(WatchSettings([:]) == nil)
    }

    @Test func theWatchsOwnPinGoesBeforeThePhones() throws {
        let name = "test.watchpin.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        let now = Date(timeIntervalSince1970: 1_798_183_200)
        let shown = DemoData.snapshot(now: now, zone: .gmt)
        func id(_ card: String, _ window: String) -> String { card + WindowReading.separator + window }
        func hero(_ scope: WidgetScope = .automatic) -> String? {
            WidgetSource(scope, shown: shown, defaults: defaults).pinnedOnWatch(defaults).content(at: now).home.hero?.id
        }
        WatchSettings(theme: .sky, shown: shown.source.id, choices: [shown.source.id: QuotaChoice(focus: id("c2", "weekly"))], marks: [:]).save(defaults)
        #expect(hero() == id("c2", "weekly"))
        WatchPin.set(id("c4", "monthly"), defaults)
        #expect(hero() == id("c4", "monthly"))
        // What a complication was set to stays.
        #expect(hero(.login("c3")) == id("c3", "weekly"))
        // New settings from the phone do not take it away, but hiding it there does.
        WatchSettings(theme: .sky, shown: shown.source.id, choices: [shown.source.id: QuotaChoice(hidden: ["c4"], focus: id("c2", "weekly"))], marks: [:]).save(defaults)
        #expect(hero() == id("c2", "weekly"))
        WatchPin.set(nil, defaults)
        #expect(hero() == id("c2", "weekly"))
        WatchPin.set("gone|window", defaults)
        #expect(hero() == id("c2", "weekly"))
    }

    @Test func thePhoneShowsTheLetterBesideTheAddress() throws {
        let now = Date(timeIntervalSince1970: 1_798_183_200)
        let everything = DemoData.snapshot(.crowded, now: now, zone: .gmt)
        let marks = AccountMarks(everything, own: ["c61": "\u{5BB6}"])
        // Hiding an account does not move the letters of the others.
        let shown = everything.showing(QuotaChoice(hidden: ["c1"]))
        let home = HomeModel(shown, now: now, focus: "c6" + WindowReading.separator + "a").lettered(marks)
        #expect(home.accountLabel == "A \u{B7} someone.long@example.com" && home.hero?.account == home.accountLabel)
        #expect(home.others.first { $0.cardID == "c61" }?.account == "\u{5BB6} \u{B7} another.person@example.com")
        #expect(DetailModel(shown, cardID: "c5", now: now)?.lettered(marks).accountLabel == "B \u{B7} work@example.com")
        // One without an address has the letter alone.
        var bare = shown
        for index in bare.cards.indices { (bare.cards[index].account, bare.cards[index].folder, bare.cards[index].plan, bare.cards[index].accountNumber) = (nil, nil, nil, nil) }
        #expect(HomeModel(bare, now: now).lettered(marks).others.first { $0.cardID == "c61" }?.account == "\u{5BB6}")
        // The only login of a service has no letter.
        #expect(home.others.first { $0.provider == "grok" }?.account == nil)
    }
}
