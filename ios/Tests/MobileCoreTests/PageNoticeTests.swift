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

    /// Other tests change the language meanwhile, so only the number is compared.
    private func unread(_ summary: CacheSummary, _ expected: ReadProblem) -> String? {
        guard case .unread(let provider, expected, _) = PageNotice(summary) else { return nil }
        return provider
    }

    @Test func oneAccountIsNotTheWholeService() {
        var value = summary()
        var second = value.shown!.cards[0]
        second.id = "second"
        (second.account, second.folder) = (nil, nil)
        second.accountNumber = 2
        second.problem = .signedOut
        value.shown!.cards.append(second)
        let source = Copy.computer(value.shown!.source.name)
        let name = Copy.provider("claude")
        #expect(unread(value, .signedOut)?.hasSuffix(" 2") == true)
        value.shown!.cards[value.shown!.cards.count - 1].problem = nil
        value.shown!.cards[0].problem = .other
        #expect(PageNotice(value) == .unread(provider: name + " me@example.com", .other, source: source))
        value.shown = value.shown?.withoutAccountNames
        #expect(unread(value, .other)?.hasSuffix(" 1") == true)
    }

    @Test func twoLoginsOfOneAddressAreToldApart() {
        var value = summary()
        value.shown!.cards[0].problem = nil
        var second = value.shown!.cards[0]
        (second.id, second.folder, second.accountNumber, second.problem) = ("second", "work", 2, .signedOut)
        value.shown!.cards.append(second)
        #expect(unread(value, .signedOut)?.hasSuffix(" me@example.com (work)") == true)
        // Without a folder of its own, the number.
        value.shown!.cards[value.shown!.cards.count - 1].folder = value.shown!.cards[0].folder
        #expect(unread(value, .signedOut)?.hasSuffix(" 2)") == true)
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
