import Foundation

/// One record as the cloud returned it. Both values are untrusted.
public struct SnapshotRecord: Equatable, Sendable {
    /// The record's own opaque name. It is what ties a payload that cannot be
    /// read, and so has no readable `source.id`, to the Mac it belongs to.
    public var name: String
    /// Empty when the record exists but its contents could not be opened.
    public var payload: Data
    public init(name: String, payload: Data) {
        self.name = name
        self.payload = payload
    }
}

/// What one fetch learned. `account` is an opaque hash of the iCloud account.
public enum FetchResult: Equatable, Sendable {
    /// EVERY record there is: a Mac missing from the list is taken as deleted.
    /// A fetch that got only some of them is `failed`.
    case found(account: String, records: [SnapshotRecord])
    /// The fetch succeeded and there is no record.
    case empty(account: String)
    /// Nobody is signed in to iCloud. Not for "could not be determined".
    case noAccount
    /// Network, timeout, temporarily unavailable. Pass the account when it was
    /// learned before the failure: another account's data must go even so.
    case failed(account: String? = nil)
}

public struct KnownMac: Equatable, Sendable, Identifiable {
    public var id: String
    public var name: String
    /// When its snapshot was made, by that Mac's clock.
    public var writtenAt: Date
    public init(id: String, name: String, writtenAt: Date) {
        self.id = id
        self.name = name
        self.writtenAt = writtenAt
    }
}

/// A record of the last successful fetch that could not be used.
public struct RecordProblem: Codable, Equatable, Sendable {
    public enum Reason: Codable, Equatable, Sendable {
        case newerSchema(Int)
        case unreadable
    }
    /// Nil when no snapshot from that record was ever held.
    public var macID: String?
    public var reason: Reason

    var needsUpdate: Bool {
        // Compared when asked, so it stops being true once this app is updated.
        if case .newerSchema(let schema) = reason { schema > QuotaSnapshot.currentSchema } else { false }
    }
}

/// Something the app must act on once. It is kept until acknowledged because
/// the widget may be the process that finds out.
public enum CacheNotice: Codable, Hashable, Sendable {
    /// Everything held before was dropped: redraw the widgets, end the Live
    /// Activities. Also raised by the first sync, when there is nothing to end.
    case cleared(UUID)
    /// The Mac on screen is gone from iCloud and the newest other one took its place.
    case replaced(UUID)
}

/// All a screen or widget needs to know about what is held.
public struct CacheSummary: Equatable, Sendable {
    public enum State: Equatable, Sendable {
        case nothing
        case showing
        case noAccount
        /// The shown Mac, or the only one, writes a format this app cannot read.
        /// `shown` is its earlier snapshot, if there is one.
        case needsUpdate
        /// The last fetch failed. `shown` is what was held before, if anything.
        case failed
    }
    public var state: State
    /// In an order that does not change as they take turns writing.
    public var macs: [KnownMac]
    public var shown: QuotaSnapshot?
    /// Of every Mac, for a widget that was set to an account of another one.
    public var snapshots: [QuotaSnapshot]
    /// When the last fetch that answered began.
    public var checkedAt: Date?
    /// Includes Macs that are not shown, which `state` says nothing about.
    public var problems: [RecordProblem]
    public var notices: [CacheNotice]
    /// False when this could not be stored, so the other process does not see it.
    public var isSaved = true
    public init(
        state: State, macs: [KnownMac], shown: QuotaSnapshot?, problems: [RecordProblem], notices: [CacheNotice],
        snapshots: [QuotaSnapshot] = [], checkedAt: Date? = nil
    ) {
        self.state = state
        self.macs = macs
        self.shown = shown
        self.problems = problems
        self.notices = notices
        self.snapshots = snapshots
        self.checkedAt = checkedAt
    }

    /// No Mac has ever written, as far as is known. One that is known but whose
    /// snapshot cannot be read is waited for, not replaced by sample data.
    public var isUntouched: Bool { state == .nothing && problems.isEmpty && macs.isEmpty }

    /// Something of the user's is in iCloud, shown or not.
    public var hasRecords: Bool { !macs.isEmpty || !problems.isEmpty }

    /// Whether iCloud was asked so short a time ago that the answer would be the
    /// same. The app has just stored what a push told it of when it has the
    /// widgets drawn, and each of them would fetch that again.
    public func isRecent(_ now: Date) -> Bool {
        guard state == .showing, let checkedAt else { return false }
        return (0..<5 * 60).contains(now.timeIntervalSince(checkedAt))
    }
}

