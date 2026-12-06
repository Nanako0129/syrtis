//! Cursor usage synced from the signed-in Cursor desktop app.
//!
//! Data flow, per Cursor profile (the default one plus each added
//! `--user-data-dir` root, walked one at a time): its `state.vscdb`
//! (read-only; `cursor_desktop::read_login_checked` for an added profile,
//! `read_login_resolved` for the default) → access token + its
//! own JWT `sub` → POST `get-filtered-usage-events` on cursor.com,
//! paginated (full history, or a Quick Sync window, below) → a trimmed JSON file `usage.<hmac>.json` in that
//! profile's Syrtis-owned dir (`<appDir>/cursor-cache` for the default,
//! `<appDir>/cursor-profiles/<uuid>` for an added one) → the engine scans
//! the newest copy of each account's file as an extra Cursor root
//! (`apply_takeover`, files only, never a directory). Aggregation happens in
//! the engine; this module only produces the files and the scan settings.
//!
//! Security contract (plan `cursor-desktop-sync-plan.md`, S-1..S-6, P3-*):
//! - The token is never logged, stored, or put in a status/error string;
//!   every failure maps to a fixed literal `reason`.
//! - The cookie is keyed by the sent token's own JWT `sub`; a stored glass or
//!   profile id that differs refuses the walk (S-1). Token, cookie and target
//!   are fixed for one walk.
//! - An expired token is refused locally, before any request; Cursor's
//!   refresh token is never used (rotating it could sign the user out).
//! - The endpoint is a constant; only tests inject one, by parameter (S-4).
//! - Redirects are never followed and production is https-only; any 3xx
//!   (cursor.com sends an expired session to WorkOS) means `expired`.
//! - The switch is in Rust, default off, and is re-read before every page (S-3).
//! - Only the engine parser's fields are deserialised and written (S-6).
//! - Only a complete walk writes the file; partial or failed walks leave it.
//!   A complete Full or Background walk replaces it; a complete Quick walk
//!   replaces only its window (Rounds, below).
//! - Every round re-checks the appDir first; one that no longer passes
//!   (`check_app_dir`) gets no read, lock, write or takeover file
//!   (`app_dir_rejected`).
//! - A sealed token (`cursor-safe-storage:v1:`, Cursor 3.27+) is opened with
//!   Cursor's Safe Storage key only while the user's "cursor" Keychain
//!   consent stands; a plaintext token never consults consent or the
//!   Keychain. The Keychain is read at most once per round, and only by a
//!   round the user started or the process's first round; the derived key
//!   stays in memory until the grant is removed or sync is turned off
//!   (plan CURSOR-SS-M, `SealedRound`). Every outcome is a fixed reason:
//!   `keychain_consent`, `keychain_denied`, `keychain_missing`,
//!   `keychain_unavailable`, `keychain_unlock`, `token_sealed_unreadable`,
//!   `token_sealed_unsupported`.
//! - Append-only `<appDir>/cursor-sync-debug.log` (#520), written by every
//!   round while sync is on and the appDir passes the checks (never through
//!   a rejected appDir): fixed event names and decimal timings only (page
//!   send/retry/fail, round and profile outcomes). Never token, cookie,
//!   `sub`, user id, stem, URL query or folder path. Rotated at 2 MiB to
//!   `.log.old`; turning sync off deletes both. Off in hermetic tests unless
//!   a test sets `Limits::debug_log`.
//! - Swift passes a bundle id and `(uuid, root)` pairs, never a directory or a
//!   database path; Rust derives both (CMP-520 B2). `sub` never crosses the
//!   FFI: a profile whose account an earlier profile already covered this
//!   round reports only that profile's id (`duplicateOf`). A walk covers its
//!   account when it synced, or failed in a way a second session would only
//!   repeat (`covers_account`): every failure except one specific to that
//!   profile's session or to this machine — expired (local expiry, 401,
//!   redirect, 403 JSON), disabled (removed mid-walk), client_unavailable,
//!   write_failed — which leaves the account to the next profile on it.
//!
//! Rounds (`tb_cursor_sync` mode, `SyncMode`):
//! - Background (`0`, the 30-minute timer) and Full Sync (`1`; any value but
//!   `0` and `2`) behave as main's `user_initiated` zero and non-zero: the
//!   old walk reads the whole history (`startDate "0"`) and replaces the
//!   file; Billing V2 reads, newest first, every month in range (Full) or
//!   the last three months plus months never read (Background).
//! - Quick Sync (`2`, the user's button) is a delta per account. Only an
//!   account whose own live file exists gets one; any other profile in the
//!   round runs Full. A stem whose Billing V2 sidecar describes its live
//!   file skips the old endpoint and reads V2 months overlapping
//!   `[max(cutover, now − 3 d), now]` (that month's `startTime` one second
//!   before it, not before the month start; `commit_v2` replacing only rows
//!   at or after it) plus months never read, whole. Any other stem asks the
//!   old endpoint from one second before `now − 3 d` (`INCLUSIVE_SLACK_MS`)
//!   and `commit_file` keeps the stored rows before `now − 3 d`, adding the
//!   delta's rows from it; a delta page 1 that reads as Billing V2 re-runs the profile
//!   as Full. If the live file is gone by the commit, neither commit writes
//!   (Partial, `too_many_pages`); the next round runs Full.
//! - Quick Sync's ceiling: a row Cursor changes or removes more than 3 days
//!   after its time (Billing V2: before the window's start) stays as stored
//!   until the next Background round (old API: always; Billing V2: if its
//!   month is among the last three) or Full Sync. A Billing V2 month is
//!   replaced only when the round returned rows for it: a month that comes
//!   back empty keeps its stored rows, in Full Sync too, so a month whose
//!   rows Cursor all removed is not cleared. Quick never drops a row outside
//!   its window and never writes one twice.
//!
//! Billing V2 (plan CURSOR-BV2-M r4): the old walk runs first (except the
//! Quick case above) and keeps every result it has today. When page 1 is a
//! 2xx JSON object without `usageEventsDisplay`, or only rows with no token
//! meter above zero (number or numeric string), that profile's round reads
//! `query-billing-items` (`cursor_billing_v2`) on cursor.com with the same
//! client and cookie; the cookie goes to no other host. The live
//! `usage.<stem>.json` stays the one file the engine reads; beside it, the
//! dot-prefixed sidecar
//! `.cursor-sync.history.<stem>.json` (never scanned) keeps the old rows
//! frozen at the first V2 commit, the cutover, and the months V2 has read
//! (`History`). A V2 commit writes frozen rows ∪ V2 rows after the cutover;
//! an old-walk commit deletes the sidecar (the full old history is back).
//! Fixed reasons: `billing_v2_team_required`, `billing_v2_unavailable`,
//! `billing_v2_no_items`, `billing_v2_principal_mismatch`.

use crate::cursor_billing_v2::{self, Fetched};
use crate::cursor_desktop::{self, CursorLogin};
use fs2::FileExt as _;
use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const USAGE_EVENTS_URL: &str = "https://cursor.com/api/dashboard/get-filtered-usage-events";
const FILE_NAME_DOMAIN: &str = "cursor-sync-file";
const LOCK_FILE_NAME: &str = ".cursor-sync.lock";
/// Starts with a dot so it can never match the engine's `usage*` patterns: a
/// half-written temp file must not be scanned.
const TEMP_FILE_PREFIX: &str = ".cursor-sync.tmp-";
/// The Billing V2 history sidecar, `.cursor-sync.history.<stem>.json`: dot
/// prefixed (never one of the engine's `usage.*` files) and not the temp
/// prefix (which every commit deletes).
const SIDECAR_PREFIX: &str = ".cursor-sync.history.";

const PAGE_SIZE: u32 = 500;
/// Per-page HTTP timeout, clamped to the remaining round budget.
/// Measured (#520 `cursor-sync-debug.log`): page `took_ms` tops out ~30–32 s;
/// 90 s is about three times that. Multi-profile `partial` was round-budget
/// starvation (Keychain + heavy Billing V2), not this cap. With the two
/// retries (`TRANSIENT_PAGE_BACKOFFS`) one stalled page can hold the round
/// for about 4.5 min before it stops.
const PAGE_TIMEOUT: Duration = Duration::from_secs(90);
/// 256 pages × 500 = 128k events. The byte cap below normally binds first.
const MAX_PAGES: u32 = 256;
/// Billing V2 pages hold 100 items (`cursor_billing_v2::PAGE_SIZE`), a fifth
/// of the old 500: 1280 pages keep the old walk's ceiling of 128k events,
/// counted over every window of one walk (S4). Unmeasured: no V2 history of
/// that size has been seen; at ~1 s/page the round's budget binds first.
const MAX_V2_PAGES: u32 = 1280;
/// Cumulative over the walk. C0.5 measured ≈ 553 bytes/event (33173 bytes for
/// 60 events), so 64 MiB is ≈ 120k events, far above the largest history
/// seen (3542 events ≈ 2 MB).
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
/// Only a 403 body is read, to tell an auth refusal (JSON) from an HTML wall.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
/// D4: per-profile allowance for the first sync (no complete file yet) and
/// every round the user starts (Full Sync, Quick Sync); the round multiplies
/// it by the profile count up to [`FULL_BUDGET_CAP`] (#520 multi-profile).
/// The result is one budget shared by the whole round: an earlier profile
/// may use all of it. Measured profile `took_ms` up to ~598 s on Billing V2
/// — 15 min leaves headroom. A budget is a cap: a Quick round that reads
/// three days ends long before it, but one whose profile falls back to Full
/// (no file for this account yet, B4) needs the room.
const FULL_BUDGET: Duration = Duration::from_secs(15 * 60);
/// Cap on a user-started / first-file round across every profile. Measured round
/// `took_ms` ~21 min when every profile finished; 45 min covers that plus a
/// slow Keychain prompt without starving later profiles.
const FULL_BUDGET_CAP: Duration = Duration::from_secs(45 * 60);
/// D4: per-profile allowance for later background syncs. A Billing V2 profile
/// can need several minutes (measured ~275–598 s); 3 min × profile count,
/// capped by [`BACKGROUND_BUDGET_CAP`], shared by the round like the full
/// budget. A walk that does not fit leaves the existing complete file in
/// place and reports `partial`.
const BACKGROUND_BUDGET: Duration = Duration::from_secs(3 * 60);
/// Cap on a background round across every profile; it binds from 7 profiles.
const BACKGROUND_BUDGET_CAP: Duration = Duration::from_secs(20 * 60);
/// Quick Sync's window: the old API reads `[now − this, now]`; Billing V2
/// reads from `max(cutover, now − this)`.
const QUICK_LOOKBACK_MS: i64 = 3 * 24 * 60 * 60 * 1000;
/// Quick Sync asks both endpoints from one second before its `since`, so a
/// row stamped exactly at `since` is answered even if Cursor reads the lower
/// bound as exclusive. The merge rules keep using `since` itself.
pub(crate) const INCLUSIVE_SLACK_MS: i64 = 1000;

/// `tb_cursor_sync` mode: `0` background (the 30-minute timer; plans and
/// commits as main's `user_initiated == 0`: old API from `startDate "0"`,
/// whole-file replace; Billing V2 the last three months plus never-read
/// ones), `1` Full Sync (main's non-zero), `2` Quick Sync (the delta, see
/// the module doc). Any other value is Full, as any non-zero was on main.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncMode {
    Background,
    Full,
    Quick,
}

impl SyncMode {
    pub(crate) fn from_i32(value: i32) -> Self {
        match value {
            0 => Self::Background,
            2 => Self::Quick,
            _ => Self::Full,
        }
    }

    /// The user started it (Full or Quick): it may read the Keychain and
    /// gets the full budget, as main's `user_initiated != 0` did.
    pub(crate) fn user_started(self) -> bool {
        !matches!(self, Self::Background)
    }

    fn log_label(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Full => "full",
            Self::Quick => "quick",
        }
    }
}
/// Backoffs before the 2nd and 3rd attempts when a page fails transiently
/// (Cursor 5xx or a request/body timeout), in every round, old walk and
/// Billing V2 alike (#520). Tests override them through `Limits::backoffs`.
const TRANSIENT_PAGE_BACKOFFS: [Duration; 2] =
    [Duration::from_millis(500), Duration::from_secs(1)];
/// A token this close to `exp` could expire mid-walk; treat it as expired.
const EXP_SKEW_SECS: f64 = 60.0;
/// Debug log under `appDir` (`cursor-sync-debug.log`). Rotated at
/// [`DEBUG_LOG_MAX_BYTES`]: the active file is renamed to
/// `cursor-sync-debug.log.old` (the previous `.old` is replaced), then a
/// fresh log starts, so at most two generations are on disk.
const DEBUG_LOG_NAME: &str = "cursor-sync-debug.log";
const DEBUG_LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Switch registry (in-memory, default off; Swift re-applies it at launch).

/// The default Cursor profile's sync dir, `<appDir>/cursor-cache` (the one
/// location every release has used, so no migration).
const DEFAULT_DIR_NAME: &str = "cursor-cache";
/// Added profiles live in `<appDir>/cursor-profiles/<uuid>/`, a sibling of
/// `cursor-cache` and never nested in it: a build that registers the
/// `cursor-cache` dir (before CMP-520) never walks into them.
const PROFILES_DIR_NAME: &str = "cursor-profiles";
/// The default profile's id in statuses and results; not a UUID, so it can
/// never collide with an added profile's.
const DEFAULT_PROFILE_ID: &str = "default";
/// `cleanupFailedProfiles` entry: a previous appDir that no longer passes
/// `check_app_dir` (nothing in it was cleaned) or whose files could not all be
/// deleted. It is remembered in `STALE_APP_DIRS` and retried by every accepted
/// push while Syrtis keeps running; after a relaunch it is no longer known.
const APP_DIR_FAILURE: &str = "appDir";
/// Bounds the per-sync work one config can ask for.
const MAX_PROFILES: usize = 32;

