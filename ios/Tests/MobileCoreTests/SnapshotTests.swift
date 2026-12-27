import CoreGraphics
import Foundation
import Testing

@testable import MobileCore

private let taipei = TimeZone(identifier: "Asia/Taipei")!
private let now = Date(timeIntervalSince1970: 1_798_183_200)  // 2026-12-25 15:20 Taipei

private func minutes(_ value: Double) -> Date { now.addingTimeInterval(value * 60) }

private func window(
    _ id: String = "s", _ kind: WindowKind = .session, left: Double, resets: Date? = minutes(150),
    runsOut: Date? = nil, pace: Bool = true
) -> QuotaWindow {
    QuotaWindow(
        id: id, kind: kind, remaining: left, resetsAt: resets, durationSeconds: 18_000,
        pace: pace ? .init(deltaPercent: 0, runsOutAt: runsOut) : nil)
}

private func snapshot(_ cards: [(readAt: Date, windows: [QuotaWindow])], usageReadAt: Date = now)
    -> QuotaSnapshot
{
    var value = DemoData.snapshot(now: now, zone: taipei)
    value.cards = cards.enumerated().map {
        QuotaCard(id: "c\($0.offset)", provider: "claude", readAt: $0.element.readAt, windows: $0.element.windows)
    }
    value.usage.readAt = usageReadAt
    return value
}

private func home(_ cards: [(readAt: Date, windows: [QuotaWindow])], at moment: Date = now) -> HomeModel {
    HomeModel(snapshot(cards), now: moment)
}

@Suite struct Contract {
    @Test(arguments: DemoScenario.allCases) func roundTrip(_ scenario: DemoScenario) throws {
        let value = DemoData.snapshot(scenario, now: now, zone: taipei)
        #expect(try QuotaSnapshot.decode(value.encoded()) == value)
    }

    @Test func datesAreMillisecondIntegers() throws {
        let json = String(decoding: try DemoData.snapshot(now: now, zone: taipei).encoded(), as: UTF8.self)
        #expect(json.contains("\"generatedAt\":1798183140000"))
    }

    /// Edits the JSON the way another computer might have written it.
    private func edited(_ change: (inout [String: Any]) -> Void) throws -> Data {
        let data = try DemoData.snapshot(now: now, zone: taipei).encoded()
        var object = try #require(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        change(&object)
        return try JSONSerialization.data(withJSONObject: object)
    }

    @Test func figuresThatWouldOverflowAreRefused() {
        func rejects(_ change: (inout QuotaSnapshot) -> Void) {
            var value = DemoData.snapshot(now: now, zone: taipei)
            change(&value)
            #expect(throws: SnapshotError.malformed) { try value.encoded() }
        }
        rejects { $0.cards[0].windows[0].pace?.deltaPercent = 1e300 }
        rejects { $0.usage.days[0].usd = 1e308 }
        rejects { $0.cards[0].windows[0].resetsAt = Date(timeIntervalSince1970: 1e13) }
        rejects { $0.cards[0].windows[0].durationSeconds = 1e18 }
    }

    @Test func unknownFieldsAndValuesStillDecode() throws {
        let data = try edited { root in
            root["future"] = ["a": 1]
            var cards = root["cards"] as! [[String: Any]]
            cards[0]["provider"] = "brand-new"
            cards[0]["problem"] = "solar-flare"
            var windows = cards[0]["windows"] as! [[String: Any]]
            windows[0]["kind"] = "fortnightly"
            cards[0]["windows"] = windows
            root["cards"] = cards
        }
        let value = try QuotaSnapshot.decode(data)
        #expect(value.cards[0].provider == "brand-new")
        #expect(value.cards[0].problem == .other)
        #expect(value.cards[0].windows[0].kind == .other)
    }

