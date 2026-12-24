#ifndef CTB_H
#define CTB_H

#include <stdint.h>

// C-ABI surface of crates/tb_core_ffi. Every function returns a heap-allocated
// NUL-terminated JSON string that must be released with tb_free.
//
// Envelope: every entry point except tb_probe returns
//   {"ok":true,"data":<payload>}   on success
//   {"ok":false,"err":"..."}       on failure
// Payload fields use the Tauri frontend's camelCase contract. In particular,
// AgentUsagePayload is `{generatedAt, publicationGeneration?, agents,
// opencodeSubscriptions}` (the subscription array is omitted when empty).
// `publicationGeneration` is an additive optional Rust `u64` JSON integer for
// generated payloads; demo/legacy payloads omit it.
// Rust assigns it with a checked increment at process-wide publication-gate
// entry before the complete provider run; exhaustion returns an outer error
// rather than repeating a generation. The gate orders generations and pointer
// creation, but is released before `tb_agent_usage` returns and therefore does
// not promise C return order. Swift's shared MainActor publication coordinator
// rejects a lower generation for dashboard, Settings, tray, and snapshot
// consumers. AgentUsage snapshots may additionally carry the additive optional
// camelCase field
// `transportDiagnostic?: {category, status?, osCode?}`. `error` remains the
// user-visible provider status and may coexist with last-good windows;
// `transportDiagnostic` is the only provider failure detail permitted in the
// public Unified Log. Its `category` is limited to timeout/dns/tls/
// connectionRefused/connectionReset/connect/request/responseBody/rateLimited/
// serverError. `rateLimited` accepts only status 429; `serverError` accepts only
// 500...599. HTTP categories do not carry `osCode`; non-HTTP categories do not
// carry `status`. `osCode`, when present, is a 32-bit OS error integer. Neither
// field carries token, header,
// body, URL/query, email, account ID, credential path, or free-form cause data.
// Other report payloads retain their existing camelCase shapes from the Tauri
// contract. Adding these fields does not change C function signatures, ownership,
// ABI, or any other wire fields. Each v3 quota window uses
// `{cardId, label, usedPercent, remainingPercent, resetsAt, resetText,
// windowMinutes, paceStatus, historicalPace}`. `paceStatus` is required and
// carries `{state, windowKey, durationSeconds, durationSource, completeCycles,
// reason}`; positive durationSeconds is the pace calculation source of truth,
// while windowMinutes is compatibility output derived by integer division.
// historicalPace is present only for `available` and carries one coherent Rust
// result: `{expectedUsedPercent, etaSeconds, willLastToReset,
// runOutProbability}`. A legacy payload missing the entire paceStatus key is
// not eligible for an implicit Linear fallback. ETA/risk remain optional inside
// an available historical result. Other report payloads retain their existing
// camelCase shapes from the Tauri contract.
// tb_probe keeps its Phase 0 top-level shape (no "data" wrapper):
// {"ok":true,"messages":N,"opencodeDb":{...}} / {"ok":false,"err":...}.
// opencodeDb = {"settingsFile":"absent"|"ok"|"tooLarge"|"unreadable"|
// "invalidJson","handedToEngine":N,"issues":[{"source":"env"|"file","index":i,
// "reason":"notAbsolute"|"emptyEnv"|"badFileName"|"missing"}]} reports what the last read
// of the user's OpenCode DB settings (OPENCODE_DB, tokscale settings.json
// scanner.opencodeDbPaths) found. index is the zero-based position within that
// source's list; "notAbsolute" and "emptyEnv" are withheld from the engine, the other
// reasons are paths it will probably skip. No path crosses the ABI. OPENCODE_DB is
// read as opencode does (packages/cli/src/database-path.ts): a relative value
// is resolved against opencode's data dir, the exact string ":memory:" names
// no file; an exactly empty value is ignored by our own choice and reported as
// "emptyEnv". settings.json entries must be absolute.
// Visibility: only tb_probe callers (Smoke, tests) and stderr see these; the
// WinUI app does not call tb_probe and a GUI process discards stderr, so UI
// surfacing is a deferred product decision.
//
// `year` parameters may be NULL or "" for the all-time view, otherwise a
// 4-digit year string ("2026"). All calls are blocking; tb_agent_usage also
// performs network requests — invoke from a background thread.