/// An added Cursor profile (`--user-data-dir`): a Swift-assigned UUID and the
/// folder the user chose. Never an account id or anything derived from one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Profile {
    pub id: String,
    pub root: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Config {
    pub enabled: bool,
    /// `<home>/Library/Application Support/<bundle id>`, derived here from
    /// the validated bundle id; Swift never passes a directory (B2).
    pub app_dir: Option<PathBuf>,
    /// Added profiles only; the default profile is implicit.
    pub profiles: Vec<Profile>,
    pub cli_takeover_confirmed: bool,
}

static CONFIG: LazyLock<RwLock<Config>> = LazyLock::new(|| RwLock::new(Config::default()));

/// Previous appDirs whose files could not be cleaned (refused by
/// `check_app_dir` now, or a delete failed); every accepted push retries them
/// until they are clean, while Syrtis keeps running. Not persisted: after a
/// relaunch the previous appDir is no longer known and is not retried.
static STALE_APP_DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub(crate) fn config() -> Config {
    #[cfg(test)]
    if let Some(config) = THREAD_CONFIG.with(|c| c.borrow().clone()) {
        return config;
    }
    CONFIG
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn default_dir(app_dir: &Path) -> PathBuf {
    app_dir.join(DEFAULT_DIR_NAME)
}

fn profiles_dir(app_dir: &Path) -> PathBuf {
    app_dir.join(PROFILES_DIR_NAME)
}

/// One profile to sync: where its usage file goes and which login it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Slot {
    id: String,
    /// None for the default profile.
    root: Option<PathBuf>,
    dir: PathBuf,
    db: PathBuf,
}

/// The default profile first, then the added ones in config order. The
/// default reads `default_db` (the fixed path, or `TOKENBAR_CURSOR_STATE_VSCDB`);
/// an added one only ever reads `<root>/User/globalStorage/state.vscdb`.
fn slots(config: &Config, default_db: &Path) -> Vec<Slot> {
    let Some(app_dir) = config.app_dir.as_deref() else {
        return Vec::new();
    };
    let mut slots = vec![Slot {
        id: DEFAULT_PROFILE_ID.to_string(),
        root: None,
        dir: default_dir(app_dir),
        db: default_db.to_path_buf(),
    }];
    slots.extend(config.profiles.iter().map(|p| Slot {
        id: p.id.clone(),
        root: Some(p.root.clone()),
        dir: profiles_dir(app_dir).join(&p.id),
        db: p.root.join("User/globalStorage/state.vscdb"),
    }));
    slots
}

impl Slot {
    /// Still configured exactly as when the walk started: sync on, same
    /// appDir, and (for an added profile) the same `(id, root)`.
    fn still_in(&self, start: &Config, now: &Config) -> bool {
        now.enabled
            && now.app_dir == start.app_dir
            && self.root.as_ref().is_none_or(|root| {
                now.profiles
                    .iter()
                    .any(|p| p.id == self.id && &p.root == root)
            })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SetInput {
    enabled: bool,
    bundle_id: String,
    #[serde(default)]
    profiles: Vec<ProfileInput>,
    #[serde(default)]
    cli_takeover_confirmed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileInput {
    id: String,
    root: String,
}

/// `<HOME>/.config/tokscale/cursor-cache`, the CLI's Cursor root
/// (engine `clients.rs`, `PathRoot::Home`).
fn cli_root(home: &Path) -> PathBuf {
    home.join(".config/tokscale/cursor-cache")
}

/// Reverse-DNS: `[A-Za-z0-9-]` labels, at least two, none empty (so no
/// `..`, no `/`, no leading or trailing dot).
fn valid_bundle_id(id: &str) -> bool {
    id.len() <= 255
        && id.split('.').count() >= 2
        && id.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// Swift's `UUID().uuidString`: 8-4-4-4-12 uppercase hex. Uppercase only, so
/// two ids can never name the same dir on a case-insensitive volume.
fn valid_profile_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'A'..=b'F').contains(&b),
        })
}

/// `path` with its longest existing ancestor resolved, the rest appended.
fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(cursor) {
            return rest.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (cursor.parent(), cursor.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                cursor = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

fn app_dir_for(bundle_id: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    if !valid_bundle_id(bundle_id) {
        return Err("cursor sync bundle id is invalid".to_string());
    }
    let home = home.ok_or_else(|| "cursor sync needs a home directory".to_string())?;
    let app_dir = home.join("Library/Application Support").join(bundle_id);
    check_app_dir(&app_dir, home)?;
    Ok(app_dir)
}

/// An appDir Syrtis may write into or clean: absent, or (followed through a
/// symlink, as earlier releases allowed) a directory owned by this user;
/// never inside the tokscale CLI's tree. Re-run on an old appDir before
/// cleaning it, since it may have changed since it was accepted.
fn check_app_dir(app_dir: &Path, home: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(app_dir) {
        Ok(_) if own_real_dir(app_dir) => {}
        Ok(_) => return Err("cursor sync app dir is not a directory of this user".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("cursor sync app dir cannot be examined".to_string()),
    }
    // D1: Syrtis never writes into the tokscale CLI's tree (and a sync file
    // there would be dropped by the takeover's own exclusion), including
    // through a symlinked ancestor.
    let tokscale = home.join(".config/tokscale");
    if app_dir.starts_with(&tokscale) || resolved(app_dir).starts_with(resolved(&tokscale)) {
        return Err("cursor sync app dir must not be inside ~/.config/tokscale".to_string());
    }
    Ok(())
}

/// `path`, followed through symlinks, is a directory owned by this user.
fn own_real_dir(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if meta.uid() != cursor_desktop::current_uid() {
            return false;
        }
    }
    meta.is_dir()
}

fn validate_root(raw: &str) -> Result<PathBuf, String> {
    let root = PathBuf::from(raw);
    if !root.is_absolute()
        || root.parent().is_none()
        || root.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err("cursor profile root must be an absolute path without '..'".to_string());
    }
    Ok(root)
}

/// Cursor's own user-data folder, the default profile's.
fn cursor_own_root(home: &Path) -> PathBuf {
    home.join("Library/Application Support/Cursor")
}

/// The folder's file identity (device and inode, a final symlink followed),
/// so another spelling of one folder (a symlink, a firmlink, another case on
/// a case-insensitive volume) compares equal. `None` for a folder that
/// cannot be read (gone, unmounted): never an identity match, so it can only
/// match by path.
fn folder_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(path).ok()?;
    meta.is_dir().then(|| (meta.dev(), meta.ino()))
}

/// Whether `a` and `b` name one folder: the same path, or the same
/// directory identity.
fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || folder_identity(a).is_some_and(|identity| Some(identity) == folder_identity(b))
}

/// An off push is always accepted: it turns sync (and so the takeover) off
/// whatever else it carries. Only its bundle id is read; an appDir that
/// fails `app_dir_for` becomes `None`, and nothing in it is touched.
fn parse_off(raw: &str, home: Option<&Path>) -> Option<Config> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    if value.get("enabled") != Some(&serde_json::Value::Bool(false)) {
        return None;
    }
    let bundle_id = value
        .get("bundleId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    Some(Config {
        enabled: false,
        app_dir: app_dir_for(bundle_id, home).ok(),
        profiles: Vec::new(),
        cli_takeover_confirmed: value
            .get("cliTakeoverConfirmed")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    })
}

/// The registry from an on push, plus the profiles refused for their root
/// (`{"index","reason"}`, index in the pushed list; reasons `cursor_default`
/// and `duplicate`). Whole-push errors stay for what makes the list itself
/// unusable (bad JSON, bundle id, too many profiles, an invalid or repeated
/// id, a root that is not an absolute path): a refused root drops only its own
/// profile, so the default profile and the other profiles keep syncing.
fn parse_config(
    raw: &str,
    home: Option<&Path>,
) -> Result<(Config, Vec<serde_json::Value>), String> {
    let input: SetInput =
        serde_json::from_str(raw).map_err(|_| "invalid cursor sync JSON".to_string())?;
    let app_dir = app_dir_for(&input.bundle_id, home)?;
    if input.profiles.len() > MAX_PROFILES {
        return Err("too many cursor profiles".to_string());
    }
    let mut profiles: Vec<Profile> = Vec::with_capacity(input.profiles.len());
    let mut ids: Vec<String> = Vec::with_capacity(input.profiles.len());
    let mut rejected = Vec::new();
    let own = home.map(cursor_own_root);
    for (index, profile) in input.profiles.into_iter().enumerate() {
        if !valid_profile_id(&profile.id) || ids.contains(&profile.id) {
            return Err("cursor profile id is invalid".to_string());
        }
        ids.push(profile.id.clone());
        let root = validate_root(&profile.root)?;
        // The Swift check at add time is a pre-check of these two rules, which
        // the core owns: Cursor's own folder is the default profile (a second
        // read of the same login), and a folder already listed (an earlier
        // entry wins) would be a second profile on the same database.
        let reason = if own.as_deref().is_some_and(|own| same_folder(&root, own)) {
            Some("cursor_default")
        } else if profiles.iter().any(|p| same_folder(&root, &p.root)) {
            Some("duplicate")
        } else {
            None
        };
        match reason {
            Some(reason) => rejected.push(serde_json::json!({"index": index, "reason": reason})),
            None => profiles.push(Profile {
                id: profile.id,
                root,
            }),
        }
    }
    Ok((
        Config {
            enabled: input.enabled,
            app_dir: Some(app_dir),
            profiles,
            cli_takeover_confirmed: input.cli_takeover_confirmed,
        },
        rejected,
    ))
}

/// Replace the registry from
/// `{"enabled":bool,"bundleId":"a.b","profiles":[{"id":"<UUID>","root":"/abs"}],"cliTakeoverConfirmed":bool}`.
/// Invalid input leaves the registry untouched; a profile whose root is
/// Cursor's own folder or repeats an earlier one is left out and reported in
/// `rejectedProfiles` by index (`parse_config`). Cleanup (P3-7, B2): turning
/// sync off deletes our files from every profile dir; while on, dirs of
/// profiles no longer listed (orphans) are emptied of our files and removed.
pub(crate) fn set_from_json(raw: &str, home: Option<&Path>) -> Result<serde_json::Value, String> {
    let (new, rejected_profiles) = match parse_off(raw, home) {
        Some(off) => (off, Vec::new()),
        None => parse_config(raw, home)?,
    };
    let old = {
        let mut guard = CONFIG
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::replace(&mut *guard, new.clone())
    };
    // Sync turned off: the cached Cursor key goes with it (U3, Design 4).
    if !new.enabled {
        drop_sealed_key();
    }
    let mut cleanup = Cleanup::default();
    // The appDir in use until now (files may be left there) is cleaned only
    // if it still passes the checks; otherwise it is reported. A refused new
    // appDir with no earlier one has nothing of ours: no failure. A previous
    // appDir that could not be cleaned is kept in `STALE_APP_DIRS` and tried
    // again by every accepted push until it is clean, so a later push with
    // the same appDir cannot hide the failure (in this process only).
    {
        let mut stale = STALE_APP_DIRS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(old_app) = old.app_dir.as_deref() {
            if new.app_dir.as_deref() != Some(old_app) && !stale.iter().any(|d| d == old_app) {
                stale.push(old_app.to_path_buf());
            }
        }
        // An appDir that is the current one again is cleaned by the passes below.
        stale.retain(|dir| new.app_dir.as_deref() != Some(dir.as_path()));
        stale.retain(|dir| {
            let mut attempt = Cleanup::default();
            let clean = match home.map(|home| check_app_dir(dir, home)) {
                Some(Ok(())) => {
                    attempt.everything(dir);
                    attempt.failed.is_empty()
                }
                _ => false,
            };
            cleanup.removed += attempt.removed;
            if !clean && !cleanup.failed.iter().any(|id| id == APP_DIR_FAILURE) {
                cleanup.failed.push(APP_DIR_FAILURE.to_string());
            }
            !clean
        });
    }
    match (new.app_dir.as_deref(), new.enabled) {
        (Some(app_dir), true) => cleanup.orphans(app_dir, &new.profiles),
        (Some(app_dir), false) => cleanup.everything(app_dir),
        (None, _) => {}
    }
    let profiles: Vec<_> = slots(&new, Path::new(""))
        .into_iter()
        .map(|slot| serde_json::json!({"id": slot.id, "dir": slot.dir.to_string_lossy()}))
        .collect();
    Ok(serde_json::json!({
        "enabled": new.enabled,
        "appDir": new.app_dir.as_deref().map(Path::to_string_lossy),
        "profiles": profiles,
        "cliTakeoverConfirmed": new.cli_takeover_confirmed,
        "removedFiles": cleanup.removed,
        "cleanupFailed": !cleanup.failed.is_empty(),
        "cleanupFailedProfiles": cleanup.failed,
        "rejectedProfiles": rejected_profiles,
    }))
}

#[derive(Default)]
struct Cleanup {
    removed: usize,
    /// What could not be fully cleaned: a profile id (`default` or a UUID)
    /// whose files could not all be deleted, `cursor-profiles` (that parent
    /// folder could not be read), or `appDir` (a previous appDir was refused
    /// or its files could not all be deleted; see `STALE_APP_DIRS`).
    failed: Vec<String>,
}

impl Cleanup {
    fn record(&mut self, id: &str, (removed, failed): (usize, bool)) {
        self.removed += removed;
        if failed {
            self.failed.push(id.to_string());
        }
    }

    fn everything(&mut self, app_dir: &Path) {
        self.record(
            DEFAULT_PROFILE_ID,
            remove_usage_files_locked(&default_dir(app_dir), false),
        );
        self.orphans(app_dir, &[]);
        // The sync debug log and its rotated copy: nothing of the sync is
        // left once it is off. Best effort, not counted in `removed` (not a
        // usage file); `remove_file` deletes a symlink itself, never its target.
        for name in [DEBUG_LOG_NAME.to_string(), format!("{DEBUG_LOG_NAME}.old")] {
            let _ = std::fs::remove_file(app_dir.join(name));
        }
    }