    @Test func aNewerSchemaIsNamedEvenWhenItsBodyIsUnreadable() throws {
        #expect(throws: SnapshotError.newerSchema(2)) {
            try QuotaSnapshot.decode(Data(#"{"schema":2,"cards":"moved"}"#.utf8))
        }
    }

    @Test func aBadNumberOrDuplicateRejectsTheWholeSnapshot() throws {
        func rejects(_ change: (inout QuotaSnapshot) -> Void, _ comment: Comment) {
            var value = DemoData.snapshot(now: now, zone: taipei)
            change(&value)
            #expect(throws: SnapshotError.malformed, comment) { try value.encoded() }
        }
        rejects({ $0.cards[0].windows[0].remaining = 100.1 }, "over 100")
        rejects({ $0.cards[0].windows[0].remaining = -0.1 }, "below 0")
        rejects({ $0.cards[0].windows[0].remaining = .nan }, "not a number")
        rejects({ $0.cards[0].windows[0].durationSeconds = 0 }, "empty window")
        rejects({ $0.cards[1].id = $0.cards[0].id }, "two cards, one id")
        rejects({ $0.cards[0].windows[1].id = $0.cards[0].windows[0].id }, "two windows, one id")
        rejects({ $0.usage.timeZone = "Mars/Syrtis" }, "unknown zone")
        rejects({ $0.usage.usd = .infinity }, "infinite cost")
        rejects({ $0.usage.days.swapAt(0, 1) }, "days out of order")
        rejects({ $0.usage.days[0].day = "2026-02-30" }, "no such day")
        rejects({ $0.usage.day = "2026-12-24" }, "day is not the last of days")
        #expect(throws: SnapshotError.malformed) {
            try QuotaSnapshot.decode(edited { root in
                var cards = root["cards"] as! [[String: Any]]
                var windows = cards[0]["windows"] as! [[String: Any]]
                windows[0]["remaining"] = 250
                cards[0]["windows"] = windows
                root["cards"] = cards
            })
        }
    }
}

@Suite struct HomeState {
    @Test func aReadingGoesStaleAfterThirtyMinutesNotAtThirty() {
        let card = [window(left: 80, runsOut: minutes(100))]
        #expect(home([(minutes(-30), card)]).state == .runsOutEarly)
        let old = home([(minutes(-30).addingTimeInterval(-1), card)])
        #expect(old.state == .stale)
        #expect(old.hero?.remaining == 80)
        #expect(old.hero?.runsOutAt == nil)
        #expect(old.hero?.paceDelta == nil)
    }

    @Test func aClockFiveMinutesAheadIsToleratedAndMoreIsNot() {
        #expect(home([(minutes(5), [window(left: 80)])]).state == .plenty)
        #expect(home([(minutes(5).addingTimeInterval(1), [window(left: 80)])]).state == .stale)
    }

    @Test func theSameWindowStaysTheMainOneAsItsPredictionPasses() {
        // The other session has more left, so losing the first would read as "plenty".
        let cards: [(Date, [QuotaWindow])] = [
            (now, [window("a", left: 12, runsOut: now), window("b", left: 90)])
        ]
        for (offset, state) in [(-1.0, QuotaState.runsOutEarly), (0, .likelyEmpty), (1, .likelyEmpty)] {
            let model = home(cards, at: now.addingTimeInterval(offset))
            #expect(model.hero?.windowID == "a")
            #expect(model.state == state)
        }
    }

    @Test func endingExactlyAtTheResetLasts() {
        #expect(home([(now, [window(left: 60, runsOut: minutes(150))])]).state == .plenty)
        #expect(home([(now, [window(left: 60, runsOut: minutes(149))])]).state == .runsOutEarly)
    }

    @Test func aPredictionWithoutAResetTimeStillWarns() {
        #expect(home([(now, [window(left: 60, resets: nil, runsOut: minutes(20))])]).state == .runsOutEarly)
    }

    @Test func tenPercentIsCriticalAsShownOnScreen() {
        #expect(home([(now, [window(left: 10)])]).state == .critical)
        #expect(home([(now, [window(left: 10.4)])]).state == .critical)
        #expect(home([(now, [window(left: 10.5)])]).state == .normal)
        #expect(home([(now, [window(left: 9, runsOut: minutes(5))])]).state == .critical)
    }

    @Test func halfIsNormalAndAboveHalfIsPlenty() {
        #expect(home([(now, [window(left: 50)])]).state == .normal)
        #expect(home([(now, [window(left: 50.1)])]).state == .plenty)
    }

    @Test func calmWindowsPreferTheSessionOverALowerLongWindow() {
        let model = home([(now, [window("w", .weekly, left: 30), window("s", left: 80)])])
        #expect(model.hero?.windowID == "s")
        #expect(home([(now, [window("w", .weekly, left: 30)])]).hero?.windowID == "w")
    }

    @Test func aLowLongWindowBeatsACalmSession() {
        let model = home([(now, [window("s", left: 80), window("w", .weekly, left: 8)])])
        #expect(model.hero?.windowID == "w")
        #expect(model.state == .critical)
    }

    @Test func theFirstListedWinsATie() {
        #expect(home([(now, [window("a", left: 40), window("b", left: 40)])]).hero?.windowID == "a")
    }

    @Test func aFreshCardWinsOverAStaleOneEvenWhenTheStaleOneWasLower() {
        let model = home([(minutes(-90), [window(left: 3)]), (now, [window(left: 80)])])
        #expect(model.hero?.cardID == "c1")
        #expect(model.state == .plenty)
        #expect(model.othersSummary == .readAt(minutes(-90)))
    }

