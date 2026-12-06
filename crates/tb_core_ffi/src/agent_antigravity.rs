//! Antigravity (Google Code Assist) usage/quota.
//!
//! Antigravity 2.0 (the IDE and `agy` CLI) does NOT persist per-message token
//! counts locally, so a contribution-graph breakdown isn't derivable; the quota
//! interface is the only usable signal.
//!
//! Syrtis queries Antigravity quota exclusively through the official unmodified
//! `agy` CLI (`agy usage --json`, falling back to `agy --print /usage
//! --output-format json` for older CLI versions) in compliance with the Google
//! Antigravity Terms of Service. Local IDE loopback RPC, direct OAuth and
//! internal Cloud Code `v1internal:*` API calls, binary OAuth credential
//! scanning, and multi-account Keychain capture/polling are not performed.
//!
//! Only `remove` remains for deleting legacy `com.nyanako.tokenbar.antigravity-account`
//! Keychain items saved by earlier versions of Syrtis.

use crate::agent_account_scope::{AccountScope, AccountScopeError, HistoryScope};
use crate::agent_quota_duration::DurationEvidence;
use crate::agent_usage::{
    parse_datetime, AgentIdentity, ProviderCacheBinding, ProviderFetchFailure, UsageWindow,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Marker error for "Antigravity is not configured on this Mac".
/// `agent_usage::fetch_antigravity` pairs it with `source == "unconfigured"` —
/// see `required_card_source` there.
pub(crate) const ANTIGRAVITY_UNCONFIGURED_ERROR: &str =
    "Antigravity is not logged in. Re-login in Antigravity.";

/// Shown when Antigravity is installed on this Mac, but the `agy` CLI was not found.
pub(crate) const ANTIGRAVITY_CLI_REQUIRED_ERROR: &str =
    "Antigravity CLI (agy) was not found. Install and sign in to `agy`.";

/// Shown when `agy` is installed but not signed in.
pub(crate) const ANTIGRAVITY_CLI_NOT_SIGNED_IN_ERROR: &str =
    "Antigravity CLI is not signed in. Sign in to `agy`.";

#[derive(Debug, Clone)]
pub(crate) struct Fetched {
    pub source: String,
    pub identity: Option<AgentIdentity>,
    pub account_scope: Result<AccountScope, AccountScopeError>,
    pub history_scope: Result<HistoryScope, AccountScopeError>,
    pub cache_binding: Option<ProviderCacheBinding>,
    pub windows: Vec<UsageWindow>,
}

/// Fetch Antigravity quota solely through the official headless `agy` CLI.
pub(crate) async fn fetch(now: DateTime<Utc>) -> Result<Fetched, ProviderFetchFailure> {
    fetch_primary(|| fetch_agy_cli(now), antigravity_in_use).await
}

async fn fetch_primary<Agy, AgyFuture>(
    agy_attempt: Agy,
    in_use: impl FnOnce() -> bool,
) -> Result<Fetched, ProviderFetchFailure>
where
    Agy: FnOnce() -> AgyFuture,
    AgyFuture: std::future::Future<Output = Result<Fetched, ProviderFetchFailure>>,
{
    let agy_failure = match agy_attempt().await {
        Ok(fetched) => return Ok(fetched),
        Err(failure) => failure,
    };

    let agy_not_found =
        matches!(&agy_failure, ProviderFetchFailure::Terminal { display } if display == AGY_NOT_FOUND);
    let agy_not_signed_in = matches!(
        &agy_failure,
        ProviderFetchFailure::Terminal { display } if display == AGY_NOT_SIGNED_IN
    );

    if !in_use() {
        return Err(ProviderFetchFailure::terminal(
            ANTIGRAVITY_UNCONFIGURED_ERROR,
        ));
    }

    if agy_not_found {
        return Err(ProviderFetchFailure::terminal(ANTIGRAVITY_CLI_REQUIRED_ERROR));
    }

    if agy_not_signed_in {
        return Err(ProviderFetchFailure::terminal(
            ANTIGRAVITY_CLI_NOT_SIGNED_IN_ERROR,
        ));
    }

    Err(agy_failure)
}

/// Any trace of Antigravity on this Mac, from existence checks only: an
/// `Antigravity.app` bundle or an executable `agy` on this process's PATH or
/// well-known CLI paths. No file is opened, no process starts, and the login
/// shell is not consulted.
fn antigravity_in_use() -> bool {
    let home = crate::user_home_dir();
    let extra_agy = well_known_agy_paths(home.as_deref());
    antigravity_in_use_with(
        &antigravity_app_roots(),
        std::env::var_os("PATH").as_deref(),
        &extra_agy,
    )
}

fn antigravity_in_use_with(
    app_roots: &[PathBuf],
    path_env: Option<&OsStr>,
    extra_agy: &[PathBuf],
) -> bool {
    app_roots.iter().any(|root| root.exists())
        || executable_from_path(path_env, "agy").is_some()
        || extra_agy.iter().any(|path| is_executable(path))
}

fn antigravity_app_roots() -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from("/Applications/Antigravity.app")];
    if let Some(home) = crate::user_home_dir() {
        roots.push(home.join("Applications/Antigravity.app"));
    }
    roots
}

fn well_known_agy_paths(user_home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = vec![
        PathBuf::from("/opt/homebrew/bin/agy"),
        PathBuf::from("/usr/local/bin/agy"),
        PathBuf::from("/Applications/Antigravity.app/Contents/Resources/app/bin/agy"),
    ];
    if let Some(home) = user_home {
        paths.push(home.join(".local/bin/agy"));
        paths.push(home.join(".antigravity/bin/agy"));
        paths.push(home.join("Applications/Antigravity.app/Contents/Resources/app/bin/agy"));
    }
    paths
}