    /// Every `<uuid>` dir under `cursor-profiles` not in `keep`. Only real
    /// directories with a UUID name are touched: a symlink is not followed
    /// (`remove_usage_files_locked`) and anything else is left alone.
    fn orphans(&mut self, app_dir: &Path, keep: &[Profile]) {
        let parent = profiles_dir(app_dir);
        match std::fs::symlink_metadata(&parent) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => return self.failed.push(PROFILES_DIR_NAME.to_string()),
        }
        let Ok(entries) = std::fs::read_dir(&parent) else {
            return self.failed.push(PROFILES_DIR_NAME.to_string());
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|n| valid_profile_id(n)) else {
                continue;
            };
            if keep.iter().any(|p| p.id == name) {
                continue;
            }
            // Skips (as nothing of ours) an entry that is not a real dir.
            self.record(name, remove_usage_files_locked(&entry.path(), true));
        }
    }
}

// ---------------------------------------------------------------------------
// Takeover (Core rule + D6 ownership guard).

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Takeover {
    Off,
    /// CLI Cursor files exist and the user has not confirmed: `cliPresent`.
    Blocked,
    On {
        cli_root: PathBuf,
        /// One file per account (B1): never a directory.
        files: Vec<PathBuf>,
    },
}

pub(crate) fn takeover(config: &Config, home: Option<&Path>) -> Takeover {
    let (true, Some(home)) = (config.enabled, home) else {
        return Takeover::Off;
    };
    // Never register files from an appDir that no longer passes the checks.
    if config
        .app_dir
        .as_deref()
        .is_some_and(|app_dir| check_app_dir(app_dir, home).is_err())
    {
        return Takeover::Off;
    }
    let files = newest_per_account(config);
    if files.is_empty() {
        return Takeover::Off;
    }
    let cli_root = cli_root(home);
    if cli_has_cursor_files(&cli_root) && !config.cli_takeover_confirmed {
        return Takeover::Blocked;
    }
    Takeover::On { cli_root, files }
}

/// B1: every complete sync file across the default and the added profile
/// dirs, grouped by file name (`usage.<HMAC(sub)>.json`, one name per
/// account), keeping the newest copy of each. A stale copy in another
/// profile's dir (an account switch whose delete failed) is never returned.
fn newest_per_account(config: &Config) -> Vec<PathBuf> {
    let mut newest: std::collections::BTreeMap<String, (SystemTime, PathBuf)> =
        std::collections::BTreeMap::new();
    for slot in slots(config, Path::new("")) {
        for (path, modified) in sync_files(&slot.dir) {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            // Strictly newer: on a tie the earlier profile (default first) wins.
            if newest.get(&name).is_none_or(|(seen, _)| modified > *seen) {
                newest.insert(name, (modified, path));
            }
        }
    }
    newest
        .into_values()
        .map(|(_, path)| std::fs::canonicalize(&path).unwrap_or(path))
        .collect()
}

/// Merge the takeover into settings already holding the registry's extra
/// paths (e.g. Claude's), never replacing them. Only file paths are
/// registered, never `cursor-cache`, `cursor-profiles` or a profile dir (B3);
/// the engine walks a file root as that single file.
pub(crate) fn apply_takeover(
    settings: &mut tokscale_core::scanner::ScannerSettings,
    config: &Config,
    home: Option<&Path>,
) {
    if let Takeover::On { cli_root, files } = takeover(config, home) {
        settings
            .extra_scan_paths
            .entry("cursor".to_string())
            .or_default()
            .extend(files);
        settings
            .excluded_scan_paths
            .entry("cursor".to_string())
            .or_default()
            .push(cli_root);
    }
}

/// Any `usage*.csv` / `usage*.json` anywhere under the CLI root, including
/// files the engine would skip (archive, backups): the ownership guard errs
/// toward asking. An unreadable root counts as present for the same reason.
fn cli_has_cursor_files(root: &Path) -> bool {
    fn walk(dir: &Path, depth: u32) -> bool {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) => return error.kind() != std::io::ErrorKind::NotFound,
        };
        entries.flatten().any(|entry| {
            let Ok(kind) = entry.file_type() else {
                return true;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if kind.is_dir() {
                return depth < 4 && walk(&entry.path(), depth + 1);
            }
            name.starts_with("usage") && (name.ends_with(".csv") || name.ends_with(".json"))
        })
    }
    walk(root, 0)
}

fn is_sync_file_name(name: &str) -> bool {
    name.strip_prefix("usage.")
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Every complete synced file in `dir` (a real directory), with its mtime.
/// Only complete walks ever create one, so existence is completeness.
fn sync_files(dir: &Path) -> Vec<(PathBuf, SystemTime)> {
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| is_sync_file_name(&entry.file_name().to_string_lossy()))
        .filter_map(|entry| {
            let meta = std::fs::symlink_metadata(entry.path()).ok()?;
            let modified = meta.modified().ok()?;
            meta.is_file().then(|| (entry.path(), modified))
        })
        .collect()
}

/// The newest complete synced file in `dir`, with its mtime.
fn complete_file(dir: &Path) -> Option<(PathBuf, SystemTime)> {
    sync_files(dir)
        .into_iter()
        .max_by_key(|(_, modified)| *modified)
}

// ---------------------------------------------------------------------------
// Files.

/// What a delete pass did: `removed` counts every file of ours (usage files,
/// temp leftovers, history sidecars), `usage` only the usage files, which are
/// what the engine reads (a temp file or a sidecar never changes what is
/// counted).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Removal {
    removed: usize,
    usage: usize,
    failed: bool,
}

/// Delete Syrtis usage files (and temp leftovers and history sidecars) in
/// `dir` except the names in `keep`. Never touches anything else. Caller
/// holds the dir lock. `failed`: any of ours could not be deleted, or the dir
/// could not be read. `spare_sidecar_dirs`: the old walk's commit only.
fn remove_usage_files(dir: &Path, keep: &[&str], spare_sidecar_dirs: bool) -> Removal {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Removal {
            failed: true,
            ..Removal::default()
        };
    };
    let mut result = Removal::default();
    for entry in entries {
        let Ok(entry) = entry else {
            result.failed = true;
            continue;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !is_ours(&name) || keep.contains(&name.as_ref()) {
            continue;
        }
        // Syrtis only ever writes a sidecar as a file: a directory with that
        // name must not turn an old walk's otherwise unchanged commit into a
        // cleanup failure. Disable and profile removal still try it, and
        // report it when it cannot go.
        if spare_sidecar_dirs
            && is_sidecar_name(&name)
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => {
                result.removed += 1;
                result.usage += usize::from(is_sync_file_name(&name));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => result.failed = true,
        }
    }
    result
}

/// B2: exactly our file names, `usage.<64 hex>.json`, our temp prefix and
/// `.cursor-sync.history.<64 hex>.json` (a sidecar of any stem).
fn is_ours(name: &str) -> bool {
    is_sync_file_name(name) || name.starts_with(TEMP_FILE_PREFIX) || is_sidecar_name(name)
}

fn is_sidecar_name(name: &str) -> bool {
    name.strip_prefix(SIDECAR_PREFIX)
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn live_name(stem: &str) -> String {
    format!("usage.{stem}.json")
}

fn sidecar_name(stem: &str) -> String {
    format!("{SIDECAR_PREFIX}{stem}.json")
}

/// `(removed, failed)`. A missing dir, or one that is not a real directory,
/// holds nothing of ours: nothing to delete, not a failure. A dir that cannot
/// be examined, or whose files of ours cannot be deleted, is a failure.
/// `remove_dir`: an orphaned profile dir; once our files are gone, drop our
/// lock file and `rmdir` it, which succeeds only if nothing else is left
/// (never `remove_dir_all`).
fn remove_usage_files_locked(dir: &Path, remove_dir: bool) -> (usize, bool) {
    let result = locked_removal(dir, &[], remove_dir);
    (result.removed, result.failed)
}

/// `remove_usage_files_locked` that spares `keep` (file names) and reports
/// the usage files separately.
fn locked_removal(dir: &Path, keep: &[&str], remove_dir: bool) -> Removal {
    let nothing = Removal::default();
    // Only a real directory: never follow a symlink to delete elsewhere.
    match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return nothing,
        Err(error) => {
            return Removal {
                failed: error.kind() != std::io::ErrorKind::NotFound,
                ..nothing
            }
        }
    }
    let locked = crate::agent_quota_history::open_owner_only(&dir.join(LOCK_FILE_NAME))
        .ok()
        .filter(|lock| lock.lock_exclusive().is_ok());
    if locked.is_none() {
        // No lock, no delete; a failure only if something of ours is there.
        // An entry that cannot be read counts as ours (fail closed).
        let holds_ours = std::fs::read_dir(dir).map_or(true, |mut entries| {
            entries.any(|entry| {
                entry.map_or(true, |entry| is_ours(&entry.file_name().to_string_lossy()))
            })
        });
        return Removal {
            failed: holds_ours,
            ..nothing
        };
    }
    let result = remove_usage_files(dir, keep, false);
    if remove_dir && !result.failed {
        let _ = std::fs::remove_file(dir.join(LOCK_FILE_NAME));
        let _ = std::fs::remove_dir(dir);
    }
    result
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_file_name() -> String {
    format!(
        "{TEMP_FILE_PREFIX}{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageFile<'a> {
    total_usage_events_count: usize,
    usage_events_display: &'a [Event],
}

/// Whether the usage file at `path` already holds exactly `bytes`; if so its
/// modified time is set to now, on the same handle, so it still dates the
/// last complete walk (`lastSuccessMs`, the newest copy per account) without
/// a rewrite. Any failure answers `false`: the caller then writes as usual.
/// A symlink or a non-regular file is never read (it is replaced instead);
/// the length is compared first, so a file of another size is not read.
fn refresh_if_same(path: &Path, bytes: &[u8]) -> bool {
    use std::io::Read as _;
    (|| -> std::io::Result<bool> {
        let meta = std::fs::symlink_metadata(path)?;
        if !meta.is_file() || meta.len() != bytes.len() as u64 {
            return Ok(false);
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)?;
        if file.metadata()?.len() != bytes.len() as u64 {
            return Ok(false);
        }
        let mut old = Vec::with_capacity(bytes.len());
        file.read_to_end(&mut old)?;
        if old != bytes {
            return Ok(false);
        }
        file.set_modified(SystemTime::now())?;
        Ok(true)
    })()
    .unwrap_or(false)
}

/// Write the complete walk: dir 0700, temp 0600, fsync, atomic rename, dir
/// fsync, then drop every other usage file. Returns whether a usage file's
/// content changed: a file whose bytes already equal the new ones is not
/// rewritten (only its modified time moves to now), so an identical walk
/// changes nothing, unless a superseded usage file was removed (an orphan
/// temp does not count).
///
/// `still_wanted` is checked before anything is created, so a profile or
/// switch turned off earlier (say, during its last page) creates no dir and
/// no lock file. That check is not atomic with the creation: a removal racing
/// it can still leave an empty dir and lock file. It is checked again under
/// the lock, which is what guarantees that no usage file is written after a
/// concurrent disable or removal, because those delete under the same lock.
///
/// `since`: a Quick round's old-API delta (S3); its request asked from one
/// second earlier (`walk`), so a row stamped exactly at `since` comes back
/// even from a server that reads `startDate` as exclusive. With no live file
/// under the lock nothing is written (see the guard below). The live file,
/// read under the lock, keeps its rows
/// before `since` and its rows with no readable time; `events` adds only its
/// rows at or after `since` (a delta row with no readable time is dropped:
/// the stored file owns those, and a Full or Background round refreshes
/// them). So a row revised or removed upstream inside the window is
/// corrected, and a server that ignores `startDate` counts nothing twice.
/// None: `events` replace the file. Returns the commit and the row count
/// written.
// ponytail: a row Cursor changes or removes more than 3 days after its time
// stays as stored until the next Background or Full round, which replace the
// whole file; widen QUICK_LOOKBACK_MS if late revisions show up.
fn commit_file(
    dir: &Path,
    stem: &str,
    events: &[Event],
    still_wanted: &dyn Fn() -> bool,
    since: Option<i64>,
) -> Result<(Committed, usize), Stop> {
    let failed = || Stop::error("write_failed");
    let _lock = lock_dir(dir, still_wanted)?;
    let merged: Vec<Event>;
    let events = match since {
        None => events,
        Some(since) => {
            let live = read_live(dir, stem).map_err(|_| failed())?;
            // The live file `run` chose Quick for is gone (or no longer a
            // regular file): the delta alone is three days of history, so
            // write nothing and report the round as an incomplete walk does
            // (Partial, `too_many_pages`: the history read is not whole). The
            // next round finds no live file and runs Full.
            if live.sha256.is_none() {
                return Err(Stop::new(State::Partial, Some("too_many_pages")));
            }
            merged = live
                .rows
                .into_iter()
                .filter(|event| event_ms(event).is_none_or(|ms| ms < since))
                .chain(
                    events
                        .iter()
                        .filter(|event| event_ms(event).is_some_and(|ms| ms >= since))
                        .cloned(),
                )
                .collect();
            &merged
        }
    };
    let payload = serde_json::to_vec(&UsageFile {
        total_usage_events_count: events.len(),
        usage_events_display: events,
    })
    .map_err(|_| failed())?;
    let final_name = live_name(stem);
    let changed = write_atomic(dir, &final_name, &payload)?;
    // An old walk brings the full old history back, so this stem's Billing
    // V2 sidecar is not kept: the pass below deletes it, only once the live
    // file holds the old walk's rows. A Quick merge is an old-walk commit as
    // well: `run` sends a stem whose sidecar matches its live file to the V2
    // delta instead, so any sidecar here is stale. A failed live write
    // returns above and leaves the V2 live file and its sidecar a matching
    // pair, so the next V2 round does not freeze V2 rows as old history. A
    // sidecar that outlives this commit (reported as a cleanup failure) no
    // longer matches the live file's SHA-256: it is stale, and the next V2
    // commit freezes this file afresh (`commit_v2`). A non-file at that name
    // never gets here (`run` refuses the round first).
    let removal = remove_usage_files(dir, &[&final_name], true);
    Ok((
        Committed {
            changed: changed || removal.usage > 0,
            cleanup_failed: removal.failed,
        },
        events.len(),
    ))
}

/// `dir` as a real directory, locked exclusively (released when the returned
/// file drops); `still_wanted` checked before anything is created and again
/// under the lock (see `commit_file`).
fn lock_dir(dir: &Path, still_wanted: &dyn Fn() -> bool) -> Result<std::fs::File, Stop> {
    let failed = || Stop::error("write_failed");
    if !still_wanted() {
        return Err(Stop::new(State::Disabled, None));
    }
    // An added profile's dir sits in `cursor-profiles`: that must be a real
    // directory too, or `create_dir_all` would follow a symlink there.
    if dir.parent().and_then(Path::file_name) == Some(PROFILES_DIR_NAME.as_ref()) {
        let parent = dir.parent().unwrap_or(dir);
        crate::agent_quota_history::ensure_real_directory(parent).map_err(|_| failed())?;
    }
    crate::agent_quota_history::ensure_real_directory(dir).map_err(|_| failed())?;
    let lock = crate::agent_quota_history::open_owner_only(&dir.join(LOCK_FILE_NAME))
        .map_err(|_| failed())?;
    lock.lock_exclusive().map_err(|_| failed())?;
    if !still_wanted() {
        return Err(Stop::new(State::Disabled, None));
    }
    Ok(lock)
}

/// `dir/name` holds `payload` afterwards: unchanged bytes only get a new
/// mtime (`refresh_if_same`); otherwise temp 0600, fsync, atomic rename, dir
/// fsync. Returns whether the bytes changed. Caller holds the dir lock.
fn write_atomic(dir: &Path, name: &str, payload: &[u8]) -> Result<bool, Stop> {
    if refresh_if_same(&dir.join(name), payload) {
        return Ok(false);
    }
    let temp_path = dir.join(temp_file_name());
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temp_path)?;
        file.write_all(payload)?;
        file.sync_all()?;
        drop(file);
        tokscale_core::fs_atomic::replace_file(&temp_path, &dir.join(name))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp_path);
        return Err(Stop::error("write_failed"));
    }
    // The rename is the commit point; a failed dir fsync cannot undo it.
    let _ = crate::agent_quota_history::sync_directory(dir);
    Ok(true)
}