// Smoke probe: total locally parsed messages.
char *tb_probe(void);

// Contribution graph (UsagePayload). Serves a <=30s-old cached payload.
char *tb_graph(const char *year);
// Contribution graph, local-first per call: bypasses pricing resolution and the
// authoritative year-only graph cache. Provider-reported costs remain intact.
char *tb_graph_local_first(const char *year);
// Contribution graph, always recomputed (cache refreshed as a side effect).
char *tb_refresh_graph(const char *year);
// Writes to disk the parse results live-tail ticks still hold in memory, and
// the parsed Antigravity databases for the next launch. Call before a normal
// exit; takes the cache lock and rewrites the affected shards.
void tb_flush_caches(void);

// Per-model report (ModelReport).
char *tb_model_report(const char *year);
// Per-hour report (HourlyReport). `clients` = comma-joined canonical ids to
// restrict to, or NULL/empty for all clients (filtered in the streaming scan).
char *tb_hourly_report(const char *year, const char *clients);
// Per-(sub-)agent report (AgentsReport). `clients` as in tb_hourly_report.
char *tb_agents_report(const char *year, const char *clients);

// Source configuration identity. Stable while the scan roots are; it changes
// when tb_set_extra_scan_paths replaces them, so read it again after that
// call rather than once per process. Success uses the standard
// envelope with `data` equal to exactly `sc1:` plus 64 lowercase hex digits.
// Failure is the fixed redacted `sourceContextUnavailable`; no path, descriptor,
// panic payload, or native cause crosses this boundary. The ID is not a secret
// and must not be written to normal diagnostics, UI, or Smoke output.
char *tb_source_context_id(void);

// Source-generation-aware hourly/Agents filter parity diagnostic. The graph
// client list is derived from a fresh graph and all reports are bracketed by
// one opaque local-source token sequence. The success payload contains only
// lower-camel status values (match/mismatch/sourceChanged/tokenUnavailable),
// bounded report aggregates, and presentClientCount; it never exposes source
// paths, raw messages, cache data, credentials, providers, models, agents, or
// workspaces. A token probe failure is a successful tokenUnavailable result;
// graph/report/mapping/serialization failures use the normal outer error
// envelope. All calls are blocking and must be made off the main thread.
char *tb_filter_parity_probe(void);

// Live trace buckets over the trailing window (array of TraceBucket;
// snake_case fields, e.g. tokens_per_min). Lazily re-parses at most every 10s.
char *tb_usage_trace(int64_t window_secs);
// Live rate: {"tokensPerMin": <number>} (10-minute-window average).
char *tb_tokens_per_min(void);

// OAuth quota cards (AgentUsagePayload) for codex/claude/antigravity/copilot/grok.
// Network-bound; per-provider failures are reported inside each snapshot.
// Claude can appear more than once: the primary card has no accountKey; each
// configured config directory and the Claude Desktop login ("claude-desktop")
// carry one. A card of the same account as an earlier card is merged away.
char *tb_agent_usage(void);

// Persisted quota-pace history for the quota lens, one entry per stored series:
// [{providerId, accountScope, windowKey, samples:[{resetAt, durationSeconds,
//   durationSource, usedPercent, sampledAt, origin, isActiveGroup}]}].
// Identity is the store's own triple; cardId/label are not in the store and are
// joined consumer-side on (clientId, paceStatus.windowKey). `isActiveGroup` is
// always emitted and is the producer's answer to whether the sample belongs to
// the cycle still running — a consumer cannot derive it, because the series'
// active reset is the raw provider value while stored samples are normalized.
// Disk-bound (call off the UI thread) and strictly read-only: unlike the
// recording path, this never quarantines, locks, or rewrites the store. A
// missing history file is an empty array; an unparseable one is an error
// envelope.
char *tb_quota_history(void);

