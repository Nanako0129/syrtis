import AppKit

/// Whether anyone can see a Syrtis window right now.
///
/// An open window can go unseen for hours: Settings behind another app or on
/// another Space, or any window on a locked Mac. One left open overnight had
/// the quotas fetched every minute until morning.
@MainActor
enum WindowSight {
    /// The windows that show quotas. Set once at launch.
    static var windows: () -> [NSWindow?] = { [] }

    static var isSeen: Bool {
        isSeen(
            displayAsleep: CGDisplayIsAsleep(CGMainDisplayID()) != 0,
            locked: isScreenLocked,
            occlusion: windows().compactMap { $0 }.filter(\.isVisible).map(\.occlusionState))
    }

    nonisolated static func isSeen(
        displayAsleep: Bool, locked: Bool, occlusion: [NSWindow.OcclusionState]
    ) -> Bool {
        !displayAsleep && !locked && occlusion.contains { $0.contains(.visible) }
    }

    /// `loginwindow` sets the key while the lock screen is up; it is absent
    /// otherwise.
    private static var isScreenLocked: Bool {
        let session = CGSessionCopyCurrentDictionary() as? [String: Any]
        return session?["CGSSessionScreenIsLocked"] as? Bool ?? false
    }
}