// ---------------------------------------------------------------------------
// Billing V2 history (plan CURSOR-BV2-M r4, design 3-5b, D5, D6).

/// The sidecar `.cursor-sync.history.<stem>.json`. The first V2 commit for a
/// stem creates it from that stem's live file. While the live file is the
/// one its last V2 commit wrote (`live_sha256`), `frozen` and `cutover_ms`
/// never change, only `fetched` and `live_sha256`. Every V2 commit writes
/// the live file as `frozen` followed by its V2 rows, so those V2 rows are
/// the ones after the first `frozen.len()`. A live file another writer
/// replaced (an old walk whose sidecar delete failed, an older build) makes
/// the sidecar stale: it is never trusted, and the next V2 commit freezes
/// again from that live file, which then holds the old endpoint's history.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct History {
    /// The old endpoint's rows as they were when this sidecar was made.
    frozen: Vec<Event>,
    /// V2 rows at or before it are never written. None: no old rows.
    cutover_ms: Option<i64>,
    /// UTC months (`cursor_billing_v2::month_index`) V2 has read to their
    /// last page.
    fetched: std::collections::BTreeSet<i32>,
    /// SHA-256 (hex) of the live file the last V2 commit wrote.
    #[serde(default)]
    live_sha256: Option<String>,
}

/// `History` as written, its frozen rows borrowed from the live file's rows.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryOut<'a> {
    frozen: &'a [Event],
    cutover_ms: Option<i64>,
    fetched: &'a std::collections::BTreeSet<i32>,
    live_sha256: &'a str,
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The stem's live file: its rows and the SHA-256 of its bytes.
struct Live {
    rows: Vec<Event>,
    sha256: Option<String>,
}

impl History {
    /// This sidecar describes the live file (its last V2 commit wrote it).
    fn trusts(&self, live: &Live) -> bool {
        self.live_sha256.is_some() && self.live_sha256 == live.sha256
    }
}

/// The stem's sidecar: None when there is none; Err when one is there but is
/// not a regular file we can read and parse (fail closed: no round).
fn read_history(dir: &Path, stem: &str) -> Result<Option<History>, ()> {
    let path = dir.join(sidecar_name(stem));
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Ok(meta) if meta.is_file() => {
            let bytes = std::fs::read(&path).map_err(|_| ())?;
            serde_json::from_slice(&bytes).map(Some).map_err(|_| ())
        }
        _ => Err(()),
    }
}

/// The stem's live file; no rows and no digest when it is absent or not a
/// regular file (never followed, as in `refresh_if_same`); Err when it
/// cannot be parsed.
fn read_live(dir: &Path, stem: &str) -> Result<Live, ()> {
    let path = dir.join(live_name(stem));
    if !std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
        return Ok(Live {
            rows: Vec::new(),
            sha256: None,
        });
    }
    let bytes = std::fs::read(&path).map_err(|_| ())?;
    let rows = serde_json::from_slice::<Page>(&bytes)
        .map(|page| page.usage_events_display)
        .map_err(|_| ())?;
    Ok(Live {
        rows,
        sha256: Some(sha256_hex(&bytes)),
    })
}

/// Unix ms from a timestamp the engine accepts: base-10 ms, else RFC 3339
/// (engine `parse_ms_timestamp`).
pub(crate) fn timestamp_ms(text: &str) -> Option<i64> {
    let text = text.trim();
    text.parse::<i64>().ok().or_else(|| {
        chrono::DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|time| time.timestamp_millis())
    })
}

fn event_ms(event: &Event) -> Option<i64> {
    match event.timestamp.as_ref()? {
        Timestamp::Text(text) => timestamp_ms(text),
        Timestamp::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|ms| ms as i64)),
    }
}

/// D5: the newest frozen time, clamped to now (S8: a future timestamp must
/// not hold V2 rows back); now when no frozen time can be read; None without
/// frozen rows.
fn cutover_of(frozen: &[Event], now_ms: i64) -> Option<i64> {
    if frozen.is_empty() {
        return None;
    }
    Some(
        frozen
            .iter()
            .filter_map(event_ms)
            .max()
            .map_or(now_ms, |newest| newest.min(now_ms)),
    )
}

/// The months a V2 round reads, newest first, each with the clamp its
/// `startTime` is read from (None: the whole month); whether it stops after
/// 3 empty calendar months in a row; and the cutover it plans with.
struct Plan {
    windows: Vec<(i32, Option<i64>)>,
    stop_after_empty: bool,
    cutover: Option<i64>,
}

/// Design 5/6. Range: the cutover's month (or 11 months back, whichever is
/// later) to now. A Full round reads all of it with no early stop; a
/// Background one the last three months (not before the range) plus any
/// month V2 never read, and with no cutover stops after 3 empty months. A
/// Quick round with a trusted sidecar reads the months overlapping
/// `[since, now]` (`since = quick_since_ms`) plus any month V2 never read;
/// only the month `since` falls in is clamped to it, every other window is
/// read whole. A Quick round without one plans as Background does.
/// `history` is the trusted sidecar (None: none, or `stale`); a stale one
/// plans as a first commit would (cutover from the live file, nothing read
/// yet), with no early stop, so no month V2 had read drops out. Read
/// without the lock; the commit re-reads both files under it.
fn v2_windows(
    history: Option<&History>,
    live: &[Event],
    stale: bool,
    mode: SyncMode,
    now_ms: i64,
) -> Plan {
    let (cutover, fetched) = match history {
        Some(history) => (history.cutover_ms, Some(&history.fetched)),
        None => (cutover_of(live, now_ms), None),
    };
    let explicit = mode == SyncMode::Full;
    let stop_after_empty = cutover.is_none() && !explicit && !stale;
    let Some(current) = cursor_billing_v2::month_index(now_ms) else {
        return Plan {
            windows: Vec::new(),
            stop_after_empty,
            cutover,
        };
    };
    let floor = current - 11;
    let first = cutover
        .and_then(cursor_billing_v2::month_index)
        .map_or(floor, |month| month.max(floor));
    let recent = first.max(current - 2);
    let since = (mode == SyncMode::Quick && history.is_some())
        .then(|| quick_since_ms(cutover, now_ms))
        .and_then(|since| Some((since, cursor_billing_v2::month_index(since)?)));
    let windows = (first..=current)
        .rev()
        .filter_map(|month| {
            let unread = !fetched.is_some_and(|read| read.contains(&month));
            match since {
                Some((since, since_month)) => (month >= since_month || unread)
                    .then_some((month, (month == since_month).then_some(since))),
                None => (explicit || month >= recent || unread).then_some((month, None)),
            }
        })
        .collect();
    Plan {
        windows,
        stop_after_empty,
        cutover,
    }
}

/// Quick Sync's Billing V2 lower bound: `max(cutover, now − 3 days)`.
fn quick_since_ms(cutover: Option<i64>, now_ms: i64) -> i64 {
    let floor = now_ms.saturating_sub(QUICK_LOOKBACK_MS);
    cutover.map_or(floor, |cut| cut.max(floor))
}

/// Design 4/5b, D6: under the dir lock, the live file becomes frozen rows ∪
/// the live file's V2 rows in months this walk did not re-read with rows ∪
/// this walk's rows after the cutover. With no sidecar, or a stale one (the
/// live file is not the one its last V2 commit wrote), the sidecar is made
/// afresh from this live file: frozen = its rows, cutover = min(newest,
/// now), nothing read yet. A month re-read with no rows keeps its rows.
/// A month read from a Quick clamp (`Fetched::clamp`) only speaks for rows
/// at or after the clamp: its fresh rows before the clamp are dropped (a
/// server that ignores `startTime` must not count them twice), only live
/// rows at or after the clamp are replaced, and the month is not added to
/// `fetched` (it was not read whole). Nothing at all to write (no old rows, no V2 rows): `billing_v2_no_items`,
/// nothing written. `quick`: the round is Quick, which `run` chose because
/// this stem's live file existed; if that file is gone now, nothing is
/// written and the round stops Partial / `too_many_pages`, as `commit_file`
/// does. Returns the commit and the live file's row count.
fn commit_v2(
    dir: &Path,
    stem: &str,
    fetched: Fetched,
    now_ms: i64,
    quick: bool,
    still_wanted: &dyn Fn() -> bool,
) -> Result<(Committed, usize), Stop> {
    let failed = || Stop::error("write_failed");
    let _lock = lock_dir(dir, still_wanted)?;
    let live = read_live(dir, stem).map_err(|_| failed())?;
    // The live file the Quick round was chosen for has vanished: freezing
    // nothing and writing the delta would leave a file of a few days. The
    // next round finds no live file and runs Full.
    if quick && live.sha256.is_none() {
        return Err(Stop::new(State::Partial, Some("too_many_pages")));
    }
    let stored = read_history(dir, stem).map_err(|_| failed())?;
    let trusted = stored.as_ref().is_some_and(|history| history.trusts(&live));
    let (mut history, live_v2) = match stored {
        Some(history) if trusted => {
            let v2: Vec<Event> = live.rows.into_iter().skip(history.frozen.len()).collect();
            (history, v2)
        }
        // No sidecar, or a stale one: never keep stale frozen rows over a
        // newer old-walk file; freeze the live file as it now stands.
        _ => (
            History {
                cutover_ms: cutover_of(&live.rows, now_ms),
                frozen: live.rows,
                fetched: std::collections::BTreeSet::new(),
                live_sha256: None,
            },
            Vec::new(),
        ),
    };
    let cutover = history.cutover_ms;
    // At or after this month's clamp, or the month was read whole.
    let in_window = |month: i32, ms: i64| fetched.clamp(month).is_none_or(|since| ms >= since);
    let fresh: Vec<_> = fetched
        .rows
        .iter()
        .filter(|row| cutover.is_none_or(|cutover| row.ms > cutover))
        .filter(|row| in_window(row.month, row.ms))
        .map(|row| (row.month, &row.event))
        .collect();
    let with_rows: std::collections::BTreeSet<i32> =
        fresh.iter().map(|(month, _)| *month).collect();
    history.fetched.extend(
        fetched
            .months
            .iter()
            .copied()
            .filter(|month| fetched.clamp(*month).is_none()),
    );
    let replaced = |event: &Event| {
        event_ms(event).is_some_and(|ms| {
            cursor_billing_v2::month_index(ms)
                .is_some_and(|month| with_rows.contains(&month) && in_window(month, ms))
        })
    };
    let frozen_len = history.frozen.len();
    let mut events = history.frozen;
    events.extend(live_v2.into_iter().filter(|event| !replaced(event)));
    events.extend(fresh.into_iter().map(|(_, event)| event.clone()));
    if events.is_empty() {
        return Err(Stop::error("billing_v2_no_items"));
    }
    let payload = serde_json::to_vec(&UsageFile {
        total_usage_events_count: events.len(),
        usage_events_display: &events,
    })
    .map_err(|_| failed())?;
    let live_sha256 = sha256_hex(&payload);
    let sidecar = serde_json::to_vec(&HistoryOut {
        frozen: &events[..frozen_len],
        cutover_ms: cutover,
        fetched: &history.fetched,
        live_sha256: &live_sha256,
    })
    .map_err(|_| failed())?;
    let sidecar_name = sidecar_name(stem);
    let final_name = live_name(stem);
    // The live file first. Should the sidecar write then fail, the previous
    // sidecar (or none) no longer matches this live file, so the next
    // commit freezes this file whole (cutover at its newest row): nothing
    // counted twice.
    let changed = write_atomic(dir, &final_name, &payload)?;
    write_atomic(dir, &sidecar_name, &sidecar)?;
    let removal = remove_usage_files(dir, &[&final_name, &sidecar_name], false);
    Ok((
        Committed {
            changed: changed || removal.usage > 0,
            cleanup_failed: removal.failed,
        },
        events.len(),
    ))
}

/// What a commit left: whether a usage file's bytes changed, and whether
/// another usage file of ours (a superseded account's) could not be deleted.
#[derive(Debug)]
struct Committed {
    changed: bool,
    cleanup_failed: bool,
}

