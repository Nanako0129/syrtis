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

    @Test func anEmptyPageAsksForTheRightThing() {
        #expect(SetupReason(summary(.nothing, hasData: false)) == .notStarted)
        #expect(SetupReason(summary(.failed, hasData: false)) == .notStarted)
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
