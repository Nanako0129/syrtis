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
    }
    func session(_ session: WCSession, didReceiveApplicationContext context: [String: Any]) { take(context) }

    private func take(_ context: [String: Any]) {
        guard let new = WatchSettings(context) else { return }
        let old = WatchSettings.erasedAt(PhoneSync.defaults)
        new.save(PhoneSync.defaults)
        let wasErased = new.erasedAt.map { $0 > old ?? .distantPast } ?? false
        Task { await WatchStore.shared.settingsChanged(new, wasErased: wasErased) }
    }
}