// ---------------------------------------------------------------------------
// Wire types: exactly the fields the engine's Cursor JSON parser reads
// (tokscale-core `sessions/cursor.rs`, `CursorUsageEvent` /
// `CursorTokenUsage`, pin 8fc63ced), S-6. Everything else — owningUser,
// serviceAccountId, subscriptionProductId, customSubscriptionName, kind,
// cost breakdowns, flags — is dropped by construction.

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    usage_events_display: Vec<Event>,
    #[serde(default)]
    total_usage_events_count: Option<u64>,
}

/// The event timestamp: Unix ms as a string (observed) or a number; the
/// engine accepts both.
#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub(crate) enum Timestamp {
    Text(String),
    Number(serde_json::Number),
}

/// A count or cents value. The engine coerces a number or a numeric string
/// (`de_opt_*_lenient`), so both are accepted here; anything else (an object,
/// a non-numeric string) fails the page rather than carrying free text into
/// the file. Written back as a JSON number.
#[derive(Clone, Serialize)]
#[serde(transparent)]
pub(crate) struct Num(pub(crate) serde_json::Number);

impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::Number(number) => Ok(Num(number)),
            serde_json::Value::String(text) => text
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map(Num)
                .ok_or_else(|| D::Error::custom("not a number")),
            _ => Err(D::Error::custom("not a number")),
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TokenUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) input_tokens: Option<Num>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) output_tokens: Option<Num>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cache_read_tokens: Option<Num>,
    /// Read by the engine (`cache_write`), though absent on many events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cache_write_tokens: Option<Num>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) total_cents: Option<Num>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Event {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) timestamp: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) charged_cents: Option<Num>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) token_usage: Option<TokenUsage>,
}

// ---------------------------------------------------------------------------
// Outcome.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum State {
    Ok,
    Partial,
    Expired,
    NotSignedIn,
    Offline,
    Error,
    Disabled,
    CliPresent,
    /// The account was already covered this round by an earlier profile.
    Duplicate,
}

/// Every `reason` is a fixed literal: nothing from the token, the account,
/// the response or the filesystem can reach a status string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stop {
    state: State,
    reason: Option<&'static str>,
}

impl Stop {
    pub(crate) fn new(state: State, reason: Option<&'static str>) -> Self {
        Self { state, reason }
    }
    pub(crate) fn error(reason: &'static str) -> Self {
        Self::new(State::Error, Some(reason))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Outcome {
    stop: Stop,
    events: usize,
    /// For `Duplicate`: the index (in this round's slots) of the profile that
    /// already covered the same account. Never the account itself.
    duplicate_of: Option<usize>,
    /// A usage file in this profile's dir was written with new bytes or
    /// removed: the data the engine reads changed.
    changed: bool,
    /// A superseded usage file of ours could not be deleted: by a duplicate's
    /// cleanup, or after a successful commit (reported in
    /// `cleanupFailedProfiles`).
    cleanup_failed: bool,
    /// Stopped by a refusal decided where it arose, so no list of codes can
    /// miss one: every `Err` the login reader returns (all its refusals; no
    /// login is `Ok(None)`), a token that cannot be read or does not match
    /// its account, no installation key, a cookie that cannot be built, an
    /// appDir that fails its checks (so no storage to write to).
    refused: bool,
    /// Billing V2 rows of this account left out for an unreadable
    /// `eventTime` or no model (reported as `droppedRows`; never a row).
    dropped: usize,
}

impl Outcome {
    fn stopped(stop: Stop) -> Self {
        Self {
            stop,
            events: 0,
            duplicate_of: None,
            changed: false,
            cleanup_failed: false,
            refused: false,
            dropped: 0,
        }
    }

    fn refused(stop: Stop) -> Self {
        Self {
            refused: true,
            ..Self::stopped(stop)
        }
    }
}

/// Outcomes that write no file however long the round runs: a duplicate, no
/// login, an expired session, or a refusal (`Outcome::refused`). A profile
/// whose last round ended so does not ask for the full budget while it has
/// no file; a timeout, an outage or a spent budget does.
fn writes_no_file(outcome: &Outcome) -> bool {
    outcome.refused
        || matches!(
            outcome.stop.state,
            State::Duplicate | State::NotSignedIn | State::Expired
        )
}

// ---------------------------------------------------------------------------
// Debug log (#520): fixed fields only — never a token, cookie, user id,
// stem, or response body. Written under appDir so a Sync Now screenshot's
// timeouts can be matched to page / attempt / budget lines.

/// Append-only sync debug log. Safe to share across the round's profiles.
pub(crate) struct SyncDebugLog {
    path: PathBuf,
    /// Current page context; set by the walk before each fetch.
    ctx: Mutex<DebugCtx>,
}

#[derive(Clone, Default)]
struct DebugCtx {
    profile: String,
    phase: String,
    page: u32,
    month: Option<i32>,
}

impl SyncDebugLog {
    /// `<appDir>/cursor-sync-debug.log`. Creates appDir if needed; `None` if
    /// the path cannot be prepared (sync still runs without a log).
    /// The caller decides first: never for a rejected appDir or a round with
    /// sync off (`sync_with`).
    fn open(app_dir: &Path) -> Option<Arc<Self>> {
        std::fs::create_dir_all(app_dir).ok()?;
        let path = app_dir.join(DEBUG_LOG_NAME);
        Some(Arc::new(Self {
            path,
            ctx: Mutex::new(DebugCtx::default()),
        }))
    }

    pub(crate) fn set_ctx(&self, profile: &str, phase: &str, page: u32, month: Option<i32>) {
        if let Ok(mut ctx) = self.ctx.lock() {
            ctx.profile = profile.to_string();
            ctx.phase = phase.to_string();
            ctx.page = page;
            ctx.month = month;
        }
    }

    /// One line: `ts event=… profile=… phase=… …`. Never caller-supplied free text.
    pub(crate) fn event(&self, event: &str, fields: &[(&str, &str)]) {
        let ctx = self.ctx.lock().ok();
        let (profile, phase, page, month) = ctx
            .as_ref()
            .map(|c| {
                (
                    c.profile.as_str(),
                    c.phase.as_str(),
                    c.page,
                    c.month,
                )
            })
            .unwrap_or(("", "", 0, None));
        let ts = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ");
        let mut line = format!("ts={ts} event={event}");
        if !profile.is_empty() {
            line.push_str(&format!(" profile={profile}"));
        }
        if !phase.is_empty() {
            line.push_str(&format!(" phase={phase}"));
        }
        if page != 0 {
            line.push_str(&format!(" page={page}"));
        }
        if let Some(month) = month {
            line.push_str(&format!(" month={month}"));
        }
        for (key, value) in fields {
            // Keys and values are fixed literals or decimal digits from us.
            line.push_str(&format!(" {key}={value}"));
        }
        line.push('\n');
        let _ = self.append(&line);
    }

    fn append(&self, line: &str) -> std::io::Result<()> {
        if let Ok(meta) = std::fs::metadata(&self.path) {
            if meta.len() >= DEBUG_LOG_MAX_BYTES {
                let backup = self.path.with_extension("log.old");
                let _ = std::fs::rename(&self.path, &backup);
            }
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())
    }
}

// ---------------------------------------------------------------------------
// The walk.

#[derive(Clone)]
pub(crate) struct Limits {
    pub(crate) budget: Duration,
    pub(crate) page_timeout: Duration,
    page_size: u32,
    /// The old walk's page cap.
    pub(crate) max_pages: u32,
    /// The V2 walk's own page cap (`MAX_V2_PAGES`), over all its windows
    /// (S4). The byte cap is per walk too, old or V2.
    pub(crate) max_v2_pages: u32,
    pub(crate) max_body_bytes: usize,
    /// Round mode (`SyncMode`); `run` turns a Quick round into Full for an
    /// account without its own live file.
    mode: SyncMode,
    /// The round's #520 debug log, set by `sync_with` (`None` when the round
    /// opens none).
    pub(crate) debug: Option<Arc<SyncDebugLog>>,
    /// Whether `sync_with` may open the debug log at all. Production: true;
    /// hermetic tests: false unless a test turns it on.
    pub(crate) debug_log: bool,
    /// Waits before the 2nd and 3rd attempt of a transiently failed page.
    pub(crate) backoffs: [Duration; 2],
}

impl Limits {
    pub(crate) fn production(
        budget: Duration,
        mode: SyncMode,
        debug: Option<Arc<SyncDebugLog>>,
    ) -> Self {
        Self {
            debug_log: true,
            backoffs: TRANSIENT_PAGE_BACKOFFS,
            budget,
            page_timeout: PAGE_TIMEOUT,
            page_size: PAGE_SIZE,
            max_pages: MAX_PAGES,
            max_v2_pages: MAX_V2_PAGES,
            max_body_bytes: MAX_BODY_BYTES,
            mode,
            debug,
        }
    }
}

/// Everything one sync depends on. Production builds it from constants;
/// tests inject a local server, a fixture database and a fixed key.
struct Target<'a> {
    /// The default profile's database; added profiles derive their own.
    db_path: &'a Path,
    url: &'a str,
    /// Billing V2's base URL (production: `cursor_billing_v2::BILLING_ITEMS_URL`).
    billing_url: &'a str,
    https_only: bool,
    file_stem: &'a dyn Fn(&str) -> Option<String>,
    /// The per-account fetch of Cursor's Safe Storage password (production:
    /// `macos_safe_storage::cursor_keychain_fetch`), or `None` where there is
    /// no key source: a sealed token is then `token_sealed_unsupported`.
    key_fetch: Option<&'a KeyFetch<'a>>,
    /// The user's Cursor Keychain consent (production:
    /// `keychain_consent::allowed("cursor")`), re-read at every use.
    consent: &'a dyn Fn() -> bool,
}

/// Account name → password bytes, or the Keychain's OSStatus.
type KeyFetch<'a> = dyn Fn(&str) -> Result<Vec<u8>, i32> + 'a;

// ---------------------------------------------------------------------------
// Sealed tokens (plan CURSOR-SS-M, Design 3-4, U3).
//
// The derived key stays in memory while Syrtis runs (U3), dropped (erased by
// `Key`'s Drop) when the "cursor" grant is removed or sync is turned off. The
// Keychain is read at most once per round, and only by a round the user
// started (`explicit`) or the process's first round: a later background round
// never raises the dialog.

struct KeyCache {
    key: Option<cursor_desktop::Key>,
    /// Bumped by every drop. A read stores its key only if no drop happened
    /// while it waited on the dialog.
    generation: u64,
}

static SEALED_KEY: Mutex<KeyCache> = Mutex::new(KeyCache {
    key: None,
    generation: 0,
});

/// Set when the first `sync_with` round of the process ends, whatever it
/// found (plaintext, no token, a refusal), so only that round may read
/// without the user asking.
static FIRST_ROUND_DONE: AtomicBool = AtomicBool::new(false);

fn sealed_key() -> std::sync::MutexGuard<'static, KeyCache> {
    SEALED_KEY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Drop the cached key, if any, and invalidate a read in flight. Called with
/// no other registry lock held (`keychain_consent::set_from_json`,
/// `set_from_json` here, a round in which the key opened no token).
pub(crate) fn drop_sealed_key() {
    let mut cache = sealed_key();
    cache.key = None;
    cache.generation = cache.generation.wrapping_add(1);
}

/// Why `open_with_held_key` returned no token.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HeldKeyError {
    /// No key in memory, or no "cursor" consent: nothing was decrypted.
    NoKey,
    /// The held key did not open this blob (`token_sealed_unreadable`).
    Unopened,
}

/// The Cursor quota path's only way to a sealed token's plaintext (plan
/// pr602 S5, B5'): the key this sync already holds, never a Keychain read.
/// Takes no `KeyFetch`, so `read_key` is unreachable from here; the key is
/// borrowed under the cache lock and never returned or cloned. Consent is
/// checked under that lock, as in `SealedRound::open`: a revoke writes the
/// registry and then drops the key under this lock, so the answer read here
/// holds until the decrypt is done.
pub(crate) fn open_with_held_key(blob: &[u8]) -> Result<String, HeldKeyError> {
    let cache = sealed_key();
    if !crate::keychain_consent::allowed("cursor") {
        return Err(HeldKeyError::NoKey);
    }
    let Some(key) = cache.key.as_ref() else {
        return Err(HeldKeyError::NoKey);
    };
    cursor_desktop::unseal(blob, key).map_err(|_| HeldKeyError::Unopened)
}

