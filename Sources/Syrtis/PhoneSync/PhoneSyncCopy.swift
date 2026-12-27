import Foundation

/// What the settings say about sending to the iPhone. English is the catalog
/// key. The two lists are statements about privacy: they repeat section 4 of
/// what `SnapshotExporter` sends and leaves out, and change only with it.
enum PhoneSyncCopy {
    static let section = "iPhone"
    static let toggle = "Sync to iPhone"
    static let summary = "Your quotas and usage in the Syrtis app on your iPhone, through your own iCloud."
    static let unsupported = "This build can't sync. The app from the download page can."

    static let title = "Sync to iPhone?"
    static let whereTo = "This Mac keeps one encrypted record in your own iCloud. Syrtis has no server and can't read it. Its developer sees only anonymous records of when apps sync and on which system version."
    static let sent = "What is sent"
    static let sentItems = [
        "Quotas: service, plan, name and length of each quota, percent or credits left, times of reading, reset and running out, pace, and whether a login could be read",
        "Usage: cost and tokens per day, up to 400 days, and today's per model, by the names in your logs",
        "This Mac's name as written below, and its time zone",
        "Codes that tell accounts and computers apart and can't be turned back into names",
    ]
    static let kept = "What never leaves"
    static let keptItems = [
        "Passwords and login credentials", "Your projects, files and conversations", "Error messages",
    ]
    static let name = "This Mac's name"
    static let noName = "No name"
    static let accounts = "Include account names"
    static let accountsNote = "The email address, or the name of the login folder. Without it, accounts are only numbered."
    static let include = "Include linked devices"
    static let includeNote = "Their names and today's figures, and their usage of up to 370 days as part of your totals, are then in your iCloud too. If one belongs to somebody else, ask them first."
    static let look = "See exactly what is sent"
    static let looking = "Reading…"
    static let nothingYet = "There is no reading yet. Try again in a minute."
    static let cancel = "Cancel"
    static let start = "Start syncing"
    static let done = "Done"
    static let now = "Sync now"

    static let starting = "Sending for the first time…"
    static let synced = "Synced at %@"
    static let deleting = "Deleting this Mac's data from iCloud…"
    static let deleted = "Off. The iCloud account signed in now holds nothing from this Mac."
    static let removed = "Turned off, because the data was deleted from iCloud."
    static let notSent = "Not sent: %@"
    static let notDeleted = "Not deleted yet: %@ Syrtis keeps trying."

    static let noAccount = "this Mac is not signed in to iCloud."
    static let offline = "no connection."
    static let full = "your iCloud storage is full."
    static let denied = "iCloud is not allowed on this Mac."
    static let later = "iCloud is busy."
    static let failed = "something went wrong."
    static let noReading = "waiting for the first reading."
    static let tooLarge = "there is too much to send."
    static let earlierAccount = "the data is in the iCloud account used before. Sign in to that one."

    static let all =
        [
            toggle, summary, unsupported, title, whereTo, sent, kept, name, noName, accounts, accountsNote, include, includeNote, look,
            looking, nothingYet, cancel, start, done, now, starting, synced, deleting, deleted, removed, notSent,
            notDeleted, noAccount, offline, full, denied, later, failed, noReading, tooLarge, earlierAccount,
        ] + sentItems + keptItems

    static func text(_ problem: PhoneSyncMachine.Problem) -> String {
        switch problem {
        case .noAccount: noAccount
        case .offline: offline
        case .full: full
        case .denied: denied
        case .later: later
        case .failed: failed
        case .noReading: noReading
        case .tooLarge: tooLarge
        case .earlierAccount: earlierAccount
        }
    }

    /// The line under the switch, localized, and whether it asks for attention.
    static func line(_ status: PhoneSyncCoordinator.Status, time: (Date) -> String) -> (text: String, isProblem: Bool)? {
        switch status {
        case .unsupported: (unsupported.localized, false)
        case .phase(.off): nil
        case .phase(.starting): (starting.localized, false)
        case .phase(.synced(let date)): (synced.localized(time(date)), false)
        // Not yet read is how every launch begins.
        case .phase(.failing(.noReading, _)): (starting.localized, false)
        case .phase(.failing(let problem, _)): (notSent.localized(text(problem).localized), true)
        case .phase(.deleting): (deleting.localized, false)
        case .phase(.deletionWaiting(let problem)): (notDeleted.localized(text(problem).localized), true)
        case .phase(.deleted): (deleted.localized, false)
        case .phase(.removedByUser): (removed.localized, true)
        }
    }
}