/// The host whose DNS failure precedes the CLI's interactive escalation.
///
/// `agy --print` is documented as non-interactive, and it is not: with an
/// expired cached token and no resolver it logs
/// `lookup oauth2.googleapis.com: no such host`, promotes that network failure
/// to an authentication failure, and opens a browser tab for a consumer OAuth
/// flow (#329). A quota poll must not be able to start that.
#[cfg(target_os = "macos")]
const OAUTH_TOKEN_HOST: &str = "oauth2.googleapis.com";

/// Whether the CLI's token endpoint resolves right now.
///
/// DNS only. The escalation in #329 is gated on resolution failing, so a
/// connect would buy no additional signal and would spend a real round trip on
/// every poll. Two seconds because this runs ahead of a subprocess that is
/// already allowed 35, and a resolver that has not answered in two is the
/// just-woken state this guards.
#[cfg(target_os = "macos")]
async fn oauth_endpoint_resolves() -> bool {
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::net::lookup_host((OAUTH_TOKEN_HOST, 443)),
    )
    .await
    {
        // An empty answer is not a usable resolution, so it is treated as a
        // failure rather than as "resolved with no addresses".
        Ok(Ok(mut addresses)) => addresses.next().is_some(),
        Ok(Err(_)) | Err(_) => false,
    }
}

/// Whether the `agy` route may spawn the CLI. `Failed` carries the login
/// marker that was current when a spawned attempt failed; a different marker
/// (the Keychain item was rewritten by a re-login) re-arms the route.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AgyLatch {
    Idle,
    InFlight,
    /// `retry_at` is set only for a timeout: the route re-arms at that time
    /// for the same login. Nil keeps it latched until the marker changes.
    Failed {
        marker: String,
        retry_at: Option<DateTime<Utc>>,
    },
}

const AGY_TIMED_OUT: &str = "Antigravity CLI usage timed out.";
const AGY_NOT_FOUND: &str = "Antigravity CLI was not found.";
const AGY_NOT_SIGNED_IN: &str = "Antigravity CLI is not signed in.";
const AGY_TIMED_OUT_RETRYING: &str =
    "Antigravity CLI usage timed out. Retrying automatically.";
/// Cooldown after a timed-out `agy` usage poll, three tray cycles.
const AGY_RETRY_SECS: i64 = 15 * 60;

#[cfg(target_os = "macos")]
static AGY_LATCH: std::sync::Mutex<AgyLatch> = std::sync::Mutex::new(AgyLatch::Idle);

/// A failed `agy` run, with whether any CLI process was actually attempted.
/// Only an attempted run may latch the route off; "no CLI installed" must not.
#[derive(Debug)]
struct AgyRunError {
    failure: ProviderFetchFailure,
    spawned: bool,
}

/// Writes `next` into the latch when dropped, so `InFlight` cannot outlive the
/// attempt that set it, whether that attempt returns, panics or is cancelled.
struct AgyLatchRelease<'a> {
    latch: &'a std::sync::Mutex<AgyLatch>,
    next: AgyLatch,
}

impl Drop for AgyLatchRelease<'_> {
    fn drop(&mut self) {
        let next = std::mem::replace(&mut self.next, AgyLatch::Idle);
        *lock_agy_latch(self.latch) = next;
    }
}

/// The latch holds no invariant a panic could break halfway, so a poisoned
/// lock is recovered rather than propagated; propagating would panic inside
/// `AgyLatchRelease::drop` during an unwind.
fn lock_agy_latch(latch: &std::sync::Mutex<AgyLatch>) -> std::sync::MutexGuard<'_, AgyLatch> {
    latch
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The Keychain lookup that answers "is `agy` signed in" — the login keychain
/// generic-password item `gemini` / `antigravity`. Measured on macOS: exit 0
/// while signed in, exit 44 after `agy`'s `/logout`, with no access prompt.
///
/// Attributes only. Neither `-w` nor `-g` is passed, so the secret is never
/// requested; a test pins this exact slice so neither can be added silently.
const AGY_KEYCHAIN_QUERY: &[&str] = &["find-generic-password", "-s", "gemini", "-a", "antigravity"];

/// The value of the `"mdat"<timedate>=` attribute line (modification date) in
/// `security find-generic-password` output, trimmed. A re-login rewrites the
/// item, which is what lets it re-arm a latched-off route.
fn parse_keychain_mdat(stdout: &str) -> Option<String> {
    stdout.lines().find_map(|line| {
        let value = line
            .trim_start()
            .strip_prefix("\"mdat\"<timedate>=")?
            .trim();
        (!value.is_empty()).then(|| value.to_string())
    })
}

/// `Some(marker)` when `agy`'s Keychain login item exists, `None` otherwise
/// (exit 44, any other exit, spawn failure or timeout — all read as "do not
/// spawn `agy`"). The marker is the item's modification date, or the fixed
/// `"present"` when that cannot be parsed, so the latch still applies; with the
/// sentinel only an app restart re-arms a latched route.
///
/// stdout is parsed and dropped here, never logged.
#[cfg(target_os = "macos")]
async fn agy_login_marker() -> Option<String> {
    let future = tokio::process::Command::new("/usr/bin/security")
        .args(AGY_KEYCHAIN_QUERY)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(std::time::Duration::from_secs(3), future)
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let marker = parse_keychain_mdat(&String::from_utf8_lossy(&output.stdout));
    Some(marker.unwrap_or_else(|| "present".to_string()))
}