fn read_key(fetch: &KeyFetch<'_>) -> Result<cursor_desktop::Key, &'static str> {
    #[cfg(target_os = "macos")]
    {
        use crate::macos_safe_storage::{read_cursor_key, KeychainError};
        read_cursor_key(fetch).map_err(|error| match error {
            KeychainError::Denied => "keychain_denied",
            KeychainError::NotFound => "keychain_missing",
            KeychainError::Other => "keychain_unavailable",
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = fetch;
        Err("token_sealed_unsupported")
    }
}

/// One round's sealed-token state.
struct SealedRound<'a> {
    /// The round may still read the Keychain: explicit or the process's
    /// first round, and no read yet this round.
    may_read: bool,
    /// The global sync switch (the round's live config), as opposed to one
    /// profile's `enabled`: a key read is kept only while it is on.
    switch_on: &'a dyn Fn() -> bool,
    /// The round's one read failed; later profiles reuse the reason (never a
    /// second dialog).
    failed: Option<&'static str>,
    /// Some profile tried the key; some profile's token opened with it.
    tried: bool,
    opened: bool,
}

impl<'a> SealedRound<'a> {
    fn new(may_read: bool, switch_on: &'a dyn Fn() -> bool) -> Self {
        Self {
            may_read,
            switch_on,
            failed: None,
            tried: false,
            opened: false,
        }
    }

    /// The plaintext of one profile's sealed token, or the fixed refusal.
    /// `enabled`: the profile's live switch (still configured as when the
    /// round started).
    fn open(
        &mut self,
        blob: &[u8],
        target: &Target<'_>,
        enabled: &dyn Fn() -> bool,
    ) -> Result<String, Stop> {
        let refuse = |reason| Err(Stop::error(reason));
        let Some(fetch) = target.key_fetch else {
            return refuse("token_sealed_unsupported");
        };
        let mut cache = sealed_key();
        // Checked under the key-cache lock, never before it: a revoke writes
        // the registry first and then drops the key under this lock, so the
        // answer read here holds until the decrypt below is done.
        if !(target.consent)() {
            return refuse("keychain_consent");
        }
        if cache.key.is_none() {
            if let Some(reason) = self.failed {
                return refuse(reason);
            }
            if !self.may_read {
                return refuse("keychain_unlock");
            }
            self.may_read = false;
            let generation = cache.generation;
            // Not held across the read: it blocks until the dialog is
            // answered, and a drop must not wait for that.
            drop(cache);
            let key = match read_key(fetch) {
                Ok(key) => key,
                Err(reason) => {
                    self.failed = Some(reason);
                    return refuse(reason);
                }
            };
            cache = sealed_key();
            // Stored only if no drop happened while the dialog was up (an off
            // push or a consent payload without "cursor" bumps the
            // generation), consent stands and sync is still on; otherwise
            // `key` is dropped (erased) here.
            if !(self.switch_on)() {
                return Err(Stop::new(State::Disabled, None));
            }
            if cache.generation != generation || !(target.consent)() {
                return refuse("keychain_consent");
            }
            cache.key = Some(key);
            // A profile removed while the dialog was up only skips itself:
            // the key the user just allowed stays for the other profiles.
            if !enabled() {
                return Err(Stop::new(State::Disabled, None));
            }
        }
        let Some(key) = cache.key.as_ref() else {
            return refuse("keychain_unlock");
        };
        self.tried = true;
        let token = cursor_desktop::unseal(blob, key).map_err(Stop::error)?;
        self.opened = true;
        Ok(token)
    }

    /// A key no profile of the round could open its token with is dropped
    /// (a rotated Safe Storage key: the next Sync Now reads again). One bad
    /// profile beside a good one keeps it.
    fn finish(self) {
        if self.tried && !self.opened {
            drop_sealed_key();
        }
    }
}

/// Unix ms now; a test on this thread may pin it (`NOW_MS`) so a plan's
/// months do not depend on the wall-clock date.
fn now_ms() -> i64 {
    #[cfg(test)]
    if let Some(ms) = NOW_MS.with(std::cell::Cell::get) {
        return ms;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
thread_local! {
    /// `now_ms` for rounds run on this thread (`RUNTIME.block_on` polls the
    /// round on the calling thread).
    static NOW_MS: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// The cookie user id: the part of the token's own `sub` after the last `|`.
/// Refuses (S-1) when a stored glass/profile id exists and differs.
fn token_user(login: &CursorLogin) -> Result<(String, f64), Stop> {
    let unreadable = Stop::error("token_unreadable");
    let claims = cursor_desktop::jwt_claims(&login.access_token).ok_or(unreadable)?;
    let sub = claims
        .get("sub")
        .and_then(serde_json::Value::as_str)
        .ok_or(unreadable)?;
    let user = sub.rsplit('|').next().unwrap_or_default();
    if user.is_empty() || !user.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(unreadable);
    }
    for stored in [&login.glass_user_id, &login.profile_user_id]
        .into_iter()
        .flatten()
    {
        if stored != user {
            return Err(Stop::error("account_mismatch"));
        }
    }
    // A missing or non-numeric `exp` cannot be shown to be valid: treat it
    // like an expired login rather than send it.
    let exp = claims
        .get("exp")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0);
    Ok((user.to_string(), exp))
}

pub(crate) enum BodyError {
    TooLarge,
    Timeout,
    Transport,
}

pub(crate) async fn read_capped(
    response: &mut reqwest::Response,
    cap: usize,
) -> Result<Vec<u8>, BodyError> {
    if response
        .content_length()
        .is_some_and(|length| length > cap as u64)
    {
        return Err(BodyError::TooLarge);
    }
    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len() + chunk.len() > cap {
                    return Err(BodyError::TooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(body),
            Err(error) if error.is_timeout() => return Err(BodyError::Timeout),
            Err(_) => return Err(BodyError::Transport),
        }
    }
}

/// A send that failed: a timeout is `partial`, anything else `offline`.
pub(crate) fn send_stop(error: &reqwest::Error) -> Stop {
    if error.is_timeout() {
        Stop::new(State::Partial, Some("timeout"))
    } else {
        Stop::new(State::Offline, Some("unreachable"))
    }
}

pub(crate) fn body_stop(error: BodyError) -> Stop {
    match error {
        BodyError::TooLarge => Stop::error("body_too_large"),
        BodyError::Timeout => Stop::new(State::Partial, Some("timeout")),
        BodyError::Transport => Stop::new(State::Offline, Some("unreachable")),
    }
}

/// The stop for a response that is not a 2xx, or None for a 2xx. Shared by
/// both walks, so V2 answers each status the way the old walk does.
pub(crate) async fn refusal(response: &mut reqwest::Response) -> Option<Stop> {
    let status = response.status();
    if status.is_redirection() || status.as_u16() == 401 {
        return Some(Stop::new(State::Expired, None));
    }
    if status.as_u16() == 403 {
        // P3-4: an auth refusal is JSON; an HTML wall (bot check, outage
        // page) is not a sign-in problem and must not tell the user to
        // sign in again.
        let json = read_capped(response, MAX_ERROR_BODY_BYTES)
            .await
            .ok()
            .is_some_and(|b| serde_json::from_slice::<serde_json::Value>(&b).is_ok());
        return Some(if json {
            Stop::new(State::Expired, None)
        } else {
            Stop::error("forbidden_non_json")
        });
    }
    if status.as_u16() == 429 {
        // A maintainer stop condition (plan C2 stops), distinct on purpose.
        return Some(Stop::error("rate_limited"));
    }
    if status.is_server_error() {
        return Some(Stop::error("server_error"));
    }
    if !status.is_success() {
        return Some(Stop::error("http_status"));
    }
    None
}

/// A page failure that is worth retrying: Cursor 5xx, or a send/body timeout.
fn transient_page_stop(stop: &Stop) -> bool {
    *stop == Stop::error("server_error")
        || *stop == Stop::new(State::Partial, Some("timeout"))
}

/// Fetch one page's body. On Cursor 5xx or a send/body timeout, retry the
/// same page once per entry of `backoffs` (production:
/// [`TRANSIENT_PAGE_BACKOFFS`], twice; budget and the
/// live switch still bind). 429, auth and redirects are not retried.
pub(crate) async fn fetch_page_body<F, Fut>(
    deadline: Instant,
    page_timeout: Duration,
    enabled: &dyn Fn() -> bool,
    cap: usize,
    debug: Option<&SyncDebugLog>,
    backoffs: &[Duration],
    mut send: F,
) -> Result<Vec<u8>, Stop>
where
    F: FnMut(Duration) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Response, reqwest::Error>>,
{
    let mut attempt = 0usize;
    let started = Instant::now();
    let log_fail = |debug: Option<&SyncDebugLog>,
                    event: &str,
                    attempt: usize,
                    remaining: Duration,
                    reason: &str| {
        if let Some(debug) = debug {
            let attempt = (attempt + 1).to_string();
            let max = (backoffs.len() + 1).to_string();
            let budget_ms = remaining.as_millis().to_string();
            let timeout_ms = page_timeout.min(remaining).as_millis().to_string();
            let elapsed_ms = started.elapsed().as_millis().to_string();
            debug.event(
                event,
                &[
                    ("attempt", &attempt),
                    ("attempts", &max),
                    ("budget_ms", &budget_ms),
                    ("timeout_ms", &timeout_ms),
                    ("elapsed_ms", &elapsed_ms),
                    ("reason", reason),
                ],
            );
        }
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            log_fail(debug, "page_fail", attempt, remaining, "budget_exhausted");
            return Err(Stop::new(State::Partial, Some("budget_exhausted")));
        }
        if !enabled() {
            log_fail(debug, "page_fail", attempt, remaining, "disabled");
            return Err(Stop::new(State::Disabled, None));
        }
        if let Some(debug) = debug {
            let attempt_n = (attempt + 1).to_string();
            let budget_ms = remaining.as_millis().to_string();
            let timeout_ms = page_timeout.min(remaining).as_millis().to_string();
            debug.event(
                "page_send",
                &[
                    ("attempt", &attempt_n),
                    ("budget_ms", &budget_ms),
                    ("timeout_ms", &timeout_ms),
                ],
            );
        }
        let send_started = Instant::now();
        let sent = send(page_timeout.min(remaining)).await;
        let mut response = match sent {
            Ok(response) => response,
            Err(error) => {
                let stop = send_stop(&error);
                let reason = stop.reason.unwrap_or("send_error");
                if transient_page_stop(&stop) && attempt < backoffs.len() {
                    log_fail(debug, "page_retry", attempt, remaining, reason);
                    let delay = backoffs[attempt];
                    attempt += 1;
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        log_fail(debug, "page_fail", attempt, remaining, "budget_exhausted");
                        return Err(Stop::new(State::Partial, Some("budget_exhausted")));
                    }
                    if !enabled() {
                        return Err(Stop::new(State::Disabled, None));
                    }
                    tokio::time::sleep(delay.min(remaining)).await;
                    continue;
                }
                log_fail(debug, "page_fail", attempt, remaining, reason);
                return Err(stop);
            }
        };
        if let Some(stop) = refusal(&mut response).await {
            let reason = stop.reason.unwrap_or(match stop.state {
                State::Expired => "expired",
                State::Disabled => "disabled",
                _ => "refused",
            });
            if transient_page_stop(&stop) && attempt < backoffs.len() {
                drop(response);
                log_fail(debug, "page_retry", attempt, remaining, reason);
                let delay = backoffs[attempt];
                attempt += 1;
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    log_fail(debug, "page_fail", attempt, remaining, "budget_exhausted");
                    return Err(Stop::new(State::Partial, Some("budget_exhausted")));
                }
                if !enabled() {
                    return Err(Stop::new(State::Disabled, None));
                }
                tokio::time::sleep(delay.min(remaining)).await;
                continue;
            }
            log_fail(debug, "page_fail", attempt, remaining, reason);
            return Err(stop);
        }
        match read_capped(&mut response, cap).await {
            Ok(body) => {
                if let Some(debug) = debug {
                    let bytes = body.len().to_string();
                    let took_ms = send_started.elapsed().as_millis().to_string();
                    let attempt_n = (attempt + 1).to_string();
                    debug.event(
                        "page_ok",
                        &[
                            ("attempt", &attempt_n),
                            ("bytes", &bytes),
                            ("took_ms", &took_ms),
                        ],
                    );
                }
                return Ok(body);
            }
            Err(BodyError::Timeout) if attempt < backoffs.len() => {
                log_fail(debug, "page_retry", attempt, remaining, "timeout");
                let delay = backoffs[attempt];
                attempt += 1;
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    log_fail(debug, "page_fail", attempt, remaining, "budget_exhausted");
                    return Err(Stop::new(State::Partial, Some("budget_exhausted")));
                }
                if !enabled() {
                    return Err(Stop::new(State::Disabled, None));
                }
                tokio::time::sleep(delay.min(remaining)).await;
            }
            Err(error) => {
                let stop = body_stop(error);
                log_fail(
                    debug,
                    "page_fail",
                    attempt,
                    remaining,
                    stop.reason.unwrap_or("body_error"),
                );
                return Err(stop);
            }
        }
    }
}

/// D1a: page 1 is a Billing V2 account shim. True when there is no
/// `usageEventsDisplay` key, or every listed row lacks token meters (new
/// billing often leaves a single stub event with model/chargedCents only
/// while included Auto history is on `query-billing-items`). An empty
/// display array is still the old endpoint's "no events" answer — keep the
/// old walk. Malformed bodies are not a V2 signal, nor is a display list
/// with a non-object row: that page fails `Page` decoding
/// (`unexpected_response`).
fn lacks_usage_events(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let Some(obj) = value.as_object() else {
        return false;
    };
    match obj.get("usageEventsDisplay") {
        None => true,
        Some(display) => match display.as_array() {
            Some(rows) if !rows.is_empty() && rows.iter().all(serde_json::Value::is_object) => {
                !rows.iter().any(old_event_has_token_meters)
            }
            _ => false,
        },
    }
}

/// A token meter above zero, read leniently as `Num` reads one: a JSON
/// number or a numeric string.
fn old_event_has_token_meters(row: &serde_json::Value) -> bool {
    let Some(usage) = row.get("tokenUsage").and_then(|v| v.as_object()) else {
        return false;
    };
    ["inputTokens", "outputTokens", "cacheReadTokens", "cacheWriteTokens"]
        .iter()
        .any(|key| {
            usage
                .get(*key)
                .and_then(|v| {
                    v.as_f64()
                        .or_else(|| v.as_str()?.trim().parse::<f64>().ok())
                })
                .is_some_and(|n| n > 0.0)
        })
}

/// The client both walks use: no redirects, https only in production.
fn client(target: &Target<'_>) -> Result<reqwest::Client, Stop> {
    crate::agent_usage::provider_http_client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .https_only(target.https_only)
        .build()
        .map_err(|_| Stop::error("client_unavailable"))
}

