import Foundation

// Usage per project folder on this Mac (`tb_projects_report`).

public struct ProjectModelEntry: Decodable, Sendable {
    public let model: String
    public let provider: String
    public let total: Int64
    public let cost: Double

    public var key: String { "\(model)|\(provider)" }
}

public struct ProjectEntry: Decodable, Sendable {
    public enum Kind: String, Decodable, Sendable {
        case project
        /// Folders the system clears by itself.
        case temporary
        /// The client records no folder, or this message had none.
        case none
    }

    public let key: String
    public let kind: Kind
    public let name: String
    public let path: String?
    /// Linked worktrees counted into this project.
    public let worktrees: Int
    /// The project's name, where the row is one worktree of it.
    public let worktreeOf: String?
    public let clients: [String]
    public let total: Int64
    public let cost: Double
    public let messages: Int
    public let models: [ProjectModelEntry]

    public var title: String { worktreeOf.map { "\($0) / \(name)" } ?? name }
}

public struct ProjectsReport: Decodable, Sendable {
    public let entries: [ProjectEntry]

    public init(entries: [ProjectEntry]) { self.entries = entries }
}