    @Test func aResetWindowHasNoFigureAndIsNeverUrgent() {
        let model = home([(minutes(-20), [window(left: 9, resets: minutes(-5), runsOut: minutes(-7))])])
        #expect(model.state == .reset)
        #expect(model.hero?.remaining == nil)
        #expect(model.hero?.runsOutAt == nil)
    }

    @Test func staleAndResetTogetherReadsAsReset() {
        let model = home([(minutes(-300), [window(left: 9, resets: minutes(-5))])])
        #expect(model.state == .reset)
        #expect(model.hero?.isStale == true)
    }

    @Test func aResetWindowGivesWayToOneWithAFigure() {
        let model = home([
            (minutes(-20), [window("s", left: 2, resets: minutes(-5)), window("w", .weekly, left: 70)])
        ])
        #expect(model.hero?.windowID == "w")
        #expect(model.state == .plenty)
    }

    @Test func aResetAtThisInstantCounts() {
        #expect(home([(minutes(-20), [window(left: 40, resets: now)])]).state == .reset)
        // Read after the reset: this is the new window's figure.
        #expect(home([(now, [window(left: 40, resets: minutes(-5))])]).state == .normal)
    }

    @Test func noWindowsIsEmpty() {
        #expect(HomeModel(.waiting(now: now), now: now).state == .empty)
        // Usage and no account: the computer has answered.
        #expect(home([]).state == .balanceOnly)
        #expect(home([(now, [])]).state == .empty)
    }

    @Test func theLineAboutOtherWindowsPromisesOnlyWhatIsKnown() {
        let hero = window("h", left: 40, runsOut: minutes(5))
        func line(_ others: QuotaWindow...) -> OthersSummary { home([(now, [hero] + others)]).othersSummary }
        #expect(line() == .none)
        #expect(line(window("a", left: 60), window("b", left: 60)) == .allLast)
        #expect(line(window("a", left: 60, runsOut: minutes(9)), window("b", left: 5)) == .runOutEarly(1))
        #expect(line(window("a", left: 60), window("b", left: 10)) == .nearlyGone(1))
        #expect(line(window("a", left: 60, pace: false)) == .readAt(now))
    }

    @Test func anUnresolvedResetAmongTheOthersIsNotAPromise() {
        let model = home([
            (minutes(-20), [window("h", left: 40), window("w", .weekly, left: 70, resets: minutes(-1))])
        ])
        #expect(model.othersSummary == .readAt(minutes(-20)))
    }
}

@Suite struct Time {
    @Test func yesterdaysCostIsNotCalledToday() {
        let midnight = DayKey.calendar(taipei).startOfDay(for: now).addingTimeInterval(86_400)
        let read = midnight.addingTimeInterval(-600)
        let usage = DemoData.snapshot(now: read, zone: taipei).usage
        #expect(usage.figure(now: midnight.addingTimeInterval(-60)).label == .today)
        #expect(usage.figure(now: midnight.addingTimeInterval(300)).label == .day(DayKey(usage.day)!))
    }

    @Test func theDayBelongsToTheComputersZone() {
        // 23:20 in Taipei: a phone in Auckland is already on the 26th.
        let late = now.addingTimeInterval(8 * 3600)
        let usage = DemoData.snapshot(now: late, zone: taipei).usage
        #expect(usage.day == "2026-12-25")
        #expect(usage.figure(now: late).label == .today)
    }

    @Test func aStaleCostSaysHowFarItGoes() {
        let value = DemoData.snapshot(.stale, now: now, zone: taipei)
        #expect(HomeModel(value, now: now).today.label == .todayUntil(value.usage.readAt))
    }

    @Test func everyTransitionIsListedOnceInOrder() {
        let value = snapshot([
            (minutes(-10), [window("a", left: 40, resets: minutes(60), runsOut: minutes(15))]),
            (minutes(-10), [window("b", left: 40, resets: minutes(60)), window("c", left: 1, resets: minutes(-3))]),
        ], usageReadAt: minutes(-4))
        let midnight = DayKey.calendar(taipei).startOfDay(for: now).addingTimeInterval(86_400)
        let dates = value.transitionDates(after: now)
        let expected = [
            minutes(15), minutes(20).addingTimeInterval(1), minutes(26).addingTimeInterval(1), minutes(60), midnight,
        ]
        #expect(dates.filter { $0 <= midnight && $0 != minutes(-10).addingTimeInterval(12 * 3600 + 1) } == expected)
        #expect(dates == Array(Set(dates)).sorted())
    }