/// The old endpoint's complete history, or None when its page 1 is a 2xx
/// Billing V2 shim (D1a: no `usageEventsDisplay`, or only token-less stubs).
/// `start_ms`: a Quick round's delta start (`startDate`, Unix ms); None
/// asks for the whole history (`"0"`).
async fn walk(
    client: &reqwest::Client,
    target: &Target<'_>,
    cookie: &reqwest::header::HeaderValue,
    limits: Limits,
    enabled: &dyn Fn() -> bool,
    profile_id: &str,
    start_ms: Option<i64>,
) -> Result<Option<Vec<Event>>, Stop> {
    use reqwest::header;
    let end_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // Asked from one second before `start_ms` in case Cursor reads
    // `startDate` as exclusive; `commit_file` still merges at `start_ms`, so
    // the extra second's rows are dropped there.
    let start_date = start_ms
        .map(|ms| ms.saturating_sub(INCLUSIVE_SLACK_MS).to_string())
        .unwrap_or_else(|| "0".to_string());
    let deadline = Instant::now() + limits.budget;
    let mut events: Vec<Event> = Vec::new();
    let mut bytes_read = 0usize;
    for page in 1..=limits.max_pages {
        let request_body = serde_json::json!({
            "startDate": start_date,
            "endDate": end_ms.to_string(),
            "page": page,
            "pageSize": limits.page_size,
        });
        let cap = limits.max_body_bytes.saturating_sub(bytes_read);
        if let Some(debug) = limits.debug.as_deref() {
            debug.set_ctx(profile_id, "old", page, None);
        }
        // S-3: fetch_page_body re-reads the switch before every attempt.
        let body = fetch_page_body(
            deadline,
            limits.page_timeout,
            enabled,
            cap,
            limits.debug.as_deref(),
            &limits.backoffs,
            |timeout| {
                client
                    .post(target.url)
                    .header(header::COOKIE, cookie.clone())
                    .header(header::ORIGIN, "https://cursor.com")
                    .header(header::REFERER, "https://cursor.com/dashboard")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::ACCEPT, "application/json")
                    .header(header::USER_AGENT, "TokenBar")
                    .body(request_body.to_string())
                    .timeout(timeout)
                    .send()
            },
        )
        .await?;
        bytes_read += body.len();
        if page == 1 && lacks_usage_events(&body) {
            if let Some(debug) = limits.debug.as_deref() {
                debug.event("old_migrated", &[]);
            }
            return Ok(None);
        }
        let page: Page =
            serde_json::from_slice(&body).map_err(|_| Stop::error("unexpected_response"))?;
        let received = page.usage_events_display.len();
        events.extend(page.usage_events_display);
        let reached_total = page
            .total_usage_events_count
            .is_some_and(|total| events.len() as u64 >= total);
        if received < limits.page_size as usize || reached_total {
            return Ok(Some(events));
        }
    }
    Err(Stop::error("too_many_pages"))
}

/// A walk failure covers the account for the round (a second session would
/// only repeat it: 429 amplification), except one specific to this
/// profile's session or to this machine: expired (local expiry, 401,
/// redirect, 403 JSON), disabled (removed mid-walk), client_unavailable,
/// write_failed.
fn covers_account(stop: Stop) -> bool {
    !matches!(stop.state, State::Expired | State::Disabled)
        && !matches!(stop.reason, Some("client_unavailable" | "write_failed"))
}

/// One profile's sync, start to finish. `enabled` is the live switch (and,
/// in production, "this profile is still configured as when the round
/// started"). `claim(stem, false)` returns the index of an earlier profile
/// that already covered the same account this round; `claim(stem, true)`
/// records this one: after its file is committed, or after a walk failure
/// that is not this session's own (see the module doc). An added profile
/// (`slot.root` set) is read with `read_login_checked` (a symlinked database
/// refused); the default profile follows a symlinked `state.vscdb`, as every
/// release did, and opens the resolved file the checked way without an owner
/// check (`read_login_resolved`). `sealed`: the round's sealed-token state.
async fn run(
    target: &Target<'_>,
    slot: &Slot,
    limits: Limits,
    enabled: &dyn Fn() -> bool,
    claim: &mut dyn FnMut(&str, bool) -> Option<usize>,
    sealed: &mut SealedRound<'_>,
) -> Outcome {
    let stopped = Outcome::stopped;
    // `limits.budget` is what was left of the round's budget when this
    // profile started; time spent waiting on the Keychain dialog comes off it.
    let started = Instant::now();
    let dir = slot.dir.as_path();
    if !enabled() {
        return stopped(Stop::new(State::Disabled, None));
    }
    let read = if slot.root.is_some() {
        cursor_desktop::read_login_checked(&slot.db)
    } else {
        cursor_desktop::read_login_resolved(&slot.db)
    };
    let mut login = match read {
        Ok(Some(login)) => login,
        Ok(None) => return stopped(Stop::new(State::NotSignedIn, None)),
        Err(reason) => return Outcome::refused(Stop::error(reason)),
    };
    // A sealed token is opened before anything reads it; a plaintext one is
    // used as stored, with no consent lookup and no key (Design 1, 3).
    match cursor_desktop::stored_token(&login.access_token) {
        cursor_desktop::StoredToken::Plain => {}
        cursor_desktop::StoredToken::Sealed(blob) => match sealed.open(&blob, target, enabled) {
            Ok(token) => login.access_token = token,
            Err(stop) if stop.state == State::Disabled => return stopped(stop),
            Err(stop) => return Outcome::refused(stop),
        },
        cursor_desktop::StoredToken::Refused(reason) => {
            return Outcome::refused(Stop::error(reason))
        }
    }
    let (user, exp) = match token_user(&login) {
        Ok(found) => found,
        Err(stop) => return Outcome::refused(stop),
    };
    // C0.5: Cursor refreshes the token only while it runs, and an expired
    // one is answered with a redirect to WorkOS. Decide locally; send nothing.
    if exp <= now_secs() + EXP_SKEW_SECS {
        return stopped(Stop::new(State::Expired, None));
    }
    let Some(stem) = (target.file_stem)(&user) else {
        return Outcome::refused(Stop::error("key_unavailable"));
    };
    // B1: an account already covered this round by an earlier profile is
    // not walked again (saves requests, avoids 429); its file name is the
    // same, so the takeover keeps one copy. Any other account's file this
    // profile still holds (it was signed in to that one before) goes, under
    // its lock, the way a commit drops superseded files; otherwise the
    // takeover would keep counting that old account (MA-22). This
    // account's own copy stays: it is the same file name, so the takeover
    // still keeps only the newest.
    if let Some(first) = claim(&stem, false) {
        // The switch and the appDir are re-checked first: nothing is deleted
        // for a profile or appDir that is no longer wanted.
        if !enabled() {
            return stopped(Stop::new(State::Disabled, None));
        }
        // The account's own Billing V2 sidecar stays with its live file.
        let cleaned = locked_removal(dir, &[&live_name(&stem), &sidecar_name(&stem)], false);
        return Outcome {
            duplicate_of: Some(first),
            changed: cleaned.usage > 0,
            cleanup_failed: cleaned.failed,
            ..stopped(Stop::new(State::Duplicate, None))
        };
    }
    let Ok(mut cookie) = reqwest::header::HeaderValue::from_str(&format!(
        "WorkosCursorSessionToken={user}%3A%3A{}",
        login.access_token
    )) else {
        return Outcome::refused(Stop::error("token_unreadable"));
    };
    cookie.set_sensitive(true);
    drop(login);
    let limits = Limits {
        budget: limits.budget.saturating_sub(started.elapsed()),
        ..limits
    };
    // D5: a same-stem sidecar Syrtis cannot read (a non-file, or not ours
    // to parse) stops the round before any request, old or V2.
    if read_history(dir, &stem).is_err() {
        return stopped(Stop::error("write_failed"));
    }
    let client = match client(target) {
        Ok(client) => client,
        Err(stop) => return stopped(stop),
    };
    let profile_id = slot.id.as_str();
    let now_ms = now_ms();
    // S3: Quick reads a delta only for an account whose own live file
    // exists (`complete_file(dir)` is per profile, and another account's
    // file would leave this one with three days of history); otherwise the
    // profile runs Full.
    let quick = limits.mode == SyncMode::Quick
        && std::fs::symlink_metadata(dir.join(live_name(&stem))).is_ok_and(|meta| meta.is_file());
    let mut limits = Limits {
        mode: if limits.mode == SyncMode::Quick && !quick {
            SyncMode::Full
        } else {
            limits.mode
        },
        ..limits
    };
    // B4': a Quick stem whose Billing V2 sidecar describes its live file
    // goes straight to the V2 delta; the old endpoint is not asked, so its
    // answer cannot fail the round or merge over the V2 rows.
    let trusted_v2 = quick
        && matches!(
            (read_history(dir, &stem), read_live(dir, &stem)),
            (Ok(Some(history)), Ok(live)) if history.trusts(&live)
        );
    // B3: computed once, for the request and the merge.
    let mut since = quick.then(|| now_ms.saturating_sub(QUICK_LOOKBACK_MS));
    if let Some(debug) = limits.debug.as_deref() {
        let budget_ms = limits.budget.as_millis().to_string();
        let timeout_ms = limits.page_timeout.as_millis().to_string();
        debug.set_ctx(profile_id, "start", 0, None);
        debug.event(
            "profile_start",
            &[
                ("budget_ms", &budget_ms),
                ("timeout_ms", &timeout_ms),
                ("mode", limits.mode.log_label()),
            ],
        );
    }
    let walk_started = Instant::now();
    let events = if trusted_v2 {
        None
    } else {
        loop {
            let attempt = Limits {
                budget: limits.budget.saturating_sub(walk_started.elapsed()),
                ..limits.clone()
            };
            match walk(&client, target, &cookie, attempt, enabled, profile_id, since).await {
                Ok(Some(events)) => break Some(events),
                // B4: a delta page 1 that reads as Billing V2 (no list, or
                // only stubs) with no trusted sidecar: the profile runs Full,
                // so the switch is decided on the whole history.
                Ok(None) if since.is_some() => {
                    since = None;
                    limits.mode = SyncMode::Full;
                }
                Ok(None) => break None,
                Err(stop) => {
                    if covers_account(stop) {
                        claim(&stem, true);
                    }
                    if let Some(debug) = limits.debug.as_deref() {
                        let took_ms = walk_started.elapsed().as_millis().to_string();
                        let reason = stop.reason.unwrap_or("error");
                        let state = match stop.state {
                            State::Ok => "ok",
                            State::Partial => "partial",
                            State::Expired => "expired",
                            State::NotSignedIn => "notSignedIn",
                            State::Offline => "offline",
                            State::Error => "error",
                            State::Disabled => "disabled",
                            State::CliPresent => "cliPresent",
                            State::Duplicate => "duplicate",
                        };
                        debug.set_ctx(profile_id, "old", 0, None);
                        debug.event(
                            "profile_fail",
                            &[
                                ("state", state),
                                ("reason", reason),
                                ("took_ms", &took_ms),
                                ("path", "old"),
                            ],
                        );
                    }
                    return stopped(stop);
                }
            }
        }
    };
    let Some(events) = events else {
        let limits = Limits {
            budget: limits.budget.saturating_sub(walk_started.elapsed()),
            ..limits
        };
        let debug = limits.debug.clone();
        let (synced, dropped) = billing_v2(
            &client,
            target,
            dir,
            &stem,
            &user,
            &cookie,
            limits,
            enabled,
            profile_id,
        )
        .await;
        drop(cookie);
        return match synced {
            Ok((committed, events)) => {
                claim(&stem, true);
                if let Some(debug) = debug.as_deref() {
                    let events_s = events.to_string();
                    let took_ms = walk_started.elapsed().as_millis().to_string();
                    debug.set_ctx(profile_id, "v2", 0, None);
                    debug.event(
                        "profile_ok",
                        &[("events", &events_s), ("took_ms", &took_ms), ("path", "v2")],
                    );
                }
                Outcome {
                    events,
                    changed: committed.changed,
                    cleanup_failed: committed.cleanup_failed,
                    dropped,
                    ..stopped(Stop::new(State::Ok, None))
                }
            }
            Err(stop) => {
                if covers_account(stop) {
                    claim(&stem, true);
                }
                if let Some(debug) = debug.as_deref() {
                    let took_ms = walk_started.elapsed().as_millis().to_string();
                    let reason = stop.reason.unwrap_or("error");
                    let state = match stop.state {
                        State::Ok => "ok",
                        State::Partial => "partial",
                        State::Expired => "expired",
                        State::NotSignedIn => "notSignedIn",
                        State::Offline => "offline",
                        State::Error => "error",
                        State::Disabled => "disabled",
                        State::CliPresent => "cliPresent",
                        State::Duplicate => "duplicate",
                    };
                    debug.set_ctx(profile_id, "v2", 0, None);
                    debug.event(
                        "profile_fail",
                        &[
                            ("state", state),
                            ("reason", reason),
                            ("took_ms", &took_ms),
                            ("path", "v2"),
                        ],
                    );
                }
                Outcome {
                    dropped,
                    ..stopped(stop)
                }
            }
        };
    };
    drop(cookie);
    match commit_file(dir, &stem, &events, enabled, since) {
        Ok((committed, written)) => {
            claim(&stem, true);
            if let Some(debug) = limits.debug.as_deref() {
                let events_s = written.to_string();
                let took_ms = walk_started.elapsed().as_millis().to_string();
                debug.set_ctx(profile_id, "old", 0, None);
                debug.event(
                    "profile_ok",
                    &[("events", &events_s), ("took_ms", &took_ms), ("path", "old")],
                );
            }
            Outcome {
                events: written,
                changed: committed.changed,
                cleanup_failed: committed.cleanup_failed,
                ..stopped(Stop::new(State::Ok, None))
            }
        }
        Err(stop) => stopped(stop),
    }
}

