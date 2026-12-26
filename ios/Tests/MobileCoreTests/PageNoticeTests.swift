import Foundation
import Testing

@testable import MobileCore

private let now = Date(timeIntervalSince1970: 1_798_183_200)

private func summary(
    _ state: CacheSummary.State = .showing, problems: [ReadProblem?] = [], notices: [CacheNotice] = [],
    records: [RecordProblem] = [], hasData: Bool = true
) -> CacheSummary {
    var value = DemoData.snapshot(now: now, zone: TimeZone(identifier: "Asia/Taipei")!)
    for (index, problem) in problems.enumerated() { value.cards[index].problem = problem }
    return CacheSummary(state: state, macs: [], shown: hasData ? value : nil, problems: records, notices: notices)
}

@Suite struct PageNotices {
    @Test func theMostImportantOneIsSaid() {
        let replaced = [CacheNotice.replaced(UUID())]
        let source = Copy.computer(summary().shown!.source.name)
        #expect(PageNotice(summary()) == nil && PageNotice(summary(notices: [.cleared(UUID())])) == nil)
        #expect(PageNotice(summary(notices: replaced)) == .replaced(source: source))
        #expect(
            PageNotice(summary(problems: [nil, .signedOut], notices: replaced))
                == .unread(provider: Copy.provider("codex"), .signedOut, source: source))
        #expect(PageNotice(summary(problems: [.other, .unreachable])) == .severalUnread(2))
        #expect(PageNotice(summary(.needsUpdate, problems: [.other])) == .needsUpdate(source: source))
        #expect(PageNotice(summary(.needsUpdate, hasData: false)) == nil)
    }

    @Test func oneAccountIsNotTheWholeService() {
        var value = summary()
        var second = value.shown!.cards[0]
        second.id = "second"
        second.accountNumber = 2
        second.problem = .signedOut
        value.shown!.cards.append(second)
        let source = Copy.computer(value.shown!.source.name)
        let name = Copy.provider("claude")
        #expect(PageNotice(value) == .unread(provider: name + " " + Copy.account(2), .signedOut, source: source))
        value.shown!.cards[value.shown!.cards.count - 1].problem = nil
        value.shown!.cards[0].problem = .other
        #expect(PageNotice(value) == .unread(provider: name + " " + Copy.account(1), .other, source: source))
    }

    @Test func anEmptyPageAsksForTheRightThing() {
        #expect(SetupReason(summary(.nothing, hasData: false)) == .notStarted)
        #expect(SetupReason(summary(.failed, hasData: false)) == .offline)
        var known = summary(.failed, hasData: false)
        known.macs = [KnownMac(id: "a", name: "Mac", writtenAt: now)]
        #expect(SetupReason(known) == .unreadable)
        #expect(SetupReason(summary(.noAccount, hasData: false)) == .noAccount)
        #expect(SetupReason(summary(.needsUpdate, hasData: false)) == .needsUpdate)
        let damaged = [RecordProblem(macID: nil, reason: .unreadable)]
        #expect(SetupReason(summary(.nothing, records: damaged, hasData: false)) == .unreadable)
    }

    @Test func aComputerNeverReadHasNoFigure() {
        var value = summary().shown!
        value.usage.devices[1].state = .unread
        value.usage.isIncomplete = true
        let usage = UsageModel(value, now: now)
        #expect(usage.devices[1].state == .unread && usage.caveat != nil)
        #expect(UsageModel(value, now: now, month: DayKey(year: 2026, month: 11, day: 1)).caveat == nil)
        value.usage.isIncomplete = false
        #expect(UsageModel(value, now: now).caveat == nil)
    }
}