    @Test func aFastClockIsBelievedOnceThePhoneCatchesUp() {
        let value = snapshot([(minutes(10), [window(left: 60)])])
        #expect(HomeModel(value, now: now).state == .stale)
        #expect(value.transitionDates(after: now).contains(minutes(5)))
        #expect(HomeModel(value, now: minutes(5)).state == .plenty)
    }

    @Test func anActivityPastItsLastUpdateKeepsOnlyTheReading() {
        // Read after a reset the provider has not moved on from: still a figure.
        let value = snapshot([(now, [window(left: 98, resets: minutes(-1), runsOut: minutes(20))])])
        let model = HomeModel(value, now: now, assumingStale: true)
        #expect(model.state == .stale && model.hero?.shownPercent == 98)
        #expect(model.hero?.runsOutAt == nil)
    }

    @Test(arguments: DemoScenario.allCases)
    func noEntryAfterTheReadingExpiresHasAPrediction(_ scenario: DemoScenario) {
        let value = DemoData.snapshot(scenario, now: now, zone: taipei)
        let expiry = value.cards.map(\.readAt).max()!.addingTimeInterval(Freshness.limit + 1)
        let later = value.transitionDates(after: now).filter { $0 >= expiry }
        #expect(!later.isEmpty)
        for date in later {
            let model = HomeModel(value, now: date)
            #expect(([model.hero].compactMap(\.self) + model.others).allSatisfy { $0.runsOutAt == nil })
            #expect([.stale, .reset].contains(model.state))
        }
    }

    @Test(arguments: DemoScenario.allCases, [0, 8_411_800])
    func aDemoMeansTheSameOnAnyDate(_ scenario: DemoScenario, _ shift: Int) throws {
        let moment = now.addingTimeInterval(Double(shift))
        let value = DemoData.snapshot(scenario, now: moment, zone: taipei)
        #expect(HomeModel(value, now: moment).state == scenario.expectedState)
        _ = try value.encoded()
    }
}

@Suite struct Figures {
    let value = DemoData.snapshot(now: now, zone: taipei)

    @Test func theDemoMatchesTheDesigns() throws {
        let home = HomeModel(value, now: now)
        #expect(home.hero?.shownPercent == 48)
        #expect(abs((home.hero?.gapSeconds ?? 0) - 1140) < 0.01)
        #expect(home.hero.map { Int($0.paceDelta!.rounded()) } == -3)
        #expect(home.others.map(\.shownPercent) == [93, 100, 81, 72, 64, 61])
        #expect(home.othersSummary == .allLast)

        let usage = UsageModel(value, now: now)
        #expect(abs(usage.total - 6218.40) < 0.005)
        #expect(abs(usage.average - 248.74) < 0.005)
        #expect(usage.days.count == 31)
        #expect(usage.days[24].isLatest && usage.days[25].value == nil)
        #expect(usage.models.map { Int(($0.share * 100).rounded()) } == [66, 20, 9, 5])
        #expect(usage.axis == (600, 200))

        let stats = try #require(StatsModel(value))
        #expect(abs(stats.total - 19_836.71) < 0.005)
        #expect(stats.activeDays == 165 && stats.currentStreak == 61 && stats.longestStreak == 61)
        #expect(abs(stats.averageActive - 120.22) < 0.005)
        #expect(stats.weeks.count == 27)
        #expect(stats.months.map(\.covered) == [9, 31, 31, 30, 31, 30, 25])
        #expect(stats.top?.day == DayKey(year: 2026, month: 12, day: 25))
    }

    @Test func accountsAreNamedOnlyWhenAProviderAppearsTwice() {
        #expect(value.readings(now: now).allSatisfy { $0.account == nil })
        let crowded = DemoData.snapshot(.crowded, now: now, zone: taipei).readings(now: now)
        #expect(crowded.filter { $0.provider == "claude" }.allSatisfy { $0.account != nil })
        #expect(crowded.filter { !["claude", "antigravity"].contains($0.provider) }.allSatisfy { $0.account == nil })
    }

    @Test func oneHugeDayDoesNotDarkenTheRest() throws {
        let plain = try #require(StatsModel(value, unit: .cost))
        #expect(!plain.isCapped && plain.brightest == plain.top?.value)
        var spiky = value
        spiky.usage.days[spiky.usage.days.count - 1].usd = 4100
        let stats = try #require(StatsModel(spiky, unit: .cost))
        // Too few days to call one of them the exception.
        var short = spiky
        short.usage.days = Array(spiky.usage.days.suffix(3))
        #expect(StatsModel(short, unit: .cost)?.brightest == 4100)
        #expect(stats.isCapped && stats.brightest < 500 && stats.brightest > 200)
    }