// Per-message usage rows inside the absolute interval [from_ms, until_ms)
// (WindowUsage: {messages:[{timestamp,client,providerId,modelId,input,output,
// cacheRead,cacheWrite,reasoning,cost,isTurnStart}], undatedCount,
// processingTimeMs}). No bucketing and no attribution — attribution is applied
// C#-side, since it is the user's own declaration. Backs the quota lens's
// per-cycle folds, which need usage scoped to one quota cycle's observed span
// (HourlyReport's hour buckets and tb_usage_trace's trailing live window can't
// slice an arbitrary five-hour cycle). Expensive: an unbounded window scans
// the whole local corpus, so this is never a call the UI thread should make
// directly. Cached per (account_key, from_ms); until_ms is NOT quantised and
// is NOT part of the cache key. A poll-every-60s caller gets a cache hit on every
// call after the first through a source-change-token probe — see the
// tb_core_ffi window_usage module. account_key is NULL for the primary Claude
// account (its window excludes every registered extra account's roots), or an
// extra account's config directory exactly as registered (its window reads
// only that account's registered roots; none registered is an error, never an
// empty window). The cache is per (account, from_ms).
char *tb_window_usage(const char *account_key, int64_t from_ms, int64_t until_ms);

// Replace the extra scan-root registry with {"<client>":["<path>",...]}
// ("claude", "pi", "dsh"; absolute drive paths, e.g. an extra account's
// <dir>\projects and <dir>\transcripts, or a Pi or DeepSeek Harness sessions
// folder); {} clears it. The next report scans the new roots.
// Success data: {"registeredCount":N,"rejected":[{"client","index","reason"}],
// "unreadable":[{"client","index","reason":"unreadable"}]}. Errors and reasons
// are fixed codes (a claude root at, under or above one already accepted is
// overlappingRoot; pi and dsh roots may overlap and are not capped); the
// input is never echoed. On error nothing changed.
char *tb_set_extra_scan_paths(const char *json);

// Replace the registry of extra Claude config directories (CLAUDE_CONFIG_DIR
// accounts) with a JSON array of absolute drive paths; [] clears it. Each
// directory becomes its own Claude card (accountKey = the directory) on the
// next tb_agent_usage, with the login in <dir>\.credentials.json and no other,
// and only when the directory is on a fixed drive (a mapped drive is still
// accepted here and scanned; its card shows a fixed "not on a local fixed
// drive" error). Once expired, that login is renewed at platform.claude.com and
// written back to the same file. Success data:
// {"registeredCount":N,"rejected":[{"index":i,"reason":code}]}. Errors and
// reasons are fixed codes: empty, unsupportedPath, rootDirectory,
// invalidComponent, homeDirectory (the home folder itself), defaultConfigDir
// (the primary's <home>\.claude or a folder above it), primaryScanRoot (at,
// under or above a <home>\.cc-mirror root the primary scans; read from disk,
// so call off the UI thread), duplicate, limitExceeded. A directory nested in
// another is allowed. The input is never echoed. On error the registry is
// unchanged.
char *tb_set_claude_config_dirs(const char *json);

// Pre-save check for one extra Claude config directory:
// {"candidate":"<dir>","existing":["<dir>",...]} -> data {"reason":null} or
// {"reason":"<code>"}: tb_set_claude_config_dirs's code for that position,
// else tb_set_extra_scan_paths's for the account's projects/transcripts:
// defaultConfigDir (under <home>\.claude) or overlappingRoot (at, under or
// above a root of an account already in the list). Changes no
// registry and reads only <home>\.cc-mirror, never the candidate; call off the
// UI thread. The input is never echoed.
char *tb_validate_claude_config_dir(const char *json);

// Replace the registry of credential reads the user has agreed to with
// {"<client>":true|false} (only "grok-bot"); {} clears every grant. In-memory,
// empty at launch: the caller re-applies the stored answer before the first
// tb_agent_usage. Without a grant the grok-bot card has source
// "keychain-consent" and the Grok Bot desktop login is not read (Windows shows
// no OS prompt; this is the only gate). Success data:
// {"grantedCount":N,"rejectedCount":M}. Errors are fixed codes (nullPayload,
// invalidUtf8, invalidJson); the input is never echoed. On error nothing
// changed.
char *tb_set_keychain_consent(const char *json);

