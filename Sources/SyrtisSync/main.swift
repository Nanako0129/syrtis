import Darwin
import Foundation
import PhoneSyncCore
import SyrtisSnapshot

// SyrtisSync write RECORD new|ACCOUNT,... < snapshot
// SyrtisSync delete RECORD
//
// The only program with access to the user's iCloud. It runs once, prints one
// line of fixed codes (`SyncAnswer`) and ends.

// The app stops it sooner. This is for the one the app left behind by quitting.
alarm(30)

func finish(_ answer: SyncAnswer) -> Never {
    FileHandle.standardOutput.write(Data(answer.line.utf8))
    exit(0)
}

guard let command = SyncCommand(arguments: Array(CommandLine.arguments.dropFirst())) else { finish(.init(.usage)) }
let record: UUID
var input = Data()
switch command {
case .write(let id, _):
    record = id
    // One byte more than allowed, so that too much is refused and not cut.
    input = (try? FileHandle.standardInput.read(upToCount: QuotaSnapshot.Limit.bytes + 1)) ?? Data()
case .delete(let id): record = id
}
finish(await SnapshotSync(CloudDatabase(record: record), now: Date()).run(command, input: input))