    @Test func aDayWithNoRecordBreaksAStreak() throws {
        var gap = value
        gap.usage.days.remove(at: gap.usage.days.count - 3)
        #expect(try #require(StatsModel(gap)).currentStreak == 2)
    }

    @Test func axesAreRoundAndCoverThePeak() {
        for peak in [0.004, 0.9, 7, 21.4, 99, 100, 101, 480.41, 1310, 25_000] {
            let axis = UsageModel.axis(for: peak)
            #expect(axis.top >= peak)
            #expect((1.0...4).contains((axis.top / axis.step).rounded()))
        }
        #expect(UsageModel.axis(for: 0) == (1, 0.5))
    }
}

/// `Copy.language` is global, so these run one at a time.
@Suite struct Ahead {
    private func model(_ left: Double, runsOut: Date?) -> HomeModel {
        home([(now, [window(left: left, resets: minutes(150), runsOut: runsOut)])])
    }

    @Test func theFigureFallsToNothingAtThePredictedMoment() {
        let start = model(48, runsOut: minutes(120))
        #expect(start.lookingAhead(0).hero?.shownPercent == 48)
        #expect(start.lookingAhead(0.4).hero.map { abs($0.remaining! - 24) < 0.5 } == true)
        #expect(start.lookingAhead(0.9).hero?.shownPercent == 0)
        // Never past the reset, where it would be full again.
        #expect(start.lookingAhead(1).now < minutes(150))
    }

    @Test func aWindowThatLastsFollowsItsAverageSoFar() {
        // Five hours long with half to go and 30% used: as much again by the end.
        let later = model(70, runsOut: nil).lookingAhead(1)
        #expect(later.hero.map { abs($0.remaining! - 40) < 0.5 } == true)
    }

    @Test func waitingForAReadingDoesNotMakeThePaceSlower() throws {
        // Read when half of five hours had gone. The same reading, drawn later.
        let source = [(now, [window(left: 70, resets: minutes(150))])]
        let first = try #require(home(source).hero), later = try #require(home(source, at: minutes(25)).hero)
        #expect(try #require(first.rate(from: now)) == #require(later.rate(from: minutes(25))))
        #expect(abs(try #require(first.leftAtReset(from: now)) - 40) < 0.5)
        // The mark where it runs out and the figure there agree, to the minute.
        let short = try #require(home([(now, [window(left: 50, resets: minutes(2), runsOut: minutes(1))])]).hero)
        #expect(try #require(short.projected(0.5, from: now)).0.remaining! < 0.01)
        // Looking ahead goes down the same line to the same end.
        let (halfway, then) = try #require(first.projected(0.5, from: now))
        #expect(abs(try #require(halfway.leftAtReset(from: then)) - 40) < 0.5)
        // The computer says that it lasts, the average that it does not: no line.
        #expect(model(20, runsOut: nil).hero?.leftAtReset(from: now) == nil)
        #expect(home([(now, [window(left: 92, resets: minutes(295), pace: false)])]).hero?.leftAtReset(from: now) == nil)
        let unused = home([(now, [window(left: 100, resets: minutes(300))])], at: minutes(5))
        #expect(unused.hero?.leftAtReset(from: minutes(5)) == 100 && unused.hero?.canLookAhead(from: minutes(5)) == true)
    }

    @Test func nothingIsForeseenWithoutAPaceOrAgainstTheComputer() {
        // The computer gives no pace.
        let bare = home([(now, [window(left: 92, resets: minutes(295), pace: false)])])
        // The average so far will do for moving it.
        #expect(bare.hero?.canLookAhead(from: now) == true && bare.lookingAhead(0.5) != bare)
        // It says the window lasts, though the average so far would not.
        let lasts = model(20, runsOut: nil)
        #expect(lasts.hero?.canLookAhead(from: now) == true && lasts.lookingAhead(1).hero!.shownPercent! >= 1)
    }

    @Test func aKnownRiskTakesThePlaceOfThePromise() {
        var risky = window(left: 60)
        risky.pace!.runOutRisk = 49
        let model = home([(now, [risky])])
        #expect(!Copy.headline(model.state, model.actual, source: "", now: now).contains(Copy.lasts))
        #expect(Copy.headline(model.state, model.actual, source: "", now: now).contains("49"))
        var other = window("w", .weekly, left: 90)
        other.pace!.runOutRisk = 1
        #expect(home([(now, [window(left: 60), other])]).othersSummary == .readAt(now))
        #expect(home([(now, [window(left: 60), window("w", .weekly, left: 90)])]).othersSummary == .allLast)
    }

