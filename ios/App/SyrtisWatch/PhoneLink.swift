import Foundation
import MobileCore
import WatchConnectivity

/// Receives the settings made on the phone. The last ones are kept by the system
/// and handed over again at every start, so none is missed.
final class PhoneLink: NSObject, WCSessionDelegate {
    @MainActor static let shared = PhoneLink()

    func start() {
        guard WCSession.isSupported() else { return }
        WCSession.default.delegate = self
        WCSession.default.activate()
    }

    func session(_ session: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: (any Error)?) {
        take(session.receivedApplicationContext)
        ask()
    }

    /// At every start and each time the app comes to the front.
    func ask() {
        guard WCSession.isSupported(), WCSession.default.activationState == .activated, WCSession.default.isReachable else { return }
        // Out of reach, the ones held stay as they are.
        WCSession.default.sendMessage(WatchSettings.question, replyHandler: { [weak self] in self?.take($0) }, errorHandler: nil)
    }
    func sessionReachabilityDidChange(_ session: WCSession) { ask() }
    func session(_ session: WCSession, didReceiveApplicationContext context: [String: Any]) { take(context) }

    private func take(_ context: [String: Any]) {
        guard let new = WatchSettings(context) else { return }
        let old = WatchSettings.held(PhoneSync.defaults)
        #if DEBUG
            CloudLog.add("settings new=\(new != old) pinned=\(new.choices.values.contains { $0.focus != nil })")
        #endif
        if new != old { new.save(PhoneSync.defaults) }
        let wasErased = new.erasedAt.map { $0 > old?.erasedAt ?? .distantPast } ?? false
        Task { await WatchStore.shared.settingsArrived(areNew: new != old, wasErased: wasErased) }
    }
}