// Replace the registry of captured Antigravity accounts with
// [{"key":"<64 lowercase hex>","label":"..."}]; [] clears it. Each entry
// becomes its own Antigravity card (accountKey = key) after the primary on
// the next tb_agent_usage. Success data: {"registeredCount":N,"rejected":
// [{"index":i,"reason":"..."}]}; malformed JSON is invalid_accounts_json and
// changes nothing. Holds no secret.
char *tb_set_antigravity_accounts(const char *json);

// Bind agy's current account for the next tb_agent_usage calls:
// {"key":"<64 lowercase hex>","marker":"<agy login marker>"} sets, NULL or
// {"key":null} clears. marker is what tb_antigravity_login_marker returns for
// a present login (non-zero decimal FILETIME; "absent" is refused). Success
// data: {"bound":true|false}. Any other input clears the binding first, then
// fails with a fixed code (invalid_binding_json, invalid_key, invalid_marker);
// the input is never echoed. Read only while Tiers 2 and 3 are both on, and
// only when the key is a registered captured account and agy's live login
// marker, read before the fetch, equals marker. That account is then fetched
// first, and the primary Antigravity card's OAuth route (reached only after
// agy, and the local IDE route when on, have failed) is replaced by that
// account's result only when all of these hold at the decision point:
// (a) Tiers 2 and 3 are both still on (read again there); (b) the OAuth route
// ended in a Terminal failure (a success, or a Transient failure, passes
// through unchanged, and a Transient keeps its own last-good); (c) agy's
// login marker read there equals the one read before the fetch (an absent or
// unreadable marker never matches); (d) the captured account's own raw result
// is a success with at least one quota window (not a last-good stand-in). The
// replacement has source "oauth" with agyLoginMarker. Holds no secret.
char *tb_set_antigravity_binding(const char *json);

// Allow or forbid the primary Antigravity card's OAuth routes (Tier 2, macOS
// #596/#605): oauth_creds.json, token refresh, OAuth client scan and Google's
// Code Assist endpoints, plus (with Tier 3 also on) the bound captured-account
// substitution and its agy login-marker read. It does not gate the agy CLI
// (Tier 0), which Tier 2 follows. {"allowed":true|false}; NULL turns them off,
// which is also every process's default. Success data:
// {"allowed":true|false}. Any other input turns them off first, then fails
// with invalid_remote_fallback_json; the input is never echoed.
char *tb_set_antigravity_remote_fallback(const char *json);

// Allow or forbid the primary Antigravity card's local IDE route (Tier 1):
// finding the IDE's language_server process and calling its loopback RPC.
// When on, it is tried first, and agy only when it misses (when off, agy is
// first). {"allowed":true|false}; NULL turns it off, which is also
// every process's default. Success data: {"allowed":true|false}. Any other
// input turns it off first, then fails with invalid_local_ide_rpc_json; the
// input is never echoed.
char *tb_set_antigravity_local_ide_rpc(const char *json);

// Allow or forbid Antigravity captured accounts (Tier 3): capture, automatic
// capture, per-account polling and (with Tier 2 also on) the bound
// substitution. Off: tb_antigravity_capture and tb_antigravity_auto_capture
// fail with captured_accounts_disabled, and each registered account is a
// paused card; tb_antigravity_remove and tb_antigravity_account_presence are
// not gated. {"allowed":true|false}; NULL turns it off, which is also every
// process's default. Success data: {"allowed":true|false}. Any other input
// turns it off first, then fails with invalid_captured_accounts_enabled_json;
// the input is never echoed.
char *tb_set_antigravity_captured_accounts_enabled(const char *json);