    @Test func aTriedPaceIsDroppedWithItsControl() throws {
        func detail(_ left: Double, _ runsOut: Date?) throws -> DetailModel {
            try #require(
                DetailModel(
                    snapshot([(now, [window(left: left, resets: minutes(150), runsOut: runsOut)])]), cardID: "c0",
                    now: now))
        }
        let lasting = try detail(70, nil)
        #expect(lasting.slowdownNeeded == nil && lasting.slowed(by: 0.3) == lasting)
        let hopeless = try detail(3, minutes(6))
        #expect(hopeless.slowdownNeeded == nil && hopeless.slowed(by: 0.3) == hopeless)
    }

    @Test func theSentencesStayWithThePresent() {
        let later = model(48, runsOut: minutes(120)).lookingAhead(0.5)
        #expect(later.clock == now && later.actual?.shownPercent == 48 && later.state == .runsOutEarly)
        #expect(later.actual?.projectedAt == nil && later.hero?.projectedAt == later.now)
    }

    @Test func nothingIsForeseenFromAnOldReading() {
        let old = home([(minutes(-40), [window(left: 48, runsOut: minutes(120))])])
        #expect(old.lookingAhead(0.5) == old)
        #expect(old.hero?.canLookAhead(from: now) == false)
    }

    @Test func theDetailPageLeadsWithTheMainQuotaOfItsCard() throws {
        let value = snapshot([
            (now, [window("a", left: 48), window("b", left: 90)]), (now, [window("c", left: 5), window("d", left: 60)]),
        ])
        let plain = try #require(DetailModel(value, cardID: "c0", now: now)).hero.id
        let other = try #require(value.readings(now: now).first { $0.cardID == "c0" && $0.id != plain }).id
        #expect(DetailModel(value, cardID: "c0", now: now, focus: other)?.hero.id == other)
        #expect(DetailModel(value, cardID: "c0", now: now, focus: other)?.others.map(\.id) == [plain])
        // Of another card, or gone: as if none was chosen.
        #expect(DetailModel(value, cardID: "c0", now: now, focus: "c1\u{1F}d")?.hero.id == plain)
    }

    @Test func slowingDownEnoughLasts() throws {
        let value = snapshot([(now, [window(left: 48, resets: minutes(150), runsOut: minutes(120))])])
        let detail = try #require(DetailModel(value, cardID: "c0", now: now))
        let needed = try #require(detail.actual.slowdownToLast(from: now))
        #expect(abs(needed - 0.2) < 0.001)
        #expect(detail.slowed(by: 0.1).hero.runsOutAt != nil)
        #expect(detail.slowed(by: 0.21).hero.runsOutAt == nil)
        #expect(detail.slowed(by: 0.21).actual == detail.actual)
        // Half the pace leaves 48 less half of the 60 it would have used.
        #expect(detail.slowed(by: 0.5).present.expectedAtReset.map { abs($0 - 18) < 0.01 } == true)
        #expect(detail.slowed(by: 0.1).present.expectedAtReset == nil)
        #expect(detail.slowed(by: 0.5).lookingAhead(1).hero.remaining! > 10)
    }
}

@Suite struct FollowingTheFinger {
    private let size = CGSize(width: 400, height: 400)

    @Test func downAndLeftAreLess() {
        var track = LookAheadTrack(.down(share: 0.5), in: size, from: CGPoint(x: 200, y: 100))
        #expect(track.move(to: CGPoint(x: 200, y: 200)) == 0.5)
        var other = LookAheadTrack(.down(share: 0.5), in: size, from: CGPoint(x: 200, y: 100))
        #expect(other.move(to: CGPoint(x: 100, y: 100)) == 0.5)
        #expect(other.move(to: CGPoint(x: 300, y: 100)) == 0)
    }

    @Test func turningBackPastAnEndShowsAtOnce() {
        var track = LookAheadTrack(.right, in: size, from: CGPoint(x: 200, y: 100))
        #expect(track.move(to: CGPoint(x: 20, y: 100)) == 0)
        #expect(track.move(to: CGPoint(x: 110, y: 100)) == 0.5)
        #expect(track.move(to: CGPoint(x: 390, y: 100)) == 1)
        #expect(track.move(to: CGPoint(x: 300, y: 100)) == 0.5)
    }

    @Test func leavingTheMiddleOfADialIsNoTurn() {
        var track = LookAheadTrack(.turn(degrees: 180), in: size, from: CGPoint(x: size.width / 2, y: size.height / 2))
        #expect(track.move(to: CGPoint(x: size.width / 2 + 60, y: size.height / 2)) == 0)
        #expect(track.move(to: CGPoint(x: size.width / 2, y: size.height / 2 + 60)) == 0.5)
    }

