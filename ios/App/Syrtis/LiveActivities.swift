import ActivityKit
import Foundation
import MobileCore
import Observation
import os

@Observable @MainActor
final class LiveActivities {
    typealias QuotaActivity = Activity<QuotaActivityAttributes>

    /// Cards that have an activity on the Lock Screen now.
    private(set) var cards: Set<String> = []
    private(set) var isAllowed = ActivityAuthorizationInfo().areActivitiesEnabled
    private let log = Logger(subsystem: "com.nyanako.syrtis.mobile", category: "live-activity")

    init() {
        // An activity outlives the app that started it.
        for activity in QuotaActivity.activities { follow(activity) }
        Task { [weak self] in
            for await allowed in ActivityAuthorizationInfo().activityEnablementUpdates {
                self?.isAllowed = allowed
            }
        }
    }

    func start(_ snapshot: QuotaSnapshot, cardID: String, focus: String?, theme: ThemeID, isDemo: Bool, now: Date) {
        guard !cards.contains(cardID), let state = LiveQuota(snapshot, cardID: cardID, focus: focus, now: now) else {
            return
        }
        do {
            follow(
                try QuotaActivity.request(
                    attributes: QuotaActivityAttributes(theme: theme, cardID: cardID, isDemo: isDemo),
                    content: ActivityContent(state: state, staleDate: state.staleDate)))
        } catch {
            log.error("Could not start: \(error)")
        }
    }

    func stop(cardID: String) async {
        for activity in QuotaActivity.activities where activity.attributes.cardID == cardID {
            await activity.end(nil, dismissalPolicy: .immediate)
        }
        cards.remove(cardID)
    }

    func stopAll() async {
        for activity in QuotaActivity.activities { await activity.end(nil, dismissalPolicy: .immediate) }
        cards = []
    }

    /// What was asked for last. An update waits for the system between two
    /// activities, and must not end one that is wanted again by then.
    @ObservationIgnored private var latest: (snapshot: QuotaSnapshot, focus: String?, now: Date)?

    /// `snapshot` holds what the reader wants to see. Ends the activity of a card
    /// it no longer has.
    func update(_ snapshot: QuotaSnapshot, focus: String?, now: Date) async {
        latest = (snapshot, focus, now)
        for activity in QuotaActivity.activities {
            let (snapshot, focus, now) = latest ?? (snapshot, focus, now)
            if let state = LiveQuota(snapshot, cardID: activity.attributes.cardID, focus: focus, now: now) {
                await activity.update(ActivityContent(state: state, staleDate: state.staleDate))
            } else {
                await stop(cardID: activity.attributes.cardID)
            }
        }
    }

    /// Notices when the reader swipes the activity away or the system ends it.
    private func follow(_ activity: QuotaActivity) {
        let cardID = activity.attributes.cardID
        guard activity.activityState == .active || activity.activityState == .stale else { return }
        cards.insert(cardID)
        Task { [weak self] in
            for await state in activity.activityStateUpdates where state == .dismissed || state == .ended {
                self?.cards.remove(cardID)
                return
            }
        }
    }
}