/// Refuse to invoke the CLI when its own token endpoint cannot be resolved or
/// when `agy` has no signed-in Keychain entry.
///
/// The guard has to sit in front of the invocation rather than around it. The
/// call site already wraps the subprocess in a 35-second `timeout` with
/// `kill_on_drop`, and #329 still recorded a process that started at 13:05:57
/// and escalated at 13:23:23 — eighteen minutes, across a sleep. A monotonic
/// timer does not advance while the machine is asleep, so the deadline that
/// should have killed that process had barely moved when it woke and carried on
/// to the browser. Anything that manages the child after spawning it is subject
/// to the same freeze; only not spawning it is not.
///
/// The same freeze applies to the logged-out case below: with `agy` signed out,
/// `agy --print /usage --output-format json --print-timeout 30s </dev/null` was
/// measured on macOS to open a browser tab on Google's OAuth consent page and
/// wait there. That is exactly the command the fallback runs unattended, so the
/// login check also has to happen before the spawn, not after it.
async fn fetch_agy_cli_gated<Run, RunFuture>(
    now: DateTime<Utc>,
    endpoint_resolves: bool,
    marker: Option<String>,
    latch: &std::sync::Mutex<AgyLatch>,
    run: Run,
) -> Result<Fetched, ProviderFetchFailure>
where
    Run: FnOnce(DateTime<Utc>) -> RunFuture,
    RunFuture: std::future::Future<Output = Result<Fetched, AgyRunError>>,
{
    if !endpoint_resolves {
        return Err(ProviderFetchFailure::terminal(
            "Antigravity quota is unavailable while the network is unreachable.",
        ));
    }
    let Some(marker) = marker else {
        return Err(ProviderFetchFailure::terminal(AGY_NOT_SIGNED_IN));
    };
    {
        // Scoped so the guard is released before the await below: polls can
        // overlap (there is no per-provider single-flight upstream), and a
        // std mutex held across an await would block the other poll's thread.
        let mut state = lock_agy_latch(latch);
        match &*state {
            AgyLatch::InFlight => {
                return Err(ProviderFetchFailure::terminal(
                    "Antigravity CLI usage is already running.",
                ));
            }
            AgyLatch::Failed {
                marker: failed,
                retry_at,
            } if *failed == marker => match retry_at {
                Some(at) if now >= *at => *state = AgyLatch::InFlight,
                Some(_) => {
                    return Err(ProviderFetchFailure::terminal(AGY_TIMED_OUT_RETRYING));
                }
                None => {
                    return Err(ProviderFetchFailure::terminal(
                        "Antigravity CLI usage is paused after a failed attempt.",
                    ));
                }
            },
            AgyLatch::Idle | AgyLatch::Failed { .. } => *state = AgyLatch::InFlight,
        }
    }
    // Created with no await between it and the InFlight write, so a panic in
    // `run` or a drop of this future mid-flight still leaves the latch Idle.
    let mut release = AgyLatchRelease {
        latch,
        next: AgyLatch::Idle,
    };
    match run(now).await {
        Ok(fetched) => Ok(fetched),
        Err(AgyRunError { failure, spawned }) => {
            if spawned {
                // A timeout is transient: retry it after a cooldown. Any other
                // failure of a run that started may be agy asking for
                // re-authentication, which can open a browser, so it stays
                // latched until the login marker changes.
                let timed_out = matches!(
                    &failure,
                    ProviderFetchFailure::Terminal { display } if display == AGY_TIMED_OUT
                );
                release.next = AgyLatch::Failed {
                    marker,
                    retry_at: timed_out.then(|| now + chrono::Duration::seconds(AGY_RETRY_SECS)),
                };
            }
            Err(failure)
        }
    }
}

#[cfg(target_os = "macos")]
async fn fetch_agy_cli(now: DateTime<Utc>) -> Result<Fetched, ProviderFetchFailure> {
    let candidates = agy_cli_default_candidates();
    if candidates.is_empty() {
        return Err(ProviderFetchFailure::terminal(AGY_NOT_FOUND));
    }
    let endpoint_resolves = oauth_endpoint_resolves().await;
    // The Keychain is not consulted when the gate has already closed.
    let marker = if endpoint_resolves {
        agy_login_marker().await
    } else {
        None
    };
    fetch_agy_cli_gated(
        now,
        endpoint_resolves,
        marker,
        &AGY_LATCH,
        move |now| run_agy_cli_candidates(candidates, now),
    )
    .await
}

#[cfg(not(target_os = "macos"))]
async fn fetch_agy_cli(_now: DateTime<Utc>) -> Result<Fetched, ProviderFetchFailure> {
    Err(ProviderFetchFailure::terminal(
        "Antigravity CLI is only supported on macOS.",
    ))
}

#[cfg(target_os = "macos")]
fn agy_cli_default_candidates() -> Vec<PathBuf> {
    agy_cli_candidates_from(
        std::env::var_os("PATH").as_deref(),
        &well_known_agy_paths(crate::user_home_dir().as_deref()),
    )
}

fn agy_cli_candidates_from(path_env: Option<&OsStr>, extra_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = executable_from_path(path_env, "agy") {
        candidates.push(path);
    }
    for path in extra_paths {
        if is_executable(path) && !candidates.contains(path) {
            candidates.push(path.clone());
        }
    }
    candidates
}