    @Test func aHandFollowsTheFingerRoundTheDial() {
        // From three o'clock down to six is a quarter turn clockwise.
        var track = LookAheadTrack(.turn(degrees: 180), in: size, from: CGPoint(x: 380, y: 200))
        #expect(abs(track.move(to: CGPoint(x: 200, y: 380)) - 0.5) < 0.001)
        // On past nine o'clock and over the top, where the angle starts again.
        #expect(abs(track.move(to: CGPoint(x: 20, y: 200)) - 1) < 0.001)
        #expect(abs(track.move(to: CGPoint(x: 200, y: 380)) - 0.5) < 0.001)
    }
}

@Suite struct Units {
    let value = DemoData.snapshot(now: now, zone: taipei)

    @Test func tokensReplaceCostsEverywhere() throws {
        let usage = UsageModel(value, now: now, unit: .tokens)
        #expect(usage.days[24].value == Double(value.usage.tokens))
        #expect(usage.models[0].value == Double(value.usage.models[0].tokens))
        #expect(usage.todayText == "1.2B" && usage.todayOtherText == "$480.41")
        let stats = try #require(StatsModel(value, unit: .tokens))
        #expect(stats.daily.values.max()! > 1e9)
        #expect(DevicesModel(value, now: now, unit: .tokens).devices.reduce(0) { $0 + $1.share } > 0.999)
    }

    @Test func anEarlierMonthHasNoBreakdown() {
        let month = UsageModel(value, now: now, month: DayKey(year: 2026, month: 11, day: 1))
        #expect(month.days.count == 30 && month.models.isEmpty && !month.isCurrentMonth)
        #expect(!month.days.contains { $0.isLatest })
        #expect(UsageModel(value, now: now, month: DayKey(year: 2020, month: 1, day: 1)).hasEarlier == false)
    }

    @Test func aGapInTheRecordCountsAsNothingUsed() {
        var value = value
        value.usage.days.removeAll { $0.day.hasPrefix("2026-11") && $0.day < "2026-11-16" }
        let month = UsageModel(value, now: now, month: DayKey(year: 2026, month: 11, day: 1))
        #expect(abs(month.average - month.total / 30) < 0.001)
        // Where the record itself starts, it is averaged from there.
        let first = UsageModel(value, now: now, month: DayKey(value.usage.days[0].day))
        let start = DayKey(value.usage.days[0].day)!
        #expect(abs(first.average - first.total / Double(start.daysInMonth - start.day + 1)) < 0.001)
    }

    @Test func daysCanBeReadOneByOne() {
        let usage = UsageModel(value, now: now)
        #expect(usage.neighbour(-1) == 25 && usage.neighbour(1) == 1)
        #expect(usage.selecting(18).neighbour(-1) == 17 && usage.selecting(25).neighbour(1) == nil)
    }

    @Test func aDayUnderTheFingerTakesTheHeadline() {
        let usage = UsageModel(value, now: now)
        #expect(usage.selecting(18).figure == usage.days[17].value)
        #expect(usage.selecting(28).selectedDay == nil && usage.selecting(28).figure == usage.total)
    }
}

@Suite(.serialized) struct Wording {
    init() {
        Copy.language = "zh-Hant"
        Copy.zone = taipei
    }

    @Test func aRunOutDaysAheadNamesTheDay() {
        let model = home([(now, [window(left: 12, resets: minutes(6000), runsOut: minutes(25 * 60))])])
        #expect(Copy.headline(model.state, model.hero, source: "", now: now) == "預計 週六\u{A0}16:20 用盡")
    }

    /// Everything a widget may say, across nine days: it can only change at a
    /// moment the timeline has an entry for.
    @Test(arguments: DemoScenario.allCases) func aWidgetIsRedrawnWheneverItsWordsChange(_ scenario: DemoScenario) {
        let snapshot = DemoData.snapshot(scenario, now: now, zone: Copy.zone)
        func words(_ moment: Date) -> [String?] {
            let model = HomeModel(snapshot, now: moment)
            let readings = [model.hero].compactMap(\.self) + model.others
            return [
                Copy.headline(model.state, model.hero, source: "Mac", now: moment),
                Copy.others(model.othersSummary, now: moment), Copy.today(model.today),
            ] + readings.flatMap {
                [
                    Copy.resetLine($0, now: moment), Copy.remainingLabel($0, now: moment), Copy.percent($0),
                    Copy.updatedAt($0.readAt, now: moment), $0.runsOutAt.map { Copy.moment($0, now: moment) },
                ]
            }
        }
        let entries = [now] + snapshot.transitionDates(after: now)
        for step in 0..<(9 * 32) {
            let moment = minutes(Double(step) * 45 + 0.05)
            let shown = entries.last { $0 <= moment }!
            #expect(words(shown) == words(moment), "\(moment)")
        }
    }

