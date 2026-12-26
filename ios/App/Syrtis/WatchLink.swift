import Foundation
import MobileCore
import WatchConnectivity

/// Hands the reader's settings to the Watch. The system keeps only the last ones
/// and delivers them when it can, which is all that is needed.
@MainActor
final class WatchLink: NSObject {
    private var wanted: WatchSettings?
    private var sent: WatchSettings?

    func start() {
        guard WCSession.isSupported() else { return }
        WCSession.default.delegate = self
        WCSession.default.activate()
    }

    func send(_ settings: WatchSettings) {
        wanted = settings
        deliver()
    }

    private func deliver() {
        guard let wanted, wanted != sent, WCSession.isSupported() else { return }
        let session = WCSession.default
        guard session.activationState == .activated, session.isPaired, session.isWatchAppInstalled else { return }
        if (try? session.updateApplicationContext(wanted.message)) != nil { sent = wanted }
    }

    /// Another Watch, or the app was installed there again: it has nothing yet.
    private func startOver() {
        sent = nil
        deliver()
    }
}

extension WatchLink: WCSessionDelegate {
    nonisolated func session(_ session: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: (any Error)?) {
        Task { @MainActor in deliver() }
    }
    nonisolated func sessionWatchStateDidChange(_ session: WCSession) { Task { @MainActor in startOver() } }
    nonisolated func sessionDidBecomeInactive(_ session: WCSession) {}
    nonisolated func sessionDidDeactivate(_ session: WCSession) { session.activate() }
}
