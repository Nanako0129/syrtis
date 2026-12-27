import Foundation
import PhoneSyncCore

/// Runs the helper that writes to the user's iCloud. Blocking: call off the
/// main thread. One at a time is up to `PhoneSyncMachine`.
struct PhoneSyncHelper: Sendable {
    enum Outcome: Equatable, Sendable {
        case answered(SyncAnswer)
        /// It ran and did not answer: killed, stopped by the system, or not
        /// making sense. A write it had begun can still arrive in iCloud, since
        /// a system service finishes it.
        case lost
        case notStarted
    }

    static let path = "Contents/Helpers/SyrtisSync.app/Contents"
    /// HOME and the names of the user; nothing the app was started with, such as
    /// a proxy, a key or a library to load.
    static let inheritedEnvironment = ["HOME", "USER", "LOGNAME", "TMPDIR"]

    let executable: URL
    var deadline: TimeInterval = 30

    /// Nil in a build that cannot sync: without the profile the system ends the
    /// helper at once, so its absence is the answer and nothing is tried.
    init?(app: URL = Bundle.main.bundleURL) {
        let contents = app.appendingPathComponent(Self.path)
        executable = contents.appendingPathComponent("MacOS/SyrtisSync")
        guard FileManager.default.isExecutableFile(atPath: executable.path),
            FileManager.default.fileExists(atPath: contents.appendingPathComponent("embedded.provisionprofile").path)
        else { return nil }
    }

    func run(_ command: SyncCommand, input: Data) -> Outcome {
        let source = ProcessInfo.processInfo.environment
        let environment = source.filter { Self.inheritedEnvironment.contains($0.key) }
        guard
            let result = try? SSHRunner.execute(
                path: executable.path, arguments: command.arguments, environment: environment,
                stdin: .data(input), timeout: deadline, maxStdout: 256, cancel: nil)
        else { return .notStarted }
        // What else it printed goes no further than this: it could be anything.
        guard result.end == .exited(0), let answer = SyncAnswer(line: result.stdout) else { return .lost }
        return .answered(answer)
    }
}