fn executable_from_path(path_env: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    let path_env = path_env?;
    std::env::split_paths(path_env)
        .map(|directory| directory.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(target_os = "macos")]
async fn run_agy_cli_candidates(
    candidates: Vec<PathBuf>,
    now: DateTime<Utc>,
) -> Result<Fetched, AgyRunError> {
    let mut last_failure = None;
    for executable in candidates {
        match fetch_agy_cli_from(&executable, now).await {
            Ok(fetched) => return Ok(fetched),
            Err(failure) => last_failure = Some(failure),
        }
    }
    Err(match last_failure {
        Some(failure) => AgyRunError {
            failure,
            spawned: true,
        },
        None => AgyRunError {
            failure: ProviderFetchFailure::terminal(AGY_NOT_FOUND),
            spawned: false,
        },
    })
}

const AGY_USAGE_ARGS: &[&str] = &["usage", "--json"];
const AGY_PRINT_USAGE_ARGS: &[&str] = &[
    "--print",
    "/usage",
    "--output-format",
    "json",
    "--print-timeout",
    "30s",
];

enum AgyInvocation {
    Exited { success: bool, stdout: Vec<u8> },
    TimedOut,
    SpawnFailed,
}

#[cfg(target_os = "macos")]
async fn invoke_agy_command(executable: &Path, args: &[&str]) -> AgyInvocation {
    let future = tokio::process::Command::new(executable)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(std::time::Duration::from_secs(35), future).await {
        Err(_) => AgyInvocation::TimedOut,
        Ok(Err(_)) => AgyInvocation::SpawnFailed,
        Ok(Ok(output)) => AgyInvocation::Exited {
            success: output.status.success(),
            stdout: output.stdout,
        },
    }
}

#[cfg(target_os = "macos")]
async fn fetch_agy_cli_from(
    executable: &Path,
    now: DateTime<Utc>,
) -> Result<Fetched, ProviderFetchFailure> {
    fetch_agy_cli_with(now, |args| invoke_agy_command(executable, args)).await
}

/// Prefer `agy usage --json`; fall back to `agy --print /usage --output-format json`
/// only when the dedicated subcommand exits non-zero (e.g. older `agy` builds).
async fn fetch_agy_cli_with<Invoke, InvokeFuture>(
    now: DateTime<Utc>,
    mut invoke: Invoke,
) -> Result<Fetched, ProviderFetchFailure>
where
    Invoke: FnMut(&'static [&'static str]) -> InvokeFuture,
    InvokeFuture: std::future::Future<Output = AgyInvocation>,
{
    let stdout = match invoke(AGY_USAGE_ARGS).await {
        AgyInvocation::Exited {
            success: true,
            stdout,
        } => stdout,
        AgyInvocation::Exited { success: false, .. } => match invoke(AGY_PRINT_USAGE_ARGS).await {
            AgyInvocation::Exited {
                success: true,
                stdout,
            } => stdout,
            AgyInvocation::Exited { success: false, .. } | AgyInvocation::SpawnFailed => {
                return Err(ProviderFetchFailure::terminal(
                    "Antigravity CLI usage failed.",
                ));
            }
            AgyInvocation::TimedOut => return Err(ProviderFetchFailure::terminal(AGY_TIMED_OUT)),
        },
        AgyInvocation::TimedOut => return Err(ProviderFetchFailure::terminal(AGY_TIMED_OUT)),
        AgyInvocation::SpawnFailed => {
            return Err(ProviderFetchFailure::terminal(
                "Antigravity CLI usage failed.",
            ));
        }
    };
    parse_agy_usage(&stdout, now)
        .map_err(|_| ProviderFetchFailure::terminal("Antigravity CLI usage could not be decoded."))
}

// ── agy JSON decoding ─────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct AgyUsageResponse {
    status: Option<String>,
    command: Option<AgyUsageCommand>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageCommand {
    name: Option<String>,
    data: Option<AgyUsageData>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageData {
    #[serde(default)]
    groups: Vec<AgyUsageGroup>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageGroup {
    name: Option<String>,
    #[serde(default)]
    buckets: Vec<AgyUsageBucket>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageBucket {
    id: Option<String>,
    name: Option<String>,
    /// The bucket's window, as `agy /usage` and `agy usage --json` both state it:
    /// "weekly" or "5h".
    window: Option<String>,
    #[serde(default)]
    disabled: bool,
    #[serde(rename = "remaining_fraction")]
    remaining_fraction: Option<f64>,
    #[serde(rename = "reset_time")]
    reset_time: Option<String>,
}

/// The window length a grouped Antigravity bucket declares in its `window`
/// field. Without it the engine has to learn the duration over several resets,
/// and until then the window card cannot draw a curve ("no recorded quota
/// history"); unknown values stay unknown and are learned as before.
fn agy_window_duration(window: Option<&str>) -> Option<DurationEvidence> {
    match window?.trim() {
        "weekly" => Some(DurationEvidence::contract(7 * 86_400)),
        "5h" => Some(DurationEvidence::contract(5 * 3_600)),
        _ => None,
    }
}

/// A grouped bucket (`agy usage --json` / `agy -p /usage`): card id and window
/// key `agy.<bucketId>.v1`, with the declared window as a contract duration
/// once the bucket is in use and its cycle has started by this Mac's clock.
fn agy_bucket_window(
    label: String,
    fraction: f64,
    reset: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    card_id: String,
    window: Option<&str>,
) -> Option<UsageWindow> {
    let in_use = fraction < 1.0;
    let contract = agy_window_duration(window).filter(|evidence| {
        in_use
            && reset.is_some_and(|reset| {
                reset
                    .timestamp()
                    .checked_sub(evidence.duration_seconds)
                    .is_some_and(|cycle_start| cycle_start <= now.timestamp())
            })
    });
    UsageWindow::try_from_provider_fraction(label, fraction, reset, now)
        .map(|usage| usage.with_identity(card_id.clone(), Some(card_id), None, contract))
}

pub(crate) fn parse_agy_usage(body: &[u8], now: DateTime<Utc>) -> Result<Fetched, String> {
    let response: AgyUsageResponse =
        serde_json::from_slice(body).map_err(|e| format!("decode agy usage: {e}"))?;
    if response.status.as_deref() != Some("SUCCESS") {
        return Err("agy usage command was not successful".to_string());
    }
    let command = response
        .command
        .ok_or_else(|| "agy usage response missing command".to_string())?;
    if command.name.as_deref() != Some("usage") {
        return Err("agy usage response missing usage command".to_string());
    }
    let data = command
        .data
        .ok_or_else(|| "agy usage response missing data".to_string())?;

    let mut windows = Vec::new();
    for group in data.groups {
        let group_name = group
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("Antigravity");
        for bucket in group.buckets {
            if bucket.disabled {
                continue;
            }
            let Some(id) = bucket
                .id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            let Some(fraction) = bucket.remaining_fraction else {
                continue;
            };
            let reset = bucket.reset_time.as_deref().and_then(parse_datetime);
            let label = bucket
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(|name| format!("{group_name} · {name}"))
                .unwrap_or_else(|| format!("{group_name} · Limit"));
            let card_id = format!("agy.{id}.v1");
            if let Some(window) = agy_bucket_window(
                label,
                fraction,
                reset,
                now,
                card_id,
                bucket.window.as_deref(),
            ) {
                windows.push(window);
            }
        }
    }
    if windows.is_empty() {
        return Err("agy usage response contained no valid quota windows".to_string());
    }

    Ok(Fetched {
        source: "agy".to_string(),
        identity: None,
        account_scope: Err(AccountScopeError::NoTrustedEvidence),
        history_scope: Err(AccountScopeError::NoTrustedEvidence),
        cache_binding: None,
        windows,
    })
}

// ── Legacy Keychain cleanup (remove items saved by earlier versions) ──────────

const CAPTURED_SERVICE: &str = "com.nyanako.tokenbar.antigravity-account";
const SECURITY_TOOL: &str = "/usr/bin/security";
const SECURITY_ITEM_NOT_FOUND: i32 = 44;
const CAPTURED_ITEM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoveError {
    InvalidKey,
    KeychainDeleteFailed,
}

impl RemoveError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::InvalidKey => "invalid_key",
            Self::KeychainDeleteFailed => "keychain_delete_failed",
        }
    }
}