// Copy agy's current Google login (Credential Manager
// gemini:antigravity-unified, else gemini:antigravity; read only) into a
// Syrtis generic credential com.nyanako.tokenbar.antigravity-account:<key> (persist local machine),
// after a refresh at Google: with a stored id_token, the client named by its
// aud, the secrets found next to that client id tried until one is accepted;
// for agy 1.4.x's login (no id_token, only id_token_email), the candidate
// clients from agy's files tried in turn until one succeeds. Both stop on a
// transport failure (refresh_unreachable), which includes HTTP 429 and 5xx
// answers even with an OAuth error body. The agy 1.4.x search goes on only
// after an OAuth error answer; it stops on a 2xx without access_token, even
// one carrying an error field (invalid_credential_format), or an answer that
// is not an OAuth one (refresh_unreachable). On the stored-id_token path a
// non-OAuth answer is reported as refresh_rejected (unchanged), and every
// secret answering invalid_client or unauthorized_client as
// oauth_client_rejected. Google's answer must carry an id_token naming the
// client used and agy's account (account_mismatch otherwise); a response
// without a usable id_token fails with invalid_credential_format. The key
// comes from Google's sub. Starts no process. Success data: {"key","label"}.
// Errors are fixed codes
// (agy_not_signed_in, agy_login_unreadable, agy_login_missing_identity,
// oauth_client_not_found, oauth_client_rejected, refresh_rejected,
// refresh_unreachable, account_mismatch, invalid_credential_format,
// keychain_write_failed, or captured_accounts_disabled while Tier 3 is off,
// before anything is read). Blocking (network). Does not register the account.
char *tb_antigravity_capture(void);

// agy's login marker: {"marker":"<LastWritten FILETIME, decimal>"} or
// {"marker":"absent"}; an unreadable credential is marker_unavailable.
char *tb_antigravity_login_marker(void);

// One automatic capture. removed_keys_json is ["<64 hex>",...]; a listed
// account is never stored: with agy's stored id_token it is skipped before
// any request; agy 1.4.x's login (no id_token) names its account only in
// Google's answer, so it is refreshed with each candidate client until one
// succeeds and skipped before the write.
// Success data:
// {"status":"captured"|"unchanged","key","label"} or
// {"status":"skipped_removed"}. Errors: the capture codes (except
// agy_not_signed_in), not_signed_in, paused, invalid_removed_keys
// (captured_accounts_disabled while Tier 3 is off, before agy's login is read).
char *tb_antigravity_auto_capture(const char *removed_keys_json);

// Delete one captured account's credential and cached access token. key must
// be 64 lowercase hex, else invalid_key before any Credential Manager call.
// Already gone counts as removed; never revokes at Google. Success data:
// {"removed":true}; errors invalid_key, keychain_delete_failed. Not gated by
// Tier 3.
char *tb_antigravity_remove(const char *key);

// Whether a captured account's credential exists on this PC (one-time move of
// Antigravity settings out of the roaming profile). Existence only: the blob
// is never copied; only a persist-local-machine credential counts. Success
// data: {"presence":"present"|"absent"|"failed"}; an invalid or NULL key is
// absent without a Credential Manager call. Blocking.
char *tb_antigravity_account_presence(const char *key);

// The Factory API key behind the Droid quota card: one Syrtis-owned generic
// credential, com.nyanako.tokenbar.factory-api-key (persist local machine).
// Each call is blocking, at most 10 s; the key is never returned or echoed.
//
// Whether a key is stored. Success data:
// {"status":"present"|"absent"|"unreadable"}.
char *tb_factory_key_status(void);

// Store a key, replacing any stored one. Surrounding whitespace is dropped;
// the rest must be 20 to 256 of [A-Za-z0-9_-], else invalid_key without a
// Credential Manager call. Success data: {"stored":true}; the other error is
// credential_write_failed, which after 10 s also covers a write that had
// started and may still finish; one that had not started never runs.
char *tb_factory_key_store(const char *key);

// Delete the stored key. Already gone counts as removed; nothing is revoked at
// Factory. Success data: {"removed":true}; error credential_delete_failed.
char *tb_factory_key_remove(void);