    @Test func anEmptyWindowIsUsedUp() {
        let model = home([(now, [window(left: 0, resets: minutes(60), runsOut: nil)])])
        #expect(Copy.headline(model.state, model.hero, source: "", now: now) == "已用盡")
        // Rounds to 0% with minutes predicted: still chosen first, but silent
        // about a moment that has in effect come.
        let last = home([(now, [
            window("a", left: 0.4, resets: minutes(60), runsOut: minutes(3)),
            window("b", left: 40, resets: minutes(200), runsOut: minutes(90)),
        ])])
        #expect(last.hero?.windowID == "a" && last.state == .critical)
        #expect(last.hero?.runsOutAt == nil)
    }

    @Test func theWaitMatchesTheTimeShown() {
        let start = now.addingTimeInterval(20)
        #expect(Copy.countdown(to: now.addingTimeInterval(4 * 60 + 55), now: start) == "4 分鐘後")
    }

    @Test func yesterdaysCostIsNotCalledTodays() {
        let snapshot = DemoData.snapshot(now: now, zone: Copy.zone)
        #expect(Copy.models(UsageModel(snapshot, now: now).today) == "今天的模型")
        #expect(Copy.models(UsageModel(snapshot, now: minutes(24 * 60)).today) == "模型")
    }

    @Test func aReadingFromAnotherDaySaysSo() {
        #expect(Copy.updatedAt(minutes(-24 * 60), now: now) == "12月24日 更新")
        #expect(Copy.others(.readAt(minutes(-48 * 60)), now: now) == "額度讀數 12月23日")
    }

    @Test func theDesignsWording() {
        let model = HomeModel(DemoData.snapshot(now: now, zone: taipei), now: now)
        #expect(Copy.title(model.hero!) == "Claude Code 工作階段")
        #expect(Copy.headline(model.state, model.hero, source: "", now: now) == "預計 17:35 用盡")
        #expect(Copy.resetLine(model.hero, now: now) == "17:54 重置")
        #expect(Copy.updated(model.hero!.readAt, now: now) == "1 分鐘前更新")
        #expect(Copy.updatedAt(model.hero!.readAt, now: now) == "15:19 更新")
        #expect(Copy.pace(model.hero!) == "超前步調 3%")
        #expect(Copy.gap(model.hero!) == "空窗 19 分鐘")
        #expect(Copy.paceAndReset(model.others[0], now: now) == "保留 30%，週三\u{A0}00:20 重置")
        #expect(Copy.others(model.othersSummary, now: now) == "其他額度都撐得到重置")
        #expect(Copy.moment(model.others[5].resetsAt!, now: now) == "1月6日")
        #expect(Copy.pace(model.others[3]) == "依進度")
        #expect(Copy.usd(6218.4) == "$6,218.40")
        #expect(Copy.tokens(1_200_000_000) == "1.2B tokens")
        #expect(Copy.compact(999_500_000) == "1B")
    }

    @Test(arguments: [QuotaState.stale, .reset, .empty, .hidden, .plenty, .normal])
    func calmStatesNeverMentionRunningOut(_ state: QuotaState) {
        for language in ["zh-Hant", "zh-Hans", "en"] {
            Copy.language = language
            let text = Copy.headline(state, nil, source: "Mac", now: now)
            for word in ["用盡", "用尽", "Runs out", "used up"] { #expect(!text.contains(word)) }
        }
    }

    @Test func everyLanguageHasEveryKeyWithTheSameArguments() throws {
        func table(_ language: String) throws -> [String: String] {
            let path = try #require(Copy.resources.path(forResource: "Localizable", ofType: "strings", inDirectory: nil, forLocalization: language))
            return try #require(NSDictionary(contentsOfFile: path) as? [String: String])
        }
        let english = try table("en")
        #expect(english.count > 80)
        for language in ["zh-Hant", "zh-Hans"] {
            let other = try table(language)
            #expect(Set(other.keys) == Set(english.keys))
            for (key, text) in other {
                for token in ["%@", "%lld"] {
                    #expect(
                        key.components(separatedBy: token).count == text.components(separatedBy: token).count,
                        "\(language): \(key)")
                }
            }
        }
    }
}