/// `^[0-9a-f]{64}$`. Checked before any `security` process starts.
fn valid_captured_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn delete_item_argv(key: &str) -> Option<[String; 5]> {
    valid_captured_key(key).then(|| {
        [
            "delete-generic-password".to_string(),
            "-s".to_string(),
            CAPTURED_SERVICE.to_string(),
            "-a".to_string(),
            key.to_string(),
        ]
    })
}

/// Delete a legacy captured-account item from the macOS login Keychain.
/// Never revokes at Google.
pub(crate) async fn remove(key: &str) -> Result<(), RemoveError> {
    remove_with(key, |argv| async move {
        let mut command = tokio::process::Command::new(SECURITY_TOOL);
        command
            .args(&argv)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(CAPTURED_ITEM_TIMEOUT, command.output())
            .await
            .ok()?
            .ok()?;
        output.status.code()
    })
    .await
}

async fn remove_with<Run, RunFuture>(key: &str, run_delete: Run) -> Result<(), RemoveError>
where
    Run: FnOnce([String; 5]) -> RunFuture,
    RunFuture: std::future::Future<Output = Option<i32>>,
{
    let argv = delete_item_argv(key).ok_or(RemoveError::InvalidKey)?;
    match run_delete(argv).await {
        Some(0 | SECURITY_ITEM_NOT_FOUND) => Ok(()),
        _ => Err(RemoveError::KeychainDeleteFailed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn mark_executable(path: &Path) {
        #[cfg(unix)]
        {
            let mut permissions = std::fs::metadata(path).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(path, permissions).unwrap();
        }
        #[cfg(not(unix))]
        let _ = path;
    }

    fn agy_now() -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_700_000_000, 0).unwrap()
    }

    fn marker(value: &str) -> Option<String> {
        Some(value.to_string())
    }

    fn probe_fetched(now: DateTime<Utc>) -> Fetched {
        Fetched {
            source: "agy".to_string(),
            identity: None,
            account_scope: Err(AccountScopeError::NoTrustedEvidence),
            history_scope: Err(AccountScopeError::NoTrustedEvidence),
            cache_binding: None,
            windows: vec![UsageWindow::from_provider_used_percent(
                "Probe".to_string(),
                10.0,
                None,
                now,
            )],
        }
    }

    const AGY_ROLLING_5H_USAGE: &[u8] = br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
        {"name":"Gemini Models","buckets":[
          {"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.8,"reset_time":"2026-10-08T18:46:28Z"},
          {"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1,"reset_time":"2026-10-04T18:30:15Z"}
        ]},
        {"name":"Claude and GPT models","buckets":[
          {"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.6,"reset_time":"2026-10-04T16:00:00Z"}
        ]}]}}}"#;

    #[test]
    fn an_unused_rolling_bucket_gets_no_contract_at_any_clock() {
        let google_now = DateTime::parse_from_rfc3339("2026-10-04T13:30:15Z")
            .unwrap()
            .with_timezone(&Utc);
        let at = |now| -> Vec<Option<i64>> {
            parse_agy_usage(AGY_ROLLING_5H_USAGE, now)
                .unwrap()
                .windows
                .iter()
                .map(|w| w.duration_seconds_for_test())
                .collect()
        };
        for offset in [-1, 0, 1] {
            assert_eq!(
                at(google_now + chrono::Duration::seconds(offset)),
                [Some(7 * 86_400), None, Some(5 * 3_600)],
                "clock offset {offset}s"
            );
        }
        let early = DateTime::parse_from_rfc3339("2026-10-04T10:59:59Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(at(early)[2], None, "3p-5h before 11:00 cycle start");
    }

    #[test]
    fn a_chained_unused_bucket_after_a_reset_gets_no_contract() {
        let now = DateTime::parse_from_rfc3339("2026-10-04T21:40:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let chained = DateTime::parse_from_rfc3339("2026-10-05T02:32:24Z")
            .unwrap()
            .with_timezone(&Utc);
        let window = |fraction| {
            agy_bucket_window(
                "Gemini Models · Five Hour Limit Remaining".to_string(),
                fraction,
                Some(chained),
                now,
                "agy.gemini-5h.v1".to_string(),
                Some("5h"),
            )
            .unwrap()
            .duration_seconds_for_test()
        };
        assert_eq!(window(1.0), None, "chained phase, fraction 1");
        assert_eq!(window(0.99), Some(5 * 3_600));
    }

    #[test]
    fn parses_agy_usage_json_and_skips_disabled_buckets() {
        let now = DateTime::parse_from_rfc3339("2026-08-24T06:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let body = br#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"id": "gemini-weekly", "name": "Weekly Limit Remaining", "remaining_fraction": 0.8837259411811829, "reset_time": "2026-08-28T06:58:51Z"},
                                {"id": "gemini-5h", "name": "Five Hour Limit Remaining", "remaining_fraction": 1, "reset_time": "2026-08-24T18:14:23Z"}
                            ]
                        },
                        {
                            "name": "Claude and GPT models",
                            "buckets": [
                                {"id": "3p-weekly", "name": "Weekly Limit Remaining", "remaining_fraction": 0.0, "reset_time": "2026-08-31T13:14:23Z"},
                                {"id": "3p-5h", "name": "Five Hour Limit Remaining", "disabled": true, "remaining_fraction": 1, "reset_time": "2026-08-24T18:14:23Z"}
                            ]
                        }
                    ]
                }
            }
        }"#;

        let fetched = parse_agy_usage(body, now).unwrap();
        assert_eq!(fetched.source, "agy");
        assert_eq!(fetched.windows.len(), 3);
        assert_eq!(
            fetched.windows[0].label_for_test(),
            "Gemini Models · Weekly Limit Remaining"
        );
        assert!((fetched.windows[0].remaining_for_test() - 88.37259411811829).abs() < f64::EPSILON);
        assert_eq!(
            fetched.windows[0].pace_window_key_for_test(),
            Some("agy.gemini-weekly.v1")
        );
        assert_eq!(
            fetched.windows[2].pace_window_key_for_test(),
            Some("agy.3p-weekly.v1")
        );
        let wire = serde_json::to_value(&fetched.windows[1]).unwrap();
        assert_eq!(wire["cardId"], "agy.gemini-5h.v1");
    }

    #[test]
    fn agy_usage_window_field_sets_the_duration() {
        let now = DateTime::parse_from_rfc3339("2026-10-03T06:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let body = br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
              {"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.8456,"reset_time":"2026-10-08T18:46:28Z"},
              {"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.9389,"reset_time":"2026-10-03T07:43:34Z"},
              {"id":"odd","name":"Odd Limit Remaining","window":"monthly","remaining_fraction":1,"reset_time":"2026-10-30T00:00:00Z"}
            ]}]}}}"#;
        let fetched = parse_agy_usage(body, now).unwrap();
        let durations: Vec<Option<i64>> = fetched
            .windows
            .iter()
            .map(|w| w.duration_seconds_for_test())
            .collect();
        assert_eq!(durations, [Some(7 * 86_400), Some(5 * 3_600), None]);
    }

    #[test]
    fn rejects_agy_usage_without_valid_windows() {
        let now = Utc::now();
        let body = br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"bad","remaining_fraction":2.0}]}]}}}"#;
        assert!(parse_agy_usage(body, now).is_err());

        let all_disabled = br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"3p-5h","disabled":true,"remaining_fraction":1.0}]}]}}}"#;
        assert!(parse_agy_usage(all_disabled, now).is_err());
    }

    #[test]
    fn rejects_agy_chat_response_without_usage_command() {
        let now = Utc::now();
        let body = br#"{
            "status": "SUCCESS",
            "response": "A model-generated answer",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        }"#;
        assert!(parse_agy_usage(body, now).is_err());
    }

    #[tokio::test]
    async fn primary_fetch_maps_cli_not_found_and_not_signed_in_by_in_use() {
        let missing = fetch_primary(
            || async { Err(ProviderFetchFailure::terminal(AGY_NOT_FOUND)) },
            || false,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            missing,
            ProviderFetchFailure::Terminal { ref display } if display == ANTIGRAVITY_UNCONFIGURED_ERROR
        ));

        let installed = fetch_primary(
            || async { Err(ProviderFetchFailure::terminal(AGY_NOT_FOUND)) },
            || true,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            installed,
            ProviderFetchFailure::Terminal { ref display } if display == ANTIGRAVITY_CLI_REQUIRED_ERROR
        ));

        let signed_out = fetch_primary(
            || async { Err(ProviderFetchFailure::terminal(AGY_NOT_SIGNED_IN)) },
            || true,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            signed_out,
            ProviderFetchFailure::Terminal { ref display } if display == ANTIGRAVITY_CLI_NOT_SIGNED_IN_ERROR
        ));
    }

    #[test]
    fn antigravity_in_use_reads_only_existence() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("Antigravity.app");
        let bin = root.path().join("bin");
        let extra = root.path().join("homebrew-agy");
        std::fs::create_dir_all(&bin).unwrap();
        let path_env = bin.clone().into_os_string();
        let apps = [app.clone()];

        assert!(!antigravity_in_use_with(
            &apps,
            Some(&path_env),
            std::slice::from_ref(&extra)
        ));
        std::fs::create_dir_all(&app).unwrap();
        assert!(antigravity_in_use_with(&apps, None, &[]));

        let agy = bin.join("agy");
        std::fs::write(&agy, b"").unwrap();
        mark_executable(&agy);
        assert!(antigravity_in_use_with(&[], Some(&path_env), &[]));

        std::fs::write(&extra, b"").unwrap();
        mark_executable(&extra);
        assert!(antigravity_in_use_with(
            &[],
            None,
            std::slice::from_ref(&extra)
        ));
    }

    #[tokio::test]
    async fn agy_usage_subcommand_is_preferred_and_falls_back_to_print_on_nonzero_exit() {
        let now = agy_now();
        let valid_json = br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","remaining_fraction":0.9,"reset_time":"2026-10-08T18:46:28Z"}]}]}}}"#.to_vec();

        // Subcommand succeeds -> --print /usage is never invoked.
        let calls: RefCell<Vec<&'static [&'static str]>> = RefCell::new(Vec::new());
        let fetched = fetch_agy_cli_with(now, |args| {
            calls.borrow_mut().push(args);
            let body = valid_json.clone();
            async move {
                AgyInvocation::Exited {
                    success: true,
                    stdout: body,
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(fetched.source, "agy");
        assert_eq!(*calls.borrow(), vec![AGY_USAGE_ARGS]);

        // Subcommand exits non-zero (older agy) -> falls back to --print /usage.
        let calls: RefCell<Vec<&'static [&'static str]>> = RefCell::new(Vec::new());
        let fetched = fetch_agy_cli_with(now, |args| {
            calls.borrow_mut().push(args);
            let body = valid_json.clone();
            async move {
                if args == AGY_USAGE_ARGS {
                    AgyInvocation::Exited {
                        success: false,
                        stdout: Vec::new(),
                    }
                } else {
                    AgyInvocation::Exited {
                        success: true,
                        stdout: body,
                    }
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(fetched.source, "agy");
        assert_eq!(*calls.borrow(), vec![AGY_USAGE_ARGS, AGY_PRINT_USAGE_ARGS]);

        // Subcommand times out -> stops immediately without falling back.
        let calls: RefCell<Vec<&'static [&'static str]>> = RefCell::new(Vec::new());
        let err = fetch_agy_cli_with(now, |args| {
            calls.borrow_mut().push(args);
            async { AgyInvocation::TimedOut }
        })
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ProviderFetchFailure::Terminal { ref display } if display == AGY_TIMED_OUT
        ));
        assert_eq!(*calls.borrow(), vec![AGY_USAGE_ARGS]);
    }

    async fn run_gate(
        latch: &std::sync::Mutex<AgyLatch>,
        marker: Option<String>,
        runs: &Cell<usize>,
        outcome: Result<(), bool>,
    ) -> Result<Fetched, ProviderFetchFailure> {
        fetch_agy_cli_gated(agy_now(), true, marker, latch, |now| {
            runs.set(runs.get() + 1);
            async move {
                match outcome {
                    Ok(()) => Ok(probe_fetched(now)),
                    Err(spawned) => Err(AgyRunError {
                        failure: ProviderFetchFailure::terminal("Antigravity CLI usage failed."),
                        spawned,
                    }),
                }
            }
        })
        .await
    }

    fn latch_state(latch: &std::sync::Mutex<AgyLatch>) -> AgyLatch {
        latch.lock().unwrap().clone()
    }

    #[tokio::test]
    async fn a_missing_login_marker_does_not_spawn_the_cli() {
        let latch = std::sync::Mutex::new(AgyLatch::Idle);
        let runs = Cell::new(0);

        let blocked = run_gate(&latch, None, &runs, Ok(())).await;
        assert_eq!(runs.get(), 0, "a signed-out agy must not be spawned");
        assert!(matches!(blocked, Err(ProviderFetchFailure::Terminal { .. })));
        assert_eq!(latch_state(&latch), AgyLatch::Idle);

        assert!(run_gate(&latch, marker("m1"), &runs, Ok(())).await.is_ok());
        assert_eq!(runs.get(), 1);
        assert_eq!(latch_state(&latch), AgyLatch::Idle);
    }

    #[tokio::test]
    async fn a_spawned_failure_latches_until_the_marker_changes() {
        let latch = std::sync::Mutex::new(AgyLatch::Idle);
        let runs = Cell::new(0);

        assert!(run_gate(&latch, marker("m1"), &runs, Err(true))
            .await
            .is_err());
        assert_eq!(runs.get(), 1);
        assert_eq!(
            latch_state(&latch),
            AgyLatch::Failed {
                marker: "m1".to_string(),
                retry_at: None
            }
        );

        let paused = run_gate(&latch, marker("m1"), &runs, Ok(())).await;
        assert_eq!(runs.get(), 1);
        assert!(matches!(paused, Err(ProviderFetchFailure::Terminal { .. })));

        assert!(run_gate(&latch, marker("m2"), &runs, Ok(())).await.is_ok());
        assert_eq!(runs.get(), 2);
        assert_eq!(latch_state(&latch), AgyLatch::Idle);
    }

    #[tokio::test]
    async fn a_timed_out_run_retries_after_the_cooldown() {
        let latch = std::sync::Mutex::new(AgyLatch::Idle);
        let runs = Cell::new(0);
        let t0 = agy_now();
        let (latch, runs) = (&latch, &runs);
        let gate = |at: DateTime<Utc>, display: Option<&'static str>| {
            fetch_agy_cli_gated(at, true, marker("m1"), latch, move |now| {
                runs.set(runs.get() + 1);
                async move {
                    match display {
                        None => Ok(probe_fetched(now)),
                        Some(text) => Err(AgyRunError {
                            failure: ProviderFetchFailure::terminal(text),
                            spawned: true,
                        }),
                    }
                }
            })
        };
        assert!(gate(t0, Some(AGY_TIMED_OUT)).await.is_err());
        assert_eq!(runs.get(), 1);
        let early = gate(t0 + chrono::Duration::seconds(AGY_RETRY_SECS - 1), None).await;
        assert_eq!(runs.get(), 1);
        assert!(
            matches!(early, Err(ProviderFetchFailure::Terminal { display }) if display == AGY_TIMED_OUT_RETRYING)
        );
        assert!(gate(t0 + chrono::Duration::seconds(AGY_RETRY_SECS), None)
            .await
            .is_ok());
        assert_eq!(runs.get(), 2);
        assert_eq!(latch_state(latch), AgyLatch::Idle);
    }

    #[tokio::test]
    async fn an_in_flight_attempt_blocks_an_overlapping_poll() {
        let latch = std::sync::Mutex::new(AgyLatch::InFlight);
        let runs = Cell::new(0);
        let blocked = run_gate(&latch, marker("m1"), &runs, Ok(())).await;
        assert_eq!(runs.get(), 0);
        assert!(matches!(blocked, Err(ProviderFetchFailure::Terminal { .. })));
        assert_eq!(latch_state(&latch), AgyLatch::InFlight);
    }

    #[tokio::test]
    async fn a_cancelled_attempt_releases_the_latch() {
        let latch = std::sync::Mutex::new(AgyLatch::Idle);
        let runs = Cell::new(0);

        let cancelled = tokio::time::timeout(
            std::time::Duration::from_millis(10),
            fetch_agy_cli_gated(agy_now(), true, marker("m1"), &latch, |_| {
                runs.set(runs.get() + 1);
                std::future::pending::<Result<Fetched, AgyRunError>>()
            }),
        )
        .await;
        assert!(cancelled.is_err());
        assert_eq!(runs.get(), 1);
        assert_eq!(latch_state(&latch), AgyLatch::Idle);
    }

    // Pins that neither `-w` nor `-g` (which would request the secret) is added.
    #[test]
    fn keychain_query_requests_attributes_only() {
        assert_eq!(
            AGY_KEYCHAIN_QUERY,
            &["find-generic-password", "-s", "gemini", "-a", "antigravity"]
        );
    }

    #[test]
    fn keychain_mdat_is_parsed_from_attribute_output() {
        let with_mdat = "keychain: \"/Users/x/Library/Keychains/login.keychain-db\"\n\
            attributes:\n    \"acct\"<blob>=\"antigravity\"\n    \
            \"mdat\"<timedate>=0x32303236303932333137343035365A00  \"20260923174056Z\\000\"\n    \
            \"svce\"<blob>=\"gemini\"\n";
        assert_eq!(
            parse_keychain_mdat(with_mdat).as_deref(),
            Some("0x32303236303932333137343035365A00  \"20260923174056Z\\000\"")
        );

        let without_mdat = "attributes:\n    \"acct\"<blob>=\"antigravity\"\n";
        assert_eq!(parse_keychain_mdat(without_mdat), None);
    }

    #[tokio::test]
    async fn remove_validates_key_before_spawning_and_accepts_missing_items() {
        let valid_key = "a".repeat(64);
        let seen = Cell::new(false);
        assert_eq!(
            remove_with("not-hex", |_| {
                seen.set(true);
                async { Some(0) }
            })
            .await,
            Err(RemoveError::InvalidKey)
        );
        assert!(!seen.get());

        let expected_key = valid_key.clone();
        assert!(remove_with(&valid_key, |argv| async move {
            assert_eq!(argv[0], "delete-generic-password");
            assert_eq!(argv[2], CAPTURED_SERVICE);
            assert_eq!(argv[4], expected_key);
            Some(SECURITY_ITEM_NOT_FOUND)
        })
        .await
        .is_ok());

        assert_eq!(
            remove_with(&"b".repeat(64), |_| async { Some(1) }).await,
            Err(RemoveError::KeychainDeleteFailed)
        );
    }

    #[test]
    fn property_disabled_buckets_never_emit_windows_across_valid_fractions() {
        let now = agy_now();
        let fractions = [0.0, 0.25, 0.5, 0.99, 1.0];
        for enabled_mask in 0u8..16 {
            let mut buckets = Vec::new();
            let mut expected_ids = Vec::new();
            for (idx, fraction) in fractions.iter().take(4).enumerate() {
                let disabled = (enabled_mask & (1 << idx)) == 0;
                let id = format!("bucket-{idx}");
                if !disabled {
                    expected_ids.push(format!("agy.{id}.v1"));
                }
                buckets.push(serde_json::json!({
                    "id": id,
                    "name": format!("Bucket {idx}"),
                    "window": if idx % 2 == 0 { "weekly" } else { "5h" },
                    "disabled": disabled,
                    "remaining_fraction": fraction,
                    "reset_time": "2026-10-08T18:46:28Z",
                }));
            }
            let body = serde_json::to_vec(&serde_json::json!({
                "status": "SUCCESS",
                "command": {
                    "name": "usage",
                    "data": { "groups": [{ "name": "Group", "buckets": buckets }] }
                }
            }))
            .unwrap();
            let parsed = parse_agy_usage(&body, now);
            if expected_ids.is_empty() {
                assert!(parsed.is_err(), "mask {enabled_mask} had all buckets disabled");
            } else {
                let fetched = parsed.expect("enabled buckets must parse");
                let actual_ids: Vec<String> = fetched
                    .windows
                    .iter()
                    .map(|w| w.pace_window_key_for_test().unwrap().to_string())
                    .collect();
                assert_eq!(actual_ids, expected_ids, "mask {enabled_mask}");
            }
        }
    }
}