// Configure Cursor desktop sync. `json` is {"enabled":bool,
// "cliTakeoverConfirmed":bool,"profiles":[{"id":"<UPPERCASE UUID>",
// "root":"X:\\..."}]} (profiles optional: added --user-data-dir folders);
// any other key (a "dir" included) is invalidJson. Every Syrtis dir is chosen
// here: the default profile's
// %APPDATA%\com.nyanako.tokenbar[.secure]\cursor-cache[.secure], added
// profiles' %LOCALAPPDATA%\com.nyanako.tokenbar[.secure]\cursor-profiles[.secure]\
// <UUID>-<16 hex of SHA-256 of the folded root>[.secure].
// Full replace, in-memory, default off: the caller re-applies it at launch.
// Success data: {"enabled","dir","profilesDir","profiles":[{"id"}],
// "rejected":[{"index","reason"}],"cliTakeoverConfirmed","removedFiles":N,
// "cleanupFailed","cleanupFailedProfiles"}: profiles lists "default" then each
// registered added id (never a folder); a refused root is in rejected by index
// and the others register. An off push is accepted whatever its profiles and
// deletes Syrtis usage files from every existing candidate dir (default and
// added) without creating any. An on push removes our files from profile dirs
// no longer listed (non-fatal: cleanupFailed). Errors: nullPayload,
// invalidUtf8, invalidJson, tooManyProfiles, invalidProfileId,
// storageUnavailable (enabling); after any of these the registry keeps only
// profiles the refused input also lists. cleanupFailed (disabling: sync is off
// and the takeover removed, but a Syrtis usage file could not be deleted).
// Rechecks the takeover.
char *tb_set_cursor_sync(const char *json);

// Turn the Cursor quota provider on or off: {"enabled":bool}. Success data is
// {"enabled":bool}. In-memory and off at every launch: re-apply the user's
// choice before the first tb_agent_usage. Fail-closed: NULL, invalid UTF-8,
// bad JSON or a missing / non-bool enabled turns it off and returns the error
// cursor_quota_invalid; the input is never echoed. Every call, on or
// off, also drops the cached last-good Cursor cards. While off, the cursor
// provider reads no Cursor login database, opens no Local State and sends no
// request; turned off during a poll (even while other providers are still
// being fetched), that poll sends nothing more and returns no Cursor rows.
// While on it reads the default profile's login and, only
// while Cursor sync is on, each added sync profile's, and sends requests only
// to https://cursor.com. There is no Keychain and no OS prompt on Windows: a
// plaintext sign-in needs only this switch; a sealed (encrypted) one is
// opened only while Cursor sync is on (tb_set_cursor_sync), its profile is
// still configured with the same id and folder its login was read from and
// the "cursor" consent is given (tb_set_keychain_consent),
// read again before each request; otherwise its card has
// source "cursor-needs-key". No key is kept between polls. Each card's
// accountKey (with more than one account) is an opaque per-installation
// digest, never the Cursor user id.
char *tb_set_cursor_quota(const char *json);

// Sync Cursor usage now, every profile in turn (default first). Blocking
// (SQLite reads + network, up to 45 min for the round): never on the UI
// thread. `user_initiated` is the round's mode:
//   0 = background (the timer: 3 min budget per profile, at most 20 min; the
//       Full Sync budget while a profile that could write a file has none);
//   1 = Full Sync (15 min budget per profile, at most 45 min; whole history;
//       what non-zero meant before);
//   2 = Quick Sync (the same budget cap; per account, the last 3 days merged
//       into its own stored file; a profile with no file of its own, or
//       whose 3-day first page reads as Billing V2, runs Full);
//   any other value = Full. Single-flight.
// Success data: {"state":"ok|partial|expired|notSignedIn|offline|error|
// disabled|cliPresent","events":N,"lastSuccessMs":ms|null,"changed":bool,
// "reason"?:"<fixed code>","profiles":[{"id","state","events",
// "lastSuccessMs","reason"?,"duplicateOf"?}],"cleanupFailedProfiles":["<id>"]}
// (a profile one of whose files of ours could not be deleted this round: a
// duplicate's other-account file, or a superseded file after a commit; it can
// be "default", the default profile's id, not a stored profile). state/reason
// are the headline (ok when every profile is ok or duplicate, else the first
// other state); changed = some profile's usage file content changed (new
// bytes, or a usage file removed; not an orphan temp, not a rewrite of the
// same bytes); a profile's state may also be
// duplicate (duplicateOf names
// the earlier profile, never the account).
// cliPresent (no reason) = a profile synced but tokscale CLI Cursor files
// exist and the takeover is not confirmed, so reports read the CLI's files.
char *tb_cursor_sync(int32_t user_initiated);