/// What is held, and the rules for changing it. No files here.
struct CacheState: Codable, Equatable {
    struct Mac: Codable, Equatable {
        struct Content: Equatable {
            var payload: Data
            var snapshot: QuotaSnapshot
            var isStored: Bool
        }
        var id: String
        var name: String
        var record: String
        var writtenAt: Date
        /// Nil when its file is damaged. The Mac is still known: only a
        /// successful fetch can say that it is gone.
        var content: Content?
        private enum CodingKeys: CodingKey { case id, name, record, writtenAt }

        init(record: String, content: Content) {
            self.record = record
            self.content = content
            id = content.snapshot.source.id
            name = content.snapshot.source.name
            writtenAt = content.snapshot.generatedAt
        }

        /// A clock that is ahead must neither win a comparison nor hold its
        /// place until the time it claims has come.
        func isAhead(_ now: Date) -> Bool { writtenAt > now.addingTimeInterval(Freshness.clockSkew) }

        func isOlder(than other: Mac, now: Date) -> Bool {
            let ahead = (isAhead(now), other.isAhead(now))
            if ahead.0 != ahead.1 { return ahead.0 }
            return (writtenAt, id) < (other.writtenAt, other.id)
        }
    }

    enum Outcome { case late, kept, cleared }
    static let most = 16

    var account: String?
    var isSignedOut = false
    var hasFailed = false
    /// When the fetch behind this state began.
    var asOf = Date.distantPast
    /// When a fetch that failed, and so did not move `asOf`, last found this
    /// same account. Optional, for a state stored before it was kept.
    var accountAsOf: Date?
    var macs: [Mac] = []
    var shownID: String?
    var problems: [RecordProblem] = []
    var notices: [CacheNotice] = []
    /// The stored state was missing or damaged, so snapshots may lie in files
    /// that nothing lists. They are not shown until a fetch confirms them.
    var isIndexLost = false

    static func isLate(_ begunAt: Date, asOf: Date, now: Date) -> Bool {
        // If the phone's clock was set back, `asOf` is in the future and says
        // nothing; obeying it would refuse every fetch until then.
        begunAt < asOf && asOf <= now
    }

    /// `unlisted` finds the account's snapshots that no index lists.
    mutating func take(
        _ result: FetchResult, begunAt: Date, now: Date, unlisted: (_ account: String) -> [Mac] = { _ in [] }
    ) -> Outcome {
        // A fetch that began later has already answered: whatever this one
        // found, and whatever it missed, is out of date.
        guard !Self.isLate(begunAt, asOf: asOf, now: now) else { return .late }
        // Nor may an earlier answer bring back an account that a later fetch no
        // longer found, though that one failed. For the same account it is news.
        if let accountAsOf, Self.isLate(begunAt, asOf: accountAsOf, now: now), !isForSameAccount(result) { return .late }
        switch result {
        case .noAccount:
            let outcome: Outcome = isSignedOut ? .kept : .cleared
            if !isSignedOut { startOver(account: nil, now: now) }
            isSignedOut = true
            hasFailed = false
            asOf = begunAt
            return outcome
        case .failed(let known):
            var outcome = Outcome.kept
            if let known, known != account {
                let (wasLost, before) = (isIndexLost, asOf)
                startOver(account: known, now: now)
                isIndexLost = wasLost
                // It says whose account it is and nothing about the records: an
                // earlier answer of this new account is still worth having.
                (asOf, accountAsOf) = (before, begunAt)
                outcome = .cleared
            } else if known != nil {
                accountAsOf = max(begunAt, accountAsOf.flatMap { $0 <= now ? $0 : nil } ?? begunAt)
            }
            hasFailed = true
            return outcome
        case .empty(let account):
            return merge([], account, begunAt, now, unlisted)
        case .found(let account, let records):
            return merge(records, account, begunAt, now, unlisted)
        }
    }

    private func isForSameAccount(_ result: FetchResult) -> Bool {
        switch result {
        case .noAccount: false
        case .failed(let known): known == nil || known == account
        case .empty(let other), .found(let other, _): other == account
        }
    }