/// D1a's other half: the V2 walk over this round's months, then the V2
/// commit, with the count of rows the walk dropped (`Outcome::dropped`). A
/// refusal or partial walk returns before the commit, so the live file and
/// the sidecar stay as they were. Any failure here covers the account like
/// a walk failure (`covers_account`): write_failed and disabled do not.
#[allow(clippy::too_many_arguments)]
async fn billing_v2(
    client: &reqwest::Client,
    target: &Target<'_>,
    dir: &Path,
    stem: &str,
    user: &str,
    cookie: &reqwest::header::HeaderValue,
    limits: Limits,
    enabled: &dyn Fn() -> bool,
    profile_id: &str,
) -> (Result<(Committed, usize), Stop>, usize) {
    let now_ms = now_ms();
    // A live file (or a sidecar, since `run` checked it) the commit could
    // not read fails here, before any V2 request.
    let (Ok(stored), Ok(live)) = (read_history(dir, stem), read_live(dir, stem)) else {
        return (Err(Stop::error("write_failed")), 0);
    };
    let stale = stored
        .as_ref()
        .is_some_and(|history| !history.trusts(&live));
    let history = stored.filter(|_| !stale);
    let plan = v2_windows(history.as_ref(), &live.rows, stale, limits.mode, now_ms);
    drop((history, live));
    if let Some(debug) = limits.debug.as_deref() {
        let windows = plan.windows.len().to_string();
        debug.set_ctx(profile_id, "v2", 0, None);
        debug.event(
            "v2_plan",
            &[
                ("windows", &windows),
                ("stop_after_empty", if plan.stop_after_empty { "1" } else { "0" }),
                ("mode", limits.mode.log_label()),
            ],
        );
    }
    let fetched = match cursor_billing_v2::walk(
        client,
        target.billing_url,
        cookie,
        user,
        limits.clone(),
        enabled,
        &plan.windows,
        plan.stop_after_empty,
        now_ms,
        profile_id,
    )
    .await
    {
        Ok(fetched) => fetched,
        Err(stop) => return (Err(stop), 0),
    };
    let dropped = fetched.dropped_after(plan.cutover);
    let quick = limits.mode == SyncMode::Quick;
    (commit_v2(dir, stem, fetched, now_ms, quick, enabled), dropped)
}

// ---------------------------------------------------------------------------
// Entry point (single-flight).

/// What the last round left, behind the single-flight lock. A caller
/// arriving while a sync runs waits for it and returns its status instead of
/// starting another.
struct LastRound {
    status: Option<serde_json::Value>,
    /// The slots (`Slot::key`: id and root) whose outcome wrote no file
    /// however long the round ran (`writes_no_file`). A slot with another
    /// root is not in it, so its first round may take the full budget.
    no_file: Vec<(String, Option<PathBuf>)>,
}

static IN_FLIGHT: Mutex<LastRound> = Mutex::new(LastRound {
    status: None,
    no_file: Vec::new(),
});

#[cfg(test)]
thread_local! {
    /// The budget the last round on this thread chose.
    static ROUND_BUDGET: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

impl Slot {
    /// A profile as the next round recognises it: its id and root. The dir
    /// is derived from the id, so it is not part of the key.
    fn key(&self) -> (String, Option<PathBuf>) {
        (self.id.clone(), self.root.clone())
    }
}

/// The round's budget: 15 min × profiles capped at 45 min for a round the
/// user started (Full or Quick Sync) and while some profile has no complete
/// file but could write one; 3 min × profiles capped at 20 min otherwise
/// (#520). Shared by the round, not per profile: an earlier profile may use
/// all of it. A profile whose last round could not write a file however long
/// it ran (`writes_no_file`) does not hold every later round at the full
/// budget. One budget still covers the whole round so several profiles
/// cannot hold `IN_FLIGHT` unboundedly.
fn round_budget(mode: SyncMode, slots: &[Slot], no_file: &[(String, Option<PathBuf>)]) -> Duration {
    let wants_full = slots
        .iter()
        .any(|slot| complete_file(&slot.dir).is_none() && !no_file.contains(&slot.key()));
    let n = u32::try_from(slots.len()).unwrap_or(u32::MAX).max(1);
    if mode.user_started() || wants_full {
        FULL_BUDGET.saturating_mul(n).min(FULL_BUDGET_CAP)
    } else {
        BACKGROUND_BUDGET
            .saturating_mul(n)
            .min(BACKGROUND_BUDGET_CAP)
    }
}

/// Run one sync against Cursor. Returns the status JSON and whether a synced
/// file changed (the caller then invalidates scan caches).
pub(crate) fn sync_now(mode: SyncMode, home: Option<&Path>) -> (serde_json::Value, bool) {
    let stem = |user: &str| {
        crate::agent_account_scope::installation_digest_hex(FILE_NAME_DOMAIN, user.as_bytes()).ok()
    };
    let db_path = cursor_desktop::state_db_path();
    #[cfg(target_os = "macos")]
    let key_fetch: Option<&KeyFetch<'_>> = Some(&crate::macos_safe_storage::cursor_keychain_fetch);
    #[cfg(not(target_os = "macos"))]
    let key_fetch: Option<&KeyFetch<'_>> = None;
    sync_with(
        mode,
        home,
        &Target {
            db_path: &db_path,
            url: USAGE_EVENTS_URL,
            billing_url: cursor_billing_v2::BILLING_ITEMS_URL,
            https_only: true,
            file_stem: &stem,
            key_fetch,
            consent: &|| crate::keychain_consent::allowed("cursor"),
        },
        &config,
        None,
    )
}

/// The round's headline state for callers that show one line: `ok` when
/// every profile is `ok` or `duplicate`, else the first other state in
/// profile order (default first). A profile with no login (`notSignedIn`) is
/// not a problem while another profile synced.
fn headline(outcomes: &[Outcome]) -> Stop {
    let fine = |o: &Outcome| matches!(o.stop.state, State::Ok | State::Duplicate);
    let any_fine = outcomes.iter().any(fine);
    outcomes
        .iter()
        .find(|o| !fine(o) && !(any_fine && o.stop.state == State::NotSignedIn))
        .map(|o| o.stop)
        .unwrap_or(Stop::new(State::Ok, None))
}

fn sync_with(
    mode: SyncMode,
    home: Option<&Path>,
    target: &Target<'_>,
    config: &(dyn Fn() -> Config + Sync),
    test_limits: Option<Limits>,
) -> (serde_json::Value, bool) {
    let mut last = match IN_FLIGHT.try_lock() {
        Ok(last) => last,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let last = IN_FLIGHT.lock().unwrap_or_else(|p| p.into_inner());
            return (
                last.status.clone().unwrap_or(serde_json::Value::Null),
                false,
            );
        }
    };
    let start = config();
    // Off is decided per profile, before its login is read (`run`).
    let profiles = slots(&start, target.db_path);
    // The appDir may have changed since it was accepted (e.g. replaced by a
    // symlink into the tokscale tree). Checked at the start of the round,
    // with a fixed reason and no read from it, and again in `still_wanted`
    // before every page and under the dir lock before the write.
    let app_dir_ok = || match (start.app_dir.as_deref(), home) {
        (Some(app_dir), Some(home)) => check_app_dir(app_dir, home).is_ok(),
        _ => true,
    };
    let app_dir_rejected = !app_dir_ok();
    let budget = round_budget(mode, &profiles, &last.no_file);
    #[cfg(test)]
    ROUND_BUDGET.with(|cell| cell.set(Some(budget)));
    // Decided before anything is created: no log (and no `create_dir_all`)
    // through a rejected appDir or in a round with sync off.
    let log_wanted = test_limits.as_ref().map_or(true, |l| l.debug_log);
    let debug = if log_wanted && start.enabled && !app_dir_rejected {
        start.app_dir.as_deref().and_then(SyncDebugLog::open)
    } else {
        None
    };
    let limits = match test_limits {
        Some(limits) => Limits {
            mode,
            debug: debug.clone(),
            ..limits
        },
        None => Limits::production(budget, mode, debug.clone()),
    };
    let round_started = Instant::now();
    if let Some(debug) = debug.as_deref() {
        let n = profiles.len().to_string();
        let budget_ms = budget.as_millis().to_string();
        let timeout_ms = limits.page_timeout.as_millis().to_string();
        debug.set_ctx("-", "round", 0, None);
        debug.event(
            "round_start",
            &[
                ("profiles", &n),
                ("budget_ms", &budget_ms),
                ("timeout_ms", &timeout_ms),
                ("mode", mode.log_label()),
            ],
        );
    }
    // One budget for the whole round (scaled by profile count, capped), so
    // several profiles cannot hold IN_FLIGHT unboundedly. (A database read
    // that blocks in the kernel, e.g. on a stalled network volume, is not
    // bounded by it.)
    let deadline = Instant::now() + limits.budget;
    let mut walked: Vec<(String, usize)> = Vec::with_capacity(profiles.len());
    let mut outcomes: Vec<Outcome> = Vec::with_capacity(profiles.len());
    let switch_on = || config().enabled;
    let mut sealed = SealedRound::new(
        mode.user_started() || !FIRST_ROUND_DONE.load(Ordering::SeqCst),
        &switch_on,
    );
    for (index, profile) in profiles.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let outcome = if app_dir_rejected {
            if let Some(debug) = limits.debug.as_deref() {
                debug.set_ctx(&profile.id, "round", 0, None);
                debug.event("profile_fail", &[("reason", "app_dir_rejected")]);
            }
            Outcome::refused(Stop::error("app_dir_rejected"))
        } else if remaining.is_zero() {
            if let Some(debug) = limits.debug.as_deref() {
                debug.set_ctx(&profile.id, "round", 0, None);
                debug.event("profile_fail", &[("reason", "budget_exhausted")]);
            }
            Outcome::stopped(Stop::new(State::Partial, Some("budget_exhausted")))
        } else {
            let still_wanted = || profile.still_in(&start, &config()) && app_dir_ok();
            let mut claim = |stem: &str, record: bool| {
                if record {
                    walked.push((stem.to_string(), index));
                    return None;
                }
                walked
                    .iter()
                    .find(|(s, _)| s == stem)
                    .map(|(_, first)| *first)
            };
            crate::RUNTIME.block_on(run(
                target,
                profile,
                Limits {
                    budget: remaining,
                    mode,
                    ..limits.clone()
                },
                &still_wanted,
                &mut claim,
                &mut sealed,
            ))
        };
        outcomes.push(outcome);
    }
    sealed.finish();
    FIRST_ROUND_DONE.store(true, Ordering::SeqCst);
    let changed = outcomes.iter().any(|o| o.changed);
    let head = if profiles.is_empty() {
        Stop::new(State::Disabled, None)
    } else {
        headline(&outcomes)
    };
    // Any profile that completed a walk this round holds a current usage file,
    // whether or not its bytes changed (`changed` is bytes, not completion).
    let completed_walk = outcomes.iter().any(|o| o.stop.state == State::Ok);
    let cli_present = completed_walk && takeover(&config(), home) == Takeover::Blocked;
    let state = if cli_present {
        State::CliPresent
    } else {
        head.state
    };
    // Nothing is read from a rejected appDir.
    let last_success_ms = |dir: &Path| {
        if app_dir_rejected {
            return None;
        }
        complete_file(dir)
            .and_then(|(_, modified)| modified.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
    };
    let per_profile: Vec<serde_json::Value> = profiles
        .iter()
        .zip(&outcomes)
        .map(|(profile, outcome)| {
            let mut entry = serde_json::json!({
                "id": profile.id,
                "state": outcome.stop.state,
                "events": outcome.events,
                "lastSuccessMs": last_success_ms(&profile.dir),
            });
            if let Some(reason) = outcome.stop.reason {
                entry["reason"] = reason.into();
            }
            if let Some(first) = outcome.duplicate_of.and_then(|i| profiles.get(i)) {
                entry["duplicateOf"] = first.id.clone().into();
            }
            if outcome.dropped > 0 {
                entry["droppedRows"] = outcome.dropped.into();
            }
            entry
        })
        .collect();
    let mut status = serde_json::json!({
        "state": state,
        "events": outcomes.iter().map(|o| o.events).sum::<usize>(),
        "lastSuccessMs": profiles.iter().filter_map(|p| last_success_ms(&p.dir)).max(),
        "changed": changed,
        "profiles": per_profile,
        "cleanupFailedProfiles": profiles
            .iter()
            .zip(&outcomes)
            .filter(|(_, outcome)| outcome.cleanup_failed)
            .map(|(profile, _)| profile.id.as_str())
            .collect::<Vec<_>>(),
    });
    // `cliPresent` has no reason; another profile's must not ride along.
    if let Some(reason) = head.reason.filter(|_| !cli_present) {
        status["reason"] = reason.into();
    }
    last.no_file = profiles
        .iter()
        .zip(&outcomes)
        .filter(|(_, outcome)| writes_no_file(outcome))
        .map(|(profile, _)| profile.key())
        .collect();
    if let Some(debug) = debug.as_deref() {
        let state = match state {
            State::Ok => "ok",
            State::Partial => "partial",
            State::Expired => "expired",
            State::NotSignedIn => "notSignedIn",
            State::Offline => "offline",
            State::Error => "error",
            State::Disabled => "disabled",
            State::CliPresent => "cliPresent",
            State::Duplicate => "duplicate",
        };
        let reason = head.reason.unwrap_or("-");
        let took_ms = round_started.elapsed().as_millis().to_string();
        debug.set_ctx("-", "round", 0, None);
        debug.event(
            "round_end",
            &[
                ("state", state),
                ("reason", reason),
                ("took_ms", &took_ms),
            ],
        );
    }
    last.status = Some(status.clone());
    (status, changed)
}

#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

// A registry seen only by the calling thread's `config()`, so a report test
// (which builds its scan settings on its own thread) can turn the takeover
// on without enabling it for other tests through the global one.
#[cfg(test)]
thread_local! {
    static THREAD_CONFIG: std::cell::RefCell<Option<Config>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_thread_config_for_test(config: Option<Config>) {
    THREAD_CONFIG.with(|c| *c.borrow_mut() = config);
}

/// Test reset seam for the sealed-token state (the cached key, its
/// generation, `FIRST_ROUND_DONE`). Callers hold `TEST_LOCK`.
#[cfg(test)]
pub(crate) fn reset_sealed_for_test() {
    drop_sealed_key();
    FIRST_ROUND_DONE.store(false, Ordering::SeqCst);
}

#[cfg(test)]
pub(crate) fn sealed_key_cached_for_test() -> bool {
    sealed_key().key.is_some()
}

/// Put the key derived from `password` in the cache, as a round that read
/// the Keychain would. Callers hold `TEST_LOCK` and the consent `TEST_LOCK`.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn hold_key_for_test(password: &[u8]) {
    sealed_key().key = Some(cursor_desktop::Key::from_password(password).unwrap());
}

#[cfg(test)]
pub(crate) fn set_for_test(config: Config) {
    *CONFIG.write().unwrap_or_else(|p| p.into_inner()) = config;
    STALE_APP_DIRS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
}

#[cfg(test)]
mod tests;