// Add-time check for a Cursor profile folder, validate-only (nothing is
// committed, no database is opened): `json` is {"root":"X:\\...",
// "existing":["..."]}; data {"accepted":bool,"reason":code|null}, never a path.
// Reasons: tooManyProfiles, the path-rule codes (empty, unsupportedPath,
// rootDirectory, invalidComponent), notFixedDrive (checked before any I/O),
// cursorDefault (Cursor's own folder), duplicate (a listed folder; both by
// folded path or directory identity). Errors: nullPayload, invalidUtf8,
// invalidJson.
char *tb_validate_cursor_profile(const char *json);

// Whether Cursor desktop's state.vscdb exists: {"present":bool}. Metadata
// only; nothing in the file is read.
char *tb_cursor_present(void);

// The embedded remote-usage agent (syrtis-agent). `err` is a fixed class
// string (notRunning, invalid, unauthorized, expired, busy, unsafeState,
// internal, unsupported, control, homeRequired (test builds only), panic, and
// for pairing selfPairing, invalidOffer, offerUnusable, lostAttempt,
// incompatible, rejected, revoked, aborted, pollLimit, transport,
// identityChanged); never a path, token, Pair URL or address. Every call
// blocks; call it on a background thread, never on the UI thread.
//
// tb_remote_start: home_override must be NULL (any other value =
// unsupported, nothing opened): the secure root below the LocalAppData known
// folder and the scan roots from the process token's known folders, no
// environment variable. Already running with the same scan inputs: no
// restart. Changed inputs: restart, and the new inputs need
// tb_remote_scope_approve. The same check runs every 5 minutes; roots that
// can no longer be read stop the agent. Data: the status object below. An
// error from building the inputs or starting the agent means no agent runs
// (inputs that cannot be built stop a running one); an error from reading the
// status, or `unsupported` for a non-NULL home_override, leaves a running agent
// as it was. So not every error means stopped: re-read tb_remote_status.
char *tb_remote_start(const char *home_override);
// Data {"running":false}.
char *tb_remote_stop(void);
// {"running":false}, or {running, sharingEnabled, scopeApproved, listening,
// identityFingerprint, bindHost?, bindPort?, nodeLabel?, activeGrantCount,
// activeOfferCount, pendingCount, lastScanAt?, scanStatus, sourceFamilies}.
char *tb_remote_status(void);
// Data null. Enabling while on = invalid; the enable gate = busy. Off ends
// sharing: every active grant revoked, offers and pending claims cancelled.
char *tb_remote_sharing_set(int32_t enabled);
// node_label NULL = none. Data: the status.
char *tb_remote_listen_configure(const char *host, int32_t port, const char *node_label);
// The agent's own disclosure, the exact strings it hashed (show them as they
// are): {home, configDir, dataDir, xdgDataHome?, sourceCacheDir,
// extraScanPaths:{client:[path]}, excludedScanPaths:{client:[path]},
// opencodeDbPaths:[path]}, plus ownerInputsSha256, clients:[id], envRootsSet,
// envRoots:[{client|null, variable}] (variables set in this process that the
// local pages follow and sharing does not).
char *tb_remote_scope_disclosure(void);
// Pass the ownerInputsSha256 of the disclosure the owner was shown; invalid
// (nothing written) unless it is the running agent's. Data null.
char *tb_remote_scope_approve(const char *owner_inputs_sha256);
// {expiresAt, offerId, pairUrl}. The Pair URL is a secret: never log it.
char *tb_remote_offer_create(int64_t ttl_seconds);
char *tb_remote_offer_cancel(const char *offer_id);
// [{expiresAt, pendingId, sasCode}].
char *tb_remote_pending_list(void);
char *tb_remote_approve(const char *pending_id, int64_t sas_generation);
char *tb_remote_reject(const char *pending_id, int64_t sas_generation);
// [{grantId, peerFingerprint, createdAt, expiresAt, state}]; state is active,
// revoked, expired, or superseded (stored active, but a later scope approval
// ended its authorization).
char *tb_remote_grants(void);
char *tb_remote_revoke(const char *grant_id);
// Receiver. {host, port}: where tb_remote_pair_claim would connect for this
// Pair URL. Parses only (no connection, nothing kept); invalidOffer or expired.
char *tb_remote_pair_destination(const char *pair_url);
// Receiver. {handle, sas, expiresAt, producerFingerprint}.
char *tb_remote_pair_claim(const char *pair_url);
// Blocks up to 960 s, no cancellation. {producerStatic, fingerprint,
// expiresAt}. identityChanged: the agent was restarted on another identity
// meanwhile; nothing was written.
char *tb_remote_pair_poll(int64_t handle);
// [{producerStatic, fingerprint, nodeLabel?, host, port, createdAt, expiresAt,
// state}]; host and port are the address on the claimed Pair URL; nodeLabel is
// the name the producer last sent (the agent checked it; absent until its first
// answer, and when it set none or one the agent refuses). It is the owner's
// free text: display it only as data.
char *tb_remote_peers(void);
char *tb_remote_peer_remove(const char *producer_static);