    private mutating func merge(
        _ records: [SnapshotRecord], _ account: String, _ begunAt: Date, _ now: Date,
        _ unlisted: (String) -> [Mac]
    ) -> Outcome {
        var outcome = Outcome.kept
        var held = macs
        if isIndexLost || account != self.account {
            held = isIndexLost ? unlisted(account) : []
            startOver(account: account, now: now)
            outcome = .cleared
        }
        var found: [String: Mac] = [:]
        var refused: [String: RecordProblem.Reason] = [:]
        for record in records {
            do {
                let snapshot = try QuotaSnapshot.decode(record.payload)
                let mac = Mac(
                    record: record.name,
                    content: .init(payload: record.payload, snapshot: snapshot, isStored: false))
                if let other = found[mac.id], !other.isOlder(than: mac, now: now) { continue }
                found[mac.id] = mac
            } catch SnapshotError.newerSchema(let schema) {
                refused[record.name] = .newerSchema(schema)
            } catch {
                refused[record.name] = .unreadable
            }
        }
        macs = held.compactMap { old in
            guard let new = found.removeValue(forKey: old.id) else {
                return refused[old.record] == nil ? nil : old
            }
            // The cloud may answer with an earlier copy than it did before.
            guard old.content != nil, !old.isAhead(now), new.writtenAt < old.writtenAt else { return new }
            var kept = old
            kept.record = new.record
            return kept
        }
        macs += found.values
        // Far more than anybody has. It bounds what a widget has to read.
        if macs.count > Self.most {
            let newest = macs.sorted { $1.isOlder(than: $0, now: now) }
            let shown = newest.filter { $0.id == shownID }
            macs = shown + newest.filter { $0.id != shownID }.prefix(Self.most - shown.count)
        }
        if macs.isEmpty, !held.isEmpty {
            startOver(account: account, now: now)
            outcome = .cleared
        }
        problems = refused.sorted { $0.key < $1.key }.map { name, reason in
            RecordProblem(macID: macs.first { $0.record == name }?.id, reason: reason)
        }
        if !macs.contains(where: { $0.id == shownID }) {
            if shownID != nil {
                notices.removeAll { if case .replaced = $0 { true } else { false } }
                notices.append(.replaced(UUID()))
            }
            shownID = macs.max { $0.isOlder(than: $1, now: now) }?.id
        }
        hasFailed = false
        asOf = begunAt
        return outcome
    }

    private mutating func startOver(account: String?, now: Date) {
        // For the same account it stays known when that was last confirmed: an
        // earlier answer about another account, or none, is still out of date.
        // Not a time yet to come, from before the clock was set back.
        let confirmed = account != nil && account == self.account ? accountAsOf.flatMap { $0 <= now ? $0 : nil } : nil
        self = CacheState(account: account, accountAsOf: confirmed, notices: [.cleared(UUID())])
    }

    /// What each Mac is called on every page, in the widgets and on the Watch. A
    /// Mac sends its model unless its owner typed a name, so two of them easily
    /// have the same one, and those get a number. By id: which one is the second
    /// may not depend on who wrote last or on what this device saw first.
    var shownNames: [String: String] {
        func plain(_ mac: Mac) -> String { Copy.computer(mac.name) }
        let shared = Dictionary(grouping: macs, by: plain).filter { $1.count > 1 }
        var taken = Set(macs.map(plain))
        var names = Dictionary(macs.map { ($0.id, $0.name) }) { first, _ in first }
        for (name, group) in shared.sorted(by: { $0.key < $1.key }) {
            var number = 1
            for (index, mac) in group.sorted(by: { $0.id < $1.id }).enumerated() {
                var own = name
                while index > 0, !taken.insert(own).inserted {
                    number += 1
                    own = "\(name) \(number)"
                }
                names[mac.id] = own
            }
        }
        return names
    }

    var summary: CacheSummary {
        let names = shownNames
        let snapshots = macs.compactMap { mac in mac.content?.snapshot.called(names[mac.id] ?? mac.name) }
        let shown = snapshots.first { $0.source.id == shownID }
        let problems = problems.filter { $0.reason == .unreadable || $0.needsUpdate }
        let state: CacheSummary.State =
            if isSignedOut {
                .noAccount
            } else if problems.contains(where: { $0.needsUpdate && $0.macID == shownID }) {
                .needsUpdate
            } else if hasFailed {
                .failed
            } else {
                shown == nil ? .nothing : .showing
            }
        return CacheSummary(
            state: state,
            macs: macs.map { KnownMac(id: $0.id, name: names[$0.id] ?? $0.name, writtenAt: $0.writtenAt) }
                .sorted { ($0.name, $0.id) < ($1.name, $1.id) },
            shown: shown, problems: problems, notices: notices, snapshots: snapshots,
            checkedAt: asOf == .distantPast ? nil : asOf)
    }
}

extension QuotaSnapshot {
    /// The same snapshot, of a computer that is shown under this name.
    fileprivate func called(_ name: String) -> QuotaSnapshot {
        guard name != source.name else { return self }
        var copy = self
        copy.source.name = name
        for index in copy.usage.devices.indices where copy.usage.devices[index].isSource {
            copy.usage.devices[index].name = name
        }
        return copy
    }
}
