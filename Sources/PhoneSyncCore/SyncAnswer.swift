import Foundation

/// What the app asks of the helper. Both sides use this one definition; there
/// is deliberately no command that gives back what is stored.
public enum SyncCommand: Equatable, Sendable {
    /// `writtenIn`: the iCloud accounts this Mac has written to since the user
    /// turned sync on. In one of them a missing record was deleted by the user.
    case write(record: UUID, writtenIn: [String])
    case delete(record: UUID)

    public var arguments: [String] {
        switch self {
        case .write(let record, let accounts):
            ["write", record.uuidString, accounts.isEmpty ? "new" : accounts.joined(separator: ",")]
        case .delete(let record): ["delete", record.uuidString]
        }
    }

    public init?(arguments: [String]) {
        guard arguments.count >= 2, let record = UUID(uuidString: arguments[1]) else { return nil }
        switch (arguments[0], arguments.count) {
        case ("write", 3):
            let accounts = arguments[2] == "new" ? [] : arguments[2].components(separatedBy: ",")
            guard accounts.allSatisfy(SyncAnswer.isAccount) else { return nil }
            self = .write(record: record, writtenIn: accounts)
        case ("delete", 2): self = .delete(record: record)
        default: return nil
        }
    }
}

public enum SyncCode: String, Error, CaseIterable, Sendable {
    case written
    /// The stored reading is newer: nothing was written.
    case older
    /// The user deleted the record or its zone: nothing was written.
    case removed
    /// Deleted, and looked for afterwards.
    case absent
    /// Still there after deleting it.
    case present
    case noAccount, offline, full, denied, misconfigured, later
    /// The input is not a snapshot, or the command is not one.
    case invalid, usage
    case failed
}

/// The one line the helper prints: a fixed code and the account, hashed.
public struct SyncAnswer: Equatable, Sendable {
    public var code: SyncCode
    /// Nil when the helper stopped before it knew one, and so before it could
    /// have changed anything.
    public var account: String?

    public init(_ code: SyncCode, account: String? = nil) {
        self.code = code
        self.account = account
    }

    public var line: String { "\(code.rawValue) \(account ?? "-")\n" }

    public init?(line: Data) {
        guard let text = String(data: line, encoding: .utf8), text.hasSuffix("\n") else { return nil }
        let parts = text.dropLast().components(separatedBy: " ")
        guard parts.count == 2, let code = SyncCode(rawValue: parts[0]) else { return nil }
        guard parts[1] != "-" else {
            // These speak about an account's record.
            if [.written, .older, .removed, .absent, .present].contains(code) { return nil }
            self.init(code)
            return
        }
        guard Self.isAccount(parts[1]) else { return nil }
        self.init(code, account: parts[1])
    }

    static func isAccount(_ text: String) -> Bool {
        text.utf8.count == 32 && text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
}
