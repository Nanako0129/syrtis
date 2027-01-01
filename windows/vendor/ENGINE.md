# Shared Rust engine consumer

TokenBar for Windows consumes the public
[`Nanako0129/tokscale-core`](https://github.com/Nanako0129/tokscale-core)
repository through an immutable Git submodule. Shared parser, scanner, cache,
pricing, and aggregation changes land in the engine repository before either
app consumer advances its reviewed pin.

| Field | Value |
|---|---|
| Path | `vendor/tokscale-core` |
| Repository | `https://github.com/Nanako0129/tokscale-core.git` |
| Reviewed pin | `6158b341d36066f0b123afc0f654c2d98792822b` |
| Upstream and local-patch ledger | Immutable [`UPSTREAM.md`](https://github.com/Nanako0129/tokscale-core/blob/6158b341d36066f0b123afc0f654c2d98792822b/UPSTREAM.md) |

> **Warning:** Do not edit shared source on a consumer branch. Engine changes
> must pass review in `tokscale-core`; this repository then advances only the
> reviewed gitlink and runs the Windows consumer gates.

What each pin advance changed in the engine is recorded once, for both apps, in
[`docs/knowledge/vendor-tokscale.md`](../../docs/knowledge/vendor-tokscale.md).
This file keeps only what was measured or observed on Windows, under the pin it
was measured with. The longer text it held before 2026-12-23 is in git history.

## Current pin: `6158b341`, engine PRs #129 and #130 (summed records, projects)

Estimated cost goes down where one record sums several requests (Hermes, Zed,
Goose, Mux, Copilot Desktop, some Reasonix and Droid rows): it is priced at the
base rates. A compressed Codex rollout is not read beside its plain file. The
report of usage per project folder is new: the optional Projects page shows it
through `tb_projects_report`.

## Pin `3d635f89`, engine PR #128 (fewer cache writes)

No consumer change. A full refresh no longer writes the entries the live tail
holds, unless it writes their shard anyway or an earlier write failed; a
background thread writes them every 30 minutes. `tb_flush_caches` tries to write
the rest at a normal exit, which waits at most two seconds for it, and when the
Windows session ends. What is not written is parsed again at the next launch,
except turns that left their transcript before then. Not measured on Windows.

## Pin `c336ad60`, engine PR #127 (Grok Build 2.x sessions)

No consumer change. Grok Build 2.x usage is read from
`%USERPROFILE%\.grok\agent-host\sessions` as well. Not measured on Windows: no
Grok Build 2.x data was available there.

## Pin `6c4f9f22`, engine PR #126 (the saved scan is kept across an update)

No consumer change. `held-sources.bin` is still used after an update. All saved
databases are dropped only when the engine parses a database differently
(`DATABASES` in `held_file.rs`); the Claude and Codex sources stay even then. A
database whose own content changed is parsed again, as before. Not measured on
Windows.

## Historical: `d8892692`, engine PRs #124 and #125 (an empty `-wal` counts as absent)

No consumer change. SQLite deletes the `-wal` file when the last read-write
connection closes, and a read-only reader makes a new, empty one. The engine
took that for a change and parsed the database again. Not measured on Windows.

## Historical: `2d9d8ec9`, engine PRs #110 to #123 (pricing, Grok cost, refresh cost, unreadable sources)

Consumer changes made with this pin:

- `tb_flush_caches` (flush, then `save_held_sources`), called on the app's one
  quit path beside the remote agent's stop, both under one 2 s bound. A Windows
  sign-out or shutdown is not handled by the app and does not run it.
- Holding is turned on in the FFI entry guard. Since engine PR #123 it holds
  unchanged Claude and Codex sources on Windows too, on local NTFS volumes.
  Measured on 188 (2026-12-23) with a generated history of 16,500 files, one
  line added, median of three: graph 4.07 to 2.04 s, models 2.99 to 0.94 s,
  window usage 3.53 to 1.55 s, graph after a restart 4.67 to 3.00 s. The first
  graph of a process without a saved file takes 5.84 instead of 4.80 s. 126
  reports over 20 random edits had the same values as before.
- The graph cache is stamped with the time a compute started, and an older
  compute no longer replaces a newer entry.
- An incomplete graph (a source could not be read) is kept without its source
  token, so it is served for 30 s at most. A compute's start decides which graph
  is newer and its end how old it is.

## Historical: `ed38cd99`, engine PRs #94 to #99 (2026-12 upstream sync)

Measured on the x64 test machine (2026-12-06): release DLLs built from
Syrtis-Windows `413b7c50` (engine `d7a14751`) and from this change (engine
`ed38cd99`), each run with a fresh `TOKSCALE_CONFIG_DIR` holding a copy of
the live pricing files and `TOKSCALE_PRICING_CACHE_ONLY=1`, in the order old
cold, new warm on the old build's cache, new cold, old warm on the new
build's cache. The harness calls `tb_graph` for all time and writes one row
per date, client, provider and model for dates before the run day. This is
narrower than the twelve-output comparison of the earlier advances: the
model, hourly and agents reports were not compared.

| Client | Tokens before | Tokens after | Cost before | Cost after | Rows |
|---|---|---|---|---|---|
| `antigravity-cli` | 72,464,530 | 71,189,214 (−1,275,316, −1.76%) | $34.94 | $33.56 | 26, all changed |
| `opencode` | 1,290,378,670 | same | $426.14 | same | 118 → 117 (7 rows became 6) |
| `claude`, `codex`, `grok`, `dsh` | 29,734,165,514 | same | $21,290.74 | same | 386, identical |

Both new runs gave the same file, and so did both old runs, so the old build
still reads a cache directory the new build has written. Totals: 31.097
billion tokens and $21,751.82 before, $21,750.44 after. The `opencode` change
keeps every total and removes one row, which is what the prefix fold does;
which model ids merged was not inspected. The live tokscale and app
directories had the same 636 entries, sizes and write times before and after.

Not covered by this run: the test machine has no Copilot session-state data
visible in the result (no `copilot` client row before or after), so the new
source and the cache rebuild were not observed on real data; clients whose
data lives under the tokscale config directory (`antigravity-cache`,
`trae-cache`, Warp) and the app's extra scan paths are absent from both
sides, because the scratch config directories do not hold them; and sharing
with a linked device across the upgrade was not exercised by this
comparison.

## Historical: `d7a14751`, engine PR #92 (bounded shard load, context-less parse)

Measured on the x64 test machine (2026-11-22) with the SA-4a method: release
DLLs built from Syrtis-Windows `ba67ecd4` (engine `2378f31a`) and from this
change (engine `d7a14751`), each run with a fresh `TOKSCALE_CONFIG_DIR`
holding a copy of the live pricing files and `TOKSCALE_PRICING_CACHE_ONLY=1`,
in the order old cold, new warm, new cold, old warm. All twelve outputs per
run (`tb_refresh_graph`, `tb_model_report`, `tb_hourly_report`,
`tb_agents_report` for all time, 2025 and 2026) are equal across all four
runs once `generatedAt` is ignored and lists are compared as multisets: 31.1
billion tokens, $16,103.66, six clients with data. A copy with one output
token changed is reported as a difference. The live tokscale and app
directories were unchanged. The bounded loader itself is not reached from
this app, so no test here exercises it; the engine's own bounded-load tests
cover it.

## Historical: `2378f31a`, engine PR #91 (remote scan roots on Windows)

Measured on the x64 test machine (2026-11-21) with the SA-4a method: release
DLLs built from Syrtis-Windows `a2e1f8b5` (engine `51047602`) and from this
change (engine `2378f31a`), each run with a fresh
`TOKSCALE_CONFIG_DIR` holding a copy of the live pricing files and
`TOKSCALE_PRICING_CACHE_ONLY=1`, in the order old cold, new warm, new cold,
old warm. All twelve outputs per run (`tb_refresh_graph`, `tb_model_report`,
`tb_hourly_report`, `tb_agents_report` for all time, 2025 and 2026) are equal
across all four runs once `generatedAt` is ignored and lists are compared as
multisets: 31.1 billion tokens, $16,103.66, six clients with data (claude,
codex, opencode, grok, antigravity-cli, dsh). A copy with one output token
changed is reported as a difference. The live tokscale and app directories
were unchanged.

## Historical: `51047602`, engine PRs #89 and #90 (remote report lane)

This app does not call the remote lane yet (the Devices port, SA-4, is the
first consumer), so the local Graph, Models, Hourly and Agents reports should
be the same as at `e156d67c`. Measured on the x64 test machine (2026-11-21):
release DLLs of both pins, each run with a fresh `TOKSCALE_CONFIG_DIR` holding
a copy of the live pricing files and `TOKSCALE_PRICING_CACHE_ONLY=1`, in the
order old cold, new warm, new cold, old warm. All twelve outputs per run
(`tb_refresh_graph`, `tb_model_report`, `tb_hourly_report`, `tb_agents_report`
for all time, 2025 and 2026) are equal across all four runs once
`generatedAt` is ignored and lists are compared as multisets: 31.1 billion
tokens, $16,103.66, six clients with data (claude, codex, opencode, grok,
antigravity-cli, dsh). The live tokscale and app directories were unchanged.
Compared in list order, the rows inside a day's `clients` list and some rows
of the model report come back in a different order from one run to the next,
the old pin against itself included; that is existing behaviour, not this
advance (the cause was not traced here).

## Historical: `fc339e98`, the 2026-11 upstream sync (engine PRs #75 to #87)

- `ClientId` is unchanged (`clients.rs` is not in the diff), so
  `Fixtures/engine-client-ids.json`, the C# registry and the C header needed no
  edit. `engine_client_ids_match_the_fixture` passes on 188 without a fixture
  change. `crates/tb_core_ffi` compiled against the new engine and needed no
  production change.

- `CACHE_FORMAT_VERSION` stays 4 (`message_cache.rs:39`). Claude shards are
  written in an envelope of their own, `CLAUDE_CACHE_FORMAT_VERSION = 100`
  (`message_cache.rs:48`), on every target. Only the checkpoint inside it is
  macOS-arm64-only (`CLAUDE_CHECKPOINTS`, `sessions/claudecode.rs:737`), so on
  Windows the shards take the new envelope and pv 5 but never carry a
  checkpoint, and a grown transcript is still parsed from byte 0.

- `RESOLVER_CONTRACT_VERSION` is 5 (`source_context.rs:183`). The consumer
  grep for it is empty: nothing in `crates`, `src` or `include` binds a scope
  approval to it. The only persisted source-context id is the one
  `GraphSnapshotStore` writes into each snapshot envelope, where a differing
  id reads as `ContextMismatch` (`src/TokenBar.Core/GraphSnapshotStore.cs:104`), so by the code
  path the first launch after this update waits for the live pass instead of
  drawing the restored picture. Not observed on a Windows machine.

- On 188 (`win188`, lane `x4-pin`): `cargo test -p tb_core_ffi --locked`
  passes, 854 passed, 0 failed, 11 ignored, including
  `engine_client_ids_match_the_fixture`. `cargo clippy -D warnings` still
  fails, with the same 28 lib / 31 test errors, the same multiset of messages,
  on the commit before this pin (`dcf1b68`) and on this one; all are in
  `crates/tb_core_ffi`, none in the engine, none from this advance.
  `dotnet test` (TokenBar.Core.Tests) passes, 2288 passed, 0 failed, 0
  skipped, and `build-app` (`dotnet build src/TokenBar.App`, x64, win-x64)
  succeeds with 0 warnings and 0 errors. The gates ran on the gitlink and
  `Cargo.lock` of this commit; this document was edited afterwards.

- Not compared against a real Windows corpus: no before/after totals were run
  on Windows. The figures below that carry numbers come from the engine's
  ledger or from macOS measurements and say so.

### Release-note items

These are the items the next Windows release that carries this pin should
state. The repository keeps no unreleased-notes file; `release-notes/` at the root
holds one file per released version, for both apps.

1. **Claude is re-parsed once.** The first scan after updating re-parses every
   Claude transcript once (Claude `parser_version` 4 → 5). By the code path
   (`message_cache.rs:1573-1580`) the upgrade loses nothing: an entry on an
   older Claude `parser_version` is migrated rather than dropped, so turns that
   only the cache still holds survive. Observed on 188 (2026-11-04, X4 build, real
   cache): the first launch rewrote all 246 non-empty pv4 shards as pv5 within about
   10.6 s of launch, the next launch rewrote none, and no crash or error-log entry
   appeared. Whether any cache-only turn was kept was not checked (totals were not
   compared). On macOS the same step took 25 to 27 s for 256 shards. Claude input tokens fall because input is now taken from the
   line that carries the cache split instead of the larger of a prompt
   snapshot and the split (#77): on the maintainer's Mac, Claude only, input
   47,960,589 → 19,631,634 (-59.1%) and cost -0.23%, the change confined to
   two Claude Code rows routed to non-Claude models. The size depends on the
   corpus. Not measured on Windows.
2. **Going back to an older version loses cache-only Claude history unless the
   cache is backed up before pressing Install in the update dialog.** The
   updater relaunches the new build at once, so afterwards it is too late. See
   the procedure below.
3. **Goose usage is detected on Windows.** A Goose database at
   `%APPDATA%\Block\goose\data\sessions\sessions.db` is now found; it is
   ranked after an explicit `GOOSE_PATH_ROOT` and before the XDG and legacy
   candidates, so a stale leftover cannot mask it. `GOOSE_PATH_ROOT` itself
   behaves as before (UPSTREAM.md, decision D7). 0 → N for a profile with that
   file; not seen on a Windows machine, because 188 has no Goose data.
4. **Pricing.** Rows with a Google provider hint are priced from Google's own
   `gemini/<model>` entry; the hinted vendor's own root row wins over a longer
   reseller row; Antigravity `gemini-3.8-flash-*` route labels fold onto
   `gemini-3.8-flash`. Engine measurement on the maintainer's data, one frozen
   pricing snapshot: total -$521.12 (-1.54%), anthropic -$452.16
   (`claude-sonnet-5-5`), openai -$68.97 (`gpt-5.3-codex`), google and xai 0;
   tokens and messages identical. One machine, not re-measured on Windows. The
   memo (#84) leaves output byte-identical. Cached Claude, Muse, DSH, Junie and
   OpenCodeReview messages keep their old folded-label names until re-parsed.
5. **Other clients move.** Roo Code and Kilo Code (and Cline) are read under
   `%APPDATA%\Code\User\globalStorage\<extension-id>\tasks` (`scanner.rs:970-986`), and their cost is
   the extension's own; Hermes and Qwen totals drop where reasoning and cached
   prefix had been counted twice; Droid replies are counted on their own
   dates. Roo, Kilo, Cline, Droid and Qwen re-parse once. None of this was
   compared against Windows data.

### Windows backup and rollback of the Claude cache (D8)

An engine at Claude `parser_version` 4 reads a pv 5 shard as stale and
rewrites it from an empty map, dropping the Claude turns that only the cache
still holds; an engine without the format 100 envelope does the same
(`message_cache.rs:46-47` says "rolling back needs the Claude-cache backup";
`message_cache.rs:1573-1574`: a downgrade cannot be migrated). The only way
back is a backup taken before the new build first scans.

Which releases this covers: v0.3.0 (pins `d6512f5`, Claude pv 4) up to and
including v1.3.0 (pins `2d64ec42`, Claude pv 4); `ClientId::Claude => 4` at
both pins (`message_cache.rs`), and no advance in between moved it (see the
sections below). v0.1.0 to v0.2.2 (v0.2.2 pins `84e0d66`) predate the
format 4 / pv 4 layout, so v0.3.0 is the oldest version this procedure can
roll back to.

Where the cache is, derived from the engine:

| Step | Source |
|---|---|
| The app does not set `TOKSCALE_CONFIG_DIR` (only tests and CI do), so unless the user set it, the engine's default applies | `paths.rs:55-59` (the override), `paths.rs:52` (doc: Windows is `dirs::config_dir().join("tokscale")`), `paths.rs:68-70` (the code) |
| `dirs::config_dir()` on Windows is the Roaming AppData known folder (FOLDERID_RoamingAppData), so the config root is `<ApplicationData>\tokscale`, usually `%APPDATA%\tokscale`. The commands below ask Windows for that folder instead of reading the environment variable | `dirs` 5 (`Cargo.toml:36`); `clients.rs:93-95` states default Windows scans read "the same %APPDATA% root used by cache writers"; `docs/lite-distribution.md:18` |
| The cache is `<config>\cache` | `paths.rs` `get_cache_dir` (`<config_dir>/cache`) |
| Shards are under `source-message-cache-v2`, one folder per client namespace | `message_cache.rs:57`, `message_cache.rs:2101-2103` |

So the folder to keep is
`<ApplicationData>\tokscale\cache\source-message-cache-v2\claude\` (or
`<TOKSCALE_CONFIG_DIR>\cache\source-message-cache-v2\claude\` when that
variable is set to a non-empty value; then set `$claude` below to it). Seen on
188 (read-only listing): that folder holds 256 files `shard-00.bin` to
`shard-ff.bin`, and the first bytes of each are `04 06 63 6c 61 75 64 65 04`,
that is format 4, the string `claude`, `parser_version` 4. A shard written by
this pin starts `64 06 63 6c 61 75 64 65 05` (format 100, `claude`, pv 5),
which is what `bincode::options()` writes for the envelope fields at
`message_cache.rs:2474-2485`. The first bytes do not prove a restore: a pv 4
engine that rebuilt a shard from an empty map writes the same
`04 06 63 6c 61 75 64 65 04`. The restore is therefore checked by comparing the
restored folder with the backup, not by looking at the header.

Windows PowerShell 5.1 and PowerShell 7 both run these commands. They were
exercised on 188 against a scratch folder (backup equals source and a changed
file shows as a difference; restore leaves no nested `claude\claude`; running
the restore twice gives the same result); not against a real Claude cache.

Setup, used by both procedures (paste it first in each PowerShell window):

```powershell
$claude = Join-Path ([Environment]::GetFolderPath('ApplicationData')) 'tokscale\cache\source-message-cache-v2\claude'
$h = { param($d) Get-ChildItem -LiteralPath $d -File | Sort-Object Name | ForEach-Object { '{0} {1}' -f (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash, $_.Name } }
```

Backup, before pressing Install in the update dialog. The in-app updater
quits Syrtis and relaunches the new build at once
(`src/TokenBar.App/UpdateFlow.cs:219-222`, `restart: true`), so there is no
moment between the update and the first scan in which to back up. A user who
has already updated can no longer back up the pv 4 shards: the first scan has
rewritten them.

1. Quit Syrtis (tray menu, Quit) and any other program that uses the tokscale
   engine, such as a `tokscale` CLI, then run the setup above.
2. Copy to a new, dated destination outside `...\tokscale\cache`. The
   destination does not exist yet, so the copy cannot nest and an earlier
   backup is never overwritten:

   ```powershell
   $backup = Join-Path $env:USERPROFILE ('syrtis-claude-cache-backup-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
   Copy-Item -Recurse -LiteralPath $claude -Destination $backup
   Compare-Object (& $h $claude) (& $h $backup)
   $backup
   ```

   `Compare-Object` printing nothing means the copy matches file for file
   (SHA-256 and name). Note the printed `$backup` folder name; the restore
   needs it. Optionally, also write down the Claude totals shown before the
   update.
3. Only then press Install.

Rollback to an older Syrtis (v0.3.0 or later), in this order:

1. Quit every program running the new engine: this Syrtis, a test build, any
   other tokscale build that writes the cache. The cache lock is advisory and
   taken only when the engine saves, so a running pv 5 process re-parses the
   restored pv 4 entries and writes them back as pv 5. Do not start the older
   Syrtis yet.
2. Run the setup, then set `$backup` to the folder the backup printed, and
   restore:

   ```powershell
   $backup = Join-Path $env:USERPROFILE 'syrtis-claude-cache-backup-<the stamp printed by the backup>'
   & {
     if (Test-Path -LiteralPath $claude) { Remove-Item -Recurse -Force -LiteralPath $claude -ErrorAction Stop }
     if (Test-Path -LiteralPath $claude) { throw 'claude folder still exists; quit every Syrtis/tokscale process and retry' }
     Copy-Item -Recurse -LiteralPath $backup -Destination $claude -ErrorAction Stop
   }
   Compare-Object (& $h $backup) (& $h $claude)
   ```

   `claude` is removed first and then recreated as a copy of the backup, so
   the result is `...\claude\shard-00.bin`, never `...\claude\claude\...`. The
   backup is only read, so the step can be run again and gives the same
   result. If a shard is still held open, `Remove-Item` stops the block
   (`-ErrorAction Stop`) before anything is copied, so a partial delete never
   turns into a nested `claude\<backup>` copy. The three lines sit in one `& { }`
   block so the first error ends all of them, also when pasted into a console.
3. Check that `Compare-Object` printed nothing. If it printed anything, do not
   start the older Syrtis; repeat step 2.
4. Install and start the older Syrtis. Optionally compare its Claude totals
   with the ones written down before the update.

The shard header (`04 06 63 6c 61 75 64 65 04`) is not a restore check, see
above.

Without a backup the loss is accepted. A pv 4 build that runs on the same
profile after a pv 5 build has written the cache drops the cache-only turns on
every scan, so do not run an older Syrtis or tokscale against this profile
between the update and the restore.

Known limit: neither the app nor the engine takes this backup, and a pv 5
build shares the one cache folder with older builds instead of using a cache
directory of its own. Both were considered and not done (user decision D1,
2026-11-02); the procedure above is the only protection.

## Historical: `15204f4e`, Antigravity extension client (engine PRs #70, #71, #73)

- Measured on this advance: `crates/tb_core_ffi` needed no production change.
  On 188, `cargo test -p tb_core_ffi --locked` passes (772 passed, 7 ignored,
  including `engine_client_ids_match_the_fixture`) and `dotnet test` passes
  (2238). `cargo clippy -D warnings` fails with the same 27 lib / 30 test
  errors on `d189b82` (before this pin), in files this advance does not touch.
  Not compared against a real Windows corpus.

## Historical: `2d64ec42`, DeepSeek Harness client (engine PR #66)

- The source-context descriptor moves: it includes every client's id, root
  and pattern, and the engine's macOS and Linux goldens change with it. By the
  code path (`GraphRequestCoordinator` keys `GraphSnapshotStore` on the
  source-context id), the first launch after this update finds no matching
  snapshot and waits for the live pass instead of drawing the restored
  picture. Not observed on a Windows machine.

- Not compared against a real Windows corpus: the DeepSeek Harness data used
  to check this advance was recorded on the maintainer's Mac.

## Historical: `fcb85923`, Grok Bot attribution (engine PRs #68, #69)

- Effect on figures: the events whose model starts with `grok-bot` move from
  client `cursor` to client `grok-bot`. Cursor totals drop by exactly those
  events (tokens, messages, cost); "Grok Build & Bot" gains exactly them; the
  all-clients total is unchanged. Covered hermetically by
  `model_report::tests::grok_bot_usage_moves_from_cursor_to_the_grok_tab`
  (fails on `8fc63ced`, passes here). Not compared against a real Windows
  corpus.

## Historical: `8fc63ced`, Cursor usage-events JSON (engine PRs #65, #67)

- Effect on figures: Cursor usage that exists only as `usage.json` is now
  counted, in tokens and cost. CSV-only installs are unchanged, covered by a
  control in `model_report::tests::cursor_usage_json_and_csv_reach_the_report`.
  Not compared against a real Windows corpus.

## Historical: `726efd70`, lazy cache namespaces (engine PRs #63, #64)

- Memory, as measured in #63 on macOS (warm scan, maintainer corpus snapshot,
  frozen pricing, median of 3; warm peak RSS before → after): all clients
  329.0 → 301.9 MiB (−8.2%), cursor only 153.2 → 17.8 MiB (−88%), claude only
  218.1 → 148.6 MiB (−32%), codex only 219.9 → 155.4 MiB (−29%). Cold scans
  are unchanged. All clients drops only 8% because the Claude namespace stays
  resident while the Codex lane runs; reordering the lanes is recorded in
  `UPSTREAM.md` as the next candidate. These figures were not re-measured on
  Windows.

## Historical: `6712ed8a`, the 2026-10-02 upstream sync (engine PRs #41–#62)

- Oh My Pi usage moves from `pi` to `omp` (#62): the `pi` client no longer
  scans `~/.omp/agent/sessions`. Totals are unchanged when the two trees share
  no records. A record present under both `~/.pi` and `~/.omp` (a session
  copied during a move, say) used to count once in `pi` and now counts once in
  each client, as upstream: there is no cross-client dedup. The same holds for
  a session under both the Pi root and the Kimchi or Senpi root. Kimi Desktop ("Kimi Work")
  sessions are scanned as Kimi on Windows and macOS (#56; `%APPDATA%` or the
  relocated `shareDir` when environment roots are on).

## Ownership

| Owner | Surface |
|---|---|
| `tokscale-core` | Shared Rust source, tests, standalone lock and CI, upstream baseline, and local-patch ledger |
| TokenBar for Windows | Gitlink, root `Cargo.lock`, `crates/tb_core_ffi`, C header, C# bridge, application, and packaging wiring |

## Checkout

Clone recursively:

```bash
git clone --recurse-submodules https://github.com/Nanako0129/syrtis.git
```

Initialize an existing checkout before building:

```bash
git submodule update --init --recursive
```

The submodule must be clean, and its checked-out `HEAD` must equal the
superproject gitlink.