// The four dashboard payloads with paired producers' usage folded in.
// devices_json = {"local": bool, "peers": ["<64 hex producerStatic>", ...]}
// (at least one source, at most 16 peers, none twice); timezone = IANA id of
// the zone the local rows are computed in (this process's own zone; the core
// cannot check it, and another zone would merge two zones' hour slots and
// dates; an id the engine's bundled tzdb does not accept is not an error:
// ok:true, every producer row incompatible, nothing sent); mode = "cached"
// (no connection) or "refresh". Errors: invalid (devices_json malformed, mode
// not cached/refresh, timezone NULL or not UTF-8), sourceContextUnavailable
// (only when local is selected; a producers-only call never captures the
// local context), internal, panic, or the existing entry point's own error
// text. Data = the existing
// payload plus devices:[{id ("local" or the 16-hex fingerprint), label (a
// producer's row: the name that producer sent, else its host:port; null on
// the local row), state (local|fresh|lastGood|stale|unavailable|overLimit|
// refused|invalidReply|incompatible; incompatible is also the producer
// answering code 6, a report schema other than this app's), lastSuccessAt
// (Unix s or null)}] (an unreadable peer store adds {id:"peers",
// state:"unavailable"}), duplicateWarning, saturated, remoteRangeLimited.
// Local only: the existing data plus those keys (a local-only row has exactly
// the four fields above).
// With at least one producer every row also has reason (null, or why the pull
// failed before it was classified: unreachable|timeout|busy|stopped|error;
// state does not depend on it) and totals (graph and models pages: this
// device's part of the merged page as [{client, messages, tokens, costUsd}],
// one per client, taken before the sum; null when none of it was merged and
// on hourly and agents pages). The rows' totals add up to the page's totals.
// Producers' rows (not the local one, not the unreadable-store one) also have
// address (the record's host:port, always, whatever the name), costIncomplete
// (true only when the body this page merged, fresh or cached, said the
// producer's price table was missing or corrupt; false when no body was
// merged) and everAnswered (the producer ever gave this receiver a body; read
// from the receiver cache, so false again after the entry is evicted or
// removed). Graph with a producer: meta.pricingMode is the local graph's when
// local is selected, else bestEffort; meta.costCoverage folds the local
// coverage (when selected) and, per producer whose records were merged,
// complete (costIncomplete false), partial (it carried some cost) or none:
// all complete = complete, all none = none, else partial; nothing merged and
// local not selected = complete. Producer strings (client, model, provider,
// agent, label) may hold bidi or control characters: show them as plain text
// only. Blocking (a refresh pulls each selected producer): call on a
// background thread. Must never be written to the dashboard snapshot.
char *tb_graph_devices(const char *year, const char *devices_json, const char *timezone,
                       const char *mode);
char *tb_model_report_devices(const char *year, const char *devices_json,
                              const char *timezone, const char *mode);
char *tb_hourly_report_devices(const char *year, const char *clients, const char *devices_json,
                               const char *timezone, const char *mode);
char *tb_agents_report_devices(const char *year, const char *clients, const char *devices_json,
                               const char *timezone, const char *mode);

// Release a string returned by any tb_* entry point.
void tb_free(char *p);

#endif
