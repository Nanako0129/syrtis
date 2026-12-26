//! Antigravity (Google Code Assist) usage/quota — ported from codexbar's
//! Antigravity provider. Antigravity 2.0 (the IDE and the `antigravity-cli`
//! that replaced `gemini-cli`) does NOT persist per-message token counts
//! locally, so a contribution-graph style breakdown isn't derivable; the quota
//! API is the only usable signal. Routes are tiered as on macOS (#605), and
//! every route but Tier 0 is off until the host turns it on:
//!
//! - **Tier 0 (always on): `agy` CLI (`agy`)** — run
//!   `agy.exe --print /usage --output-format json` for the grouped quota
//!   buckets, behind the Windows gates of `fetch_agy_cli_gated` (a trusted
//!   executable, agy's Credential Manager login, the latch, DNS).
//! - **Tier 1 (`tb_set_antigravity_local_ide_rpc`, default off): Local IDE API
//!   (`cli`)** — when Antigravity is running, find its `language_server`
//!   process (carrying a `--csrf_token`), discover its listening ports with
//!   platform-native process tools, and call the local Connect-RPC
//!   `GetUserStatus` over loopback TLS.
//! - **Tier 2 (`tb_set_antigravity_remote_fallback`, default off): OAuth
//!   remote (`oauth`)** — read the shared Google creds under
//!   `GEMINI_CLI_HOME` (falling back to `~/.gemini`), refresh against Google
//!   (client id/secret scanned from the installed IDE / agy binaries), and hit
//!   the `cloudcode-pa.googleapis.com` Code Assist quota endpoints.
//! - **Tier 3 (`tb_set_antigravity_captured_accounts_enabled`, default off):
//!   captured accounts** — capture, automatic capture, per-account polling and
//!   (with Tier 2 also on) the bound substitution of plan E.
//!
//! Routing is in `fetch_tiers`; each gate reads its flag itself. Tier 0 runs
//! first unless Tier 1 is on, in which case the local IDE route runs first and
//! agy only when it misses; Tier 2 follows a failed agy. With every
//! flag off a missing or signed-out agy ends the primary fetch with a fixed
//! Terminal message, or with `ANTIGRAVITY_UNCONFIGURED_ERROR` when existence
//! checks find no trace of Antigravity on this PC (`antigravity_in_use`).
//!
//! Every route yields per-model "remaining fraction + reset" which map to
//! `UsageWindow`s.

use crate::agent_account_scope::{
    self, AccountScope, AccountScopeError, AuthoritativeIdKind, HistoryScope, RefreshCheckpoint,
    RefreshScopeTransaction,
};
use crate::agent_quota_duration::DurationEvidence;
#[cfg(windows)]
use crate::agy_run_log;
#[cfg(windows)]
use crate::agy_usage_command::{UsageCommand, VERSION_ARGUMENT, VERSION_TIMEOUT};
use crate::agent_usage::{
    clean_plan, parse_datetime, percent_encode, provider_http_client_builder, read_response_body,
    request_after_verified_binding, AgentIdentity, ProviderCacheBinding, ProviderFetchFailure,
    QuotaSummaryFallbackReason, ResponseReadFailure, SafeQuotaSummaryFallback,
    SafeTransportDiagnostic, TransportErrorFacts, TransportPhase, UsageWindow,
};
use base64::Engine;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, value::RawValue, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// Cloud Code's answer to a sign-in it has no plan for: HTTP 200 and a full
/// allowance for everything, not an error. Accounts signed in with the unified
/// login (Antigravity 2.40, agy 1.4) get it on this API: `loadCodeAssist`
/// names no tier, and `retrieveUserQuotaSummary` returns one "All Models"
/// group with a bucket per model, each `remainingFraction: 1` with no window
/// and no reset (#674; also CodexBar #4293 and Claude-Code-Usage-Monitor
/// #264). `agy /usage` still reports the account's real quota.
const ANTIGRAVITY_PLACEHOLDER_QUOTA: &str =
    "Google returned no real quota for this sign-in. Sign in to this account with agy to see it.";

const LANG_SERVICE: &str = "/exa.language_server_pb.LanguageServerService/GetUserStatus";
const LANG_QUOTA_SUMMARY: &str =
    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
/// A chosen bound, not a measured latency: the summary request runs after
/// `GetUserStatus` on every local poll, and the client's 8 s would let a slow
/// answer hold up the whole refresh.
const LOCAL_SUMMARY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
const CODE_ASSIST_BASE: &str = "https://cloudcode-pa.googleapis.com/v1internal";
/// `retrieveUserQuotaSummary` only; see `code_assist_url`.
const CODE_ASSIST_DAILY_BASE: &str = "https://daily-cloudcode-pa.googleapis.com/v1internal";
const QUOTA_SUMMARY_METHOD: &str = "retrieveUserQuotaSummary";
/// The summary is tried before the model catalog on every poll, so a daily
/// host that never answers must not hold each refresh for the client's 30 s.
/// codexbar caps the same call at 2 s; 10 s here is a chosen bound, not a
/// measurement.
const QUOTA_SUMMARY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// codexbar dbdd465b4 reports that Cloud Code answers quota calls with 403
/// SUBSCRIPTION_REQUIRED or a legacy model list unless the User-Agent is in
/// the `antigravity/hub/` family (not measured on Windows). Sent on every
/// Code Assist method (loadCodeAssist, fetchAvailableModels,
/// retrieveUserQuota, retrieveUserQuotaSummary), never on the oauth2 token
/// refresh. The maintainer accepted the fingerprint risk
/// for the Mac on 2026-11-04 and this Windows suffix on 2026-11-05 (WIN-P9 U2).
///
/// The version also decides which quota groups the summary carries. Measured
/// on the maintainer's Mac only (2026-11-04/05, darwin suffix): with hub/2.9.1
/// both accounts got "Gemini Models" and "Claude and GPT models" while
/// `agy /usage` showed a third group, "Gemini 4 Argon"; with 2.23.0 the
/// entitled account got Argon too. agy-swap (aklkbqx/agy-swap
/// internal/app/user_agent.go) states the hub from 2.20 adds Argon, sends
/// 2.23.0, and builds the suffix from Go's runtime.GOOS/GOARCH. What Google
/// returns for this Windows suffix is unmeasured until the device check on the
/// Windows test machine. Bump the version here when Google raises the
/// threshold again. Windows ships x86_64 and aarch64 only; any other target
/// fails to compile here instead of sending a wrong suffix.
#[cfg(target_arch = "x86_64")]
const CODE_ASSIST_USER_AGENT: &str = "antigravity/hub/2.23.0 windows/amd64";
#[cfg(target_arch = "aarch64")]
const CODE_ASSIST_USER_AGENT: &str = "antigravity/hub/2.23.0 windows/arm64";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const REFRESH_SAFETY_SECS: i64 = 60;

pub(crate) const ANTIGRAVITY_UNCONFIGURED_ERROR: &str =
    "Antigravity is not logged in. Re-login in Antigravity.";
/// A credential that exists but cannot be used (permission error, corrupt
/// JSON, ...). Distinct from `ANTIGRAVITY_UNCONFIGURED_ERROR`: a genuinely
/// absent file means nothing is configured, but a file that exists and can't
/// be read belongs to a configured account with a broken credential and must
/// say so rather than reading as "you never set this up".
const ANTIGRAVITY_UNREADABLE_ERROR: &str =
    "Antigravity credentials could not be read. Re-login in Antigravity.";
/// A Code Assist 401. A captured account rewrites it (`fetch_captured_with`):
/// re-login in Antigravity would sign in the wrong account.
const ANTIGRAVITY_AUTH_EXPIRED: &str = "Antigravity Google auth expired. Re-login in Antigravity.";

#[derive(Debug, Clone)]
pub(crate) struct Fetched {
    pub source: String,
    pub identity: Option<AgentIdentity>,
    pub account_scope: Result<AccountScope, AccountScopeError>,
    pub history_scope: Result<HistoryScope, AccountScopeError>,
    pub cache_binding: Option<ProviderCacheBinding>,
    pub windows: Vec<UsageWindow>,
    /// Set by the agy route (`fetch_agy_cli_gated`): the login marker of agy's
    /// credential as read BEFORE the run; and by the bound substitution
    /// (`BoundOAuth::substitute`): the marker read before this fetch. `None` on
    /// every other route, so `source == "oauth"` with a marker can only be the
    /// substitution (the `oauth_creds.json` route never sets it).
    pub agy_login_marker: Option<String>,
    /// Secret-free diagnostic attached when `retrieveUserQuotaSummary` fell
    /// back to the per-model catalog (`fetchAvailableModels` /
    /// `retrieveUserQuota`). `None` when summary succeeded or was not used.
    pub summary_fallback: Option<SafeQuotaSummaryFallback>,
}

#[derive(Debug)]
enum LocalAttempt {
    Success(Fetched),
    RouteMiss,
}

#[derive(Debug)]
enum PrimaryAttempt<Context> {
    Success(Fetched),
    Forbidden(Context),
    SchemaContradiction {
        context: Context,
        failure: ProviderFetchFailure,
    },
    Transient(Context),
    FinalFailure(ProviderFetchFailure),
}

async fn fetch_with<
    Local,
    LocalFuture,
    Primary,
    PrimaryFuture,
    Secondary,
    SecondaryFuture,
    Context,
>(
    local_attempt: Local,
    primary_remote_attempt: Primary,
    secondary_remote_attempt: Secondary,
) -> Result<Fetched, ProviderFetchFailure>
where
    Local: FnOnce() -> LocalFuture,
    LocalFuture: std::future::Future<Output = LocalAttempt>,
    Primary: FnOnce() -> PrimaryFuture,
    PrimaryFuture: std::future::Future<Output = PrimaryAttempt<Context>>,
    Secondary: FnOnce(Context) -> SecondaryFuture,
    SecondaryFuture: std::future::Future<Output = Result<Fetched, ProviderFetchFailure>>,
{
    if let LocalAttempt::Success(fetched) = local_attempt().await {
        return Ok(fetched);
    }

    match primary_remote_attempt().await {
        PrimaryAttempt::Success(fetched) => Ok(fetched),
        PrimaryAttempt::Forbidden(context) => secondary_remote_attempt(context).await,
        PrimaryAttempt::SchemaContradiction { context, failure } => {
            match secondary_remote_attempt(context).await {
                Ok(fetched) => Ok(fetched),
                Err(_) => Err(failure),
            }
        }
        PrimaryAttempt::Transient(context) => match secondary_remote_attempt(context).await {
            Ok(fetched) => Ok(fetched),
            Err(failure) => Err(failure),
        },
        PrimaryAttempt::FinalFailure(failure) => Err(failure),
    }
}

/// The primary card: `fetch_tiers` with the real routes. With Tier 1 off (the
/// default) `agy` runs first, then Tier 2 when on. With Tier 1 on the local
/// IDE route runs first, and `agy` only when it misses; Tier 2 follows a
/// failed agy as before. With `bound` (plan E:
/// agy's current account is a captured account bound under agy's current
/// login) and Tiers 2 and 3 on, a failed OAuth route is replaced by that
/// account's OAuth result when the login is still the same at the decision
/// point (`fetch_oauth_with_bound`).
pub(crate) async fn fetch(
    now: DateTime<Utc>,
    bound: Option<BoundOAuth>,
) -> Result<Fetched, ProviderFetchFailure> {
    let identity = bound.as_ref().and_then(BoundOAuth::identity_without_quota);
    let bound_key = bound.as_ref().map(|bound| bound.key.clone());
    fetch_tiers(
        || async move {
            let mut fetched = fetch_agy_cli(now).await?;
            // Switched off, the stored accounts have no cards that record.
            let stored = if captured_accounts_allowed() { captured_accounts() } else { Vec::new() };
            assign_history(
                &mut fetched,
                bound_key.as_deref(),
                identity,
                &stored,
                agent_account_scope::resolve_authoritative,
                agent_account_scope::resolve_history_scope,
            );
            Ok(fetched)
        },
        || async move {
            match fetch_local_ide(now).await {
                Ok(local) if !local.windows.is_empty() => LocalAttempt::Success(local),
                Ok(_) | Err(_) => LocalAttempt::RouteMiss,
            }
        },
        antigravity_in_use,
        || fetch_oauth_primary(now),
        |context| fetch_oauth_secondary(context, now),
        bound,
        login_marker,
    )
    .await
}

/// Shown when Antigravity's IDE or credentials exist on this PC, the risky
/// routes are off, and the `agy` CLI was not found. Text identical to macOS
/// (#605); not translated.
pub(crate) const ANTIGRAVITY_CLI_REQUIRED_ERROR: &str = "Antigravity CLI (agy) was not found. Install and sign in to `agy`, or enable \"Read from running Antigravity IDE\" in Settings › Accounts › Antigravity.";

/// Shown when `agy` is installed but has no saved login and Tier 1 is off.
/// Text identical to macOS (#605).
pub(crate) const ANTIGRAVITY_CLI_NOT_SIGNED_IN_ERROR: &str = "Antigravity CLI is not signed in. Sign in to `agy`, or enable \"Read from running Antigravity IDE\" in Settings › Accounts › Antigravity.";

/// Shown when Tier 1 is on and missed, Tier 2 is off, and `agy` was not
/// found. Terminal, and not `ANTIGRAVITY_UNCONFIGURED_ERROR`, so the card
/// keeps its tab and says what to do. Text identical to macOS (#605).
pub(crate) const ANTIGRAVITY_LOCAL_ONLY_ERROR: &str = "Antigravity isn't running. Open it to see quota, or install `agy` CLI for compliant quota checks.";

/// Tier 2 gate: whether the primary card may use the OAuth routes (creds
/// read, token refresh, client scan, Code Assist) and, with Tier 3 also on,
/// the bound substitution and its agy login-marker read. It does not gate the
/// `agy` CLI (Tier 0). Off until the host says otherwise
/// (`tb_set_antigravity_remote_fallback`), so a process that never heard from
/// C# never reaches Google's internal endpoints on the primary's behalf.
static REMOTE_FALLBACK_ALLOWED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(REMOTE_FALLBACK_DEFAULT);
const REMOTE_FALLBACK_DEFAULT: bool = false;

/// Tier 1 gate: whether the primary card may look for the IDE's
/// `language_server` process (PowerShell process discovery) and call its
/// loopback RPC (`tb_set_antigravity_local_ide_rpc`). Off by default.
static LOCAL_IDE_RPC_ALLOWED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(LOCAL_IDE_RPC_DEFAULT);
const LOCAL_IDE_RPC_DEFAULT: bool = false;

/// Tier 3 gate: capture, automatic capture, captured-account polling and the
/// bound substitution (`tb_set_antigravity_captured_accounts_enabled`). Off by
/// default.
static CAPTURED_ACCOUNTS_ALLOWED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(CAPTURED_ACCOUNTS_DEFAULT);
const CAPTURED_ACCOUNTS_DEFAULT: bool = false;

pub(crate) fn remote_fallback_allowed() -> bool {
    REMOTE_FALLBACK_ALLOWED.load(std::sync::atomic::Ordering::SeqCst)
}

pub(crate) fn local_ide_rpc_allowed() -> bool {
    LOCAL_IDE_RPC_ALLOWED.load(std::sync::atomic::Ordering::SeqCst)
}

pub(crate) fn captured_accounts_allowed() -> bool {
    CAPTURED_ACCOUNTS_ALLOWED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Serialises every test that sets one of the three gates
/// (`REMOTE_FALLBACK_ALLOWED`, `LOCAL_IDE_RPC_ALLOWED`,
/// `CAPTURED_ACCOUNTS_ALLOWED`) or runs code that reads them. A test that also
/// needs `CAPTURED_ACCOUNTS_TEST_LOCK` takes that one first.
#[cfg(test)]
pub(crate) static GATES_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const REMOTE_FALLBACK_INVALID_JSON: &str = "invalid_remote_fallback_json";
const LOCAL_IDE_RPC_INVALID_JSON: &str = "invalid_local_ide_rpc_json";
const CAPTURED_ACCOUNTS_ENABLED_INVALID_JSON: &str = "invalid_captured_accounts_enabled_json";

/// The one setter shape for the three gates: `{"allowed":true|false}`. `None`
/// (a NULL pointer) turns the gate off with `{"allowed":false}`. Anything else
/// turns it off first, then fails with `invalid_code`: a bad input never
/// leaves a gate on, and the input is never echoed.
fn set_allowed_flag(
    flag: &std::sync::atomic::AtomicBool,
    raw: Option<&[u8]>,
    invalid_code: &str,
) -> Result<Value, String> {
    use std::sync::atomic::Ordering::SeqCst;
    flag.store(false, SeqCst);
    let Some(raw) = raw else {
        return Ok(json!({ "allowed": false }));
    };
    // `from_slice` also rejects bytes that are not UTF-8.
    let allowed = serde_json::from_slice::<Value>(raw)
        .ok()
        .and_then(|input| input.as_object()?.get("allowed")?.as_bool())
        .ok_or_else(|| invalid_code.to_string())?;
    flag.store(allowed, SeqCst);
    Ok(json!({ "allowed": allowed }))
}

/// `tb_set_antigravity_remote_fallback` (Tier 2).
pub(crate) fn set_remote_fallback(raw: Option<&[u8]>) -> Result<Value, String> {
    set_allowed_flag(&REMOTE_FALLBACK_ALLOWED, raw, REMOTE_FALLBACK_INVALID_JSON)
}

/// `tb_set_antigravity_local_ide_rpc` (Tier 1).
pub(crate) fn set_local_ide_rpc(raw: Option<&[u8]>) -> Result<Value, String> {
    set_allowed_flag(&LOCAL_IDE_RPC_ALLOWED, raw, LOCAL_IDE_RPC_INVALID_JSON)
}

/// `tb_set_antigravity_captured_accounts_enabled` (Tier 3).
pub(crate) fn set_captured_accounts_enabled(raw: Option<&[u8]>) -> Result<Value, String> {
    set_allowed_flag(
        &CAPTURED_ACCOUNTS_ALLOWED,
        raw,
        CAPTURED_ACCOUNTS_ENABLED_INVALID_JSON,
    )
}

/// Every primary route, tiered (macOS `fetch_tiers`, #605). Each gate reads
/// its flag itself (never a parameter). Tier 1's flag is read once, at the
/// top, and decides the order and the messages for this whole fetch (a switch
/// flipped mid-fetch takes effect on the next poll); Tier 2's (and Tier 3's)
/// are read right before their steps start, so turning one off mid-fetch
/// starts no new step; a step already running may finish.
///
/// 1. Tier 1 on (`local_ide_rpc_allowed()`): the local IDE route first. Its
///    success is the card, and `agy` is not run at all on that poll (no
///    Credential Manager read, no agy process). On a miss, step 2. The local
///    route is asked at most once per fetch: never again after agy fails.
///    Tier 1 off (the default): the local route is not run; step 2 first.
/// 2. Tier 0, `agy`. Its success is the card; its failure goes on to step 3.
/// 3. Tier 2, the OAuth routes (and, inside `fetch_oauth_with_bound`, the
///    bound substitution), only while `remote_fallback_allowed()`. When they
///    fail too, their failure is shown if agy was not found or not signed in,
///    or if it is Transient (so its own last-good still serves); otherwise
///    agy's failure. One exception: agy not found or not signed in and the
///    OAuth failure is the Terminal `ANTIGRAVITY_UNCONFIGURED_ERROR`, while
///    `in_use` finds Antigravity on this PC: step 4's CLI message for agy's
///    failure (`agy_cli_failure`) is shown instead, so the card stays visible
///    with a way out. With `in_use` false the sentinel stays (card hidden).
///    `in_use` is asked only in that case.
/// 4. Nothing answered with Tier 2 off: `ANTIGRAVITY_UNCONFIGURED_ERROR` when
///    `in_use` finds no trace of Antigravity (the card stays hidden);
///    otherwise `agy_cli_failure`: agy not found:
///    `ANTIGRAVITY_LOCAL_ONLY_ERROR` with Tier 1 on, else
///    `ANTIGRAVITY_CLI_REQUIRED_ERROR`; agy not signed in with Tier 1 off:
///    `ANTIGRAVITY_CLI_NOT_SIGNED_IN_ERROR`; otherwise agy's own failure.
async fn fetch_tiers<
    Agy,
    AgyFuture,
    Local,
    LocalFuture,
    InUse,
    Primary,
    PrimaryFuture,
    Secondary,
    SecondaryFuture,
    Context,
    Marker,
>(
    agy_attempt: Agy,
    local_attempt: Local,
    in_use: InUse,
    primary_remote_attempt: Primary,
    secondary_remote_attempt: Secondary,
    bound: Option<BoundOAuth>,
    post_marker: Marker,
) -> Result<Fetched, ProviderFetchFailure>
where
    Agy: FnOnce() -> AgyFuture,
    AgyFuture: std::future::Future<Output = Result<Fetched, AgyFailure>>,
    Local: FnOnce() -> LocalFuture,
    LocalFuture: std::future::Future<Output = LocalAttempt>,
    InUse: FnOnce() -> bool,
    Primary: FnOnce() -> PrimaryFuture,
    PrimaryFuture: std::future::Future<Output = PrimaryAttempt<Context>>,
    Secondary: FnOnce(Context) -> SecondaryFuture,
    SecondaryFuture: std::future::Future<Output = Result<Fetched, ProviderFetchFailure>>,
    Marker: FnOnce() -> Option<String>,
{
    // Read once: it orders this fetch and picks its messages below.
    let local_on = local_ide_rpc_allowed();
    if local_on {
        if let LocalAttempt::Success(fetched) = local_attempt().await {
            return Ok(fetched);
        }
    }

    let agy_failure = match agy_attempt().await {
        Ok(fetched) => return Ok(fetched),
        Err(failure) => failure,
    };

    let agy_absent_or_signed_out =
        matches!(agy_failure, AgyFailure::NotFound | AgyFailure::NotSignedIn);

    if remote_fallback_allowed() {
        let oauth = fetch_oauth_with_bound(
            || {
                fetch_with(
                    || async { LocalAttempt::RouteMiss },
                    primary_remote_attempt,
                    |context| async move {
                        if !remote_fallback_allowed() {
                            return Err(ProviderFetchFailure::terminal(
                                ANTIGRAVITY_LOCAL_ONLY_ERROR,
                            ));
                        }
                        secondary_remote_attempt(context).await
                    },
                )
            },
            bound,
            post_marker,
        )
        .await;
        let oauth_failure = match oauth {
            Ok(fetched) => return Ok(fetched),
            Err(failure) => failure,
        };
        let oauth_unconfigured = matches!(
            &oauth_failure,
            ProviderFetchFailure::Terminal { display } if display == ANTIGRAVITY_UNCONFIGURED_ERROR
        );
        // `in_use` is asked only here on this path, and only for the sentinel.
        if agy_absent_or_signed_out && oauth_unconfigured && in_use() {
            return Err(agy_cli_failure(agy_failure, local_on));
        }
        if agy_absent_or_signed_out
            || matches!(oauth_failure, ProviderFetchFailure::Transient { .. })
        {
            return Err(oauth_failure);
        }
        return Err(agy_failure.into_failure());
    }

    if !in_use() {
        return Err(ProviderFetchFailure::terminal(ANTIGRAVITY_UNCONFIGURED_ERROR));
    }
    Err(agy_cli_failure(agy_failure, local_on))
}

/// The card's message for an agy failure once Antigravity is known to be on
/// this PC (`fetch_tiers` steps 3 and 4): agy not found names the switch or
/// the install, agy not signed in with Tier 1 off names the sign-in; anything
/// else is agy's own failure.
fn agy_cli_failure(agy_failure: AgyFailure, local_on: bool) -> ProviderFetchFailure {
    match agy_failure {
        AgyFailure::NotFound => ProviderFetchFailure::terminal(if local_on {
            ANTIGRAVITY_LOCAL_ONLY_ERROR
        } else {
            ANTIGRAVITY_CLI_REQUIRED_ERROR
        }),
        AgyFailure::NotSignedIn if !local_on => {
            ProviderFetchFailure::terminal(ANTIGRAVITY_CLI_NOT_SIGNED_IN_ERROR)
        }
        other => other.into_failure(),
    }
}

/// Tier 2's OAuth result, or, while it failed Terminal and Tiers 2 and 3 are
/// both on (each read here, at the decision point), the bound captured
/// account's OAuth result when agy's live login marker, read here and now
/// (`post_marker`), still equals the one read before this fetch (plan E).
/// An `Ok` or Transient OAuth result is returned unchanged (a Transient keeps
/// its own last-good), and `post_marker` is not read without `bound` or with
/// either gate off. A substituted poll does not touch `AGY_LATCH`.
async fn fetch_oauth_with_bound<Primary, PrimaryFuture, Marker>(
    oauth_attempt: Primary,
    bound: Option<BoundOAuth>,
    post_marker: Marker,
) -> Result<Fetched, ProviderFetchFailure>
where
    Primary: FnOnce() -> PrimaryFuture,
    PrimaryFuture: std::future::Future<Output = Result<Fetched, ProviderFetchFailure>>,
    Marker: FnOnce() -> Option<String>,
{
    let oauth = oauth_attempt().await;
    if !matches!(oauth, Err(ProviderFetchFailure::Terminal { .. })) {
        return oauth;
    }
    if !(remote_fallback_allowed() && captured_accounts_allowed()) {
        return oauth;
    }
    match bound.and_then(|bound| bound.substitute(post_marker())) {
        Some(fetched) => Ok(fetched),
        None => oauth,
    }
}

/// Any trace of Antigravity on this PC, from existence checks only: the shared
/// Google creds file (`<gemini home>/oauth_creds.json`), the IDE's
/// `language_server.exe` where the OAuth client scan would look, or `agy.exe`
/// where the agy route would find it. No Credential Manager call, no client
/// scan, no file opened, no process started.
fn antigravity_in_use() -> bool {
    let local_app_data = std::env::var_os("LOCALAPPDATA");
    antigravity_in_use_with(
        gemini_home()
            .map(|home| home.join("oauth_creds.json"))
            .as_deref(),
        local_app_data.as_deref(),
        std::env::var_os("ProgramFiles").as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
}

fn antigravity_in_use_with(
    creds: Option<&Path>,
    local_app_data: Option<&std::ffi::OsStr>,
    program_files: Option<&std::ffi::OsStr>,
    path: Option<&std::ffi::OsStr>,
) -> bool {
    creds.is_some_and(Path::exists)
        || windows_client_artifact_candidates(local_app_data, program_files)
            .iter()
            .any(|candidate| candidate.exists())
        || agy_executable_from(local_app_data, path, Path::is_file).is_some()
}

// ── agy CLI route ───────────────────────────────────────────────────────────
//
// A user signed in only through the `agy` CLI has neither a running IDE nor
// `oauth_creds.json`; `agy` keeps its tokens in Credential Manager. Measured on
// Windows (2026-09-23): a signed-OUT `agy --print` does not fail, it starts a
// browser OAuth flow and waits. So a background poll may spawn it only when
// agy's credential exists, the route is not latched, and DNS resolves.

const AGY_PAUSED_MESSAGE: &str =
    "Antigravity CLI quota check paused after a failed attempt. Restart Syrtis, or sign in to agy again, to retry.";

/// The pause after a run that did not finish in time. Measured on a Windows
/// host (agy 1.2.16, 2026-10-03): with a stale credential `agy --print /usage`
/// printed "Authentication required. Please visit the URL to log in:" on
/// stderr and kept waiting past its own `--print-timeout 30s`, so a timeout is
/// most likely agy waiting for a browser sign-in.
const AGY_TIMED_OUT_MESSAGE: &str =
    "Antigravity CLI quota check timed out; agy was probably waiting for a sign-in. Sign in to agy again, or restart Syrtis, to retry.";

/// agy's own login, in lookup order. Syrtis only ever reads it: the poll path
/// for `LastWritten`, and the captured-account path (`read_agy_blob`) for the
/// blob. Newer agy keeps it under `gemini:antigravity-unified` (measured on
/// agy 1.5.30, 2026-12-20: the old target was gone, the new blob has the 1.4.x
/// shape `{token:{refresh_token,…}, id_token_email, auth_method}` plus
/// `unified` and `writer_id`; the first version that switched was not pinned
/// down); older agy used `gemini:antigravity`. The first target that exists
/// wins.
const AGY_CREDENTIAL_TARGETS: [&str; 2] = ["gemini:antigravity-unified", "gemini:antigravity"];

#[cfg(windows)]
const AGY_STDOUT_CAP: u64 = 1 << 20;

/// Why the `agy` leg produced no windows. `fetch_tiers` tells `NotFound` and
/// `NotSignedIn` apart from the rest to choose the card's message; each
/// variant's own text (`into_failure`) is shown only when nothing replaces it.
// Everything but NotFound comes only from the Windows agy run
// (`fetch_agy_cli_gated`); the non-Windows build only reports NotFound.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
enum AgyFailure {
    /// No runnable `agy.exe`: none where `agy_executable_from` looks, or every
    /// one there refused by the candidate rule (`agy_candidate_trusted`).
    NotFound,
    /// agy's Credential Manager login is absent, or could not be read (as on
    /// macOS, an unreadable login reads as signed out). Not spawned: a
    /// signed-out run opens a browser sign-in.
    NotSignedIn,
    /// The token endpoint did not resolve; not spawned (#329).
    Offline,
    /// The process could not be created.
    NotStarted,
    Paused,
    /// Latched after a run that timed out (see `AGY_TIMED_OUT_MESSAGE`).
    TimedOut,
}

impl AgyFailure {
    /// The card's text for this failure when `fetch_tiers` shows agy's own
    /// failure. The first four are macOS's texts for the same cases.
    fn into_failure(self) -> ProviderFetchFailure {
        ProviderFetchFailure::terminal(match self {
            Self::NotFound => "Antigravity CLI was not found.",
            Self::NotSignedIn => "Antigravity CLI is not signed in.",
            Self::Offline => "Antigravity quota is unavailable while the network is unreachable.",
            Self::NotStarted => "Antigravity CLI usage failed.",
            Self::Paused => AGY_PAUSED_MESSAGE,
            Self::TimedOut => AGY_TIMED_OUT_MESSAGE,
        })
    }
}

/// A run's outcome as far as the latch cares: whether a process was created,
/// and for a created one whether it timed out (the latch records that so the
/// card can name the timeout).
#[cfg(any(windows, test))]
#[derive(Debug)]
enum AgyRunFailure {
    NotStarted,
    Failed,
    TimedOut,
}

#[derive(Debug)]
pub(crate) struct CredentialUnreadable;

/// Once a spawned `agy` fails, it is not spawned again while its credential
/// keeps the same `LastWritten` — a failure may be the signed-out browser
/// prompt, and repeating it every poll is the harm. A re-login (which rewrites
/// the credential) or an app restart (the latch is in memory) re-arms it.
/// Merely running agy need not: with a still-valid token it signs in silently
/// and may leave the credential untouched (unmeasured), which is why the paused
/// message names only restart and re-login. No timed re-arm, on purpose: with
/// a dead credential each re-arm is another sign-in page.
///
/// The agy route runs on every poll the local IDE route does not answer
/// (first with Tier 1 off, after a local miss with it on; macOS #605); plan
/// E's bound substitution now replaces only a failed OAuth route, after agy, so it
/// neither consults nor changes this latch. A timeout keeps this rule
/// (Q15 (c)): the route stays latched until agy is signed in again or Syrtis
/// restarts.
///
/// Check-then-set is not atomic across the await on the run. That is safe
/// because there is at most one in-flight agent-usage fetch per process:
/// `with_publication_gate` (lib.rs) is held across `agent_usage::run`, and the
/// C# `AgentUsageFetchCoordinator` shares one fetch across callers.
#[cfg(any(windows, test))]
struct AgyLatch(std::sync::Mutex<Option<(u64, bool)>>);

#[cfg(any(windows, test))]
impl AgyLatch {
    const fn new() -> Self {
        Self(std::sync::Mutex::new(None))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Option<(u64, bool)>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `Some(timed_out)` while latched on this credential write.
    fn blocks(&self, last_written: u64) -> Option<bool> {
        self.state()
            .filter(|(latched, _)| *latched == last_written)
            .map(|(_, timed_out)| timed_out)
    }

    /// `(LastWritten, whether the failed run timed out)`, or `None` to clear.
    fn set(&self, latched: Option<(u64, bool)>) {
        *self.state() = latched;
    }
}

#[cfg(windows)]
static AGY_LATCH: AgyLatch = AgyLatch::new();

// ── Plan E: the bound captured account instead of a failed OAuth route ─────
//
// agy's current account, once captured, is fetched anyway as its own card
// through its OAuth copy. When the host has bound that account to agy's login
// marker (`AntigravityAutoCapture.Current`, set only under a stable marker),
// and Tiers 2 and 3 are both on, the primary takes that result where the OAuth
// route failed Terminal (agy, Tier 0, and the local IDE route when Tier 1 is
// on, have already run and failed by then),
// under conditions 1–5 of the plan: a binding naming one login write, its key
// registered, the live marker equal to it before the fetch and again at the
// decision point, and the captured fetch's RAW result Ok with windows. Any
// miss: the OAuth route's own result. No secret is involved: the binding is a
// key hash and a FILETIME.

/// The host's binding (`tb_set_antigravity_binding`): agy's current account and
/// the login marker it was confirmed under. Never logged.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AntigravityBinding {
    pub key: String,
    pub marker: String,
}

static ANTIGRAVITY_BINDING: std::sync::Mutex<Option<AntigravityBinding>> =
    std::sync::Mutex::new(None);

fn lock_binding() -> std::sync::MutexGuard<'static, Option<AntigravityBinding>> {
    ANTIGRAVITY_BINDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The binding as last set; read once at the start of each agent-usage fetch.
pub(crate) fn antigravity_binding() -> Option<AntigravityBinding> {
    lock_binding().clone()
}

/// A login marker that names one login write: what `agy_login_marker` makes of
/// a present credential on Windows, a non-zero FILETIME in canonical decimal.
/// `"absent"` (no login) and macOS's bare `"present"` (any login) never pass.
fn valid_login_marker(marker: &str) -> bool {
    (1..=20).contains(&marker.len())
        && marker.bytes().all(|b| b.is_ascii_digit())
        && marker
            .parse::<u64>()
            .is_ok_and(|filetime| filetime != 0 && filetime.to_string() == marker)
}

const BINDING_INVALID_JSON: &str = "invalid_binding_json";
const BINDING_INVALID_KEY: &str = "invalid_key";
const BINDING_INVALID_MARKER: &str = "invalid_marker";

/// `tb_set_antigravity_binding`. `None` (a NULL pointer) or `{"key":null}`
/// clears. Anything that is not a valid `{"key","marker"}` clears too, before
/// the fixed error code is returned: a bad input never leaves an older binding
/// in force. The input is never echoed.
pub(crate) fn set_antigravity_binding(raw: Option<&[u8]>) -> Result<Value, String> {
    let mut stored = lock_binding();
    *stored = None;
    let Some(raw) = raw else {
        return Ok(json!({ "bound": false }));
    };
    let parsed = parse_binding(raw).map_err(str::to_string)?;
    let bound = parsed.is_some();
    *stored = parsed;
    Ok(json!({ "bound": bound }))
}

fn parse_binding(raw: &[u8]) -> Result<Option<AntigravityBinding>, &'static str> {
    // `from_slice` also rejects bytes that are not UTF-8.
    let input: Value = serde_json::from_slice(raw).map_err(|_| BINDING_INVALID_JSON)?;
    let object = input.as_object().ok_or(BINDING_INVALID_JSON)?;
    match (object.get("key"), object.get("marker")) {
        (Some(Value::Null), None) => Ok(None),
        (Some(Value::Null), Some(_)) => Err(BINDING_INVALID_KEY),
        (Some(Value::String(key)), _) if !valid_captured_key(key) => Err(BINDING_INVALID_KEY),
        (Some(Value::String(key)), Some(Value::String(marker))) if valid_login_marker(marker) => {
            Ok(Some(AntigravityBinding {
                key: key.clone(),
                marker: marker.clone(),
            }))
        }
        (Some(Value::String(_)), Some(Value::String(_)) | None) => Err(BINDING_INVALID_MARKER),
        _ => Err(BINDING_INVALID_JSON),
    }
}

/// Conditions 1–3, once per fetch: the binding names one login write and a
/// registered captured account, and agy's live marker, read only then, equals
/// it. Returns that account and the marker as read (the pre-fetch marker).
/// An unreadable or absent live marker never matches.
pub(crate) fn bound_account(
    binding: Option<&AntigravityBinding>,
    accounts: &[CapturedAccount],
    live_marker: impl FnOnce() -> Option<String>,
) -> Option<(CapturedAccount, String)> {
    let binding =
        binding.filter(|binding| valid_captured_key(&binding.key) && valid_login_marker(&binding.marker))?;
    let account = accounts.iter().find(|account| account.key == binding.key)?;
    let marker_pre = live_marker()?;
    (marker_pre == binding.marker).then(|| (account.clone(), marker_pre))
}

/// agy's current account as the binding names it, for a poll whose captured
/// OAuth result failed. `agy /usage` reads that account's real quota but says
/// nothing about whose it is, so without this its readings are recorded for
/// nobody and the card shows no pace. That is the normal case for a unified
/// login (`ANTIGRAVITY_PLACEHOLDER_QUOTA`).
pub(crate) struct BoundIdentity {
    key: String,
    marker_pre: String,
}

impl BoundIdentity {
    /// Gives agy's result the account's own scopes, so it continues the series
    /// the captured card recorded. Only when the login marker read right before
    /// the run equals the bound one, and only with both scopes resolved:
    /// otherwise the result keeps no identity, as before. The captured card
    /// failed, so nothing is recorded twice.
    ///
    /// The marker is not compared again after the run: agy renews its token in
    /// the first second of a run that finds less than about ten minutes left
    /// (3 of 86 renewals over eight days of its logs, on a Mac where other agy
    /// sessions did the rest), which moves the marker of the same login.
    pub(crate) fn adopt<Auth, History>(
        self,
        fetched: &mut Fetched,
        resolve_authoritative: Auth,
        resolve_history: History,
    ) where
        Auth: FnOnce(&str, AuthoritativeIdKind, &str) -> Result<AccountScope, AccountScopeError>,
        History: FnOnce(
            &str,
            Option<(AuthoritativeIdKind, &str)>,
        ) -> Result<HistoryScope, AccountScopeError>,
    {
        if fetched.agy_login_marker.as_deref() != Some(self.marker_pre.as_str()) {
            return;
        }
        if let (Ok(account), Ok(history)) =
            captured_scopes(&self.key, resolve_authoritative, resolve_history)
        {
            fetched.account_scope = Ok(account);
            fetched.history_scope = Ok(history);
        }
    }
}

/// The account agy signed in as during this very run (`agy_run_log`). The card
/// shows it. No plan: agy does not print one.
#[cfg(any(windows, test))]
fn run_identity(account: Option<String>) -> Option<AgentIdentity> {
    account.map(|email| AgentIdentity {
        email: Some(email),
        plan: None,
    })
}

/// Decides whose pace history agy's result continues: the bound account's, or
/// else the one the run names.
///
/// The binding is about the login before the run. agy can be signed in to
/// another account by the time it runs, and the run says so: then the binding is
/// not about this result, and neither is the login marker, which would let the
/// app show the two accounts as one card.
fn assign_history<Auth, History>(
    fetched: &mut Fetched,
    bound_key: Option<&str>,
    identity: Option<BoundIdentity>,
    stored: &[CapturedAccount],
    resolve_authoritative: Auth,
    resolve_history: History,
) where
    Auth: Fn(&str, AuthoritativeIdKind, &str) -> Result<AccountScope, AccountScopeError> + Copy,
    History: Fn(&str, Option<(AuthoritativeIdKind, &str)>) -> Result<HistoryScope, AccountScopeError>
        + Copy,
{
    let run = fetched.identity.as_ref().and_then(|identity| identity.email.as_deref());
    let bound = stored.iter().find(|account| Some(account.key.as_str()) == bound_key);
    let bound = bound.map(|account| account.label.trim()).filter(|label| label.contains('@'));
    let switched = matches!((run, bound), (Some(run), Some(bound)) if !run.eq_ignore_ascii_case(bound));
    if switched {
        fetched.agy_login_marker = None;
    }
    // Without an identity to take over, the bound account's own card has its
    // quota and records it.
    let recorded = bound_key.is_some() && identity.is_none() && !switched;
    if let Some(identity) = identity {
        identity.adopt(fetched, resolve_authoritative, resolve_history);
    }
    if !recorded {
        adopt_run_account(fetched, stored, resolve_authoritative, resolve_history);
    }
}

/// Gives agy's result the scopes of the account its own log names (#667), the
/// ones the local IDE route uses for the same address, so the two continue one
/// pace history. Without that name, or with an address no scope can be made of,
/// the result keeps no identity in the history, as before.
///
/// Left alone when a stored account answers for this login already: one that
/// `BoundIdentity::adopt` named, or one listed under the same address, whose own
/// card records it. A second history of one account would start from nothing.
fn adopt_run_account<Auth, History>(
    fetched: &mut Fetched,
    stored: &[CapturedAccount],
    resolve_authoritative: Auth,
    resolve_history: History,
) where
    Auth: FnOnce(&str, AuthoritativeIdKind, &str) -> Result<AccountScope, AccountScopeError>,
    History: FnOnce(
        &str,
        Option<(AuthoritativeIdKind, &str)>,
    ) -> Result<HistoryScope, AccountScopeError>,
{
    if fetched.history_scope.is_ok() {
        return;
    }
    let Some(email) = fetched.identity.as_ref().and_then(|identity| identity.email.clone()) else {
        return;
    };
    if stored.iter().any(|account| account.label.trim().eq_ignore_ascii_case(&email)) {
        return;
    }
    if let (Ok(account), Ok(history)) = (
        resolve_authoritative("antigravity", AuthoritativeIdKind::Email, &email),
        resolve_history("antigravity", Some((AuthoritativeIdKind::Email, &email))),
    ) {
        fetched.account_scope = Ok(account);
        fetched.history_scope = Ok(history);
    }
}

/// The bound account's captured OAuth result, carried to the primary: the
/// quota for its OAuth leg (`fetch_oauth_with_bound`) when that fetch had one,
/// else only whose account it is. No `Debug`: it is never logged.
pub(crate) struct BoundOAuth {
    key: String,
    marker_pre: String,
    fetched: Option<Fetched>,
}

impl BoundOAuth {
    /// Condition 4: the RAW captured result decides, Ok with at least one
    /// window. Never the card after last-good, which may be a stand-in.
    pub(crate) fn from_raw(
        key: String,
        marker_pre: String,
        raw: &Result<Fetched, ProviderFetchFailure>,
    ) -> Self {
        let fetched = raw.as_ref().ok().filter(|fetched| !fetched.windows.is_empty());
        Self {
            key,
            marker_pre,
            fetched: fetched.cloned(),
        }
    }

    /// The account, when its captured fetch gave no quota to substitute.
    pub(crate) fn identity_without_quota(&self) -> Option<BoundIdentity> {
        self.fetched.is_none().then(|| BoundIdentity {
            key: self.key.clone(),
            marker_pre: self.marker_pre.clone(),
        })
    }

    /// Condition 5 at the decision point: the live marker still equals the
    /// pre-fetch one. The result reads as the captured card does (`oauth`),
    /// carries the pre-fetch marker (which is what lets the C# dedup tell it
    /// from the `oauth_creds.json` route), and has no cache binding, so the
    /// primary slot's last-good is cleared as after an agy-route success.
    pub(crate) fn substitute(self, post_marker: Option<String>) -> Option<Fetched> {
        if post_marker.as_deref() != Some(self.marker_pre.as_str()) {
            return None;
        }
        let mut fetched = self.fetched?;
        fetched.source = "oauth".to_string();
        fetched.agy_login_marker = Some(self.marker_pre);
        fetched.summary_fallback = None;
        fetched.cache_binding = None;
        Some(fetched)
    }
}

/// At most one candidate: agy's installer location, else the first ABSOLUTE
/// PATH entry holding a file named exactly `agy.exe` that `is_file` accepts.
/// Empty and relative entries are skipped and PATHEXT is not consulted (no
/// .cmd/.bat shims), so a file planted in the working directory or a script
/// wrapper never runs. `is_file` decides each candidate in turn: the run
/// passes `agy_candidate_trusted` (a refused installer location falls through
/// to PATH, a refused PATH entry to the next one); the existence checks and
/// the client scan pass `Path::is_file`. Not cached: agy may be installed after
/// launch, and the fixed path sees that even though the process's PATH
/// snapshot does not.
fn agy_executable_from(
    local_app_data: Option<&std::ffi::OsStr>,
    path: Option<&std::ffi::OsStr>,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let installed = local_app_data
        .map(|root| Path::new(root).join("agy").join("bin").join("agy.exe"))
        .filter(|candidate| candidate.is_absolute() && is_file(candidate));
    installed.or_else(|| {
        std::env::split_paths(path?)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("agy.exe"))
            .find(|candidate| is_file(candidate))
    })
}

/// What one run of agy printed, and the account its log names.
#[cfg(any(windows, test))]
struct AgyOutput {
    stdout: Vec<u8>,
    account: Option<String>,
}

#[cfg(test)]
impl From<Vec<u8>> for AgyOutput {
    fn from(stdout: Vec<u8>) -> Self {
        Self { stdout, account: None }
    }
}

/// One poll of the `agy` leg: executable -> credential -> latch -> DNS -> run.
///
/// Every dependency is injected so the ordering and the latch table are
/// tested without a CLI, Credential Manager or the network:
/// - no process created (`NotFound`, `NotSignedIn` for a credential absent or
///   unreadable, `Offline` for a DNS refusal, `NotStarted`): no latch;
/// - process created and usage parsed: clear the latch;
/// - process created and anything else: latch on the credential's
///   `LastWritten` read AFTER the run (agy may rewrite it while failing).
#[cfg(any(windows, test))]
async fn fetch_agy_cli_gated<Cred, Dns, DnsFuture, Run, RunFuture, Out>(
    now: DateTime<Utc>,
    executable: Option<PathBuf>,
    credential_last_written: Cred,
    latch: &AgyLatch,
    endpoint_resolves: Dns,
    run: Run,
) -> Result<Fetched, AgyFailure>
where
    Cred: Fn() -> Result<Option<u64>, CredentialUnreadable>,
    Dns: FnOnce() -> DnsFuture,
    DnsFuture: std::future::Future<Output = bool>,
    Run: FnOnce(PathBuf) -> RunFuture,
    RunFuture: std::future::Future<Output = Result<Out, AgyRunFailure>>,
    Out: Into<AgyOutput>,
{
    let Some(executable) = executable else {
        return Err(AgyFailure::NotFound);
    };
    // Absent and unreadable both fail closed: without agy's credential a run
    // is the signed-out browser prompt.
    let Ok(Some(before)) = credential_last_written() else {
        return Err(AgyFailure::NotSignedIn);
    };
    if let Some(timed_out) = latch.blocks(before) {
        return Err(if timed_out { AgyFailure::TimedOut } else { AgyFailure::Paused });
    }
    // #329 (macOS): with an unresolvable token endpoint `agy --print` escalates
    // to interactive OAuth, and a post-spawn timeout cannot stop it across a
    // sleep. Only not spawning does.
    if !endpoint_resolves().await {
        return Err(AgyFailure::Offline);
    }
    let (parsed, timed_out) = match run(executable).await {
        Err(AgyRunFailure::NotStarted) => return Err(AgyFailure::NotStarted),
        Err(AgyRunFailure::Failed) => (None, false),
        Err(AgyRunFailure::TimedOut) => (None, true),
        // The raw output and the parse error are dropped here on purpose.
        Ok(output) => {
            let AgyOutput { stdout, account } = output.into();
            let mut parsed = parse_agy_usage(&stdout, now).ok();
            if let Some(fetched) = &mut parsed {
                fetched.identity = run_identity(account);
            }
            (parsed, false)
        }
    };
    match parsed {
        Some(mut fetched) => {
            latch.set(None);
            // The PRE-run value: agy may switch logins during the run, and a
            // card fetched under one login must never carry the next one's.
            fetched.agy_login_marker = agy_login_marker(Ok(Some(before)));
            Ok(fetched)
        }
        None => {
            // Credential gone or unreadable after the run: the gate already
            // closes the route while that lasts; the pre-run value keeps it
            // closed if the same credential comes back.
            let after = match credential_last_written() {
                Ok(Some(after)) => after,
                Ok(None) | Err(_) => before,
            };
            latch.set(Some((after, timed_out)));
            // Paused from this poll on, not the next: the card names the
            // pause in the very poll in which agy was found, signed in and
            // run. A timeout is
            // latched like any other failure (no timed re-arm: it is most
            // likely the sign-in wait), only named differently.
            Err(if timed_out { AgyFailure::TimedOut } else { AgyFailure::Paused })
        }
    }
}

#[cfg(windows)]
async fn fetch_agy_cli(now: DateTime<Utc>) -> Result<Fetched, AgyFailure> {
    let executable = agy_executable_from(
        std::env::var_os("LOCALAPPDATA").as_deref(),
        std::env::var_os("PATH").as_deref(),
        agy_candidate_trusted,
    );
    fetch_agy_cli_gated(
        now,
        executable,
        read_agy_credential_last_written,
        &AGY_LATCH,
        oauth_endpoint_resolves,
        run_agy_cli,
    )
    .await
}

/// The candidate rule for an `agy.exe` Syrtis would start (security review
/// P2-1, 2026-12-06), the same for the installer location and every PATH
/// entry: a drive-letter path on a fixed drive, checked before the file is
/// opened (a UNC or `\\?\` path is refused from the string alone, with no
/// system call, so no share is contacted; a drive letter that
/// `GetDriveTypeW` on its root does not call fixed, such as a mapped network
/// drive or removable media, is refused next), then
/// `open_foreign_executable`: opened without following reparse points, a
/// regular file that is not a reparse point, on a fixed-drive volume with ACLs
/// whatever junction led there, owned by the current user,
/// BUILTIN\Administrators, SYSTEM or TrustedInstaller. The handle is dropped
/// at once. A refused candidate counts as not found.
///
/// Ceiling, not claimed beyond it: this keeps another principal's planted or
/// linked file from being run. It does not stop an in-place overwrite of the
/// user's own `agy.exe` (only an Authenticode check would), nor a swap of the
/// file between this check and the spawn by a principal that can write the
/// directory holding it.
#[cfg(windows)]
fn agy_candidate_trusted(candidate: &Path) -> bool {
    use crate::cursor_desktop::{drive_type, DRIVE_FIXED};
    drive_type(candidate) == DRIVE_FIXED
        && crate::agent_storage_windows::open_foreign_executable(candidate, &drive_type).is_ok()
}

/// This repository ships Windows only; its non-Windows build exists to run the
/// tests, so the CLI leg is not wired there (and `login_marker` reads nothing
/// there, so neither is the substitution).
#[cfg(not(windows))]
async fn fetch_agy_cli(_now: DateTime<Utc>) -> Result<Fetched, AgyFailure> {
    Err(AgyFailure::NotFound)
}

/// Existence and `LastWritten` of agy's Credential Manager entry, nothing
/// else. `CredReadW` has no metadata-only mode, so the secret enters this
/// process regardless; it is zeroed before `CredFree`, and no pointer into the
/// `CREDENTIALW` (blob, `UserName`, `Comment`) leaves the unsafe block. No
/// keyring crate and no `Debug` type touches it, so nothing can format it.
#[cfg(windows)]
fn read_agy_credential_last_written() -> Result<Option<u64>, CredentialUnreadable> {
    first_existing_target(AGY_CREDENTIAL_TARGETS, read_credential_last_written)
}

/// Runs `read` over `targets` in order and returns the first answer that is
/// not "absent": a target that exists, or one that could not be read (a newer
/// target that cannot be read must not be bypassed by an older, stale one).
#[cfg_attr(not(windows), allow(dead_code))]
fn first_existing_target<E>(
    targets: [&str; 2],
    mut read: impl FnMut(&str) -> Result<Option<u64>, E>,
) -> Result<Option<u64>, E> {
    for target in targets {
        match read(target) {
            Ok(None) => continue,
            other => return other,
        }
    }
    Ok(None)
}

#[cfg(windows)]
fn read_credential_last_written(target: &str) -> Result<Option<u64>, CredentialUnreadable> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredFree, CredReadW, CREDENTIALW, CRED_TYPE_GENERIC,
    };

    let target: Vec<u16> = target
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `target` is NUL-terminated and outlives the call. On success
    // CredReadW hands back one allocation that is only read here, its blob is
    // written within `CredentialBlobSize`, and it is freed exactly once.
    unsafe {
        if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) == 0 {
            return if GetLastError() == ERROR_NOT_FOUND {
                Ok(None)
            } else {
                Err(CredentialUnreadable)
            };
        }
        if credential.is_null() {
            return Err(CredentialUnreadable);
        }
        let written = (*credential).LastWritten;
        let blob = (*credential).CredentialBlob;
        if !blob.is_null() {
            for offset in 0..(*credential).CredentialBlobSize as usize {
                std::ptr::write_volatile(blob.add(offset), 0);
            }
        }
        CredFree(credential.cast::<core::ffi::c_void>());
        Ok(Some(
            (u64::from(written.dwHighDateTime) << 32) | u64::from(written.dwLowDateTime),
        ))
    }
}

#[cfg(windows)]
const OAUTH_TOKEN_HOST: &str = "oauth2.googleapis.com";

/// DNS only, 2 s: the escalation is gated on resolution failing, and this runs
/// ahead of a subprocess already allowed 35 s. An empty answer is a failure.
#[cfg(windows)]
async fn oauth_endpoint_resolves() -> bool {
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::net::lookup_host((OAUTH_TOKEN_HOST, 443)),
    )
    .await
    {
        Ok(Ok(mut addresses)) => addresses.next().is_some(),
        Ok(Err(_)) | Err(_) => false,
    }
}

/// Turns off agy's own auto-update for the runs Syrtis starts (#204).
///
/// On a run whose update check is due (agy throttles it to once per 15
/// minutes), agy spawns `agy --bg-updater`, which can start further agy
/// children of its own. Those get a fresh console rather than the windowless
/// one `CREATE_NO_WINDOW` gave this run, and on Windows 11 with Windows
/// Terminal as the default terminal that console is handed to Terminal: a
/// visible window that takes the foreground (reproduced on 188, agy 1.2.16).
/// With this variable agy logs "Auto-update disabled via environment variable"
/// and starts no updater. The value is `true`: `1` was measured NOT to disable
/// it. agy run by the user in a terminal still updates itself.
#[cfg(windows)]
const AGY_DISABLE_AUTO_UPDATE: (&str, &str) = ("AGY_CLI_DISABLE_AUTO_UPDATE", "true");

/// One run of agy with `arguments`, without spawning it.
/// Direct spawn, no shell and no Job Object (measured: a native exe whose only
/// child is conhost; a job could also kill a browser agy started). The working
/// directory is agy's own bin directory, not whatever Syrtis inherited.
#[cfg(windows)]
fn agy_command(
    executable: &Path,
    bin_dir: &Path,
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(executable);
    command
        .args(arguments)
        .current_dir(bin_dir)
        .env(AGY_DISABLE_AUTO_UPDATE.0, AGY_DISABLE_AUTO_UPDATE.1)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .kill_on_drop(true);
    command
}

/// What `agy --version` prints, or `None` when it did not end well in time.
#[cfg(windows)]
async fn agy_version(executable: &Path) -> Option<Vec<u8>> {
    let mut command = agy_command(executable, executable.parent()?, [VERSION_ARGUMENT.into()]);
    let output = tokio::time::timeout(VERSION_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    output.status.success().then_some(output.stdout)
}

#[cfg(windows)]
async fn run_agy_cli(executable: PathBuf) -> Result<AgyOutput, AgyRunFailure> {
    let command = UsageCommand::of(&executable, || agy_version(&executable)).await;
    let (stdout, account) = agy_run_log::run_with_log(
        agy_run_log::RunLog::for_next_run(),
        |log| run_agy_usage(&executable, command, log),
        |failure| matches!(failure, AgyRunFailure::Failed),
    )
    .await?;
    Ok(AgyOutput { stdout, account })
}

#[cfg(windows)]
async fn run_agy_usage(
    executable: &Path,
    usage: UsageCommand,
    log: Option<PathBuf>,
) -> Result<Vec<u8>, AgyRunFailure> {
    use tokio::io::AsyncReadExt as _;

    let bin_dir = executable.parent().ok_or(AgyRunFailure::NotStarted)?;
    let mut child = agy_command(executable, bin_dir, usage.arguments(log.as_deref()))
        .spawn()
        .map_err(|_| AgyRunFailure::NotStarted)?;
    // `child` moves into the future, so a timeout or an early return drops it
    // and `kill_on_drop` ends the process.
    let run = async move {
        let stdout = child.stdout.take().ok_or(AgyRunFailure::Failed)?;
        let mut output = Vec::new();
        stdout
            .take(AGY_STDOUT_CAP + 1)
            .read_to_end(&mut output)
            .await
            .map_err(|_| AgyRunFailure::Failed)?;
        if output.len() as u64 > AGY_STDOUT_CAP {
            return Err(AgyRunFailure::Failed);
        }
        let status = child.wait().await.map_err(|_| AgyRunFailure::Failed)?;
        if !status.success() {
            return Err(AgyRunFailure::Failed);
        }
        Ok(output)
    };
    tokio::time::timeout(std::time::Duration::from_secs(35), run)
        .await
        .map_err(|_| AgyRunFailure::TimedOut)?
}

// ── Local IDE API ───────────────────────────────────────────────────────────

struct ProcInfo {
    pid: i32,
    csrf_token: String,
    extension_port: Option<u16>,
    extension_csrf: Option<String>,
}

async fn fetch_local_ide(now: DateTime<Utc>) -> Result<Fetched, String> {
    let processes = discover_local_ide()?;

    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true) // loopback language_server uses a self-signed cert
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|e| format!("build Antigravity local client: {e}"))?;
    let body = json!({
        "metadata": {
            "ideName": "antigravity",
            "extensionName": "antigravity",
            "ideVersion": "unknown",
            "locale": "en",
        }
    });

    let mut last_err = "Antigravity local IDE API not reachable".to_string();
    for (port, csrf) in local_api_candidates(processes) {
        let url = format!("https://127.0.0.1:{port}{LANG_SERVICE}");
        let resp = client
            .post(&url)
            .header("X-Codeium-Csrf-Token", &csrf)
            .header("Connect-Protocol-Version", "1")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&body)
            .send()
            .await;
        let resp = match resp {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("local request failed: {e}");
                continue;
            }
        };
        if !resp.status().is_success() {
            last_err = format!("local API returned {}", resp.status().as_u16());
            continue;
        }
        let Ok(text) = resp.text().await else {
            continue;
        };
        let status = match parse_user_status(&text, now) {
            Ok(status) => status,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        let summary = fetch_local_summary(&client, port, &csrf, &body).await;
        match local_quota_result(summary, status, now) {
            Ok(mut fetched) => {
                fetched.account_scope = resolve_local_account_scope(fetched.identity.as_ref());
                fetched.history_scope = resolve_local_history_scope(fetched.identity.as_ref());
                fetched.cache_binding = fetched
                    .account_scope
                    .as_ref()
                    .ok()
                    .cloned()
                    .map(ProviderCacheBinding::primary);
                return Ok(fetched);
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// The local route's windows. `status` (`GetUserStatus`) names the account, so
/// without it the route has already failed. `RetrieveUserQuotaSummary` is the
/// grouped view (one Gemini 5-hour and weekly bucket, one Claude/GPT pair, and
/// Argon when the account has it) and wins because its groups are the shared
/// pools: the per-model quotas repeat one 5-hour bucket for every effort
/// variant (High/Medium/Low). They stay the fallback when the summary is
/// missing or unusable.
fn local_quota_result(
    summary: Option<String>,
    mut status: Fetched,
    now: DateTime<Utc>,
) -> Result<Fetched, String> {
    let grouped = summary
        .map(|body| windows_from_quota_summary(&body, now))
        .unwrap_or_default();
    if !grouped.is_empty() {
        status.windows = grouped;
    }
    if status.windows.is_empty() {
        return Err("local API returned no model quotas".to_string());
    }
    Ok(status)
}

/// The same server's `RetrieveUserQuotaSummary`, asked on the port and CSRF
/// token that just answered `GetUserStatus`. Measured on the Windows test
/// machine (Antigravity desktop, 2026-10-29): `{"response": {"groups":
/// [...]}}`. Any failure is `None`, after at most `LOCAL_SUMMARY_TIMEOUT` on
/// top of the `GetUserStatus` round trip.
async fn fetch_local_summary(
    client: &reqwest::Client,
    port: u16,
    csrf: &str,
    body: &Value,
) -> Option<String> {
    let resp = client
        .post(format!("https://127.0.0.1:{port}{LANG_QUOTA_SUMMARY}"))
        .timeout(LOCAL_SUMMARY_TIMEOUT)
        .header("X-Codeium-Csrf-Token", csrf)
        .header("Connect-Protocol-Version", "1")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(body)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.text().await.ok()
}

fn local_api_candidates(processes: Vec<(ProcInfo, Vec<u16>)>) -> Vec<(u16, String)> {
    let mut candidates = Vec::new();
    for (proc, ports) in processes {
        // language-server ports use the language-server CSRF; the extension
        // server (if advertised) carries its own token.
        candidates.extend(
            ports
                .into_iter()
                .map(|port| (port, proc.csrf_token.clone())),
        );
        if let Some(port) = proc.extension_port {
            if let Some(csrf) = proc.extension_csrf.as_ref() {
                candidates.push((port, csrf.clone()));
            }
            candidates.push((port, proc.csrf_token.clone()));
        }
    }
    candidates
}

#[cfg(not(windows))]
fn discover_local_ide() -> Result<Vec<(ProcInfo, Vec<u16>)>, String> {
    let proc = detect_process()?;
    let ports = listening_ports(proc.pid)?;
    Ok(vec![(proc, ports)])
}

#[cfg(not(windows))]
fn detect_process() -> Result<ProcInfo, String> {
    let output = Command::new("/bin/ps")
        .args(["-ax", "-o", "pid=,command="])
        .output()
        .map_err(|e| format!("run ps: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);

    let mut saw_antigravity = false;
    for line in stdout.lines() {
        let line = line.trim_start();
        let Some((pid_str, cmd)) = line.split_once(' ') else {
            continue;
        };
        let Ok(pid) = pid_str.trim().parse::<i32>() else {
            continue;
        };
        let lower = cmd.to_lowercase();
        if !is_language_server(&lower) || !is_antigravity(&lower) {
            continue;
        }
        saw_antigravity = true;
        let Some(csrf) = extract_flag(cmd, "--csrf_token") else {
            continue;
        };
        return Ok(ProcInfo {
            pid,
            csrf_token: csrf,
            extension_port: extract_flag(cmd, "--extension_server_port")
                .and_then(|s| s.parse().ok()),
            extension_csrf: extract_flag(cmd, "--extension_server_csrf_token"),
        });
    }
    if saw_antigravity {
        Err("Antigravity is running but no CSRF token was found".to_string())
    } else {
        Err("Antigravity is not running".to_string())
    }
}

fn is_language_server(lower_cmd: &str) -> bool {
    lower_cmd.contains("language_server")
}

fn is_antigravity(lower_cmd: &str) -> bool {
    (lower_cmd.contains("--app_data_dir") && lower_cmd.contains("antigravity"))
        || lower_cmd.contains("/antigravity/")
}

/// Value of `flag` in a command line, accepting either `flag value` or `flag=value`.
fn extract_flag(cmd: &str, flag: &str) -> Option<String> {
    let idx = cmd.find(flag)?;
    let rest = &cmd[idx + flag.len()..];
    let rest = rest.trim_start_matches(['=', ' ']);
    let value: String = rest.chars().take_while(|c| !c.is_whitespace()).collect();
    (!value.is_empty()).then_some(value)
}

#[cfg(not(windows))]
fn listening_ports(pid: i32) -> Result<Vec<u16>, String> {
    let lsof = ["/usr/sbin/lsof", "/usr/bin/lsof"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .ok_or_else(|| "lsof not available".to_string())?;
    let output = Command::new(lsof)
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-a", "-p", &pid.to_string()])
        .output()
        .map_err(|e| format!("run lsof: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let ports: BTreeSet<u16> = stdout.lines().filter_map(parse_listen_port).collect();
    if ports.is_empty() {
        Err("no listening ports for Antigravity".to_string())
    } else {
        Ok(ports.into_iter().collect())
    }
}

/// Pull the port out of an `lsof` LISTEN line, e.g. `... TCP 127.0.0.1:54321 (LISTEN)`.
fn parse_listen_port(line: &str) -> Option<u16> {
    let idx = line.find("(LISTEN)")?;
    let before = line[..idx].trim_end();
    let colon = before.rfind(':')?;
    before[colon + 1..].trim().parse().ok()
}

#[cfg(any(windows, test))]
const WINDOWS_DISCOVERY_PREFIX: &str = "ANTIGRAVITY_V1";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(any(windows, test))]
const WINDOWS_DISCOVERY_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
try {
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
    $processes = @(Get-CimInstance -ClassName Win32_Process -Filter "Name LIKE 'language_server%.exe'")
    if ($processes.Count -eq 0) {
        [Console]::Out.WriteLine("ANTIGRAVITY_V1`tN")
        exit 0
    }

    $listeners = @(Get-NetTCPConnection -State Listen -ErrorAction Stop)
    foreach ($process in $processes) {
        $commandLine = [string]$process.CommandLine
        $encoded = [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes($commandLine))
        $ports = @(
            $listeners |
                Where-Object { $_.OwningProcess -eq [uint32]$process.ProcessId } |
                ForEach-Object { [uint16]$_.LocalPort } |
                Sort-Object -Unique
        )
        [Console]::Out.WriteLine(
            "ANTIGRAVITY_V1`tP`t$($process.ProcessId)`t$encoded`t$($ports -join ',')"
        )
    }
} catch {
    exit 1
}
exit 0
"#;

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WindowsDiscoveryError {
    ProcessNotFound,
    TokenMissing,
    PortsMissing,
    PowerShellFailed,
    MalformedOutput,
}

#[cfg(any(windows, test))]
impl WindowsDiscoveryError {
    fn message(self) -> &'static str {
        match self {
            Self::ProcessNotFound => "Antigravity is not running",
            Self::TokenMissing => "Antigravity is running but no CSRF token was found",
            Self::PortsMissing => "no listening ports for Antigravity",
            Self::PowerShellFailed => "Antigravity PowerShell discovery failed",
            Self::MalformedOutput => "malformed Antigravity PowerShell discovery output",
        }
    }
}

#[cfg(windows)]
fn discover_local_ide() -> Result<Vec<(ProcInfo, Vec<u16>)>, String> {
    let system_root = std::env::var_os("SystemRoot").ok_or_else(|| {
        WindowsDiscoveryError::PowerShellFailed
            .message()
            .to_string()
    })?;
    let powershell = PathBuf::from(system_root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let output = Command::new(powershell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            WINDOWS_DISCOVERY_SCRIPT,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|_| {
            WindowsDiscoveryError::PowerShellFailed
                .message()
                .to_string()
        })?;
    if !output.status.success() {
        return Err(WindowsDiscoveryError::PowerShellFailed
            .message()
            .to_string());
    }
    let stdout = std::str::from_utf8(&output.stdout)
        .map_err(|_| WindowsDiscoveryError::MalformedOutput.message().to_string())?;
    parse_windows_discovery(stdout).map_err(|error| error.message().to_string())
}

#[cfg(any(windows, test))]
fn parse_windows_discovery(
    stdout: &str,
) -> Result<Vec<(ProcInfo, Vec<u16>)>, WindowsDiscoveryError> {
    let mut processes = Vec::new();
    let mut saw_valid_record = false;
    let mut saw_antigravity = false;
    let mut saw_csrf = false;

    for line in stdout.lines() {
        let fields: Vec<&str> = line.trim_end_matches('\r').split('\t').collect();
        match fields.as_slice() {
            [prefix, "N"] if *prefix == WINDOWS_DISCOVERY_PREFIX => {
                saw_valid_record = true;
            }
            [prefix, "P", pid, encoded_cmd, port_field] if *prefix == WINDOWS_DISCOVERY_PREFIX => {
                let Ok(pid) = pid.parse::<i32>() else {
                    continue;
                };
                let Some(ports) = parse_windows_ports(port_field) else {
                    continue;
                };
                let Ok(command_bytes) =
                    base64::engine::general_purpose::STANDARD.decode(encoded_cmd)
                else {
                    continue;
                };
                let Ok(cmd) = String::from_utf8(command_bytes) else {
                    continue;
                };
                if cmd.is_empty() {
                    continue;
                }
                saw_valid_record = true;
                let lower = cmd.to_lowercase();
                if !is_language_server(&lower) || !is_antigravity(&lower) {
                    continue;
                }
                saw_antigravity = true;
                let Some(csrf) = extract_flag(&cmd, "--csrf_token") else {
                    continue;
                };
                saw_csrf = true;
                if ports.is_empty() {
                    continue;
                }
                processes.push((
                    ProcInfo {
                        pid,
                        csrf_token: csrf,
                        extension_port: extract_flag(&cmd, "--extension_server_port")
                            .and_then(|value| value.parse().ok()),
                        extension_csrf: extract_flag(&cmd, "--extension_server_csrf_token"),
                    },
                    ports,
                ));
            }
            _ => {}
        }
    }

    if !processes.is_empty() {
        Ok(processes)
    } else if saw_csrf {
        Err(WindowsDiscoveryError::PortsMissing)
    } else if saw_antigravity {
        Err(WindowsDiscoveryError::TokenMissing)
    } else if saw_valid_record {
        Err(WindowsDiscoveryError::ProcessNotFound)
    } else {
        Err(WindowsDiscoveryError::MalformedOutput)
    }
}

#[cfg(any(windows, test))]
fn parse_windows_ports(field: &str) -> Option<Vec<u16>> {
    if field.is_empty() {
        return Some(Vec::new());
    }
    let mut ports = BTreeSet::new();
    for value in field.split(',') {
        let port = value.parse::<u16>().ok()?;
        if port == 0 {
            return None;
        }
        ports.insert(port);
    }
    Some(ports.into_iter().collect())
}

#[derive(Debug, Deserialize)]
struct UserStatusResponse {
    #[serde(rename = "userStatus")]
    user_status: Option<UserStatus>,
}

#[derive(Debug, Deserialize)]
struct UserStatus {
    email: Option<String>,
    #[serde(rename = "planStatus")]
    plan_status: Option<PlanStatus>,
    #[serde(rename = "cascadeModelConfigData")]
    cascade_model_config_data: Option<ModelConfigData>,
    #[serde(rename = "userTier")]
    user_tier: Option<NamedTier>,
}

#[derive(Debug, Deserialize)]
struct PlanStatus {
    #[serde(rename = "planInfo")]
    plan_info: Option<LocalPlanInfo>,
}

#[derive(Debug, Deserialize)]
struct LocalPlanInfo {
    #[serde(rename = "planDisplayName")]
    plan_display_name: Option<String>,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    #[serde(rename = "productName")]
    product_name: Option<String>,
    #[serde(rename = "planName")]
    plan_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct NamedTier {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ModelConfigData {
    #[serde(rename = "clientModelConfigs")]
    client_model_configs: Option<Vec<Box<RawValue>>>,
}

#[derive(Debug, Deserialize)]
struct AvailableModelsResponse {
    #[serde(default)]
    models: BTreeMap<String, Box<RawValue>>,
}

#[derive(Debug, Deserialize)]
struct QuotaBucketsResponse {
    #[serde(default)]
    buckets: Vec<Box<RawValue>>,
}

#[cfg(any(windows, test))]
#[derive(Debug, Deserialize)]
struct AgyUsageResponse {
    status: Option<String>,
    command: Option<AgyUsageCommand>,
}

#[cfg(any(windows, test))]
#[derive(Debug, Deserialize)]
struct AgyUsageCommand {
    name: Option<String>,
    data: Option<AgyUsageData>,
}

#[cfg(any(windows, test))]
#[derive(Debug, Deserialize)]
struct AgyUsageData {
    #[serde(default)]
    groups: Vec<AgyUsageGroup>,
}

#[cfg(any(windows, test))]
#[derive(Debug, Deserialize)]
struct AgyUsageGroup {
    name: Option<String>,
    #[serde(default)]
    buckets: Vec<AgyUsageBucket>,
}

#[cfg(any(windows, test))]
#[derive(Debug, Deserialize)]
struct AgyUsageBucket {
    id: Option<String>,
    name: Option<String>,
    /// The bucket's window, as agy `/usage` and `retrieveUserQuotaSummary`
    /// both state it: "weekly" or "5h" (measured on macOS, 2026-10-02/03; the
    /// Windows fixture `AGY_WINDOWS_USAGE`, x64 2026-09-23, carries it too).
    /// Any JSON type: a non-string (a future `{"seconds":18000}`, a number)
    /// must cost only this bucket its duration, not fail the whole response.
    window: Option<serde_json::Value>,
    #[serde(rename = "remaining_fraction")]
    remaining_fraction: Option<f64>,
    #[serde(rename = "reset_time")]
    reset_time: Option<String>,
}

#[derive(Debug)]
struct ModelCandidate {
    model_id: Option<String>,
    fraction: f64,
    reset: Option<DateTime<Utc>>,
    source_index: usize,
    label: String,
}

fn valid_remaining_fraction(fraction: f64) -> bool {
    fraction.is_finite() && (0.0..=1.0).contains(&fraction)
}

/// The window length a grouped Antigravity bucket declares in its `window`
/// field. Without it the duration has to be observed over several resets.
/// Unknown values stay unknown, as before. Measured on macOS
/// (2026-10-02/03) and in the Windows fixture `AGY_WINDOWS_USAGE` (x64,
/// 2026-09-23). A pure mapping: whether the bucket may declare it is
/// `agy_bucket_window`'s call.
fn agy_window_duration(window: Option<&str>) -> Option<DurationEvidence> {
    let window = window?.trim();
    if window.eq_ignore_ascii_case("weekly") {
        Some(DurationEvidence::contract(7 * 86_400))
    } else if window.eq_ignore_ascii_case("5h") {
        Some(DurationEvidence::contract(5 * 3_600))
    } else {
        None
    }
}

/// A grouped bucket (agy `/usage` or `retrieveUserQuotaSummary`): card id and
/// window key `agy.<bucketId>.v1`, with the declared window as a contract
/// duration only when the bucket is in use (fraction < 1) and its cycle has
/// started by our own clock (`reset - duration <= now`).
///
/// Measured (Windows test machine, 2026-10-04/05, agy 1.2.16), 5h buckets:
/// rolling (reset = server now + 5h) before first use; fixed at first use +
/// 5h while in use; after the reset passes, a ~30 min chained phase
/// (fraction 1, reset = previous reset + 5h, fixed), then rolling again with
/// the reset jumping forward. In-use weekly buckets were fixed. No weekly
/// bucket reset during the run, so fraction-1 weekly behaviour is not
/// measured; the 2026-09-23 fixture shows a fixed fraction-1 `3p-weekly`
/// (unexplained). The gate stays right: a fraction-1 bucket never declares,
/// which only costs learning time.
///
/// Derived from the engine code, not measured: a contract on a rolling bucket
/// fails whichever way the clock is off, because `valid_evidence` has no
/// tolerance and a failing contract never falls back to observed (local clock
/// behind Google: `reset - duration > now`, InvalidEvidence; in step or
/// ahead: accepted, and each poll would record a 0 % sample under a later
/// reset). So an unused bucket passes no duration; its rolling reset keeps
/// restarting observation (`observe_reset` restarts Watching on a forward
/// slide), so it stays LearningDuration until first used.
///
/// The gate keeps a *contract* off the chained phase. The engine's observed
/// rollover can still learn 5h from the in-use -> chained transition and
/// record samples there; that is pre-existing engine behaviour, unchanged
/// here (follow-up outside W7c).
///
/// The cycle-start check stays for a declared window longer than the real
/// one. It is `<=`, the same as the engine's `valid_evidence`; `now` here is
/// taken before the request and enrich's after it, so it is <= enrich's and a
/// pass here also passes there. (No `reset > now` clause: enrich already
/// invalidates a reset at or before now.)
fn agy_bucket_window(
    label: String,
    fraction: f64,
    reset: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    card_id: String,
    window: Option<&str>,
) -> Option<UsageWindow> {
    let in_use = fraction < 1.0;
    let duration = agy_window_duration(window).filter(|evidence| {
        in_use
            && reset.is_some_and(|reset| {
                reset.timestamp().saturating_sub(evidence.duration_seconds) <= now.timestamp()
            })
    });
    UsageWindow::try_from_provider_fraction(label, fraction, reset, now)
        .map(|usage| usage.with_identity(card_id.clone(), Some(card_id), None, duration))
}

fn quota_window(
    label: String,
    fraction: f64,
    reset: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    card_id: String,
    window_key: Option<String>,
) -> Option<UsageWindow> {
    UsageWindow::try_from_provider_fraction(label, fraction, reset, now)
        .map(|window| window.with_identity(card_id, window_key, None, None))
}

#[cfg(any(windows, test))]
fn parse_agy_usage(body: &[u8], now: DateTime<Utc>) -> Result<Fetched, String> {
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
                bucket.window.as_ref().and_then(serde_json::Value::as_str),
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
        agy_login_marker: None,
        summary_fallback: None,
    })
}

fn parse_user_status(body: &str, now: DateTime<Utc>) -> Result<Fetched, String> {
    let response: UserStatusResponse =
        serde_json::from_str(body).map_err(|e| format!("decode GetUserStatus: {e}"))?;
    let status = response
        .user_status
        .ok_or_else(|| "GetUserStatus missing userStatus".to_string())?;

    let configs = status
        .cascade_model_config_data
        .and_then(|d| d.client_model_configs)
        .unwrap_or_default();
    let mut selected: BTreeMap<String, ModelCandidate> = BTreeMap::new();
    let mut missing_model = Vec::new();
    for (index, config) in configs.into_iter().enumerate() {
        let Ok(config) = serde_json::from_str::<Value>(config.get()) else {
            continue;
        };
        let Some(quota) = config.get("quotaInfo") else {
            continue;
        };
        let Some(fraction) = quota.get("remainingFraction").and_then(Value::as_f64) else {
            continue;
        };
        let reset = quota
            .get("resetTime")
            .and_then(Value::as_str)
            .and_then(parse_datetime);
        let model_id = config
            .pointer("/modelOrAlias/model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string);
        let label = config
            .get("label")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| model_id.clone())
            .unwrap_or_else(|| "Model".to_string());
        let candidate = ModelCandidate {
            model_id: model_id.clone(),
            fraction,
            reset,
            source_index: index,
            label,
        };
        let Some(model_id) = model_id else {
            missing_model.push(candidate);
            continue;
        };
        match selected.get(&model_id) {
            Some(current)
                if !binding_candidate_is_better(
                    candidate.fraction,
                    candidate.reset,
                    candidate.source_index,
                    current.fraction,
                    current.reset,
                    current.source_index,
                    now,
                ) => {}
            _ => {
                selected.insert(model_id, candidate);
            }
        }
    }
    let mut candidates: Vec<ModelCandidate> = selected.into_values().collect();
    candidates.extend(missing_model);
    candidates.sort_by_key(|candidate| candidate.source_index);
    let windows: Vec<UsageWindow> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let (card_id, window_key) = match candidate.model_id {
                Some(model_id) => {
                    let key = format!("model.{model_id}.v1");
                    (key.clone(), Some(key))
                }
                None => (
                    format!("row.cli.config.{}.v1", candidate.source_index),
                    None,
                ),
            };
            quota_window(
                candidate.label,
                candidate.fraction,
                candidate.reset,
                now,
                card_id,
                window_key,
            )
        })
        .collect();

    let plan = status
        .user_tier
        .and_then(|t| t.name)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            status
                .plan_status
                .and_then(|p| p.plan_info)
                .and_then(local_plan_name)
        });

    let email = status.email.filter(|value| !value.trim().is_empty());
    Ok(Fetched {
        source: "cli".to_string(),
        identity: Some(AgentIdentity { email, plan }),
        // Parsing remains pure and hermetic. fetch_local_ide resolves this only
        // after the authenticated loopback response has been accepted.
        account_scope: Err(AccountScopeError::NoTrustedEvidence),
        history_scope: Err(AccountScopeError::NoTrustedEvidence),
        cache_binding: None,
        windows,
        agy_login_marker: None,
        summary_fallback: None,
    })
}

fn resolve_local_account_scope(
    identity: Option<&AgentIdentity>,
) -> Result<AccountScope, AccountScopeError> {
    let email = identity
        .and_then(|identity| identity.email.as_deref())
        .ok_or(AccountScopeError::NoTrustedEvidence)?;
    agent_account_scope::resolve_authoritative("antigravity", AuthoritativeIdKind::Email, email)
}

/// The local IDE route is one of the two routes with an authoritative owner ID
/// today: `GetUserStatus` returns the authenticated account's email. The history
/// scope must consume it, so two accounts keep two series — and so the series
/// this route recorded before `HistoryScope` keep their exact keys.
fn resolve_local_history_scope(
    identity: Option<&AgentIdentity>,
) -> Result<HistoryScope, AccountScopeError> {
    resolve_local_history_scope_with(identity, agent_account_scope::resolve_history_scope)
}

fn resolve_local_history_scope_with<R>(
    identity: Option<&AgentIdentity>,
    resolve: R,
) -> Result<HistoryScope, AccountScopeError>
where
    R: FnOnce(&str, Option<(AuthoritativeIdKind, &str)>) -> Result<HistoryScope, AccountScopeError>,
{
    resolve(
        "antigravity",
        identity
            .and_then(|identity| identity.email.as_deref())
            .map(str::trim)
            .filter(|email| !email.is_empty())
            .map(|email| (AuthoritativeIdKind::Email, email)),
    )
}

fn local_plan_name(info: LocalPlanInfo) -> Option<String> {
    [
        info.plan_display_name,
        info.display_name,
        info.product_name,
        info.plan_name,
    ]
    .into_iter()
    .flatten()
    .map(|s| s.trim().to_string())
    .find(|s| !s.is_empty())
}

// ── OAuth remote (Google Code Assist) ─────────────────────────────────────────

/// Whether `windows` is the placeholder described at
/// `ANTIGRAVITY_PLACEHOLDER_QUOTA`. Both halves are needed: an account with a
/// plan can have limits that are untouched and carry no reset, and an answer
/// that states any use or reset was measured.
fn is_placeholder_quota(plan: Option<&str>, windows: &[UsageWindow]) -> bool {
    plan.is_none()
        && !windows.is_empty()
        && windows.iter().all(UsageWindow::is_untouched_without_reset)
}

struct RemoteContext {
    client: reqwest::Client,
    access_token: String,
    project: Option<String>,
    plan: Option<String>,
    account_scope: AccountScope,
    cache_binding: Option<ProviderCacheBinding>,
    /// Populated when `retrieveUserQuotaSummary` falls back to the per-model
    /// catalog (`fetchAvailableModels` or `retrieveUserQuota`) so both primary
    /// and secondary remote finishes preserve the diagnostic.
    summary_fallback: Option<SafeQuotaSummaryFallback>,
}

impl RemoteContext {
    fn finish(self, windows: Vec<UsageWindow>) -> Result<Fetched, ProviderFetchFailure> {
        // Remote OAuth carries no authoritative owner ID today: the stored
        // Google `id_token` is not read yet (macOS HISTID-B, not ported).
        let history_scope = agent_account_scope::resolve_history_scope("antigravity", None);
        self.finish_with_history(windows, history_scope)
    }

    /// `finish` with the caller's history scope: a captured account keys its
    /// history on its own key, not the per-installation constant. Every remote
    /// answer ends here, so a placeholder never becomes a card.
    fn finish_with_history(
        self,
        windows: Vec<UsageWindow>,
        history_scope: Result<HistoryScope, AccountScopeError>,
    ) -> Result<Fetched, ProviderFetchFailure> {
        if is_placeholder_quota(self.plan.as_deref(), &windows) {
            return Err(ProviderFetchFailure::terminal(ANTIGRAVITY_PLACEHOLDER_QUOTA));
        }
        Ok(Fetched {
            source: "oauth".to_string(),
            // google_accounts.active is unrelated local state, not authenticated
            // by the credential that fetched these quotas.
            identity: Some(remote_identity(self.plan)),
            account_scope: Ok(self.account_scope),
            history_scope,
            cache_binding: self.cache_binding,
            windows,
            agy_login_marker: None,
            summary_fallback: self.summary_fallback,
        })
    }
}

fn finished<Context>(result: Result<Fetched, ProviderFetchFailure>) -> PrimaryAttempt<Context> {
    match result {
        Ok(fetched) => PrimaryAttempt::Success(fetched),
        Err(failure) => PrimaryAttempt::FinalFailure(failure),
    }
}

enum PrimaryQuotaAttempt {
    Success(Vec<UsageWindow>),
    Forbidden,
    SchemaContradiction(ProviderFetchFailure),
    Transient,
    Terminal(ProviderFetchFailure),
}

async fn fetch_oauth_primary(now: DateTime<Utc>) -> PrimaryAttempt<RemoteContext> {
    let context = match prepare_remote_context(now).await {
        Ok(context) => context,
        Err(failure) => return PrimaryAttempt::FinalFailure(failure),
    };
    run_oauth_primary(context, now).await
}

async fn run_oauth_primary(
    mut context: RemoteContext,
    now: DateTime<Utc>,
) -> PrimaryAttempt<RemoteContext> {
    match primary_quota(&mut context, now).await {
        PrimaryQuotaAttempt::Success(windows) => finished(context.finish(windows)),
        PrimaryQuotaAttempt::Forbidden => PrimaryAttempt::Forbidden(context),
        PrimaryQuotaAttempt::SchemaContradiction(failure) => {
            PrimaryAttempt::SchemaContradiction { context, failure }
        }
        PrimaryQuotaAttempt::Transient => PrimaryAttempt::Transient(context),
        PrimaryQuotaAttempt::Terminal(failure) => PrimaryAttempt::FinalFailure(failure),
    }
}

/// The primary's quota windows for an already-built context: the grouped
/// allowances agy's `/usage` prints first, as the captured route does;
/// transient / 401 failures abort instead of silently downgrading to per-model
/// catalog rows, while non-transient declines record a secret-free diagnostic
/// on `context` so both `fetchAvailableModels` and `retrieveUserQuota`
/// preserve it. Split out of `fetch_oauth_primary` so a loopback test drives
/// it without a Gemini home and without `finish` resolving the real history
/// scope.
async fn primary_quota(context: &mut RemoteContext, now: DateTime<Utc>) -> PrimaryQuotaAttempt {
    match fetch_quota_summary(context, now).await {
        QuotaSummaryOutcome::Success(windows) => {
            return PrimaryQuotaAttempt::Success(windows);
        }
        QuotaSummaryOutcome::Failed(failure) => {
            return PrimaryQuotaAttempt::Terminal(failure);
        }
        QuotaSummaryOutcome::Fallback(fallback) => {
            context.summary_fallback = Some(fallback);
        }
    }
    fetch_available_models(context, now).await
}

async fn fetch_oauth_secondary(
    context: RemoteContext,
    now: DateTime<Utc>,
) -> Result<Fetched, ProviderFetchFailure> {
    let windows = fetch_user_quota(&context, now).await?;
    context.finish(windows)
}

async fn prepare_remote_context(now: DateTime<Utc>) -> Result<RemoteContext, ProviderFetchFailure> {
    let creds_path = gemini_home()
        .map(|home| home.join("oauth_creds.json"))
        .ok_or_else(|| {
            ProviderFetchFailure::terminal("Antigravity credential location could not be resolved.")
        })?;
    let creds = remote_credentials_or_unconfigured(&creds_path)?;
    let verified = if remote_credentials_need_refresh(&creds, now) {
        refresh_access_token(&creds_path, now).await.map(
            |(_, access_token, account_scope, cache_binding)| {
                (access_token, account_scope, cache_binding)
            },
        )
    } else {
        remote_access_token(&creds)
            .map_err(|_| {
                ProviderFetchFailure::terminal("Antigravity credentials have no access token.")
            })
            .and_then(|access_token| {
                resolve_remote_account_scope(&creds_path, &creds)
                    .map(|account_scope| {
                        let cache_binding = ProviderCacheBinding::primary(account_scope.clone());
                        (access_token, account_scope, Some(cache_binding))
                    })
                    .map_err(|_| {
                        ProviderFetchFailure::terminal(
                            "Antigravity account identity could not be verified.",
                        )
                    })
            })
    };

    request_after_verified_binding(verified, |(access_token, account_scope, cache_binding)| {
        load_remote_context(access_token, account_scope, cache_binding)
    })
    .await
}

/// The primary's bearer requests after the credential is verified: the client
/// every later Code Assist call of this poll reuses, and `loadCodeAssist`.
/// Split out of `prepare_remote_context` so a loopback test drives this exact
/// client without a Gemini home.
async fn load_remote_context(
    access_token: String,
    account_scope: AccountScope,
    cache_binding: Option<ProviderCacheBinding>,
) -> Result<RemoteContext, ProviderFetchFailure> {
    let client = antigravity_http_client("Antigravity usage client could not be created.")?;
    let code_assist_body = code_assist_post(
        &client,
        "loadCodeAssist",
        &json!({
            "metadata": { "ideType": "ANTIGRAVITY", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI" }
        }),
        &access_token,
        cache_binding.clone(),
        false,
    )
    .await
    .map_err(|failure| {
        failure.into_provider_failure("Antigravity loadCodeAssist permission was denied.")
    })?;
    let code_assist: Value = serde_json::from_str(&code_assist_body).map_err(|_| {
        ProviderFetchFailure::terminal("Antigravity loadCodeAssist response could not be decoded.")
    })?;

    Ok(RemoteContext {
        client,
        access_token,
        project: project_id(&code_assist),
        plan: resolve_remote_plan(&code_assist),
        account_scope,
        cache_binding,
        summary_fallback: None,
    })
}

fn remote_identity(plan: Option<String>) -> AgentIdentity {
    AgentIdentity { email: None, plan }
}

/// Why the shared Google credential could not be loaded. Only a genuinely
/// absent file means "nothing is configured"; a file that exists but can't be
/// read or parsed belongs to a configured account with a broken credential.
#[derive(Debug, PartialEq, Eq)]
enum RemoteCredentialError {
    Absent,
    Unreadable,
}

/// The credential step of `prepare_remote_context`, split out so the pairing
/// of "no credential at all" with `ANTIGRAVITY_UNCONFIGURED_ERROR` is
/// reachable from a test without a Gemini home, a running IDE or the network.
fn remote_credentials_or_unconfigured(path: &Path) -> Result<Value, ProviderFetchFailure> {
    load_remote_credentials(path).map_err(|error| match error {
        RemoteCredentialError::Absent => {
            ProviderFetchFailure::terminal(ANTIGRAVITY_UNCONFIGURED_ERROR)
        }
        RemoteCredentialError::Unreadable => {
            ProviderFetchFailure::terminal(ANTIGRAVITY_UNREADABLE_ERROR)
        }
    })
}

fn load_remote_credentials(path: &Path) -> Result<Value, RemoteCredentialError> {
    let raw = std::fs::read_to_string(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            RemoteCredentialError::Absent
        } else {
            RemoteCredentialError::Unreadable
        }
    })?;
    serde_json::from_str(&raw).map_err(|_| RemoteCredentialError::Unreadable)
}

fn remote_access_token(creds: &Value) -> Result<String, String> {
    creds
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Antigravity creds have no access token".to_string())
}

fn remote_refresh_marker(creds: &Value) -> Option<&[u8]> {
    creds
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::as_bytes)
}

fn remote_credentials_need_refresh(creds: &Value, now: DateTime<Utc>) -> bool {
    let expiry_ms = creds.get("expiry_date").and_then(Value::as_f64);
    let now_ms = now.timestamp_millis() as f64;
    expiry_ms.is_none_or(|expiry| expiry <= now_ms + (REFRESH_SAFETY_SECS * 1000) as f64)
}

fn remote_scope_location(path: &Path) -> Result<String, AccountScopeError> {
    agent_account_scope::canonical_file_location(path, Some("refresh_token"))
}

fn resolve_remote_account_scope(
    path: &Path,
    creds: &Value,
) -> Result<AccountScope, AccountScopeError> {
    let marker = remote_refresh_marker(creds).ok_or(AccountScopeError::NoTrustedEvidence)?;
    agent_account_scope::resolve_credential(
        "antigravity",
        "google-oauth-creds",
        &remote_scope_location(path)?,
        marker,
    )
}

async fn refresh_access_token(
    creds_path: &Path,
    now: DateTime<Utc>,
) -> Result<(Value, String, AccountScope, Option<ProviderCacheBinding>), ProviderFetchFailure> {
    let refresh = agent_account_scope::begin_refresh("antigravity").map_err(|_| {
        ProviderFetchFailure::terminal("Antigravity credential refresh lock is unavailable.")
    })?;
    refresh_access_token_with(
        creds_path,
        now,
        &refresh,
        request_access_token,
        |creds| write_creds_atomic(creds_path, creds),
        |_| Ok(()),
    )
    .await
}

async fn request_access_token(
    refresh_token: String,
    attempt_binding: ProviderCacheBinding,
) -> Result<Value, ProviderFetchFailure> {
    // Off the async poll: the first call reads and scans the installed IDE's
    // binary — 130 MB for the Windows `language_server.exe`; the manual check
    // that read it twice and scanned it three times took 11 s on the x64
    // host — and `agent_usage::run` polls every provider in one
    // `tokio::join!`, so a synchronous scan here would hold every provider's
    // result, not just this one. Later calls hit the `OnceLock` and return
    // at once.
    let client = tokio::task::spawn_blocking(resolve_oauth_client)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| {
        ProviderFetchFailure::terminal(
            "Antigravity OAuth client was not found. Install Antigravity.app or configure its OAuth client.",
        )
    })?;
    post_token_refresh(&client, &refresh_token, attempt_binding).await
}

/// The primary's oauth2 refresh POST. Split out of `request_access_token` so
/// a loopback test drives it without resolving the installed IDE's OAuth
/// client. Carries no Code Assist User-Agent.
async fn post_token_refresh(
    client: &(String, String),
    refresh_token: &str,
    attempt_binding: ProviderCacheBinding,
) -> Result<Value, ProviderFetchFailure> {
    let http = antigravity_http_client("Antigravity refresh client could not be created.")?;
    let form = format!(
        "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
        percent_encode(&client.0),
        percent_encode(&client.1),
        percent_encode(refresh_token),
    );
    let response = http
        .post(google_url(GOOGLE_TOKEN_URL))
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(form)
        .send()
        .await
        .map_err(|error| {
            ProviderFetchFailure::from_send_error(
                "Antigravity token refresh failed. Retrying automatically.",
                Some(attempt_binding.clone()),
                &error,
            )
        })?;
    let status = response.status().as_u16();
    let body = read_response_body(status, false, || async {
        response.text().await.map_err(|error| {
            TransportErrorFacts::from_reqwest(&error, TransportPhase::ResponseBody)
        })
    })
    .await
    .map_err(|failure| match failure {
        ResponseReadFailure::Transient(diagnostic) => ProviderFetchFailure::transient(
            "Antigravity token refresh failed. Retrying automatically.",
            Some(attempt_binding),
            diagnostic,
        ),
        ResponseReadFailure::Terminal(_) => ProviderFetchFailure::terminal(
            "Antigravity token refresh was rejected. Re-login in Antigravity.",
        ),
    })?;
    serde_json::from_str(&body).map_err(|_| {
        ProviderFetchFailure::terminal("Antigravity token refresh response could not be decoded.")
    })
}

async fn refresh_access_token_with<R, Request, RequestFuture, Save, Checkpoint>(
    creds_path: &Path,
    now: DateTime<Utc>,
    refresh: &R,
    request: Request,
    save: Save,
    mut checkpoint: Checkpoint,
) -> Result<(Value, String, AccountScope, Option<ProviderCacheBinding>), ProviderFetchFailure>
where
    R: RefreshScopeTransaction + ?Sized,
    Request: FnOnce(String, ProviderCacheBinding) -> RequestFuture,
    RequestFuture: std::future::Future<Output = Result<Value, ProviderFetchFailure>>,
    Save: FnOnce(&Value) -> std::io::Result<()>,
    Checkpoint: FnMut(RefreshCheckpoint) -> Result<(), ProviderFetchFailure>,
{
    let creds = load_remote_credentials(creds_path).map_err(|_| {
        ProviderFetchFailure::terminal("Antigravity credentials could not be reloaded.")
    })?;
    checkpoint(RefreshCheckpoint::Reloaded)?;
    let location = remote_scope_location(creds_path).map_err(|_| {
        ProviderFetchFailure::terminal("Antigravity auth location could not be verified.")
    })?;
    let old_marker = remote_refresh_marker(&creds)
        .ok_or_else(|| {
            ProviderFetchFailure::terminal("Antigravity credential has no trusted refresh marker.")
        })?
        .to_vec();
    let pre_scope = refresh
        .resolve_current("google-oauth-creds", &location, &old_marker)
        .map_err(|_| {
            ProviderFetchFailure::terminal("Antigravity account identity could not be verified.")
        })?;
    let pre_binding = ProviderCacheBinding::primary(pre_scope.clone());
    if !remote_credentials_need_refresh(&creds, now) {
        let access_token = remote_access_token(&creds).map_err(|_| {
            ProviderFetchFailure::terminal("Antigravity credentials have no access token.")
        })?;
        return Ok((creds, access_token, pre_scope, Some(pre_binding)));
    }

    let refresh_token = std::str::from_utf8(&old_marker)
        .map_err(|_| ProviderFetchFailure::terminal("Antigravity refresh credential is invalid."))?
        .to_string();
    let json = request(refresh_token, pre_binding).await?;
    checkpoint(RefreshCheckpoint::NetworkReturned)?;
    let access_token = json
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            ProviderFetchFailure::terminal(
                "Antigravity token refresh response had no access token.",
            )
        })?
        .to_string();

    // The provider refresh lock serializes TokenBar writers, but the credential
    // file has no cross-process compare-and-swap. Re-reading closes the network
    // wait race; an external writer can still race this check and atomic rename.
    let mut current_creds = load_remote_credentials(creds_path).map_err(|_| {
        ProviderFetchFailure::terminal(
            "Antigravity credentials changed during refresh; refusing stale write-back.",
        )
    })?;
    let current_marker = remote_refresh_marker(&current_creds).ok_or_else(|| {
        ProviderFetchFailure::terminal(
            "Antigravity credentials changed during refresh; refusing stale write-back.",
        )
    })?;
    if current_marker != old_marker.as_slice() {
        return Err(ProviderFetchFailure::terminal(
            "Antigravity credentials changed during refresh; refusing stale write-back.",
        ));
    }

    let obj = current_creds.as_object_mut().ok_or_else(|| {
        ProviderFetchFailure::terminal(
            "Antigravity credentials changed during refresh; refusing stale write-back.",
        )
    })?;
    obj.insert("access_token".into(), Value::String(access_token.clone()));
    if let Some(expires_in) = json.get("expires_in").and_then(Value::as_f64) {
        let expiry = now.timestamp_millis() as f64 + expires_in * 1000.0;
        obj.insert("expiry_date".into(), json!(expiry));
    }
    if let Some(id_token) = json.get("id_token").and_then(Value::as_str) {
        obj.insert("id_token".into(), Value::String(id_token.to_string()));
    }
    if let Some(replacement) = json
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
    {
        obj.insert(
            "refresh_token".into(),
            Value::String(replacement.to_string()),
        );
    }
    let new_marker = remote_refresh_marker(&current_creds)
        .ok_or_else(|| {
            ProviderFetchFailure::terminal(
                "Antigravity refreshed credential has no trusted marker.",
            )
        })?
        .to_vec();
    let account_scope = refresh
        .transfer("google-oauth-creds", &location, &old_marker, &new_marker)
        .map_err(|_| {
            ProviderFetchFailure::terminal("Antigravity credential lineage could not be preserved.")
        })?;
    checkpoint(RefreshCheckpoint::MetadataHandled)?;
    let persisted = save(&current_creds).is_ok();
    checkpoint(RefreshCheckpoint::CredentialsPersisted)?;
    let cache_binding = if persisted {
        Some(ProviderCacheBinding::primary(
            refresh
                .resolve_current("google-oauth-creds", &location, &new_marker)
                .map_err(|_| {
                    ProviderFetchFailure::terminal(
                        "Antigravity account identity could not be verified after refresh.",
                    )
                })?,
        ))
    } else {
        None
    };
    Ok((current_creds, access_token, account_scope, cache_binding))
}

fn write_creds_atomic(path: &Path, creds: &Value) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    let data = serde_json::to_vec_pretty(creds).map_err(std::io::Error::other)?;
    let directory = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "credential path has no parent",
        )
    })?;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let tmp = directory.join(format!(
        ".oauth_creds.json.tokenbar.{}.{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let staged = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(&data)?;
        file.sync_all()
    })();
    if let Err(error) = staged {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = crate::replace_file::replace_file(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    #[cfg(unix)]
    {
        let _ = std::fs::File::open(directory).and_then(|dir| dir.sync_all());
    }
    Ok(())
}

enum CodeAssistPostFailure {
    Forbidden,
    /// Non-401, non-403-route-miss terminal HTTP status (e.g. 400, 404, 3xx).
    RejectedStatus {
        status: u16,
        failure: ProviderFetchFailure,
    },
    Failure(ProviderFetchFailure),
}

impl CodeAssistPostFailure {
    fn into_provider_failure(self, forbidden_message: &'static str) -> ProviderFetchFailure {
        match self {
            Self::Forbidden => ProviderFetchFailure::terminal(forbidden_message),
            Self::RejectedStatus { failure, .. } | Self::Failure(failure) => failure,
        }
    }
}

async fn code_assist_post(
    client: &reqwest::Client,
    method: &'static str,
    body: &Value,
    access_token: &str,
    attempt_binding: Option<ProviderCacheBinding>,
    forbidden_is_route_miss: bool,
) -> Result<String, CodeAssistPostFailure> {
    let request = code_assist_request(client, method, access_token, body)
        .build()
        .map_err(|error| code_assist_send_failure(method, attempt_binding.clone(), &error))?;
    code_assist_execute(
        client,
        request,
        method,
        attempt_binding,
        forbidden_is_route_miss,
    )
    .await
}

/// Where a Code Assist method is served. Only `retrieveUserQuotaSummary`
/// reads the daily host: codexbar 1c14f5abd reports that the stable host
/// answers it with stale Gemini allowances, and on macOS the daily host
/// returned the Gemini groups (measured 2026-11-04/05). Unverified on Windows
/// until the 188 device check. Every other method stays on the stable host.
/// Both hosts are compile-time constants; nothing at runtime can redirect
/// them (only a test build's `google_url` can, for the loopback tests).
fn code_assist_url(method: &str) -> String {
    let base = if method == QUOTA_SUMMARY_METHOD {
        CODE_ASSIST_DAILY_BASE
    } else {
        CODE_ASSIST_BASE
    };
    google_url(&format!("{base}:{method}"))
}

/// The one place a Code Assist request is built, so the URL and headers a
/// test inspects are the ones `code_assist_post` sends.
fn code_assist_request(
    client: &reqwest::Client,
    method: &'static str,
    access_token: &str,
    body: &Value,
) -> reqwest::RequestBuilder {
    client
        .post(code_assist_url(method))
        .bearer_auth(access_token)
        .header(reqwest::header::USER_AGENT, CODE_ASSIST_USER_AGENT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(body)
}

#[cfg(not(test))]
fn google_url(url: &str) -> String {
    url.to_string()
}

/// Test builds only: a redirect test points every Google URL sent from its
/// thread at a loopback origin (scheme, host and port replaced, path kept),
/// so the test drives the real call sites. Unset, the URL is unchanged.
#[cfg(test)]
fn google_url(url: &str) -> String {
    match TEST_LOOPBACK_ORIGIN.with(|origin| origin.borrow().clone()) {
        Some(origin) => format!("{origin}{}", reqwest::Url::parse(url).unwrap().path()),
        None => url.to_string(),
    }
}

#[cfg(test)]
thread_local! {
    static TEST_LOOPBACK_ORIGIN: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

fn code_assist_send_failure(
    method: &str,
    attempt_binding: Option<ProviderCacheBinding>,
    error: &reqwest::Error,
) -> CodeAssistPostFailure {
    CodeAssistPostFailure::Failure(ProviderFetchFailure::from_send_error(
        format!("Antigravity {method} request failed. Retrying automatically."),
        attempt_binding,
        error,
    ))
}

/// Send a built Code Assist request and map its status. Diagnostics carry the
/// method name and status only: no body, URL, project id or header.
async fn code_assist_execute(
    client: &reqwest::Client,
    request: reqwest::Request,
    method: &'static str,
    attempt_binding: Option<ProviderCacheBinding>,
    forbidden_is_route_miss: bool,
) -> Result<String, CodeAssistPostFailure> {
    let response = client
        .execute(request)
        .await
        .map_err(|error| code_assist_send_failure(method, attempt_binding.clone(), &error))?;
    let status = response.status().as_u16();
    if status == 403 && forbidden_is_route_miss {
        return Err(CodeAssistPostFailure::Forbidden);
    }
    read_response_body(status, false, || async {
        response.text().await.map_err(|error| {
            TransportErrorFacts::from_reqwest(&error, TransportPhase::ResponseBody)
        })
    })
    .await
    .map_err(|failure| match failure {
        ResponseReadFailure::Transient(diagnostic) => {
            CodeAssistPostFailure::Failure(ProviderFetchFailure::transient(
                format!("Antigravity {method} request failed. Retrying automatically."),
                attempt_binding,
                diagnostic,
            ))
        }
        ResponseReadFailure::Terminal(401) => CodeAssistPostFailure::Failure(
            ProviderFetchFailure::terminal(ANTIGRAVITY_AUTH_EXPIRED),
        ),
        ResponseReadFailure::Terminal(403) => CodeAssistPostFailure::RejectedStatus {
            status: 403,
            failure: ProviderFetchFailure::terminal(format!(
                "Antigravity {method} permission was denied."
            )),
        },
        ResponseReadFailure::Terminal(status) => CodeAssistPostFailure::RejectedStatus {
            status,
            failure: ProviderFetchFailure::terminal(format!(
                "Antigravity {method} rejected the request (status {status})."
            )),
        },
    })
}

async fn fetch_available_models(
    context: &RemoteContext,
    now: DateTime<Utc>,
) -> PrimaryQuotaAttempt {
    let body = match context.project.as_deref() {
        Some(project) => json!({ "project": project }),
        None => json!({}),
    };
    let response = match code_assist_post(
        &context.client,
        "fetchAvailableModels",
        &body,
        &context.access_token,
        context.cache_binding.clone(),
        true,
    )
    .await
    {
        Ok(response) => response,
        Err(CodeAssistPostFailure::Forbidden) => return PrimaryQuotaAttempt::Forbidden,
        Err(CodeAssistPostFailure::Failure(failure @ ProviderFetchFailure::Transient { .. })) => {
            let _ = failure;
            return PrimaryQuotaAttempt::Transient;
        }
        Err(
            CodeAssistPostFailure::RejectedStatus { failure, .. }
            | CodeAssistPostFailure::Failure(failure),
        ) => {
            return PrimaryQuotaAttempt::Terminal(failure);
        }
    };
    match models_from_available(&response, now) {
        Ok(windows) if !windows.is_empty() => PrimaryQuotaAttempt::Success(windows),
        Ok(_) | Err(_) => PrimaryQuotaAttempt::SchemaContradiction(ProviderFetchFailure::terminal(
            "Antigravity fetchAvailableModels returned no usable quota windows.",
        )),
    }
}

async fn fetch_user_quota(
    context: &RemoteContext,
    now: DateTime<Utc>,
) -> Result<Vec<UsageWindow>, ProviderFetchFailure> {
    let body = match context.project.as_deref() {
        Some(project) => json!({ "project": project }),
        None => json!({}),
    };
    let response = code_assist_post(
        &context.client,
        "retrieveUserQuota",
        &body,
        &context.access_token,
        context.cache_binding.clone(),
        false,
    )
    .await
    .map_err(|failure| {
        failure.into_provider_failure("Antigravity retrieveUserQuota permission was denied.")
    })?;
    let windows = buckets_from_quota(&response, now).map_err(|_| {
        ProviderFetchFailure::terminal(
            "Antigravity retrieveUserQuota response could not be decoded.",
        )
    })?;
    if windows.is_empty() {
        return Err(ProviderFetchFailure::terminal(
            "Antigravity retrieveUserQuota returned no usable quota windows.",
        ));
    }
    Ok(windows)
}

fn project_id(code_assist: &Value) -> Option<String> {
    match code_assist.get("cloudaicompanionProject") {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(Value::Object(obj)) => obj
            .get("value")
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

fn resolve_remote_plan(code_assist: &Value) -> Option<String> {
    // A paying Google AI account still reports currentTier "free-tier"; the
    // subscription is named by paidTier (macOS #477, CodexBar resolveAccountPlan).
    if let Some(name) = code_assist
        .pointer("/paidTier/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(name.to_string());
    }
    if let Some(plan_type) = code_assist
        .pointer("/planInfo/planType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(clean_plan(plan_type));
    }
    match code_assist
        .pointer("/currentTier/id")
        .and_then(Value::as_str)
        .map(str::trim)
    {
        Some("standard-tier") => Some("Paid".to_string()),
        Some("free-tier") => Some("Free".to_string()),
        Some("legacy-tier") => Some("Legacy".to_string()),
        _ => code_assist
            .pointer("/currentTier/name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    }
}

fn models_from_available(body: &str, now: DateTime<Utc>) -> Result<Vec<UsageWindow>, String> {
    let response: AvailableModelsResponse = serde_json::from_str(body)
        .map_err(|e| format!("decode Antigravity fetchAvailableModels: {e}"))?;
    let mut selected: BTreeMap<String, ModelCandidate> = BTreeMap::new();
    let mut missing_model = Vec::new();
    for (source_index, (raw_id, model)) in response.models.into_iter().enumerate() {
        let Ok(model) = serde_json::from_str::<Value>(model.get()) else {
            continue;
        };
        let Some(quota) = model.get("quotaInfo") else {
            continue;
        };
        let Some(fraction) = quota.get("remainingFraction").and_then(Value::as_f64) else {
            continue;
        };
        let reset = quota
            .get("resetTime")
            .and_then(Value::as_str)
            .and_then(parse_datetime);
        let model_id = raw_id.trim().to_string();
        let model_id = (!model_id.is_empty()).then_some(model_id);
        let label = model
            .get("displayName")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                model
                    .get("label")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or(raw_id.as_str())
            .to_string();
        let candidate = ModelCandidate {
            model_id: model_id.clone(),
            fraction,
            reset,
            source_index,
            label,
        };
        let Some(model_id) = model_id else {
            missing_model.push(candidate);
            continue;
        };
        match selected.get(&model_id) {
            Some(current)
                if !binding_candidate_is_better(
                    candidate.fraction,
                    candidate.reset,
                    candidate.source_index,
                    current.fraction,
                    current.reset,
                    current.source_index,
                    now,
                ) => {}
            _ => {
                selected.insert(model_id, candidate);
            }
        }
    }

    let mut candidates: Vec<ModelCandidate> = selected.into_values().collect();
    candidates.extend(missing_model);
    candidates.sort_by_key(|candidate| candidate.source_index);
    Ok(candidates
        .into_iter()
        .filter_map(|candidate| {
            let (card_id, window_key) = match candidate.model_id {
                Some(model_id) => {
                    let key = format!("model.{model_id}.v1");
                    (key.clone(), Some(key))
                }
                None => (format!("row.models.{}.v1", candidate.source_index), None),
            };
            quota_window(
                candidate.label,
                candidate.fraction,
                candidate.reset,
                now,
                card_id,
                window_key,
            )
        })
        .collect())
}

#[derive(Debug)]
struct QuotaBucketCandidate {
    model_id: Option<String>,
    fraction: f64,
    reset: Option<DateTime<Utc>>,
    source_index: usize,
}

fn buckets_from_quota(body: &str, now: DateTime<Utc>) -> Result<Vec<UsageWindow>, String> {
    let response: QuotaBucketsResponse = serde_json::from_str(body)
        .map_err(|e| format!("decode Antigravity retrieveUserQuota: {e}"))?;
    let mut selected: BTreeMap<String, QuotaBucketCandidate> = BTreeMap::new();
    let mut missing = Vec::new();
    for (source_index, bucket) in response.buckets.into_iter().enumerate() {
        let Ok(bucket) = serde_json::from_str::<Value>(bucket.get()) else {
            continue;
        };
        let Some(fraction) = bucket.get("remainingFraction").and_then(Value::as_f64) else {
            continue;
        };
        let reset = bucket
            .get("resetTime")
            .and_then(Value::as_str)
            .and_then(parse_datetime);
        let model_id = bucket
            .get("modelId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string);
        let candidate = QuotaBucketCandidate {
            model_id: model_id.clone(),
            fraction,
            reset,
            source_index,
        };
        let Some(model_id) = model_id else {
            missing.push(candidate);
            continue;
        };
        match selected.get(&model_id) {
            Some(current) if !bucket_candidate_is_better(&candidate, current, now) => {}
            _ => {
                selected.insert(model_id, candidate);
            }
        }
    }

    let mut chosen: Vec<QuotaBucketCandidate> = selected.into_values().collect();
    chosen.extend(missing);
    chosen.sort_by_key(|candidate| candidate.source_index);
    Ok(chosen
        .into_iter()
        .filter_map(|candidate| {
            let label = candidate
                .model_id
                .clone()
                .unwrap_or_else(|| "Model".to_string());
            let (card_id, window_key) = match candidate.model_id {
                Some(model_id) => {
                    let key = format!("model.{model_id}.v1");
                    (key.clone(), Some(key))
                }
                None => (
                    format!("row.quota.bucket.{}.v1", candidate.source_index),
                    None,
                ),
            };
            quota_window(
                label,
                candidate.fraction,
                candidate.reset,
                now,
                card_id,
                window_key,
            )
        })
        .collect())
}

fn bucket_candidate_is_better(
    candidate: &QuotaBucketCandidate,
    current: &QuotaBucketCandidate,
    now: DateTime<Utc>,
) -> bool {
    binding_candidate_is_better(
        candidate.fraction,
        candidate.reset,
        candidate.source_index,
        current.fraction,
        current.reset,
        current.source_index,
        now,
    )
}

fn binding_candidate_is_better(
    candidate_fraction: f64,
    candidate_reset: Option<DateTime<Utc>>,
    candidate_index: usize,
    current_fraction: f64,
    current_reset: Option<DateTime<Utc>>,
    current_index: usize,
    now: DateTime<Utc>,
) -> bool {
    match (
        valid_remaining_fraction(candidate_fraction),
        valid_remaining_fraction(current_fraction),
    ) {
        (true, false) => return true,
        (false, true) => return false,
        _ => {}
    }
    match candidate_fraction.total_cmp(&current_fraction) {
        std::cmp::Ordering::Less => return true,
        std::cmp::Ordering::Greater => return false,
        std::cmp::Ordering::Equal => {}
    }
    let candidate_reset = candidate_reset.filter(|reset| *reset > now);
    let current_reset = current_reset.filter(|reset| *reset > now);
    match (candidate_reset, current_reset) {
        (Some(candidate), Some(current)) if candidate != current => return candidate < current,
        (Some(_), None) => return true,
        (None, Some(_)) => return false,
        _ => {}
    }
    candidate_index < current_index
}

// ── OAuth client discovery (scan installed Antigravity.app) ───────────────────

fn resolve_oauth_client() -> Option<(String, String)> {
    if let (Ok(id), Ok(secret)) = (
        std::env::var("ANTIGRAVITY_OAUTH_CLIENT_ID"),
        std::env::var("ANTIGRAVITY_OAUTH_CLIENT_SECRET"),
    ) {
        let (id, secret) = (id.trim().to_string(), secret.trim().to_string());
        if !id.is_empty() && !secret.is_empty() {
            return Some((id, secret));
        }
    }
    static CACHE: OnceLock<Option<(String, String)>> = OnceLock::new();
    CACHE.get_or_init(discover_client_from_app).clone()
}

fn discover_client_from_app() -> Option<(String, String)> {
    for path in client_artifact_candidates() {
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        let ids = scan_client_ids(&data);
        let secrets = scan_client_secrets(&data);
        if let Some(client) = preferred_client(&ids, &secrets) {
            return Some(client);
        }
    }
    None
}

/// Where the installed IDE's own binaries carry the OAuth client id and secret.
///
/// Windows: the IDE installs per user under
/// `%LOCALAPPDATA%\Programs\Antigravity` (measured on the x64 test host,
/// 2026-09-25: the id and secret are in `resources\bin\language_server.exe`;
/// no `main.js` carries them), or machine-wide under `%ProgramFiles%`. This
/// list used to hold only the macOS `.app` paths, so on Windows the scan never
/// read a file and an expired `oauth_creds.json` access token could not be
/// refreshed.
#[cfg(windows)]
fn client_artifact_candidates() -> Vec<PathBuf> {
    windows_client_artifact_candidates(
        std::env::var_os("LOCALAPPDATA").as_deref(),
        std::env::var_os("ProgramFiles").as_deref(),
    )
}

fn windows_client_artifact_candidates(
    local_app_data: Option<&std::ffi::OsStr>,
    program_files: Option<&std::ffi::OsStr>,
) -> Vec<PathBuf> {
    const RELATIVE: &str = "resources/bin/language_server.exe";
    [
        local_app_data.map(|root| Path::new(root).join("Programs").join("Antigravity")),
        program_files.map(|root| Path::new(root).join("Antigravity")),
    ]
    .into_iter()
    .flatten()
    // A relative root would resolve against whatever directory the app was
    // started from.
    .filter(|root| root.is_absolute())
    .map(|root| root.join(RELATIVE))
    .collect()
}

#[cfg(not(windows))]
fn client_artifact_candidates() -> Vec<PathBuf> {
    let relative = [
        "Contents/Resources/bin/language_server",
        "Contents/Resources/bin/language_server_macos",
        "Contents/Resources/app/extensions/antigravity/bin/language_server_macos_arm",
        "Contents/Resources/app/extensions/antigravity/bin/language_server_macos_x64",
        "Contents/Resources/app/extensions/antigravity/bin/language_server_macos",
        "Contents/Resources/app/out/main.js",
    ];
    let mut roots = vec![PathBuf::from("/Applications/Antigravity.app")];
    if let Some(home) = crate::user_home_dir() {
        roots.push(home.join("Applications/Antigravity.app"));
    }
    roots
        .iter()
        .flat_map(|root| relative.iter().map(move |r| root.join(r)))
        .collect()
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn find_sub(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn scan_client_ids(data: &[u8]) -> Vec<String> {
    let suffix = b".apps.googleusercontent.com";
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while let Some(pos) = find_sub(&data[i..], suffix) {
        let end = i + pos + suffix.len();
        let mut start = i + pos;
        while start > 0 && is_token_byte(data[start - 1]) {
            start -= 1;
        }
        // The walk-back is greedy over `-` and `_` as well as alphanumerics, and
        // in a packed binary the bytes in front of a client id belong to whichever
        // string was laid down next to it. A Google client id is `<digits>-<token>`
        // with a single hyphen — the token and the `.apps.googleusercontent.com`
        // suffix carry none — so the id's delimiter is the LAST hyphen in the
        // segment. Re-anchor there and keep only the digit run immediately before
        // it. Anchoring on the first hyphen instead would keep a neighbour's own
        // `…letters<digits>-` tail in the head, and because `valid_client_id` only
        // checks the digits before the first hyphen it would accept the fabricated
        // id (e.g. `123-beta456-real.apps…` instead of `456-real.apps…`).
        if let Some(dash) = data[start..end].iter().rposition(|b| *b == b'-') {
            let mut head = start + dash;
            while head > start && data[head - 1].is_ascii_digit() {
                head -= 1;
            }
            start = head;
        }
        if let Ok(candidate) = std::str::from_utf8(&data[start..end]) {
            if valid_client_id(candidate) && !out.contains(&candidate.to_string()) {
                out.push(candidate.to_string());
            }
        }
        i = i + pos + suffix.len();
    }
    out
}

fn valid_client_id(s: &str) -> bool {
    s.ends_with(".apps.googleusercontent.com")
        && s.split_once('-')
            .is_some_and(|(head, _)| !head.is_empty() && head.bytes().all(|b| b.is_ascii_digit()))
}

fn scan_client_secrets(data: &[u8]) -> Vec<String> {
    let prefix = b"GOCSPX-";
    let total = prefix.len() + 28;
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while let Some(pos) = find_sub(&data[i..], prefix) {
        let abs = i + pos;
        if abs + total <= data.len() {
            let candidate = &data[abs..abs + total];
            if candidate[prefix.len()..].iter().all(|b| is_token_byte(*b)) {
                if let Ok(s) = std::str::from_utf8(candidate) {
                    if !out.contains(&s.to_string()) {
                        out.push(s.to_string());
                    }
                }
            }
        }
        i = abs + prefix.len();
    }
    out
}

/// codexbar's pairing heuristic for the (possibly multiple) ids/secrets baked
/// into the language_server binary.
fn preferred_client(ids: &[String], secrets: &[String]) -> Option<(String, String)> {
    if ids.is_empty() || secrets.is_empty() {
        return None;
    }
    if secrets.len() == 1 && ids.len() > 1 {
        return Some((ids[ids.len() - 1].clone(), secrets[0].clone()));
    }
    let secret = if secrets.len() == ids.len() && secrets.len() > 1 {
        secrets[secrets.len() - 1].clone()
    } else {
        secrets[0].clone()
    };
    Some((ids[0].clone(), secret))
}

// ── shared ────────────────────────────────────────────────────────────────────

fn gemini_home() -> Option<PathBuf> {
    gemini_home_from(
        std::env::var("GEMINI_CLI_HOME"),
        crate::user_home_dir().as_deref(),
    )
}

fn gemini_home_from(
    gemini_cli_home: Result<String, std::env::VarError>,
    user_home: Option<&Path>,
) -> Option<PathBuf> {
    let root = match gemini_cli_home {
        Ok(root) if !root.trim().is_empty() => root,
        Ok(_) | Err(_) => format!("{}/.gemini", user_home?.to_string_lossy()),
    };
    Some(PathBuf::from(root))
}

// ── Captured accounts (extra Google accounts copied from agy's login) ─────────
//
// Ported from macOS `agent_antigravity.rs` (945dbcc2) with Windows Credential
// Manager in place of the login keychain. A captured account is a second
// Google login the user signed `agy` into once and asked Syrtis to keep.
// Capture copies that login's refresh token, plus the OAuth client that issued
// it, into a generic credential Syrtis owns; every later poll refreshes from
// that credential and calls the same Code Assist quota methods as the primary
// remote route.
//
// It deliberately does not reuse the primary's file-bound refresh path
// (`refresh_access_token_with`): that path exists to share a credential with an
// external writer, and this credential has exactly one writer, Syrtis. So there
// is no refresh lock, no lineage binding and no compare-and-swap.
//
// What crosses each boundary:
// - agy's own credential (`AGY_CREDENTIAL_TARGETS`) is read (`read_agy_blob`) when
//   the user presses Capture, or once per login change while automatic capture
//   is on (`auto_capture_with`), and never written or deleted: no builder
//   produces a write or delete for it. The poll path reads only its
//   `LastWritten` (`login_marker_with`). Nothing on this path starts a process.
// - Syrtis's credential (`CAPTURED_TARGET_PREFIX` + key) is a
//   `CRED_TYPE_GENERIC`, `CRED_PERSIST_LOCAL_MACHINE` credential whose blob is
//   the UTF-8 JSON `{"refresh_token","client_id","client_secret"}`. Its target
//   is built only by `captured_target`, which refuses anything but 64 hex.
// - The raw Google `sub` never leaves `capture_with` / `auto_capture_with`.
//   Everything downstream — the target, the registry, the FFI `accountKey`,
//   the account and history scopes — uses `captured_key(sub)`.
// - Every error leaving this section is a fixed code or a literal string: no
//   token, sub, key, email, Win32 error, serde text or Google
//   `error_description`.

/// Target prefix of the credentials Syrtis writes for captured accounts. The
/// same string as macOS's keychain service, so support can name one thing.
const CAPTURED_TARGET_PREFIX: &str = "com.nyanako.tokenbar.antigravity-account:";
/// Domain separator for `captured_key`, so the key cannot collide with a
/// SHA-256 of the bare `sub` computed anywhere else.
const CAPTURED_KEY_DOMAIN: &[u8] = b"antigravity-account\0";
/// An access token is reused until this long before its expiry.
const CAPTURED_TOKEN_MARGIN_SECS: i64 = 5 * 60;
const CAPTURED_FALLBACK_LABEL: &str = "Antigravity account";

// Win32 values (wincred.h), spelled here so the pure builders below and their
// tests compile off Windows; the Windows build asserts they equal windows-sys.
pub(crate) const CRED_TYPE_GENERIC: u32 = 1;
/// This user's sessions on this computer only. Never `CRED_PERSIST_ENTERPRISE`,
/// which roams with a domain profile and would carry the token elsewhere.
pub(crate) const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
const CRED_MAX_CREDENTIAL_BLOB_SIZE: usize = 5 * 512;

#[cfg(windows)]
const _: () = {
    use windows_sys::Win32::Security::Credentials as wincred;
    assert!(CRED_TYPE_GENERIC == wincred::CRED_TYPE_GENERIC);
    assert!(CRED_PERSIST_LOCAL_MACHINE == wincred::CRED_PERSIST_LOCAL_MACHINE);
    assert!(CRED_MAX_CREDENTIAL_BLOB_SIZE == wincred::CRED_MAX_CREDENTIAL_BLOB_SIZE as usize);
};

const CAPTURED_REFRESH_RETRY: &str = "Antigravity token refresh failed. Retrying automatically.";
pub(crate) const CAPTURED_ITEM_MISSING: &str =
    "Antigravity account credential was not found. Capture the account again.";
const CAPTURED_ITEM_UNREADABLE: &str =
    "Antigravity account credential could not be read. Capture the account again.";
const CAPTURED_REFRESH_REJECTED: &str =
    "Antigravity account sign-in was rejected. Capture the account again.";
const CAPTURED_AUTH_EXPIRED: &str =
    "Antigravity account sign-in expired. Capture the account again.";
const CAPTURED_IDENTITY_UNVERIFIED: &str = "Antigravity account identity could not be verified.";
const CAPTURED_CLIENT_UNAVAILABLE: &str = "Antigravity usage client could not be created.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapturedAccount {
    pub key: String,
    pub label: String,
}

// ── registry ──

static CAPTURED_ACCOUNTS: std::sync::LazyLock<std::sync::RwLock<Vec<CapturedAccount>>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(Vec::new()));

/// Registered captured accounts, in the order the shell listed them. Empty by
/// default, so a process that never calls the setter fetches the one
/// Antigravity card it always has. Holds no secret.
pub(crate) fn captured_accounts() -> Vec<CapturedAccount> {
    CAPTURED_ACCOUNTS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Replace the registry from `[{"key","label"}]`. Full-replace (`[]` clears).
/// A rejected entry is reported by index and a fixed reason, never echoed.
pub(crate) fn set_captured_accounts_from_json(raw: &str) -> Result<Value, String> {
    let input: Value =
        serde_json::from_str(raw).map_err(|_| "invalid_accounts_json".to_string())?;
    let entries = input
        .as_array()
        .ok_or_else(|| "invalid_accounts_json".to_string())?;
    let mut registered: Vec<CapturedAccount> = Vec::new();
    let mut rejected: Vec<Value> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let key = entry.get("key").and_then(Value::as_str);
        let label = entry.get("label").and_then(Value::as_str);
        let reason = match (key, label) {
            (Some(key), Some(_)) if !valid_captured_key(key) => "invalid key",
            (Some(key), Some(_)) if registered.iter().any(|a| a.key == key) => "duplicate key",
            (Some(key), Some(label)) => {
                registered.push(CapturedAccount {
                    key: key.to_string(),
                    label: label.to_string(),
                });
                continue;
            }
            _ => "invalid entry",
        };
        rejected.push(json!({ "index": index, "reason": reason }));
    }
    let registered_count = registered.len();
    *CAPTURED_ACCOUNTS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = registered;
    Ok(json!({ "registeredCount": registered_count, "rejected": rejected }))
}

#[cfg(test)]
pub(crate) static CAPTURED_ACCOUNTS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// ── key, target and Credential Manager calls ──

/// `hex(SHA-256("antigravity-account\0" + sub))`, 64 lowercase hex.
pub(crate) fn captured_key(sub: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(CAPTURED_KEY_DOMAIN);
    hasher.update(sub.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `^[0-9a-f]{64}$`.
fn valid_captured_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The only way a Syrtis target is built: the prefix plus a validated key. So
/// no captured call can ever name `gemini:*` or anything outside the prefix.
fn captured_target(key: &str) -> Option<String> {
    valid_captured_key(key).then(|| format!("{CAPTURED_TARGET_PREFIX}{key}"))
}

/// A credential blob, zeroed when dropped. No `Debug`, so it cannot be logged.
pub(crate) struct SecretBytes(pub(crate) Vec<u8>);

impl Drop for SecretBytes {
    fn drop(&mut self) {
        for byte in self.0.iter_mut() {
            // SAFETY: `byte` is a valid, exclusive reference into the Vec.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
    }
}

impl std::ops::Deref for SecretBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

/// One Credential Manager operation. Only the builders below create one, and
/// every captured builder goes through `captured_target`. No `Debug`: a write
/// carries the secret.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum CredCall {
    Read {
        target: String,
        cred_type: u32,
    },
    Write {
        target: String,
        cred_type: u32,
        persist: u32,
        blob: Vec<u8>,
    },
    Delete {
        target: String,
        cred_type: u32,
    },
}

/// What a `CredCall` returned. `Ok` carries the blob of a read, and is empty
/// for a write or delete. The Win32 error code is never kept.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) enum CredOutcome {
    Ok(SecretBytes),
    NotFound,
    Failed,
}

/// agy's login, read only, one call per target in lookup order. There is no
/// write or delete builder for it.
fn agy_read_calls() -> impl Iterator<Item = CredCall> {
    AGY_CREDENTIAL_TARGETS
        .into_iter()
        .map(|target| CredCall::Read {
            target: target.to_string(),
            cred_type: CRED_TYPE_GENERIC,
        })
}

/// agy's login blob from the first target that exists. A read that fails
/// stops the lookup, as in `first_existing_target`.
fn read_agy_blob<I: CapturedIo>(io: &I) -> CredOutcome {
    for call in agy_read_calls() {
        match io.credential(call) {
            CredOutcome::NotFound => continue,
            outcome => return outcome,
        }
    }
    CredOutcome::NotFound
}

fn read_item_call(key: &str) -> Option<CredCall> {
    Some(CredCall::Read {
        target: captured_target(key)?,
        cred_type: CRED_TYPE_GENERIC,
    })
}

/// Refuses an empty blob or one over Credential Manager's 2560-byte limit,
/// before any call.
fn write_item_call(key: &str, blob: Vec<u8>) -> Option<CredCall> {
    if blob.is_empty() || blob.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE {
        return None;
    }
    Some(CredCall::Write {
        target: captured_target(key)?,
        cred_type: CRED_TYPE_GENERIC,
        persist: CRED_PERSIST_LOCAL_MACHINE,
        blob,
    })
}

fn delete_item_call(key: &str) -> Option<CredCall> {
    Some(CredCall::Delete {
        target: captured_target(key)?,
        cred_type: CRED_TYPE_GENERIC,
    })
}

// ── stored credential and agy's login ──

/// The blob of a captured credential. The client is pinned at capture so a
/// poll never rescans application binaries.
#[derive(Clone, PartialEq, Eq)]
struct StoredCredential {
    refresh_token: String,
    client: OAuthClient,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OAuthClient {
    id: String,
    secret: String,
}

/// UTF-8 JSON. macOS base64-encodes the same object only because its value
/// passes through the `security -i` command language; Credential Manager
/// stores bytes.
fn encode_stored(credential: &StoredCredential) -> Vec<u8> {
    json!({
        "refresh_token": credential.refresh_token,
        "client_id": credential.client.id,
        "client_secret": credential.client.secret,
    })
    .to_string()
    .into_bytes()
}

fn non_empty_str<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn decode_stored(blob: &[u8]) -> Option<StoredCredential> {
    let value: Value = serde_json::from_slice(blob).ok()?;
    Some(StoredCredential {
        refresh_token: non_empty_str(&value, "refresh_token")?.to_string(),
        client: OAuthClient {
            id: non_empty_str(&value, "client_id")?.to_string(),
            secret: non_empty_str(&value, "client_secret")?.to_string(),
        },
    })
}

/// The claims of a JWT, decoded without verification. Callers use them only
/// as a label, a client selector, or a value compared with another JWT's.
fn jwt_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?.trim_end_matches('=');
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

struct AgyLogin {
    refresh_token: String,
    /// The stored `id_token`'s identity; `None` for agy 1.4.x, whose login
    /// names its account only by `id_token_email`.
    stored_id: Option<StoredId>,
    email: Option<String>,
}

struct StoredId {
    sub: String,
    aud: String,
}

/// agy's Windows credential blob: raw UTF-8 JSON, no prefix and no base64
/// (measured on a real device by a structure-only probe). Either
/// `{token:{refresh_token,…}, id_token, …}` (older agy), or
/// `{token:{refresh_token,…}, id_token_email, auth_method}` with no
/// `id_token` key (agy 1.4.x, measured on 1.4.8). Only an ABSENT `id_token`
/// takes the second format; a present but malformed one is
/// `AgyLoginMissingIdentity`. macOS's `go-keyring-base64:` form is not
/// accepted here.
fn parse_agy_login(blob: &[u8]) -> Result<AgyLogin, CaptureError> {
    let login: Value =
        serde_json::from_slice(blob).map_err(|_| CaptureError::AgyLoginUnreadable)?;
    let refresh_token = login
        .get("token")
        .and_then(|token| non_empty_str(token, "refresh_token"))
        .ok_or(CaptureError::AgyLoginUnreadable)?
        .to_string();
    if login.get("id_token").is_none() {
        let email =
            non_empty_str(&login, "id_token_email").ok_or(CaptureError::AgyLoginMissingIdentity)?;
        return Ok(AgyLogin {
            refresh_token,
            stored_id: None,
            email: Some(email.to_string()),
        });
    }
    let claims = non_empty_str(&login, "id_token")
        .and_then(jwt_claims)
        .ok_or(CaptureError::AgyLoginMissingIdentity)?;
    let sub = non_empty_str(&claims, "sub").ok_or(CaptureError::AgyLoginMissingIdentity)?;
    let aud = non_empty_str(&claims, "aud").ok_or(CaptureError::AgyLoginMissingIdentity)?;
    Ok(AgyLogin {
        refresh_token,
        stored_id: Some(StoredId {
            sub: sub.to_string(),
            aud: aud.to_string(),
        }),
        email: non_empty_str(&claims, "email").map(str::to_string),
    })
}

/// Every client with id `client_id` found in the artifacts, one per secret of
/// each artifact that contains that id. The id is the token's own `aud`, not
/// `preferred_client`'s positional pick: macOS measured agy's issuing client
/// differing from that pick, and a refresh token only refreshes with the
/// client that issued it.
fn clients_for_aud<I>(client_id: &str, artifacts: I) -> Vec<OAuthClient>
where
    I: IntoIterator<Item = Vec<u8>>,
{
    let mut clients: Vec<OAuthClient> = Vec::new();
    for data in artifacts {
        // An artifact without the id is skipped before its secrets are scanned.
        if !scan_client_ids(&data).iter().any(|id| id == client_id) {
            continue;
        }
        for secret in scan_client_secrets(&data) {
            let client = OAuthClient {
                id: client_id.to_string(),
                secret,
            };
            if !clients.contains(&client) {
                clients.push(client);
            }
        }
    }
    clients
}

/// Every (id, secret) pair found inside the same artifact, in scan order,
/// without duplicates: the candidates when the issuing client is unknown
/// (agy 1.4.x stores no `id_token`, so no `aud`). macOS F3 (agy 1.4.12)
/// measured nine, and the issuing one was the fifth.
fn artifact_clients<I>(artifacts: I) -> Vec<OAuthClient>
where
    I: IntoIterator<Item = Vec<u8>>,
{
    let mut clients: Vec<OAuthClient> = Vec::new();
    for data in artifacts {
        let secrets = scan_client_secrets(&data);
        for id in scan_client_ids(&data) {
            for secret in &secrets {
                let client = OAuthClient {
                    id: id.clone(),
                    secret: secret.clone(),
                };
                if !clients.contains(&client) {
                    clients.push(client);
                }
            }
        }
    }
    clients
}

/// Every file a captured account's client may be scanned from: `agy.exe`
/// first, then the IDE's binaries in their usual order, found by path lookup
/// only (never started). agy.exe is first by choice, so agy 1.4.x's
/// candidate search (no `aud`, `artifact_clients` in this order) tries its
/// clients first. The effect is unmeasured on Windows (no refresh probe), and
/// macOS F3 found the issuing pair in the IDE's `language_server` (the 5th of
/// 9 candidates), so this order may not reduce wrong-client requests.
#[cfg(any(windows, test))]
fn windows_captured_artifact_candidates(
    local_app_data: Option<&std::ffi::OsStr>,
    program_files: Option<&std::ffi::OsStr>,
    path: Option<&std::ffi::OsStr>,
    is_file: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = agy_executable_from(local_app_data, path, is_file)
        .into_iter()
        .collect();
    paths.extend(windows_client_artifact_candidates(local_app_data, program_files));
    paths
}

#[cfg(windows)]
fn captured_artifact_candidates() -> Vec<PathBuf> {
    windows_captured_artifact_candidates(
        std::env::var_os("LOCALAPPDATA").as_deref(),
        std::env::var_os("ProgramFiles").as_deref(),
        std::env::var_os("PATH").as_deref(),
        Path::is_file,
    )
}

#[cfg(not(windows))]
fn captured_artifact_candidates() -> Vec<PathBuf> {
    client_artifact_candidates()
}

// ── token endpoint ──

enum TokenRejection {
    /// `invalid_client` / `unauthorized_client`: this secret is not the
    /// issuing client's; capture tries the next candidate.
    WrongClient,
    /// `invalid_grant`. With a known client the token itself was refused;
    /// with an unknown one it may only mean another client (RFC 6749 5.2).
    InvalidGrant,
    /// A JSON object with any other OAuth `error` code (e.g. `deleted_client`,
    /// `invalid_request`).
    OtherOAuthError,
    /// A 2xx JSON object without an `access_token`.
    NoAccessToken,
    /// Not an OAuth answer: a body that is not a JSON object (a proxy or
    /// captive-portal page), or a non-2xx object without an `error` code.
    NotOAuth,
}

/// Only the OAuth `error` code is read from a rejection; `error_description`
/// is never looked at, so it cannot reach a card or the FFI.
fn token_response(status: u16, body: &str) -> Result<Value, TokenRejection> {
    let Some(json) = serde_json::from_str::<Value>(body)
        .ok()
        .filter(Value::is_object)
    else {
        return Err(TokenRejection::NotOAuth);
    };
    if (200..=299).contains(&status) {
        return if non_empty_str(&json, "access_token").is_some() {
            Ok(json)
        } else {
            Err(TokenRejection::NoAccessToken)
        };
    }
    match non_empty_str(&json, "error") {
        Some("invalid_client" | "unauthorized_client") => Err(TokenRejection::WrongClient),
        Some("invalid_grant") => Err(TokenRejection::InvalidGrant),
        Some(_) => Err(TokenRejection::OtherOAuthError),
        None => Err(TokenRejection::NotOAuth),
    }
}

// ── I/O seam ──

/// Everything the captured path does outside this process. Production is
/// `SystemCapturedIo`; tests substitute every method, so no test touches
/// Credential Manager, scans an installed binary, or reaches the network.
/// There is no process method: nothing on this path can start one.
pub(crate) trait CapturedIo {
    fn credential(&self, call: CredCall) -> CredOutcome;
    /// agy's credential `LastWritten` (FILETIME), `Ok(None)` when absent.
    fn agy_last_written(&self) -> Result<Option<u64>, CredentialUnreadable>;
    /// The bytes of each Antigravity IDE / agy artifact that may embed a
    /// client. Called when the user presses Capture, or by an automatic
    /// capture after a login change.
    async fn client_artifacts(&self) -> Vec<Vec<u8>>;
    /// POST a refresh-token grant; `Ok((status, body))` for any HTTP answer
    /// except 429 / 5xx, which are transient failures like every other
    /// transport failure.
    async fn token_post(
        &self,
        client: &OAuthClient,
        refresh_token: &str,
        binding: Option<ProviderCacheBinding>,
    ) -> Result<(u16, String), ProviderFetchFailure>;
    fn scopes(
        &self,
        key: &str,
    ) -> (
        Result<AccountScope, AccountScopeError>,
        Result<HistoryScope, AccountScopeError>,
    );
    /// The captured-account registry right now (`captured_accounts()`).
    fn registered_accounts(&self) -> Vec<CapturedAccount>;
    /// Whether `key` is in the registry right now. The token write-back asks
    /// before and after it writes (security review S10): Remove takes the key
    /// out of the registry before it deletes the credential.
    fn is_registered(&self, key: &str) -> bool;
    async fn quota(
        &self,
        access_token: String,
        account_scope: AccountScope,
        history_scope: Result<HistoryScope, AccountScopeError>,
        now: DateTime<Utc>,
    ) -> Result<Fetched, ProviderFetchFailure>;
}

/// A captured account's scopes: `OpaqueId` = its key, under the provider
/// "antigravity". The key differs per `sub`, and the primary's account scope
/// is credential-derived and its history scope the per-installation constant,
/// so neither can coincide with a captured account's.
fn captured_scopes<Auth, History>(
    key: &str,
    resolve_authoritative: Auth,
    resolve_history: History,
) -> (
    Result<AccountScope, AccountScopeError>,
    Result<HistoryScope, AccountScopeError>,
)
where
    Auth: FnOnce(&str, AuthoritativeIdKind, &str) -> Result<AccountScope, AccountScopeError>,
    History: FnOnce(
        &str,
        Option<(AuthoritativeIdKind, &str)>,
    ) -> Result<HistoryScope, AccountScopeError>,
{
    (
        resolve_authoritative("antigravity", AuthoritativeIdKind::OpaqueId, key),
        resolve_history("antigravity", Some((AuthoritativeIdKind::OpaqueId, key))),
    )
}

#[derive(Debug)]
enum QuotaSummaryOutcome {
    Success(Vec<UsageWindow>),
    /// Legitimate reason to fall back to the per-model catalog
    /// (`fetchAvailableModels` / `retrieveUserQuota`), carrying a secret-free
    /// diagnostic so the host log records why the summary was skipped.
    Fallback(SafeQuotaSummaryFallback),
    /// Transient transport/server error or 401 auth failure: must NOT silently
    /// downgrade a summary card into per-model catalog rows.
    Failed(ProviderFetchFailure),
}

/// `retrieveUserQuotaSummary`: the allowance groups agy's `/usage` prints,
/// e.g. "Gemini Models" and "Claude and GPT models", each with a weekly and a
/// five-hour bucket. Shape measured on macOS on 2026-10-02:
/// `groups[].{displayName, buckets[].{bucketId, displayName,
/// remainingFraction, resetTime, window}}`. Labels and card ids follow the
/// Windows agy route (`parse_agy_usage`), so a captured card reads like the
/// primary's. Transient failures and 401 auth errors propagate as `Failed` so
/// one blip never silently downgrades the card to per-model rows; 403 /
/// non-401 rejections and empty/unusable payloads return `Fallback` with a
/// secret-free diagnostic. Read from the daily host only (`code_assist_url`);
/// there is no stable-host retry, which per codexbar 1c14f5abd would serve
/// stale Gemini values (not measured here).
async fn fetch_quota_summary(
    context: &RemoteContext,
    now: DateTime<Utc>,
) -> QuotaSummaryOutcome {
    fetch_quota_summary_with(context, now, |request| {
        code_assist_execute(
            &context.client,
            request,
            QUOTA_SUMMARY_METHOD,
            context.cache_binding.clone(),
            true,
        )
    })
    .await
}

/// `execute` is a test seam for sending the request this function built; it
/// cannot change the request.
async fn fetch_quota_summary_with<Execute, ExecuteFuture>(
    context: &RemoteContext,
    now: DateTime<Utc>,
    execute: Execute,
) -> QuotaSummaryOutcome
where
    Execute: FnOnce(reqwest::Request) -> ExecuteFuture,
    ExecuteFuture: std::future::Future<Output = Result<String, CodeAssistPostFailure>>,
{
    let has_project = context.project.is_some();
    let body = match context.project.as_deref() {
        Some(project) => json!({ "project": project }),
        None => json!({}),
    };
    let request = match code_assist_request(
        &context.client,
        QUOTA_SUMMARY_METHOD,
        &context.access_token,
        &body,
    )
    .timeout(QUOTA_SUMMARY_TIMEOUT)
    .build()
    {
        Ok(request) => request,
        Err(_) => {
            return QuotaSummaryOutcome::Fallback(SafeQuotaSummaryFallback {
                reason: QuotaSummaryFallbackReason::BuildFailed,
                status: None,
                has_project,
            });
        }
    };
    let response = match execute(request).await {
        Ok(response) => response,
        Err(CodeAssistPostFailure::Forbidden) => {
            return QuotaSummaryOutcome::Fallback(SafeQuotaSummaryFallback {
                reason: QuotaSummaryFallbackReason::Forbidden,
                status: Some(403),
                has_project,
            });
        }
        Err(CodeAssistPostFailure::RejectedStatus { status, .. }) => {
            return QuotaSummaryOutcome::Fallback(SafeQuotaSummaryFallback {
                reason: QuotaSummaryFallbackReason::RejectedStatus,
                status: Some(status),
                has_project,
            });
        }
        Err(CodeAssistPostFailure::Failure(failure)) => {
            return QuotaSummaryOutcome::Failed(failure);
        }
    };
    classify_quota_summary(&response, now, has_project)
}

fn classify_quota_summary(
    body: &str,
    now: DateTime<Utc>,
    has_project: bool,
) -> QuotaSummaryOutcome {
    let Ok(response) = serde_json::from_str::<Value>(body) else {
        return QuotaSummaryOutcome::Fallback(SafeQuotaSummaryFallback {
            reason: QuotaSummaryFallbackReason::InvalidJson,
            status: None,
            has_project,
        });
    };
    if response
        .get("code")
        .is_some_and(|code| !code.is_null() && !quota_summary_code_is_ok(code))
    {
        return QuotaSummaryOutcome::Fallback(SafeQuotaSummaryFallback {
            reason: QuotaSummaryFallbackReason::NonOkCode,
            status: None,
            has_project,
        });
    }
    let windows = windows_from_quota_summary_value(&response, now);
    if windows.is_empty() {
        QuotaSummaryOutcome::Fallback(SafeQuotaSummaryFallback {
            reason: QuotaSummaryFallbackReason::EmptyGroups,
            status: None,
            has_project,
        })
    } else {
        QuotaSummaryOutcome::Success(windows)
    }
}

#[cfg(test)]
pub(crate) fn windows_from_quota_summary_for_test(
    body: &str,
    now: DateTime<Utc>,
) -> Vec<UsageWindow> {
    windows_from_quota_summary(body, now)
}

/// A bucket id becomes part of a card id (`agy.<id>.v1`) and a durable
/// history key, so only a short plain token is accepted.
fn valid_quota_bucket_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// codexbar `CodeValue.isOK`: `0`, `"0"`, `"ok"`, `"success"`.
fn quota_summary_code_is_ok(code: &Value) -> bool {
    match code {
        Value::Number(number) => number.as_i64() == Some(0),
        Value::String(text) => {
            text == "0" || text.eq_ignore_ascii_case("ok") || text.eq_ignore_ascii_case("success")
        }
        _ => false,
    }
}

/// The Code Assist answer, and the local server's (`local_quota_result`).
/// Envelopes follow codexbar's
/// `AntigravityQuotaSummaryResponse` (897bff317): groups under `response`,
/// `summary` or the root, in that order; a non-OK `code` is an error answer.
fn windows_from_quota_summary(body: &str, now: DateTime<Utc>) -> Vec<UsageWindow> {
    let Ok(response) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    if response
        .get("code")
        .is_some_and(|code| !code.is_null() && !quota_summary_code_is_ok(code))
    {
        return Vec::new();
    }
    windows_from_quota_summary_value(&response, now)
}

fn windows_from_quota_summary_value(response: &Value, now: DateTime<Utc>) -> Vec<UsageWindow> {
    let Some(container) = ["/response", "/summary", ""].iter().find_map(|pointer| {
        response
            .pointer(pointer)
            .filter(|value| value.get("groups").is_some_and(Value::is_array))
    }) else {
        return Vec::new();
    };
    quota_summary_windows(container, now)
}

/// The buckets of `response.groups`. Aliases follow codexbar:
/// `bucketId|id`, `displayName|name`, and the fraction as `remainingFraction`,
/// `remaining.remainingFraction` or `remaining: {case: "remainingFraction",
/// value}`. Unlike codexbar, a `disabled` bucket is skipped: it reports no
/// allowance Google measures, and drawing it would fabricate a value.
fn quota_summary_windows(response: &Value, now: DateTime<Utc>) -> Vec<UsageWindow> {
    fn either<'a>(value: &'a Value, first: &str, second: &str) -> Option<&'a str> {
        non_empty_str(value, first).or_else(|| non_empty_str(value, second))
    }
    let mut windows = Vec::new();
    for group in response
        .get("groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let group_name = either(group, "displayName", "name").unwrap_or("Antigravity");
        for bucket in group
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = either(bucket, "bucketId", "id").filter(|id| valid_quota_bucket_id(id))
            else {
                continue;
            };
            if bucket.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let window = bucket.get("window").and_then(Value::as_str);
            let remaining = bucket.get("remaining");
            let Some(fraction) = bucket
                .get("remainingFraction")
                .and_then(Value::as_f64)
                .or_else(|| remaining?.get("remainingFraction")?.as_f64())
                .or_else(|| {
                    let remaining = remaining?;
                    (remaining.get("case")?.as_str()? == "remainingFraction")
                        .then(|| remaining.get("value")?.as_f64())?
                })
            else {
                continue;
            };
            let reset = bucket
                .get("resetTime")
                .and_then(Value::as_str)
                .and_then(parse_datetime);
            let label = format!(
                "{group_name} · {}",
                either(bucket, "displayName", "name").unwrap_or("Limit")
            );
            let card_id = format!("agy.{id}.v1");
            if let Some(window) = agy_bucket_window(label, fraction, reset, now, card_id, window) {
                windows.push(window);
            }
        }
    }
    windows
}

/// Every Google request Antigravity makes off the local IDE goes through this
/// client: the captured account's token and Code Assist requests
/// (`SystemCapturedIo`), and the primary's Code Assist requests
/// (`load_remote_context`) and token refresh (`post_token_refresh`), on both
/// Code Assist hosts. No redirects: the default policy would resend a POST
/// body carrying the refresh token or the bearer to wherever a 307/308
/// points, so a 3xx ends as a terminal non-2xx. `unavailable` is the caller's
/// failure text.
fn antigravity_http_client(
    unavailable: &'static str,
) -> Result<reqwest::Client, ProviderFetchFailure> {
    provider_http_client_builder()
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ProviderFetchFailure::terminal(unavailable))
}

/// The Credential Manager calls. Kept this thin on purpose: every input
/// (target, type, persist, blob) comes from the pure builders above, which the
/// tests assert on.
#[cfg(windows)]
mod credential_manager {
    use super::{CredCall, CredOutcome, SecretBytes};
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn not_found_or_failed() -> CredOutcome {
        // SAFETY: reads the calling thread's last-error value only.
        if unsafe { GetLastError() } == ERROR_NOT_FOUND {
            CredOutcome::NotFound
        } else {
            CredOutcome::Failed
        }
    }

    pub(super) fn call(call: CredCall) -> CredOutcome {
        match call {
            CredCall::Read { target, cred_type } => read(&target, cred_type),
            CredCall::Write {
                target,
                cred_type,
                persist,
                blob,
            } => {
                let blob = SecretBytes(blob);
                write(&target, cred_type, persist, &blob)
            }
            CredCall::Delete { target, cred_type } => {
                let target = wide(&target);
                // SAFETY: `target` is NUL-terminated and outlives the call.
                if unsafe { CredDeleteW(target.as_ptr(), cred_type, 0) } != 0 {
                    CredOutcome::Ok(SecretBytes(Vec::new()))
                } else {
                    not_found_or_failed()
                }
            }
        }
    }

    /// Existence probe (S17): `CredReadW` has no metadata-only mode, so the
    /// OS allocation holds the blob; it is zeroed in place, never copied, and
    /// only `Persist` is looked at before `CredFree`.
    pub(super) fn presence(target: &str) -> super::ItemPresence {
        use super::ItemPresence;
        let target = wide(target);
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: as `read`: `target` is NUL-terminated and outlives the call;
        // on success the one allocation is only touched here and freed once.
        unsafe {
            if CredReadW(target.as_ptr(), super::CRED_TYPE_GENERIC, 0, &mut credential) == 0 {
                return if GetLastError() == ERROR_NOT_FOUND {
                    ItemPresence::Absent
                } else {
                    ItemPresence::Failed
                };
            }
            if credential.is_null() {
                return ItemPresence::Failed;
            }
            let size = (*credential).CredentialBlobSize as usize;
            let blob = (*credential).CredentialBlob;
            if !blob.is_null() {
                for offset in 0..size {
                    std::ptr::write_volatile(blob.add(offset), 0);
                }
            }
            let persist = (*credential).Persist;
            CredFree(credential.cast::<core::ffi::c_void>());
            if persist == super::CRED_PERSIST_LOCAL_MACHINE {
                ItemPresence::Present
            } else {
                ItemPresence::Absent
            }
        }
    }

    /// Copies the blob out, then zeroes the OS allocation before `CredFree`.
    /// No pointer into the `CREDENTIALW` leaves this function.
    fn read(target: &str, cred_type: u32) -> CredOutcome {
        let target = wide(target);
        let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is NUL-terminated and outlives the call. On success
        // CredReadW hands back one allocation that is only read here, its blob
        // spans `CredentialBlobSize` bytes, and it is freed exactly once.
        unsafe {
            if CredReadW(target.as_ptr(), cred_type, 0, &mut credential) == 0 {
                return not_found_or_failed();
            }
            if credential.is_null() {
                return CredOutcome::Failed;
            }
            let size = (*credential).CredentialBlobSize as usize;
            let blob = (*credential).CredentialBlob;
            let copy = if blob.is_null() || size == 0 {
                SecretBytes(Vec::new())
            } else {
                let copy = SecretBytes(std::slice::from_raw_parts(blob, size).to_vec());
                for offset in 0..size {
                    std::ptr::write_volatile(blob.add(offset), 0);
                }
                copy
            };
            CredFree(credential.cast::<core::ffi::c_void>());
            CredOutcome::Ok(copy)
        }
    }

    fn write(target: &str, cred_type: u32, persist: u32, blob: &[u8]) -> CredOutcome {
        let Ok(size) = u32::try_from(blob.len()) else {
            return CredOutcome::Failed;
        };
        let mut target = wide(target);
        let credential = CREDENTIALW {
            Type: cred_type,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: size,
            // CredWriteW only reads the blob; the `*mut` is the struct's type.
            CredentialBlob: blob.as_ptr().cast_mut(),
            Persist: persist,
            ..Default::default()
        };
        // SAFETY: every pointer in `credential` is valid for the call: `target`
        // is NUL-terminated and `blob` spans `size` bytes, both outliving it.
        if unsafe { CredWriteW(&credential, 0) } != 0 {
            CredOutcome::Ok(SecretBytes(Vec::new()))
        } else {
            CredOutcome::Failed
        }
    }
}

/// The fake `CapturedIo` backend never runs `credential_manager`, so a wrong
/// struct field, flag or blob length there would pass every other test. This
/// one writes, reads and deletes a real Credential Manager entry through the
/// production builder and dispatcher. Ignored because it mutates the running
/// user's Credential Manager; run it on a Windows host with
/// `cargo test -p tb_core_ffi -- --ignored credential_manager_round_trip`.
#[cfg(all(windows, test))]
mod credential_manager_tests {
    use super::{
        credential_manager, write_item_call, CredCall, CredOutcome, CAPTURED_TARGET_PREFIX,
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        self as wincred, CredDeleteW, CredEnumerateW, CredFree, CredReadW, CREDENTIALW,
    };

    /// Differs from `CAPTURED_TARGET_PREFIX` by `-test` before the colon, so
    /// the test can never name a real captured account.
    const TEST_PREFIX: &str = "com.nyanako.tokenbar.antigravity-account-test:";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 64 lowercase hex, unique per run. No RNG crate is a direct dependency,
    /// so it is SHA-256 of the process id and the current time.
    fn random_hex() -> String {
        use sha2::{Digest, Sha256};
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut hasher = Sha256::new();
        hasher.update(std::process::id().to_le_bytes());
        hasher.update(nanos.to_le_bytes());
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// Removes the test entry even when an assertion panics.
    struct DeleteOnDrop(Vec<u16>);

    impl Drop for DeleteOnDrop {
        fn drop(&mut self) {
            // SAFETY: the target is NUL-terminated and outlives the call. The
            // result is ignored: the test may already have deleted it.
            unsafe { CredDeleteW(self.0.as_ptr(), wincred::CRED_TYPE_GENERIC, 0) };
        }
    }

    #[test]
    #[ignore = "writes to the real Credential Manager; run on Windows with --ignored"]
    fn credential_manager_round_trip() {
        let key = random_hex();
        let target = format!("{TEST_PREFIX}{key}");
        assert!(!target.starts_with("gemini:"));
        assert!(!target.starts_with(CAPTURED_TARGET_PREFIX));
        assert!(!target.starts_with("com.nyanako.tokenbar.antigravity-account:"));
        let _guard = DeleteOnDrop(wide(&target));

        // Fake, clearly non-secret data the size of a real agy item.
        const BLOB_LEN: usize = 1434;
        let mut text = String::from(r#"{"tokenbar_test":"not a secret","pad":""#);
        text.push_str(&"x".repeat(BLOB_LEN - text.len() - 2));
        text.push_str(r#""}"#);
        let blob = text.into_bytes();
        assert_eq!(blob.len(), BLOB_LEN);

        // Type and persist come from the production builder; only the target
        // is swapped for the test one.
        let Some(CredCall::Write {
            cred_type,
            persist,
            blob: built_blob,
            ..
        }) = write_item_call(&key, blob.clone())
        else {
            panic!("write_item_call refused a valid key and blob");
        };
        let write = CredCall::Write {
            target: target.clone(),
            cred_type,
            persist,
            blob: built_blob,
        };
        if !matches!(credential_manager::call(write), CredOutcome::Ok(_)) {
            // SAFETY: reads the calling thread's last-error value only; nothing
            // since CredWriteW has made a Win32 call that sets it.
            let error = unsafe { GetLastError() };
            panic!("write failed: Win32 error {error}");
        }

        match credential_manager::call(CredCall::Read {
            target: target.clone(),
            cred_type,
        }) {
            CredOutcome::Ok(read) => assert!(*read == *blob, "read-back blob differs"),
            CredOutcome::NotFound => panic!("read after write: not found"),
            CredOutcome::Failed => panic!("read after write: failed"),
        }

        // What Windows actually stored, read independently of production.
        let wide_target = wide(&target);
        // SAFETY: `wide_target` is NUL-terminated and outlives the call; the
        // allocation is read only here and freed exactly once.
        let (stored_type, stored_persist, stored_size) = unsafe {
            let mut credential: *mut CREDENTIALW = std::ptr::null_mut();
            let ok = CredReadW(
                wide_target.as_ptr(),
                wincred::CRED_TYPE_GENERIC,
                0,
                &mut credential,
            );
            assert!(ok != 0 && !credential.is_null(), "raw CredReadW failed");
            let fields = (
                (*credential).Type,
                (*credential).Persist,
                (*credential).CredentialBlobSize,
            );
            CredFree(credential.cast::<core::ffi::c_void>());
            fields
        };
        assert_eq!(stored_type, wincred::CRED_TYPE_GENERIC);
        assert_eq!(stored_type, CRED_TYPE_GENERIC);
        assert_eq!(stored_persist, wincred::CRED_PERSIST_LOCAL_MACHINE);
        assert_eq!(stored_persist, CRED_PERSIST_LOCAL_MACHINE);
        assert_eq!(stored_size as usize, blob.len());

        assert!(
            matches!(
                credential_manager::call(CredCall::Delete {
                    target: target.clone(),
                    cred_type,
                }),
                CredOutcome::Ok(_)
            ),
            "delete failed"
        );
        assert!(
            matches!(
                credential_manager::call(CredCall::Read {
                    target: target.clone(),
                    cred_type,
                }),
                CredOutcome::NotFound
            ),
            "read after delete must be NotFound"
        );

        // No test entry left behind, from this run or an earlier one. The
        // filter is required: never enumerate the user's whole vault.
        let filter = wide(&format!("{TEST_PREFIX}*"));
        let mut count: u32 = 0;
        let mut credentials: *mut *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `filter` is NUL-terminated and outlives the call. On success
        // the array is one allocation, freed once and never dereferenced.
        let ok = unsafe { CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut credentials) };
        // SAFETY: reads the calling thread's last-error value only, right
        // after the call that set it.
        let error = unsafe { GetLastError() };
        if ok != 0 {
            unsafe { CredFree(credentials.cast::<core::ffi::c_void>()) };
            panic!("{count} test credential(s) left behind");
        }
        assert_eq!(error, ERROR_NOT_FOUND, "filtered CredEnumerateW failed");
    }
}

/// One Credential Manager call for another Syrtis-owned credential
/// (`agent_factory`), which builds its own `CredCall`s for its one target.
#[cfg(windows)]
pub(crate) fn system_credential(call: CredCall) -> CredOutcome {
    credential_manager::call(call)
}

pub(crate) struct SystemCapturedIo;

impl CapturedIo for SystemCapturedIo {
    #[cfg(windows)]
    fn credential(&self, call: CredCall) -> CredOutcome {
        credential_manager::call(call)
    }

    /// This repository ships Windows only; its non-Windows build exists to run
    /// the tests, which never use this backend.
    #[cfg(not(windows))]
    fn credential(&self, _call: CredCall) -> CredOutcome {
        CredOutcome::Failed
    }

    #[cfg(windows)]
    fn agy_last_written(&self) -> Result<Option<u64>, CredentialUnreadable> {
        read_agy_credential_last_written()
    }

    #[cfg(not(windows))]
    fn agy_last_written(&self) -> Result<Option<u64>, CredentialUnreadable> {
        Err(CredentialUnreadable)
    }

    /// Off the async poll: the IDE's `language_server.exe` is ~130 MB.
    async fn client_artifacts(&self) -> Vec<Vec<u8>> {
        tokio::task::spawn_blocking(|| {
            captured_artifact_candidates()
                .into_iter()
                .filter_map(|path| std::fs::read(path).ok())
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    async fn token_post(
        &self,
        client: &OAuthClient,
        refresh_token: &str,
        binding: Option<ProviderCacheBinding>,
    ) -> Result<(u16, String), ProviderFetchFailure> {
        let http = antigravity_http_client(CAPTURED_CLIENT_UNAVAILABLE)?;
        let form = format!(
            "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
            percent_encode(&client.id),
            percent_encode(&client.secret),
            percent_encode(refresh_token),
        );
        let response = http
            .post(google_url(GOOGLE_TOKEN_URL))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form)
            .send()
            .await
            .map_err(|error| {
                ProviderFetchFailure::from_send_error(
                    CAPTURED_REFRESH_RETRY,
                    binding.clone(),
                    &error,
                )
            })?;
        let status = response.status().as_u16();
        if status == 429 {
            return Err(ProviderFetchFailure::transient(
                CAPTURED_REFRESH_RETRY,
                binding,
                SafeTransportDiagnostic::rate_limited(status),
            ));
        }
        if (500..=599).contains(&status) {
            return Err(ProviderFetchFailure::transient(
                CAPTURED_REFRESH_RETRY,
                binding,
                SafeTransportDiagnostic::server_error(status),
            ));
        }
        let body = response.text().await.map_err(|error| {
            ProviderFetchFailure::transient(
                CAPTURED_REFRESH_RETRY,
                binding,
                SafeTransportDiagnostic::from_facts(TransportErrorFacts::from_reqwest(
                    &error,
                    TransportPhase::ResponseBody,
                )),
            )
        })?;
        Ok((status, body))
    }

    fn scopes(
        &self,
        key: &str,
    ) -> (
        Result<AccountScope, AccountScopeError>,
        Result<HistoryScope, AccountScopeError>,
    ) {
        captured_scopes(
            key,
            agent_account_scope::resolve_authoritative,
            agent_account_scope::resolve_history_scope,
        )
    }

    fn registered_accounts(&self) -> Vec<CapturedAccount> {
        captured_accounts()
    }

    fn is_registered(&self, key: &str) -> bool {
        captured_accounts().iter().any(|account| account.key == key)
    }

    /// loadCodeAssist, then retrieveUserQuotaSummary, then fetchAvailableModels
    /// with retrieveUserQuota as the fallback, with the same precedence as the
    /// primary remote route (`fetch_with` with no local route).
    async fn quota(
        &self,
        access_token: String,
        account_scope: AccountScope,
        history_scope: Result<HistoryScope, AccountScopeError>,
        now: DateTime<Utc>,
    ) -> Result<Fetched, ProviderFetchFailure> {
        let cache_binding = ProviderCacheBinding::primary(account_scope.clone());
        let client = antigravity_http_client(CAPTURED_CLIENT_UNAVAILABLE)?;
        let code_assist_body = code_assist_post(
            &client,
            "loadCodeAssist",
            &json!({
                "metadata": { "ideType": "ANTIGRAVITY", "platform": "PLATFORM_UNSPECIFIED", "pluginType": "GEMINI" }
            }),
            &access_token,
            Some(cache_binding.clone()),
            false,
        )
        .await
        .map_err(|failure| {
            failure.into_provider_failure("Antigravity loadCodeAssist permission was denied.")
        })?;
        let code_assist: Value = serde_json::from_str(&code_assist_body).map_err(|_| {
            ProviderFetchFailure::terminal(
                "Antigravity loadCodeAssist response could not be decoded.",
            )
        })?;
        let context = RemoteContext {
            client,
            access_token,
            project: project_id(&code_assist),
            plan: resolve_remote_plan(&code_assist),
            account_scope,
            cache_binding: Some(cache_binding),
            summary_fallback: None,
        };
        fetch_captured_remote_quota(context, history_scope, now).await
    }
}

async fn fetch_captured_remote_quota(
    mut context: RemoteContext,
    history_scope: Result<HistoryScope, AccountScopeError>,
    now: DateTime<Utc>,
) -> Result<Fetched, ProviderFetchFailure> {
    // The same grouped allowances agy's `/usage` prints (and the primary
    // card shows on the agy route); the per-model catalog is the fallback
    // only for non-transient / non-401 declines, carrying a secret-free
    // diagnostic explaining why summary was skipped.
    match fetch_quota_summary(&context, now).await {
        QuotaSummaryOutcome::Success(windows) => {
            return context.finish_with_history(windows, history_scope);
        }
        QuotaSummaryOutcome::Failed(failure) => return Err(failure),
        QuotaSummaryOutcome::Fallback(fallback) => {
            context.summary_fallback = Some(fallback);
        }
    }
    let secondary_history = history_scope.clone();
    fetch_with(
        || async { LocalAttempt::RouteMiss },
        || async move {
            match fetch_available_models(&context, now).await {
                PrimaryQuotaAttempt::Success(windows) => {
                    finished(context.finish_with_history(windows, history_scope))
                }
                PrimaryQuotaAttempt::Forbidden => PrimaryAttempt::Forbidden(context),
                PrimaryQuotaAttempt::SchemaContradiction(failure) => {
                    PrimaryAttempt::SchemaContradiction { context, failure }
                }
                PrimaryQuotaAttempt::Transient => PrimaryAttempt::Transient(context),
                PrimaryQuotaAttempt::Terminal(failure) => PrimaryAttempt::FinalFailure(failure),
            }
        },
        |context: RemoteContext| async move {
            let windows = fetch_user_quota(&context, now).await?;
            context.finish_with_history(windows, secondary_history)
        },
    )
    .await
}

// ── access tokens ──

pub(crate) struct CachedToken {
    access_token: String,
    expires_at: DateTime<Utc>,
}

/// An access token and the generation of the credential it came from.
struct CapturedAccessToken {
    access_token: String,
    generation: u64,
}

#[derive(Default)]
pub(crate) struct CapturedTokenCacheState {
    tokens: HashMap<String, CachedToken>,
    /// Moves whenever a key's credential is replaced by a capture or removed,
    /// so a refresh that read the previous credential can neither cache its
    /// access token nor write its rotated refresh token back.
    generations: HashMap<String, u64>,
}

impl CapturedTokenCacheState {
    fn generation(&self, key: &str) -> u64 {
        self.generations.get(key).copied().unwrap_or(0)
    }

    /// The cached token while it has more than the margin left.
    fn fresh_token(&self, key: &str, now: DateTime<Utc>) -> Option<CapturedAccessToken> {
        let cached = self.tokens.get(key).filter(|cached| {
            cached.expires_at - chrono::Duration::seconds(CAPTURED_TOKEN_MARGIN_SECS) > now
        })?;
        Some(CapturedAccessToken {
            access_token: cached.access_token.clone(),
            generation: self.generation(key),
        })
    }

    fn invalidate(&mut self, key: &str) {
        self.tokens.remove(key);
        *self.generations.entry(key.to_string()).or_insert(0) += 1;
    }
}

/// Access tokens per key, in memory only. Never persisted. The lock is also
/// held across the Credential Manager calls that go with a generation (the
/// read before a refresh, the write-back, a capture's write, a removal's
/// delete), so none of them can land between another's check and its call.
/// Those calls are synchronous; the lock is never held across an await.
/// (macOS, whose Keychain calls are async, uses one async lock per key.)
pub(crate) type CapturedTokenCache = std::sync::Mutex<CapturedTokenCacheState>;

static CAPTURED_TOKENS: std::sync::LazyLock<CapturedTokenCache> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(CapturedTokenCacheState::default()));

fn lock_tokens(
    cache: &CapturedTokenCache,
) -> std::sync::MutexGuard<'_, CapturedTokenCacheState> {
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A cached access token while it has more than five minutes left; otherwise
/// read the credential and refresh once. The credential is written only when
/// Google returns a refresh token different from the stored one.
///
/// ponytail: no cross-process lock. Two Syrtis processes refreshing one
/// captured account both succeed, because Google issues a new access token
/// without rotating the refresh token (measured on macOS). A lock is added
/// only if rotation is ever observed, which is a stop condition.
async fn captured_access_token<I: CapturedIo>(
    io: &I,
    cache: &CapturedTokenCache,
    key: &str,
    binding: &ProviderCacheBinding,
    now: DateTime<Utc>,
) -> Result<CapturedAccessToken, ProviderFetchFailure> {
    let (generation, stored) = {
        let state = lock_tokens(cache);
        if let Some(cached) = state.fresh_token(key, now) {
            return Ok(cached);
        }
        let call = read_item_call(key)
            .ok_or_else(|| ProviderFetchFailure::terminal(CAPTURED_ITEM_UNREADABLE))?;
        let stored = match io.credential(call) {
            CredOutcome::Ok(blob) => decode_stored(&blob),
            CredOutcome::NotFound => {
                return Err(ProviderFetchFailure::terminal(CAPTURED_ITEM_MISSING))
            }
            CredOutcome::Failed => None,
        }
        .ok_or_else(|| ProviderFetchFailure::terminal(CAPTURED_ITEM_UNREADABLE))?;
        (state.generation(key), stored)
    };

    let (status, body) = io
        .token_post(&stored.client, &stored.refresh_token, Some(binding.clone()))
        .await?;
    let json = token_response(status, &body)
        .map_err(|_| ProviderFetchFailure::terminal(CAPTURED_REFRESH_REJECTED))?;
    let access_token = non_empty_str(&json, "access_token")
        .ok_or_else(|| ProviderFetchFailure::terminal(CAPTURED_REFRESH_REJECTED))?
        .to_string();
    let mut state = lock_tokens(cache);
    // Not when a capture or a Remove replaced the credential while the request
    // was in flight: this answer belongs to the previous one.
    if state.generation(key) == generation {
        if let Some(expires_in) = json.get("expires_in").and_then(Value::as_i64) {
            state.tokens.insert(
                key.to_string(),
                CachedToken {
                    access_token: access_token.clone(),
                    expires_at: now + chrono::Duration::seconds(expires_in),
                },
            );
        }
        let rotated = non_empty_str(&json, "refresh_token")
            .filter(|rotated| *rotated != stored.refresh_token);
        // Only while the account is still registered (S10): Remove drops the
        // key from the registry before it deletes the credential, so a refresh
        // that was in flight during a Remove must not write the item back.
        if let Some(rotated) = rotated.filter(|_| io.is_registered(key)) {
            let updated = StoredCredential {
                refresh_token: rotated.to_string(),
                client: stored.client.clone(),
            };
            // A failed write keeps the token that was just used; the next cold
            // refresh then tries the old refresh token and reports rejection.
            if let Some(call) = write_item_call(key, encode_stored(&updated)) {
                let _ = io.credential(call);
            }
            // Checked again after the write: a Remove whose registry drop
            // landed between the check above and the write must not find the
            // item recreated, so delete it again.
            if !io.is_registered(key) {
                if let Some(call) = delete_item_call(key) {
                    let _ = io.credential(call);
                }
            }
        }
    }
    // A removed account's access token is not kept: Remove cleared the cache
    // before this refresh put it back.
    if !io.is_registered(key) {
        state.invalidate(key);
    }
    Ok(CapturedAccessToken {
        access_token,
        generation,
    })
}

// ── capture, fetch, remove ──

/// Fixed capture/remove outcomes. `code()` is the whole FFI error text, the
/// same vocabulary as macOS (hence `keychain_*` for Credential Manager).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureError {
    AgyNotSignedIn,
    AgyLoginUnreadable,
    AgyLoginMissingIdentity,
    OAuthClientNotFound,
    OAuthClientRejected,
    RefreshRejected,
    RefreshUnreachable,
    AccountMismatch,
    InvalidCredentialFormat,
    KeychainWriteFailed,
    InvalidKey,
    KeychainDeleteFailed,
    /// Automatic capture only: agy's credential read failed other than "not
    /// found".
    Paused,
    /// Automatic capture only: agy has no credential.
    NotSignedIn,
    /// Capture and automatic capture while Tier 3 is off
    /// (`captured_accounts_allowed`); nothing was read.
    Disabled,
}

impl CaptureError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::AgyNotSignedIn => "agy_not_signed_in",
            Self::AgyLoginUnreadable => "agy_login_unreadable",
            Self::AgyLoginMissingIdentity => "agy_login_missing_identity",
            Self::OAuthClientNotFound => "oauth_client_not_found",
            Self::OAuthClientRejected => "oauth_client_rejected",
            Self::RefreshRejected => "refresh_rejected",
            Self::RefreshUnreachable => "refresh_unreachable",
            Self::AccountMismatch => "account_mismatch",
            Self::InvalidCredentialFormat => "invalid_credential_format",
            Self::KeychainWriteFailed => "keychain_write_failed",
            Self::InvalidKey => "invalid_key",
            Self::KeychainDeleteFailed => "keychain_delete_failed",
            Self::Paused => "paused",
            Self::NotSignedIn => "not_signed_in",
            Self::Disabled => "captured_accounts_disabled",
        }
    }
}

/// Copy agy's current login into a Syrtis-owned credential and return its key
/// and label. Nothing is written unless the token refreshed at Google and the
/// response's `id_token` passes `verified_identity`: agy's credential is local
/// and untrusted, so Google's answer is what names the account. The key is
/// `captured_key` of Google's `sub` and the label Google's `email`, else the
/// local email, else the fallback. A response whose `id_token` names another
/// account or client is `AccountMismatch`; one with no usable `id_token`
/// (absent, not a JWT, no `sub`) says nothing about the account, so it is
/// `InvalidCredentialFormat`, and nothing is written either way.
async fn capture_with<I: CapturedIo>(
    io: &I,
    cache: &CapturedTokenCache,
) -> Result<CapturedAccount, CaptureError> {
    let CredOutcome::Ok(agy_blob) = read_agy_blob(io) else {
        return Err(CaptureError::AgyNotSignedIn);
    };
    let login = parse_agy_login(&agy_blob)?;
    drop(agy_blob);

    let (client, json) = refresh_with_issuing_client(io, &login).await?;
    let (claims, sub) = response_claims(&json)?;
    let google_email = verified_identity(&claims, &sub, &login, &client)?;
    let key = captured_key(&sub);
    write_captured(io, cache, &key, &login, client, &json)?;
    Ok(CapturedAccount {
        key,
        label: captured_label(google_email, &login),
    })
}

/// Refresh `login`'s token at Google until a client succeeds.
/// - a stored `id_token` (`aud` known): the secrets found next to the client
///   named by `aud`, in turn; `invalid_client` / `unauthorized_client` goes on
///   to the next secret, any other answer stops with `RefreshRejected`
///   (unchanged); when every secret answers so, the result is
///   `OAuthClientRejected`.
/// - agy 1.4.x (`aud` unknown): every (id, secret) pair in the artifacts, in
///   turn. Only an answer whose body is a JSON object carrying an OAuth
///   `error` code (any code: `invalid_client`, `unauthorized_client`,
///   `invalid_grant`, `deleted_client`, `invalid_request`, ...) goes on to
///   the next candidate. Any other answer stops the search: a 2xx without
///   `access_token` is `InvalidCredentialFormat` (even if it carries an
///   `error` field); a body that is not a JSON
///   object, or a non-2xx object without an `error` code (a proxy or
///   captive-portal page), is `RefreshUnreachable`. Without a success the
///   result is `RefreshRejected` when some candidate said `invalid_grant`,
///   else `OAuthClientRejected`.
///
/// Both stop at the first success and on any transport failure
/// (`RefreshUnreachable`); an HTTP 429 or 5xx answer, even with a JSON OAuth
/// `error` body, is a transport failure (`token_post` errs before reading
/// the body). The client that succeeded is returned, and is the
/// one stored.
async fn refresh_with_issuing_client<I: CapturedIo>(
    io: &I,
    login: &AgyLogin,
) -> Result<(OAuthClient, Value), CaptureError> {
    let artifacts = io.client_artifacts().await;
    let clients = match &login.stored_id {
        Some(stored) => clients_for_aud(&stored.aud, artifacts),
        None => artifact_clients(artifacts),
    };
    if clients.is_empty() {
        return Err(CaptureError::OAuthClientNotFound);
    }
    let mut grant_rejected = false;
    for client in clients {
        let (status, body) = io
            .token_post(&client, &login.refresh_token, None)
            .await
            .map_err(|_| CaptureError::RefreshUnreachable)?;
        match (token_response(status, &body), &login.stored_id) {
            (Ok(json), _) => return Ok((client, json)),
            (Err(TokenRejection::WrongClient), _) => continue,
            (Err(_), Some(_)) => return Err(CaptureError::RefreshRejected),
            (Err(TokenRejection::InvalidGrant), None) => grant_rejected = true,
            (Err(TokenRejection::OtherOAuthError), None) => continue,
            (Err(TokenRejection::NoAccessToken), None) => {
                return Err(CaptureError::InvalidCredentialFormat)
            }
            (Err(TokenRejection::NotOAuth), None) => return Err(CaptureError::RefreshUnreachable),
        }
    }
    Err(if grant_rejected {
        CaptureError::RefreshRejected
    } else {
        CaptureError::OAuthClientRejected
    })
}

/// A captured account's label: Google's email, else the local one, else the
/// fallback.
fn captured_label(google_email: Option<String>, login: &AgyLogin) -> String {
    google_email
        .or_else(|| login.email.clone())
        .unwrap_or_else(|| CAPTURED_FALLBACK_LABEL.to_string())
}

/// Check the response's `id_token` (`claims` and its `sub`, from
/// `response_claims`) against `login` and the client that refreshed it, and
/// return Google's email. Unsigned claims are acceptable here: the response
/// came over TLS straight from `GOOGLE_TOKEN_URL` with redirects off (macOS
/// security review F5).
/// - `aud` other than `client.id`: `AccountMismatch`;
/// - a stored `id_token`: `sub` other than its `sub`: `AccountMismatch`;
/// - agy 1.4.x: Google's `email` not equal, ASCII case-insensitively, to
///   `id_token_email`, or missing: `AccountMismatch`. The email is only a
///   consistency check; the key is always Google's `sub` (Google reuses no
///   `sub`, while an email can move between accounts).
///
/// The Windows response shape is inferred from the macOS F3 run (agy 1.4.12);
/// every mismatch fails closed.
fn verified_identity(
    claims: &Value,
    sub: &str,
    login: &AgyLogin,
    client: &OAuthClient,
) -> Result<Option<String>, CaptureError> {
    if non_empty_str(claims, "aud") != Some(client.id.as_str()) {
        return Err(CaptureError::AccountMismatch);
    }
    let email = non_empty_str(claims, "email");
    let same_account = match &login.stored_id {
        Some(stored) => sub == stored.sub,
        None => email
            .zip(login.email.as_deref())
            .is_some_and(|(google, local)| google.eq_ignore_ascii_case(local)),
    };
    if !same_account {
        return Err(CaptureError::AccountMismatch);
    }
    Ok(email.map(str::to_string))
}

/// The claims of the response's `id_token` and their non-empty `sub`; no
/// decodable `id_token` or no `sub` is `InvalidCredentialFormat`.
fn response_claims(json: &Value) -> Result<(Value, String), CaptureError> {
    let claims = json
        .get("id_token")
        .and_then(Value::as_str)
        .and_then(jwt_claims)
        .ok_or(CaptureError::InvalidCredentialFormat)?;
    let sub = non_empty_str(&claims, "sub")
        .ok_or(CaptureError::InvalidCredentialFormat)?
        .to_string();
    Ok((claims, sub))
}

/// Write `{refresh_token, client}` to `key`'s credential and drop `key`'s
/// cached access token, so the next poll uses the new login. The refresh token
/// is the response's when Google rotated it, otherwise the login's.
fn write_captured<I: CapturedIo>(
    io: &I,
    cache: &CapturedTokenCache,
    key: &str,
    login: &AgyLogin,
    client: OAuthClient,
    json: &Value,
) -> Result<(), CaptureError> {
    let credential = StoredCredential {
        refresh_token: non_empty_str(json, "refresh_token")
            .unwrap_or(&login.refresh_token)
            .to_string(),
        client,
    };
    let call = write_item_call(key, encode_stored(&credential))
        .ok_or(CaptureError::InvalidCredentialFormat)?;
    let mut state = lock_tokens(cache);
    match io.credential(call) {
        CredOutcome::Ok(_) => {
            state.invalidate(key);
            Ok(())
        }
        CredOutcome::NotFound | CredOutcome::Failed => Err(CaptureError::KeychainWriteFailed),
    }
}

/// What one automatic capture did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AutoCaptured {
    /// The login was verified at Google and written to its own credential.
    Captured(CapturedAccount),
    /// A captured credential already holds this refresh token: no scan, no
    /// request, no write.
    Unchanged(CapturedAccount),
    /// The user removed this account; nothing was written. With a stored
    /// `id_token`'s `sub` nothing was requested either; agy 1.4.x's login
    /// names its account only in Google's answer, so the token was first
    /// refreshed with each candidate client until one succeeded.
    SkippedRemoved,
}

/// The automatic counterpart of `capture_with`, run once per agy login change
/// while automatic capture is on. Stricter than the manual path, because
/// nobody pressed a button:
/// 1. agy's credential: found continues, not found is `NotSignedIn`, any
///    other read failure is `Paused`, which stops further automatic attempts
///    until the user acts;
/// 2. with a stored `id_token`: a key (from its `sub`) in `removed_keys` is
///    skipped before any request;
/// 3. a refresh token that a captured credential already holds is
///    `Unchanged`, with no client scan, no request and no write. With a
///    stored `id_token` that is its own key's credential; agy 1.4.x, whose
///    key is unknown before a request, reads the credential of every
///    registered account not in `removed_keys`;
/// 4. agy 1.4.x only: a key from Google's `sub` in `removed_keys` is
///    `SkippedRemoved` after the refresh (each candidate client until one
///    succeeds) and before the aud/email checks and the write. Removed means
///    no write;
/// 5. the refresh response must pass `verified_identity`, else no write.
async fn auto_capture_with<I: CapturedIo>(
    io: &I,
    cache: &CapturedTokenCache,
    removed_keys: &[String],
) -> Result<AutoCaptured, CaptureError> {
    let agy_blob = match read_agy_blob(io) {
        CredOutcome::Ok(blob) => blob,
        CredOutcome::NotFound => return Err(CaptureError::NotSignedIn),
        CredOutcome::Failed => return Err(CaptureError::Paused),
    };
    let login = parse_agy_login(&agy_blob)?;
    drop(agy_blob);

    let held_by: Vec<String> = match &login.stored_id {
        Some(stored) => {
            let key = captured_key(&stored.sub);
            if removed_keys.contains(&key) {
                return Ok(AutoCaptured::SkippedRemoved);
            }
            vec![key]
        }
        None => io
            .registered_accounts()
            .into_iter()
            .map(|account| account.key)
            .filter(|key| !removed_keys.contains(key))
            .collect(),
    };
    for key in held_by {
        if holds_refresh_token(io, &key, &login.refresh_token) {
            return Ok(AutoCaptured::Unchanged(CapturedAccount {
                key,
                label: login
                    .email
                    .clone()
                    .unwrap_or_else(|| CAPTURED_FALLBACK_LABEL.to_string()),
            }));
        }
    }

    let (client, json) = refresh_with_issuing_client(io, &login).await?;
    let (claims, sub) = response_claims(&json)?;
    let key = captured_key(&sub);
    // agy 1.4.x only: removed is decided on Google's `sub` alone, before the
    // aud and email checks. Skipping writes nothing, so an unverified claim
    // may only cause a skip, and a removed account is never reported as a
    // mismatch. The old format was checked before the request (above) and
    // keeps its AccountMismatch for another account's answer.
    if login.stored_id.is_none() && removed_keys.contains(&key) {
        return Ok(AutoCaptured::SkippedRemoved);
    }
    let google_email = verified_identity(&claims, &sub, &login, &client)?;
    write_captured(io, cache, &key, &login, client, &json)?;
    Ok(AutoCaptured::Captured(CapturedAccount {
        key,
        label: captured_label(google_email, &login),
    }))
}

/// Whether `key`'s captured credential reads back with this refresh token.
fn holds_refresh_token<I: CapturedIo>(io: &I, key: &str, refresh_token: &str) -> bool {
    let Some(call) = read_item_call(key) else {
        return false;
    };
    match io.credential(call) {
        CredOutcome::Ok(blob) => {
            decode_stored(&blob).is_some_and(|stored| stored.refresh_token == refresh_token)
        }
        CredOutcome::NotFound | CredOutcome::Failed => false,
    }
}

/// The one place agy's `LastWritten` becomes a login marker: the FILETIME as a
/// decimal string, `"absent"` when agy has no credential, `None` when it could
/// not be read (the caller does nothing that poll). `tb_antigravity_login_marker`
/// returns it, and so does the agy route's card (`fetch_agy_cli_gated`).
pub(crate) fn agy_login_marker(
    last_written: Result<Option<u64>, CredentialUnreadable>,
) -> Option<String> {
    match last_written {
        Ok(Some(filetime)) => Some(filetime.to_string()),
        Ok(None) => Some("absent".to_string()),
        Err(CredentialUnreadable) => None,
    }
}

fn login_marker_with<I: CapturedIo>(io: &I) -> Option<String> {
    agy_login_marker(io.agy_last_written())
}

/// Delete one captured credential and its cached access token. Never revokes:
/// the refresh token stays valid at Google until the user revokes it there.
fn remove_with<I: CapturedIo>(
    io: &I,
    cache: &CapturedTokenCache,
    key: &str,
) -> Result<(), CaptureError> {
    let call = delete_item_call(key).ok_or(CaptureError::InvalidKey)?;
    let mut state = lock_tokens(cache);
    state.invalidate(key);
    match io.credential(call) {
        CredOutcome::Ok(_) | CredOutcome::NotFound => Ok(()),
        CredOutcome::Failed => Err(CaptureError::KeychainDeleteFailed),
    }
}

/// One captured account's quota. Every failure is a per-account
/// `ProviderFetchFailure`; none is provider-wide.
pub(crate) async fn fetch_captured_with<I: CapturedIo>(
    io: &I,
    cache: &CapturedTokenCache,
    key: &str,
    label: &str,
    now: DateTime<Utc>,
) -> Result<Fetched, ProviderFetchFailure> {
    if !valid_captured_key(key) {
        return Err(ProviderFetchFailure::terminal(CAPTURED_ITEM_UNREADABLE));
    }
    let (account_scope, history_scope) = io.scopes(key);
    let account_scope =
        account_scope.map_err(|_| ProviderFetchFailure::terminal(CAPTURED_IDENTITY_UNVERIFIED))?;
    let binding = ProviderCacheBinding::primary(account_scope.clone());
    let CapturedAccessToken {
        access_token,
        generation,
    } = captured_access_token(io, cache, key, &binding, now).await?;
    let mut fetched = match io
        .quota(access_token.clone(), account_scope, history_scope, now)
        .await
    {
        Ok(fetched) => fetched,
        Err(failure) => {
            // A rejected token is not reused for the rest of its lifetime. A
            // newer one, from a capture or a refresh since, stays. Google
            // accepted the one behind a placeholder answer, and a new token
            // gets the same answer, so that one is kept.
            if matches!(&failure, ProviderFetchFailure::Terminal { display }
                if display != ANTIGRAVITY_PLACEHOLDER_QUOTA)
            {
                let mut state = lock_tokens(cache);
                if state.generation(key) == generation
                    && state
                        .tokens
                        .get(key)
                        .is_some_and(|cached| cached.access_token == access_token)
                {
                    state.tokens.remove(key);
                }
            }
            // The quota calls are shared with the primary, whose 401 text
            // tells the user to sign in to Antigravity again. That is wrong
            // advice here: Antigravity is signed in to a different account.
            return Err(match failure {
                ProviderFetchFailure::Terminal { ref display }
                    if display == ANTIGRAVITY_AUTH_EXPIRED =>
                {
                    ProviderFetchFailure::terminal(CAPTURED_AUTH_EXPIRED)
                }
                failure => failure,
            });
        }
    };
    fetched.identity = Some(AgentIdentity {
        email: Some(label.to_string()),
        plan: fetched.identity.and_then(|identity| identity.plan),
    });
    Ok(fetched)
}

/// The paused card of a registered captured account while Tier 3 is off, and
/// `fetch_captured`'s answer then. Text identical to macOS (#605); not
/// translated.
pub(crate) const CAPTURED_ACCOUNTS_DISABLED_ERROR: &str =
    "Antigravity multi-account polling is off. Enable \"Multi-account capture & polling\" in Settings › Accounts › Antigravity.";

pub(crate) async fn capture() -> Result<CapturedAccount, CaptureError> {
    capture_gated(&SystemCapturedIo, &CAPTURED_TOKENS).await
}

/// Tier 3 gate first: off, `Disabled` before `io` is touched (no Credential
/// Manager read, no client scan, no request).
async fn capture_gated<I: CapturedIo>(
    io: &I,
    cache: &CapturedTokenCache,
) -> Result<CapturedAccount, CaptureError> {
    if !captured_accounts_allowed() {
        return Err(CaptureError::Disabled);
    }
    capture_with(io, cache).await
}

pub(crate) async fn auto_capture(removed_keys: &[String]) -> Result<AutoCaptured, CaptureError> {
    auto_capture_gated(&SystemCapturedIo, &CAPTURED_TOKENS, removed_keys).await
}

/// Tier 3 gate first, as `capture_gated`.
async fn auto_capture_gated<I: CapturedIo>(
    io: &I,
    cache: &CapturedTokenCache,
    removed_keys: &[String],
) -> Result<AutoCaptured, CaptureError> {
    if !captured_accounts_allowed() {
        return Err(CaptureError::Disabled);
    }
    auto_capture_with(io, cache, removed_keys).await
}

pub(crate) fn login_marker() -> Option<String> {
    login_marker_with(&SystemCapturedIo)
}

/// Not gated by Tier 3: removing an account the user added stays possible
/// with the switch off, and deletes that account's Credential Manager entry.
pub(crate) fn remove(key: &str) -> Result<(), CaptureError> {
    remove_with(&SystemCapturedIo, &CAPTURED_TOKENS, key)
}

/// Whether a captured account's credential exists on this PC: the one-time
/// move of Antigravity settings out of the roaming profile (slice W item 13,
/// security review S15/S17) keeps an account only when this answers
/// `Present`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemPresence {
    /// A `CRED_PERSIST_LOCAL_MACHINE` credential under the account's target.
    Present,
    /// No credential, an invalid key (no target can be built for it), or a
    /// credential with any other persistence (not one Syrtis wrote here).
    Absent,
    /// The read failed other than "not found": the caller must not decide.
    Failed,
}

impl ItemPresence {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Absent => "absent",
            Self::Failed => "failed",
        }
    }
}

/// Existence only (S17): the target comes from `captured_target` (64 hex or
/// nothing), and the probe never copies the blob. Not gated by Tier 3: the
/// one-time move runs whatever the switch says, so Credential Manager is read
/// here with the switch off.
pub(crate) fn captured_item_presence(key: &str) -> ItemPresence {
    captured_item_presence_with(key, system_item_presence)
}

fn captured_item_presence_with(
    key: &str,
    probe: impl FnOnce(&str) -> ItemPresence,
) -> ItemPresence {
    match captured_target(key) {
        Some(target) => probe(&target),
        None => ItemPresence::Absent,
    }
}

#[cfg(windows)]
fn system_item_presence(target: &str) -> ItemPresence {
    credential_manager::presence(target)
}

#[cfg(not(windows))]
fn system_item_presence(_target: &str) -> ItemPresence {
    ItemPresence::Failed
}

pub(crate) async fn fetch_captured(
    key: &str,
    label: &str,
    now: DateTime<Utc>,
) -> Result<Fetched, ProviderFetchFailure> {
    fetch_captured_gated(&SystemCapturedIo, &CAPTURED_TOKENS, key, label, now).await
}

/// Tier 3 gate first: off, the Terminal `CAPTURED_ACCOUNTS_DISABLED_ERROR`
/// before `io` is touched. A fetch that passed the gate before the switch was
/// turned off finishes.
async fn fetch_captured_gated<I: CapturedIo>(
    io: &I,
    cache: &CapturedTokenCache,
    key: &str,
    label: &str,
    now: DateTime<Utc>,
) -> Result<Fetched, ProviderFetchFailure> {
    if !captured_accounts_allowed() {
        return Err(ProviderFetchFailure::terminal(
            CAPTURED_ACCOUNTS_DISABLED_ERROR,
        ));
    }
    fetch_captured_with(io, cache, key, label, now).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_account_scope::test_support::TestRefreshScope;

    /// #204: the agy run Syrtis starts must disable agy's auto-update, with
    /// the value agy actually honours (`true`; `1` was measured not to work).
    /// (`CREATE_NO_WINDOW` is not readable back from a `Command`.)
    #[cfg(windows)]
    #[test]
    fn the_agy_run_disables_agys_auto_update() {
        let command = agy_command(
            Path::new(r"C:\agy\bin\agy.exe"),
            Path::new(r"C:\agy\bin"),
            UsageCommand::Usage.arguments(None),
        );
        let envs: Vec<_> = command.as_std().get_envs().collect();
        assert!(
            envs.contains(&(
                std::ffi::OsStr::new("AGY_CLI_DISABLE_AUTO_UPDATE"),
                Some(std::ffi::OsStr::new("true"))
            )),
            "agy would start its updater (and a Terminal window): {envs:?}"
        );
        let args: Vec<_> = command.as_std().get_args().collect();
        assert_eq!(args, ["usage", "--json"]);
    }

    /// An **absent** credential file must report the marker verbatim.
    ///
    /// Absent, not unreadable — the two are now different verdicts.
    /// `RemoteCredentialError::Unreadable` deliberately does NOT reach this
    /// marker, and `malformed_remote_credentials_are_unreadable_not_absent`
    /// below is the assertion that keeps it out.
    #[test]
    fn absent_remote_credentials_report_the_unconfigured_marker() {
        let missing = std::env::temp_dir()
            .join("tokenbar-antigravity-unconfigured-probe")
            .join("oauth_creds.json");
        assert!(!missing.exists(), "the probe path must not exist");
        let failure = remote_credentials_or_unconfigured(&missing).unwrap_err();
        assert!(
            matches!(
                failure,
                ProviderFetchFailure::Terminal { ref display }
                    if display == ANTIGRAVITY_UNCONFIGURED_ERROR
            ),
            "absent credentials must carry the unconfigured marker, got {failure:?}"
        );
    }

    /// A credential that exists but cannot be parsed belongs to a configured
    /// account, so it must NOT reach the absence marker. Before the split it
    /// did: every `load_remote_credentials` failure became
    /// `ANTIGRAVITY_UNCONFIGURED_ERROR`, so a corrupt `oauth_creds.json` read
    /// as "never set up".
    #[test]
    fn malformed_remote_credentials_are_unreadable_not_absent() {
        let dir = std::env::temp_dir().join("tokenbar-antigravity-malformed-probe");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("oauth_creds.json");
        std::fs::write(&path, b"{ this is not json").unwrap();

        assert_eq!(
            load_remote_credentials(&path),
            Err(RemoteCredentialError::Unreadable)
        );
        let failure = remote_credentials_or_unconfigured(&path).unwrap_err();
        assert!(
            matches!(
                failure,
                ProviderFetchFailure::Terminal { ref display }
                    if display == ANTIGRAVITY_UNREADABLE_ERROR
            ),
            "a corrupt credential must not read as an absent one, got {failure:?}"
        );
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            load_remote_credentials(&path),
            Err(RemoteCredentialError::Absent),
            "control: the same path with the file gone IS absent, so the case above \
             is the parse and not the path"
        );
    }

    #[test]
    fn gemini_home_uses_nonempty_configured_root_unchanged() {
        let configured = " /tmp/gemini-cli-home ";
        assert_eq!(
            gemini_home_from(Ok(configured.to_string()), None),
            Some(PathBuf::from(configured))
        );
    }

    #[test]
    fn gemini_home_falls_back_on_environment_errors() {
        let home = PathBuf::from("resolved-home");
        let fallback = Some(PathBuf::from("resolved-home/.gemini"));
        for error in [
            std::env::VarError::NotPresent,
            std::env::VarError::NotUnicode(std::ffi::OsString::new()),
        ] {
            assert_eq!(gemini_home_from(Err(error), Some(&home)), fallback);
        }
    }

    #[test]
    fn gemini_home_falls_back_for_trim_empty_root() {
        let home = PathBuf::from("resolved-home");
        assert_eq!(
            gemini_home_from(Ok(" \t\n ".to_string()), Some(&home)),
            Some(PathBuf::from("resolved-home/.gemini"))
        );
    }

    #[test]
    fn extracts_flags_both_forms() {
        let cmd = "/x/language_server --app_data_dir /Users/me/.gemini/antigravity --csrf_token=ABC123 --extension_server_port 4567";
        assert_eq!(extract_flag(cmd, "--csrf_token").as_deref(), Some("ABC123"));
        assert_eq!(
            extract_flag(cmd, "--extension_server_port").as_deref(),
            Some("4567")
        );
        assert!(is_language_server(&cmd.to_lowercase()));
        assert!(is_antigravity(&cmd.to_lowercase()));
    }

    #[test]
    fn parses_lsof_listen_port() {
        let line = "language_ 123 nanako 30u IPv4 0x0 0t0 TCP 127.0.0.1:54321 (LISTEN)";
        assert_eq!(parse_listen_port(line), Some(54321));
        assert_eq!(parse_listen_port("... (ESTABLISHED)"), None);
    }

    fn windows_process_fixture(pid: i32, command: &str, ports: &str) -> String {
        let encoded = base64::engine::general_purpose::STANDARD.encode(command);
        format!("{WINDOWS_DISCOVERY_PREFIX}\tP\t{pid}\t{encoded}\t{ports}")
    }

    fn windows_discovery_error(stdout: &str) -> WindowsDiscoveryError {
        match parse_windows_discovery(stdout) {
            Ok(_) => panic!("Windows discovery fixture unexpectedly succeeded"),
            Err(error) => error,
        }
    }

    #[test]
    fn windows_discovery_queries_language_server_executable_family() {
        assert!(WINDOWS_DISCOVERY_SCRIPT.contains(
            r#"Get-CimInstance -ClassName Win32_Process -Filter "Name LIKE 'language_server%.exe'""#
        ));
    }

    #[test]
    fn windows_discovery_preserves_per_process_candidate_binding() {
        let first_csrf = "first-primary-secret";
        let first_extension_csrf = "first-extension-secret";
        let second_csrf = "second-primary-secret";
        let first = windows_process_fixture(
            1001,
            &format!(
                r#""C:\Program Files\Antigravity\language_server_windows_x64.exe" --app_data_dir="C:\Users\me\AppData\Roaming\Antigravity" --csrf_token={first_csrf} --extension_server_port=41999 --extension_server_csrf_token={first_extension_csrf}"#
            ),
            "41002,41001,41002",
        );
        let ignored = windows_process_fixture(
            1009,
            r#"C:\Other\language_server.exe --csrf_token=decoy-secret"#,
            "49999",
        );
        let second = windows_process_fixture(
            1002,
            &format!(
                r#"C:\Antigravity\language_server.exe --app_data_dir antigravity --csrf_token={second_csrf}"#
            ),
            "42000",
        );
        let fixture = format!(
            "garbage\n{first}\n{ignored}\n{WINDOWS_DISCOVERY_PREFIX}\tP\tnot-a-pid\tnot-base64\t80\n{second}\r\n"
        );

        let processes = match parse_windows_discovery(&fixture) {
            Ok(processes) => processes,
            Err(_) => panic!("valid Windows discovery fixture was rejected"),
        };
        assert_eq!(processes.len(), 2);
        assert_eq!(processes[0].0.pid, 1001);
        assert_eq!(processes[0].1.as_slice(), &[41001, 41002]);
        assert_eq!(processes[1].0.pid, 1002);
        assert_eq!(processes[1].1.as_slice(), &[42000]);

        assert_eq!(
            local_api_candidates(processes),
            vec![
                (41001, first_csrf.to_string()),
                (41002, first_csrf.to_string()),
                (41999, first_extension_csrf.to_string()),
                (41999, first_csrf.to_string()),
                (42000, second_csrf.to_string()),
            ]
        );
    }

    #[test]
    fn windows_discovery_rejects_malformed_rows_without_exposing_secrets() {
        let sentinel = "sentinel-secret-that-must-not-leak";
        let command = format!(
            r#"C:\Antigravity\language_server.exe --app_data_dir antigravity --csrf_token={sentinel}"#
        );
        let encoded = base64::engine::general_purpose::STANDARD.encode(&command);
        for malformed in [
            "garbage".to_string(),
            format!("{WINDOWS_DISCOVERY_PREFIX}\tP\tnot-a-pid\t{encoded}\t54321"),
            format!("{WINDOWS_DISCOVERY_PREFIX}\tP\t4242\tnot-base64\t54321"),
            windows_process_fixture(4242, &command, "not-a-port"),
            windows_process_fixture(4242, &command, "0"),
            windows_process_fixture(4242, &command, "65536"),
        ] {
            assert_eq!(
                windows_discovery_error(&malformed),
                WindowsDiscoveryError::MalformedOutput
            );
        }

        assert_eq!(
            windows_discovery_error(&format!("{WINDOWS_DISCOVERY_PREFIX}\tN\n")),
            WindowsDiscoveryError::ProcessNotFound
        );
        assert_eq!(
            windows_discovery_error(&windows_process_fixture(
                4242,
                r#"C:\Other\language_server.exe --csrf_token=decoy-secret"#,
                "54321",
            )),
            WindowsDiscoveryError::ProcessNotFound
        );
        assert_eq!(
            windows_discovery_error(&windows_process_fixture(
                4242,
                r#"C:\Antigravity\language_server.exe --app_data_dir antigravity"#,
                "54321",
            )),
            WindowsDiscoveryError::TokenMissing
        );

        let error = windows_discovery_error(&windows_process_fixture(4242, &command, ""));
        assert_eq!(error, WindowsDiscoveryError::PortsMissing);
        let display = error.message();
        let debug = format!("{error:?}");
        assert!(!display.contains(sentinel));
        assert!(!debug.contains(sentinel));
        assert!(!WindowsDiscoveryError::PowerShellFailed
            .message()
            .contains(sentinel));
    }

    #[test]
    fn scans_and_pairs_oauth_client_from_bytes() {
        let blob = b"junk\x00123-abcDEF_g.apps.googleusercontent.com\x00\x00GOCSPX-abcdefghijklmnopqrstuvwxyz12\x00tail";
        let ids = scan_client_ids(blob);
        let secrets = scan_client_secrets(blob);
        assert_eq!(
            ids,
            vec!["123-abcDEF_g.apps.googleusercontent.com".to_string()]
        );
        assert_eq!(secrets.len(), 1);
        let client = preferred_client(&ids, &secrets).unwrap();
        assert_eq!(client.0, "123-abcDEF_g.apps.googleusercontent.com");
        assert!(client.1.starts_with("GOCSPX-"));
    }

    #[test]
    fn windows_client_candidates_cover_the_per_user_and_machine_installs() {
        let (local, program_files) = if cfg!(windows) {
            (r"C:\Users\u\AppData\Local", r"C:\Program Files")
        } else {
            ("/users/u/local", "/program files")
        };
        let candidates = windows_client_artifact_candidates(
            Some(std::ffi::OsStr::new(local)),
            Some(std::ffi::OsStr::new(program_files)),
        );
        assert_eq!(
            candidates,
            vec![
                Path::new(local)
                    .join("Programs")
                    .join("Antigravity")
                    .join("resources/bin/language_server.exe"),
                Path::new(program_files)
                    .join("Antigravity")
                    .join("resources/bin/language_server.exe"),
            ]
        );
    }

    #[test]
    fn windows_client_candidates_skip_missing_and_relative_roots() {
        assert!(windows_client_artifact_candidates(None, None).is_empty());
        assert!(windows_client_artifact_candidates(
            Some(std::ffi::OsStr::new("relative")),
            Some(std::ffi::OsStr::new("")),
        )
        .is_empty());
    }

    /// Manual check on a Windows host with the Antigravity IDE installed:
    /// `cargo test -p tb_core_ffi real_antigravity_client_discovery -- --ignored --nocapture`.
    /// Prints only whether a client pair was found and how many ids and
    /// secrets the scan saw — never the values.
    #[test]
    #[ignore]
    fn real_antigravity_client_discovery() {
        for path in client_artifact_candidates() {
            match std::fs::read(&path) {
                Ok(data) => println!(
                    "candidate {}: ids={} secrets={} pair={}",
                    path.display(),
                    scan_client_ids(&data).len(),
                    scan_client_secrets(&data).len(),
                    preferred_client(&scan_client_ids(&data), &scan_client_secrets(&data))
                        .is_some()
                ),
                Err(_) => println!("candidate {}: not readable", path.display()),
            }
        }
        println!("discovered={}", discover_client_from_app().is_some());
    }

    #[test]
    fn scans_client_id_glued_to_a_neighbouring_string() {
        // The fixture above separates the id with NUL, which is not a token byte,
        // so the walk-back stops on its own. A real language_server packs strings
        // with no separator: the neighbour's tail is token bytes and gets absorbed
        // into the head, which must be all digits. Observed on Antigravity 1.x —
        // both ids in the shipped binary were rejected this way, which took the
        // whole OAuth route down whenever the IDE was not running.
        let blob = b"someNeighbourKey123-abcDEF_g.apps.googleusercontent.com\x00tail";
        assert_eq!(
            scan_client_ids(blob),
            vec!["123-abcDEF_g.apps.googleusercontent.com".to_string()]
        );

        // A neighbour whose own tail is `…<letters><digits>-` puts a second hyphen
        // in the segment. The id's delimiter is the last one (its token carries
        // none), so anchoring there recovers the real id; anchoring on the first
        // hyphen would keep the neighbour's `123-beta` and `valid_client_id` — which
        // only checks the digits before the first hyphen — would accept it.
        let two_hyphens = b"label123-beta456-real.apps.googleusercontent.com\x00tail";
        assert_eq!(
            scan_client_ids(two_hyphens),
            vec!["456-real.apps.googleusercontent.com".to_string()]
        );

        // ponytail: a neighbour whose tail is digits glued straight onto the id's
        // project number (no intervening hyphen) is indistinguishable from the head,
        // so the longest digit run wins and those digits are kept. Nothing in the
        // byte stream marks that boundary; the only stronger fix would be reading
        // Mach-O string sections instead of scanning bytes, which is a lot of
        // machinery for a case Google's 12-digit ids make rare.
        let glued_digits = b"prefix99000123-abcDEF_g.apps.googleusercontent.com\x00tail";
        assert_eq!(
            scan_client_ids(glued_digits),
            vec!["99000123-abcDEF_g.apps.googleusercontent.com".to_string()]
        );
    }

    #[test]
    fn prefers_last_id_when_single_secret() {
        let ids = vec![
            "1-a.apps.googleusercontent.com".into(),
            "2-b.apps.googleusercontent.com".into(),
        ];
        let secrets = vec!["GOCSPX-only".into()];
        assert_eq!(
            preferred_client(&ids, &secrets).unwrap().0,
            "2-b.apps.googleusercontent.com"
        );
    }

    #[test]
    fn parses_local_user_status_quotas() {
        let now = Utc::now();
        let body = r#"{
            "userStatus": {
                "email": "me@gmail.com",
                "userTier": { "name": "Pro" },
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        { "label": "Gemini 3 Pro", "modelOrAlias": {"model":"gemini-3-pro"},
                          "quotaInfo": { "remainingFraction": 0.42, "resetTime": "2026-06-09T00:00:00Z" } },
                        { "label": "No Quota", "modelOrAlias": {"model":"x"} }
                    ]
                }
            }
        }"#;
        let fetched = parse_user_status(body, now).unwrap();
        assert_eq!(fetched.source, "cli");
        assert_eq!(
            fetched.identity.as_ref().unwrap().email.as_deref(),
            Some("me@gmail.com")
        );
        assert_eq!(
            fetched.identity.as_ref().unwrap().plan.as_deref(),
            Some("Pro")
        );
        assert_eq!(fetched.windows.len(), 1);
        assert_eq!(fetched.windows[0].label_for_test(), "Gemini 3 Pro");
        assert!((fetched.windows[0].remaining_for_test() - 42.0).abs() < 0.01);
    }

    #[test]
    fn maps_available_models_and_quota_buckets() {
        let now = Utc::now();
        let models = json!({
            "models": {
                "gemini-3-pro": { "displayName": "Gemini 3 Pro", "quotaInfo": { "remainingFraction": 0.5 } }
            }
        });
        let w = models_from_available(&models.to_string(), now).unwrap();
        assert_eq!(w.len(), 1);

        let quota = json!({
            "buckets": [
                { "modelId": "claude", "remainingFraction": 0.8 },
                { "modelId": "claude", "remainingFraction": 0.3 }
            ]
        });
        let b = buckets_from_quota(&quota.to_string(), now).unwrap();
        assert_eq!(b.len(), 1);
        assert!((b[0].remaining_for_test() - 30.0).abs() < 0.01); // lowest kept
    }

    #[test]
    fn stage4_antigravity_identity_and_duplicate_rules_are_deterministic() {
        let now = DateTime::parse_from_rfc3339("2026-07-10T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let models = json!({
            "models": {
                "model-A": {
                    "displayName": "Trimmed loser",
                    "quotaInfo": { "remainingFraction": 0.5, "resetTime": "2026-07-12T00:00:00Z" }
                },
                "  model-A  ": {
                    "displayName": "Trimmed winner",
                    "quotaInfo": { "remainingFraction": 0.2, "resetTime": "2026-07-13T00:00:00Z" }
                },
                "model-B": {
                    "displayName": "Shared label",
                    "quotaInfo": { "remainingFraction": 0.4, "resetTime": "2026-07-12T00:00:00Z" }
                },
                "Model-Byte-Case": {
                    "displayName": "Shared label",
                    "quotaInfo": { "remainingFraction": 0.3, "resetTime": "2026-07-13T00:00:00Z" }
                }
            }
        });
        let windows = models_from_available(&models.to_string(), now).unwrap();
        assert_eq!(windows.len(), 3);
        let model_a = windows
            .iter()
            .find(|window| window.pace_window_key_for_test() == Some("model.model-A.v1"))
            .unwrap();
        assert_eq!(model_a.label_for_test(), "Trimmed winner");
        assert!((model_a.remaining_for_test() - 20.0).abs() < 0.01);
        assert_eq!(
            windows
                .iter()
                .filter(|window| window.label_for_test() == "Shared label")
                .count(),
            2,
            "display labels never merge distinct model IDs"
        );
        assert!(windows.iter().any(|window| {
            window.pace_window_key_for_test() == Some("model.Model-Byte-Case.v1")
        }));

        let cli = r#"{
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {
                            "label": "CLI loser",
                            "modelOrAlias": { "model": " Model-X " },
                            "quotaInfo": { "remainingFraction": 0.6, "resetTime": "2026-07-12T00:00:00Z" }
                        },
                        {
                            "label": "CLI winner",
                            "modelOrAlias": { "model": "Model-X" },
                            "quotaInfo": { "remainingFraction": 0.2, "resetTime": "2026-07-13T00:00:00Z" }
                        },
                        { "label": "Config only", "quotaInfo": { "remainingFraction": 0.7 } }
                    ]
                }
            }
        }"#;
        let fetched = parse_user_status(cli, now).unwrap();
        assert_eq!(fetched.windows.len(), 2);
        assert_eq!(
            fetched.windows[0].pace_window_key_for_test(),
            Some("model.Model-X.v1")
        );
        assert_eq!(fetched.windows[0].label_for_test(), "CLI winner");
        let missing_wire = serde_json::to_value(&fetched.windows[1]).unwrap();
        assert_eq!(missing_wire["cardId"], "row.cli.config.2.v1");
        assert_eq!(missing_wire["paceStatus"]["reason"], "windowIdentity");

        let missing_remote = models_from_available(
            &json!({
                "models": {
                    "   ": {
                        "displayName": "Remote model",
                        "quotaInfo": { "remainingFraction": 0.7 }
                    }
                }
            })
            .to_string(),
            now,
        )
        .unwrap();
        let wire = serde_json::to_value(&missing_remote[0]).unwrap();
        assert_eq!(wire["cardId"], "row.models.0.v1");
        assert_eq!(wire["paceStatus"]["reason"], "windowIdentity");

        let missing_bucket = buckets_from_quota(
            &json!({
                "buckets": [
                    { "modelId": "   ", "remainingFraction": 0.7 }
                ]
            })
            .to_string(),
            now,
        )
        .unwrap();
        let wire = serde_json::to_value(&missing_bucket[0]).unwrap();
        assert_eq!(wire["cardId"], "row.quota.bucket.0.v1");
        assert_eq!(wire["paceStatus"]["reason"], "windowIdentity");

        let duplicate = json!({
            "buckets": [
                {
                    "modelId": "same-model",
                    "remainingFraction": 0.25,
                    "resetTime": "2026-07-09T00:00:00Z"
                },
                {
                    "modelId": "same-model",
                    "remainingFraction": 0.25,
                    "resetTime": "2026-07-12T00:00:00Z"
                },
                {
                    "modelId": "same-model",
                    "remainingFraction": 0.25,
                    "resetTime": "2026-07-11T00:00:00Z"
                }
            ]
        });
        let selected = buckets_from_quota(&duplicate.to_string(), now).unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(
            selected[0].resets_at_for_test(),
            Some("2026-07-11T00:00:00.000Z"),
            "future reset beats past reset, then earliest future reset wins"
        );
        let same_reset = parse_datetime("2026-07-11T00:00:00Z");
        assert!(!binding_candidate_is_better(
            0.25, same_reset, 1, 0.25, same_reset, 0, now
        ));
    }

    #[test]
    fn stage4_antigravity_rejects_invalid_fractions_at_every_source() {
        assert!(!valid_remaining_fraction(f64::NAN));
        assert!(!valid_remaining_fraction(f64::INFINITY));
        assert!(!valid_remaining_fraction(-0.01));
        assert!(!valid_remaining_fraction(1.01));
        assert!(valid_remaining_fraction(0.0));
        assert!(valid_remaining_fraction(1.0));

        let now = DateTime::parse_from_rfc3339("2026-07-10T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let assert_rows = |windows: Vec<UsageWindow>| {
            assert_eq!(windows.len(), 1);
            assert_eq!(
                windows[0].pace_window_key_for_test(),
                Some("model.valid.v1")
            );
            for key in ["model.negative.v1", "model.over.v1"] {
                assert!(
                    windows
                        .iter()
                        .all(|window| window.pace_window_key_for_test() != Some(key)),
                    "invalid quota row must not be published: {key}"
                );
            }
        };

        let cli = r#"{
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {
                            "modelOrAlias": { "model": "valid" },
                            "quotaInfo": { "remainingFraction": 0.5 }
                        },
                        {
                            "modelOrAlias": { "model": "negative" },
                            "quotaInfo": { "remainingFraction": -0.1 }
                        },
                        {
                            "modelOrAlias": { "model": "over" },
                            "quotaInfo": { "remainingFraction": 1.1 }
                        },
                        {
                            "modelOrAlias": { "model": "missing" },
                            "quotaInfo": {}
                        }
                    ]
                }
            }
        }"#;
        assert_rows(parse_user_status(cli, now).unwrap().windows);

        let assert_overflowing_duplicate = |windows: Vec<UsageWindow>| {
            assert_eq!(windows.len(), 1);
            assert_eq!(
                windows[0].pace_window_key_for_test(),
                Some("model.same-model.v1")
            );
            assert!((windows[0].remaining_for_test() - 50.0).abs() < 0.01);
        };
        let overflowing_cli = r#"{
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {
                            "modelOrAlias": { "model": "same-model" },
                            "quotaInfo": { "remainingFraction": 1e400 }
                        },
                        {
                            "modelOrAlias": { "model": "same-model" },
                            "quotaInfo": { "remainingFraction": 0.5 }
                        }
                    ]
                }
            }
        }"#;
        assert_overflowing_duplicate(parse_user_status(overflowing_cli, now).unwrap().windows);

        assert_rows(
            models_from_available(
                &json!({
                    "models": {
                        "valid": { "quotaInfo": { "remainingFraction": 0.5 } },
                        "negative": { "quotaInfo": { "remainingFraction": -0.1 } },
                        "over": { "quotaInfo": { "remainingFraction": 1.1 } },
                        "missing": { "quotaInfo": {} }
                    }
                })
                .to_string(),
                now,
            )
            .unwrap(),
        );

        let overflowing_models = r#"{
            "models": {
                "same-model": {
                    "quotaInfo": { "remainingFraction": 1e400 }
                },
                " same-model ": {
                    "quotaInfo": { "remainingFraction": 0.5 }
                }
            }
        }"#;
        assert_overflowing_duplicate(models_from_available(overflowing_models, now).unwrap());

        assert_rows(
            buckets_from_quota(
                &json!({
                    "buckets": [
                        { "modelId": "valid", "remainingFraction": 0.5 },
                        { "modelId": "negative", "remainingFraction": -0.1 },
                        { "modelId": "over", "remainingFraction": 1.1 },
                        { "modelId": "missing" }
                    ]
                })
                .to_string(),
                now,
            )
            .unwrap(),
        );

        let overflowing_buckets = r#"{
            "buckets": [
                { "modelId": "same-model", "remainingFraction": 1e400 },
                { "modelId": "same-model", "remainingFraction": 0.5 }
            ]
        }"#;
        assert_overflowing_duplicate(buckets_from_quota(overflowing_buckets, now).unwrap());

        let malformed_cli_row = r#"{
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {
                            "label": 1e400,
                            "modelOrAlias": { "model": "same-model" },
                            "quotaInfo": { "remainingFraction": 0.4 }
                        },
                        {
                            "modelOrAlias": { "model": "same-model" },
                            "quotaInfo": { "remainingFraction": 0.5 }
                        }
                    ]
                }
            }
        }"#;
        assert_overflowing_duplicate(parse_user_status(malformed_cli_row, now).unwrap().windows);

        let malformed_model_row = r#"{
            "models": {
                "same-model": {
                    "displayName": 1e400,
                    "quotaInfo": { "remainingFraction": 0.4 }
                },
                " same-model ": {
                    "quotaInfo": { "remainingFraction": 0.5 }
                }
            }
        }"#;
        assert_overflowing_duplicate(models_from_available(malformed_model_row, now).unwrap());

        let malformed_bucket_fields = r#"{
            "buckets": [
                { "modelId": 42, "remainingFraction": 0.4 },
                { "modelId": "valid", "remainingFraction": 0.5 }
            ]
        }"#;
        let malformed_bucket_windows = buckets_from_quota(malformed_bucket_fields, now).unwrap();
        assert_eq!(malformed_bucket_windows.len(), 2);
        assert!(malformed_bucket_windows
            .iter()
            .any(|window| window.pace_window_key_for_test() == Some("model.valid.v1")));
        let malformed_bucket_wire = serde_json::to_value(&malformed_bucket_windows[0]).unwrap();
        assert_eq!(
            malformed_bucket_wire["paceStatus"]["reason"],
            "windowIdentity"
        );

        assert!(quota_window(
            "Non-finite".to_string(),
            f64::NAN,
            None,
            now,
            "model.non-finite.v1".to_string(),
            Some("model.non-finite.v1".to_string()),
        )
        .is_none());
        assert!(!binding_candidate_is_better(
            -0.1, None, 1, 0.5, None, 0, now
        ));
    }

    #[test]
    fn remote_scope_and_presentation_ignore_unbound_active_email() {
        let stale_active_email = "stale-other-account@example.com";
        let credentials = json!({
            "access_token": "short-lived-access",
            "refresh_token": "bound-google-refresh"
        });
        assert_eq!(
            remote_refresh_marker(&credentials),
            Some(b"bound-google-refresh".as_slice())
        );
        assert_ne!(
            remote_refresh_marker(&credentials),
            Some(stale_active_email.as_bytes())
        );
        let identity = remote_identity(Some("Paid".to_string()));
        assert_eq!(identity.email, None);
        assert_eq!(identity.plan.as_deref(), Some("Paid"));

        let access_only = json!({ "access_token": "access-is-not-the-frozen-marker" });
        assert_eq!(remote_refresh_marker(&access_only), None);
    }

    #[test]
    fn local_route_fails_closed_without_authenticated_email() {
        let fetched = parse_user_status(
            r#"{"userStatus":{"cascadeModelConfigData":{"clientModelConfigs":[]}}}"#,
            Utc::now(),
        )
        .unwrap();
        assert_eq!(
            fetched.account_scope,
            Err(AccountScopeError::NoTrustedEvidence)
        );
        assert_eq!(
            fetched.history_scope,
            Err(AccountScopeError::NoTrustedEvidence)
        );
    }

    /// The local IDE route resolves authoritatively by the authenticated
    /// `GetUserStatus` email. Its history scope must consume the same email, or
    /// two accounts on one installation would share one series — and the
    /// series this route recorded before `HistoryScope` would lose their key.
    #[test]
    fn histid_a_local_history_scope_consumes_the_authenticated_email() {
        let scope = TestRefreshScope::new("antigravity", "histid-antigravity");
        let resolve = |provider: &str, authoritative: Option<(AuthoritativeIdKind, &str)>| {
            scope.resolve_history(provider, authoritative)
        };
        let identity = |email: Option<&str>| AgentIdentity {
            email: email.map(str::to_string),
            plan: None,
        };

        let one =
            resolve_local_history_scope_with(Some(&identity(Some("one@example.invalid"))), resolve)
                .expect("authoritative history scope");
        let expected = scope
            .resolve_authoritative(
                "antigravity",
                AuthoritativeIdKind::Email,
                "one@example.invalid",
            )
            .unwrap();
        assert_eq!(one.as_str(), expected.as_str());

        let two =
            resolve_local_history_scope_with(Some(&identity(Some("two@example.invalid"))), resolve)
                .expect("second authoritative history scope");
        assert_ne!(
            crate::agent_quota_history::SeriesKey::new("antigravity", &one, "model.v1"),
            crate::agent_quota_history::SeriesKey::new("antigravity", &two, "model.v1")
        );

        let constant = scope.resolve_history("antigravity", None).unwrap();
        for absent in [None, Some(identity(None)), Some(identity(Some("  ")))] {
            let fallback = resolve_local_history_scope_with(absent.as_ref(), resolve)
                .expect("email-less local route must fall back to the constant, not error");
            assert_eq!(fallback.as_str(), constant.as_str());
            assert_ne!(fallback.as_str(), one.as_str());
            assert_ne!(fallback.as_str(), two.as_str());
        }
        scope.cleanup();
    }

    #[test]
    fn resolves_remote_plan_from_tier() {
        assert_eq!(
            resolve_remote_plan(&json!({"currentTier":{"id":"free-tier"}})).as_deref(),
            Some("Free")
        );
        assert_eq!(
            resolve_remote_plan(&json!({"planInfo":{"planType":"standard"}})).as_deref(),
            Some("Standard")
        );
    }

    #[test]
    fn paid_tier_name_is_the_plan_over_the_free_current_tier() {
        assert_eq!(
            resolve_remote_plan(&json!({
                "currentTier":{"id":"free-tier"},
                "paidTier":{"id":"g1-pro-tier","name":"Google AI Pro"}
            }))
            .as_deref(),
            Some("Google AI Pro")
        );
        assert_eq!(
            resolve_remote_plan(&json!({
                "planInfo":{"planType":"standard"},
                "paidTier":{"name":"Google AI Pro"}
            }))
            .as_deref(),
            Some("Google AI Pro")
        );
        for blank in ["", "   "] {
            assert_eq!(
                resolve_remote_plan(&json!({
                    "currentTier":{"id":"free-tier"},
                    "paidTier":{"id":"g1-pro-tier","name":blank}
                }))
                .as_deref(),
                Some("Free")
            );
        }
    }

    fn orchestration_fetched(source: &str) -> Fetched {
        Fetched {
            source: source.to_string(),
            identity: None,
            account_scope: Err(AccountScopeError::NoTrustedEvidence),
            history_scope: Err(AccountScopeError::NoTrustedEvidence),
            cache_binding: None,
            windows: Vec::new(),
            agy_login_marker: None,
            summary_fallback: None,
        }
    }

    fn orchestration_transient(display: &str) -> ProviderFetchFailure {
        ProviderFetchFailure::transient(
            display,
            None,
            crate::agent_usage::SafeTransportDiagnostic::from_facts(
                TransportErrorFacts::synthetic(true, false, TransportPhase::Request, None),
            ),
        )
    }

    #[derive(Default)]
    struct TierCalls {
        agy: std::cell::Cell<u32>,
        local: std::cell::Cell<u32>,
        in_use: std::cell::Cell<u32>,
        oauth: std::cell::Cell<u32>,
        secondary: std::cell::Cell<u32>,
        marker: std::cell::Cell<u32>,
        /// `"agy"` and `"local"`, in the order their routes were called.
        order: std::cell::RefCell<Vec<&'static str>>,
    }

    impl TierCalls {
        /// `(agy, local, in_use, oauth primary, oauth secondary, marker)`.
        fn counts(&self) -> (u32, u32, u32, u32, u32, u32) {
            (
                self.agy.get(),
                self.local.get(),
                self.in_use.get(),
                self.oauth.get(),
                self.secondary.get(),
                self.marker.get(),
            )
        }
    }

    /// `fetch_tiers` (the function `fetch` wraps) with every route counted:
    /// agy answers `agy`, the local route `local`, the OAuth primary is
    /// forbidden so the secondary answers `oauth`, and a bound offer (pre
    /// marker "m") is passed whose post-marker read answers `post_marker`.
    /// `off_in_primary` turns Tier 2 off while the OAuth primary runs.
    async fn tiered_fetch(
        calls: &TierCalls,
        agy: Result<Fetched, AgyFailure>,
        local: LocalAttempt,
        oauth: Result<Fetched, ProviderFetchFailure>,
        in_use: bool,
        post_marker: Option<&str>,
        off_in_primary: bool,
    ) -> Result<Fetched, ProviderFetchFailure> {
        let bound = BoundOAuth {
            key: "bound".to_string(),
            marker_pre: "m".to_string(),
            fetched: Some(orchestration_fetched("bound")),
        };
        fetch_tiers(
            || async {
                calls.agy.set(calls.agy.get() + 1);
                calls.order.borrow_mut().push("agy");
                agy
            },
            || async {
                calls.local.set(calls.local.get() + 1);
                calls.order.borrow_mut().push("local");
                local
            },
            || {
                calls.in_use.set(calls.in_use.get() + 1);
                in_use
            },
            || async {
                calls.oauth.set(calls.oauth.get() + 1);
                if off_in_primary {
                    set_remote_fallback(Some(br#"{"allowed":false}"#)).unwrap();
                }
                PrimaryAttempt::Forbidden(())
            },
            |()| async {
                calls.secondary.set(calls.secondary.get() + 1);
                oauth
            },
            Some(bound),
            || {
                calls.marker.set(calls.marker.get() + 1);
                post_marker.map(str::to_string)
            },
        )
        .await
    }

    fn terminal_display(result: Result<Fetched, ProviderFetchFailure>) -> String {
        match result {
            Err(ProviderFetchFailure::Terminal { display }) => display,
            other => panic!("expected a Terminal failure, got {other:?}"),
        }
    }

    /// Sets the three gates through their setters (the caller holds
    /// `GATES_TEST_LOCK`).
    fn set_gates(local_ide: bool, remote: bool, captured: bool) {
        let json = |on: bool| if on { &br#"{"allowed":true}"#[..] } else { &br#"{"allowed":false}"#[..] };
        set_local_ide_rpc(Some(json(local_ide))).unwrap();
        set_remote_fallback(Some(json(remote))).unwrap();
        set_captured_accounts_enabled(Some(json(captured))).unwrap();
    }

    fn reset_gates() {
        set_local_ide_rpc(None).unwrap();
        set_remote_fallback(None).unwrap();
        set_captured_accounts_enabled(None).unwrap();
    }

    /// macOS #605 defaults: with Tiers 1-3 off, agy (Tier 0) answers on its
    /// own, and when it cannot, neither the local IDE route nor any OAuth
    /// step nor the agy marker read runs; the card says why (not found, not
    /// signed in, unconfigured, or agy's own failure). Tier 2 does not gate
    /// agy: with Tier 1 off agy runs first whatever Tiers 2 and 3 say (Tier 1
    /// on is `with_the_local_ide_tier_on_the_ide_is_asked_first`).
    // The std lock is held across awaits on purpose: it serialises the
    // process-wide flags.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn tiers_default_to_agy_only_and_risky_routes_stay_off() {
        let _guard = GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reset_gates();
        let local_ok = || LocalAttempt::Success(orchestration_fetched("cli"));
        let oauth_ok = || Ok(orchestration_fetched("oauth"));

        let calls = TierCalls::default();
        let fetched = tiered_fetch(&calls, Ok(orchestration_fetched("agy")), local_ok(), oauth_ok(), true, None, false)
            .await
            .unwrap();
        assert_eq!(fetched.source, "agy");
        assert_eq!(calls.counts(), (1, 0, 0, 0, 0, 0));

        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotFound), local_ok(), oauth_ok(), true, None, false).await,
        );
        assert_eq!(shown, ANTIGRAVITY_CLI_REQUIRED_ERROR);
        assert!(shown.contains("Read from running Antigravity IDE"));
        assert_eq!(calls.counts(), (1, 0, 1, 0, 0, 0), "the local route stays off");

        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotFound), local_ok(), oauth_ok(), false, None, false).await,
        );
        assert_eq!(shown, ANTIGRAVITY_UNCONFIGURED_ERROR, "unconfigured stays unconfigured");
        assert_eq!(calls.counts(), (1, 0, 1, 0, 0, 0));

        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotSignedIn), local_ok(), oauth_ok(), true, None, false).await,
        );
        assert_eq!(shown, ANTIGRAVITY_CLI_NOT_SIGNED_IN_ERROR);
        assert!(shown.contains("Read from running Antigravity IDE"));
        assert_eq!(calls.counts(), (1, 0, 1, 0, 0, 0));

        // Any other agy failure is shown as agy's own.
        for (failure, text) in [
            (AgyFailure::Paused, AGY_PAUSED_MESSAGE),
            (AgyFailure::TimedOut, AGY_TIMED_OUT_MESSAGE),
            (AgyFailure::Offline, "Antigravity quota is unavailable while the network is unreachable."),
            (AgyFailure::NotStarted, "Antigravity CLI usage failed."),
        ] {
            let calls = TierCalls::default();
            let shown =
                terminal_display(tiered_fetch(&calls, Err(failure), local_ok(), oauth_ok(), true, None, false).await);
            assert_eq!(shown, text);
            assert_eq!(calls.counts(), (1, 0, 1, 0, 0, 0));
        }

        // Tier 0 still wins with Tiers 2 and 3 on.
        set_gates(false, true, true);
        let calls = TierCalls::default();
        let fetched = tiered_fetch(&calls, Ok(orchestration_fetched("agy")), local_ok(), oauth_ok(), true, Some("m"), false)
            .await
            .unwrap();
        assert_eq!(fetched.source, "agy");
        assert_eq!(calls.counts(), (1, 0, 0, 0, 0, 0));
        reset_gates();
    }

    /// Tier 1 alone: the local route answers before agy runs, and when it
    /// misses and agy fails too the card names the missing agy (`LOCAL_ONLY`),
    /// or shows agy's own "not signed in" (the switch it would name is already
    /// on). No OAuth step runs.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_local_ide_tier_runs_only_when_allowed() {
        let _guard = GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_gates(true, false, false);
        let oauth_ok = || Ok(orchestration_fetched("oauth"));

        let calls = TierCalls::default();
        let fetched = tiered_fetch(
            &calls,
            Err(AgyFailure::NotFound),
            LocalAttempt::Success(orchestration_fetched("cli")),
            oauth_ok(),
            true,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(fetched.source, "cli");
        assert_eq!(calls.counts(), (0, 1, 0, 0, 0, 0), "the local route answered: agy is not run");

        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotFound), LocalAttempt::RouteMiss, oauth_ok(), true, None, false)
                .await,
        );
        assert_eq!(shown, ANTIGRAVITY_LOCAL_ONLY_ERROR);
        assert_eq!(calls.counts(), (1, 1, 1, 0, 0, 0));

        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotSignedIn), LocalAttempt::RouteMiss, oauth_ok(), true, None, false)
                .await,
        );
        assert_eq!(shown, "Antigravity CLI is not signed in.");
        reset_gates();
    }

    /// Tier 1 on: the local IDE is asked first and agy only when it misses. A
    /// local success runs no agy (no Credential Manager read, no process), no
    /// OAuth step and no marker read, even with every tier on; after a local
    /// miss and an agy failure the local route is not asked again. Tier 1
    /// off: agy first and the local route never.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn with_the_local_ide_tier_on_the_ide_is_asked_first() {
        let _guard = GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let oauth_ok = || Ok(orchestration_fetched("oauth"));
        let local_ok = || LocalAttempt::Success(orchestration_fetched("cli"));

        // (a) Local success: the card, with a working agy never run.
        set_gates(true, true, true);
        let calls = TierCalls::default();
        let fetched = tiered_fetch(&calls, Ok(orchestration_fetched("agy")), local_ok(), oauth_ok(), true, Some("m"), false)
            .await
            .unwrap();
        assert_eq!(fetched.source, "cli");
        assert_eq!(calls.counts(), (0, 1, 0, 0, 0, 0));
        assert_eq!(*calls.order.borrow(), ["local"]);

        // (b) Local miss: agy runs after it and answers.
        set_gates(true, false, false);
        let calls = TierCalls::default();
        let fetched =
            tiered_fetch(&calls, Ok(orchestration_fetched("agy")), LocalAttempt::RouteMiss, oauth_ok(), true, None, false)
                .await
                .unwrap();
        assert_eq!(fetched.source, "agy");
        assert_eq!(calls.counts(), (1, 1, 0, 0, 0, 0));
        assert_eq!(*calls.order.borrow(), ["local", "agy"]);

        // (c) Local miss, agy not found, Tier 2 off, Antigravity on this PC.
        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotFound), LocalAttempt::RouteMiss, oauth_ok(), true, None, false)
                .await,
        );
        assert_eq!(shown, ANTIGRAVITY_LOCAL_ONLY_ERROR);
        assert_eq!(calls.counts(), (1, 1, 1, 0, 0, 0));
        assert_eq!(*calls.order.borrow(), ["local", "agy"], "the local route is not asked again after agy");

        // (d) Tier 1 off: agy first, the local route never, success or not.
        set_gates(false, false, false);
        let calls = TierCalls::default();
        let fetched = tiered_fetch(&calls, Ok(orchestration_fetched("agy")), local_ok(), oauth_ok(), true, None, false)
            .await
            .unwrap();
        assert_eq!(fetched.source, "agy");
        assert_eq!(calls.counts(), (1, 0, 0, 0, 0, 0));
        assert_eq!(*calls.order.borrow(), ["agy"]);
        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotFound), local_ok(), oauth_ok(), true, None, false).await,
        );
        assert_eq!(shown, ANTIGRAVITY_CLI_REQUIRED_ERROR);
        assert_eq!(calls.counts(), (1, 0, 1, 0, 0, 0));
        assert_eq!(*calls.order.borrow(), ["agy"]);
        reset_gates();
    }

    /// Tier 2: after agy fails (and, with Tier 1 on, after the local route
    /// missed before it) the OAuth routes run;
    /// which failure is shown follows macOS: OAuth's when agy was not found or
    /// not signed in, or when it is Transient (its attempt binding kept for
    /// last-good); agy's otherwise. With Tier 3 off the agy marker is never
    /// read. Turned off while the OAuth primary runs, no later step starts.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_oauth_tier_runs_only_when_allowed_and_picks_the_shown_failure() {
        let _guard = GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_gates(false, true, false);

        let calls = TierCalls::default();
        let fetched = tiered_fetch(
            &calls,
            Err(AgyFailure::NotFound),
            LocalAttempt::Success(orchestration_fetched("cli")),
            Ok(orchestration_fetched("oauth")),
            true,
            None,
            false,
        )
        .await
        .unwrap();
        assert_eq!(fetched.source, "oauth");
        assert_eq!(calls.counts(), (1, 0, 0, 1, 1, 0), "Tier 1 stays off; in_use is not asked");

        let scope_io = super::captured_test_support::FakeIo::new("tiers-transient");
        let binding = ProviderCacheBinding::primary(
            scope_io.scopes(&captured_key("oauth-acct")).0.expect("a test scope"),
        );
        let transient = ProviderFetchFailure::transient(
            "Antigravity network blip",
            Some(binding.clone()),
            crate::agent_usage::SafeTransportDiagnostic::from_facts(TransportErrorFacts::synthetic(
                true,
                false,
                TransportPhase::Request,
                None,
            )),
        );
        let calls = TierCalls::default();
        match tiered_fetch(&calls, Err(AgyFailure::Paused), LocalAttempt::RouteMiss, Err(transient), true, None, false)
            .await
        {
            Err(ProviderFetchFailure::Transient { display, attempt_binding, .. }) => {
                assert_eq!(display, "Antigravity network blip");
                assert_eq!(attempt_binding, Some(binding));
            }
            other => panic!("expected the OAuth Transient failure, got {other:?}"),
        }
        assert_eq!(calls.counts(), (1, 0, 0, 1, 1, 0));

        let oauth_terminal = || Err(ProviderFetchFailure::terminal(ANTIGRAVITY_UNCONFIGURED_ERROR));
        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::Paused), LocalAttempt::RouteMiss, oauth_terminal(), true, None, false)
                .await,
        );
        assert_eq!(shown, AGY_PAUSED_MESSAGE, "agy ran and failed: its failure is the answer");
        assert_eq!(calls.in_use.get(), 0, "agy's own failure: in_use is not asked");
        // No trace of Antigravity: the sentinel stays (the case with a trace
        // is `an_unconfigured_oauth_failure_yields_to_the_cli_message_when_in_use`).
        for quiet in [AgyFailure::NotFound, AgyFailure::NotSignedIn] {
            let calls = TierCalls::default();
            let shown = terminal_display(
                tiered_fetch(&calls, Err(quiet), LocalAttempt::RouteMiss, oauth_terminal(), false, None, false).await,
            );
            assert_eq!(shown, ANTIGRAVITY_UNCONFIGURED_ERROR, "the OAuth failure says what to do");
            assert_eq!(calls.marker.get(), 0, "Tier 3 off: no marker read");
        }

        // Turned off while the primary runs: the step finishes, none starts.
        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(
                &calls,
                Err(AgyFailure::NotFound),
                LocalAttempt::RouteMiss,
                Ok(orchestration_fetched("oauth")),
                true,
                Some("m"),
                true,
            )
            .await,
        );
        assert_eq!(shown, ANTIGRAVITY_LOCAL_ONLY_ERROR);
        assert_eq!(calls.counts(), (1, 0, 0, 1, 0, 0));
        reset_gates();
    }

    /// Tier 2 on, agy not found or not signed in, and the OAuth route ends in
    /// the unconfigured sentinel: with Antigravity on this PC (`in_use` true)
    /// the card shows the same CLI message the Tier-2-off path gives, rather
    /// than hiding behind the sentinel; with no trace the sentinel stays. Any
    /// other Terminal OAuth failure, and a Transient one even with the
    /// sentinel's text, is shown unchanged without asking `in_use`.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn an_unconfigured_oauth_failure_yields_to_the_cli_message_when_in_use() {
        let _guard = GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let unconfigured = || Err(ProviderFetchFailure::terminal(ANTIGRAVITY_UNCONFIGURED_ERROR));
        set_gates(false, true, false);

        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotFound), LocalAttempt::RouteMiss, unconfigured(), true, None, false)
                .await,
        );
        assert_eq!(shown, ANTIGRAVITY_CLI_REQUIRED_ERROR);
        assert_eq!(calls.counts(), (1, 0, 1, 1, 1, 0), "in_use asked once, after OAuth");

        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotSignedIn), LocalAttempt::RouteMiss, unconfigured(), true, None, false)
                .await,
        );
        assert_eq!(shown, ANTIGRAVITY_CLI_NOT_SIGNED_IN_ERROR);
        assert_eq!(calls.in_use.get(), 1);

        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotFound), LocalAttempt::RouteMiss, unconfigured(), false, None, false)
                .await,
        );
        assert_eq!(shown, ANTIGRAVITY_UNCONFIGURED_ERROR, "no trace: the card stays hidden");
        assert_eq!(calls.counts(), (1, 0, 1, 1, 1, 0));

        // Control: any other Terminal OAuth failure is shown as is.
        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(
                &calls,
                Err(AgyFailure::NotFound),
                LocalAttempt::RouteMiss,
                Err(ProviderFetchFailure::terminal(ANTIGRAVITY_UNREADABLE_ERROR)),
                true,
                None,
                false,
            )
            .await,
        );
        assert_eq!(shown, ANTIGRAVITY_UNREADABLE_ERROR);
        assert_eq!(calls.in_use.get(), 0, "not the sentinel: in_use is not asked");

        // A Transient failure is never the sentinel, whatever its text.
        let calls = TierCalls::default();
        match tiered_fetch(
            &calls,
            Err(AgyFailure::NotFound),
            LocalAttempt::RouteMiss,
            Err(orchestration_transient(ANTIGRAVITY_UNCONFIGURED_ERROR)),
            true,
            None,
            false,
        )
        .await
        {
            Err(ProviderFetchFailure::Transient { display, .. }) => {
                assert_eq!(display, ANTIGRAVITY_UNCONFIGURED_ERROR);
            }
            other => panic!("expected the OAuth Transient failure, got {other:?}"),
        }
        assert_eq!(calls.in_use.get(), 0);

        // Tier 1 on and the local route missed too: the local-only message.
        set_gates(true, true, false);
        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotFound), LocalAttempt::RouteMiss, unconfigured(), true, None, false)
                .await,
        );
        assert_eq!(shown, ANTIGRAVITY_LOCAL_ONLY_ERROR);
        assert_eq!(calls.counts(), (1, 1, 1, 1, 1, 0));
        assert_eq!(*calls.order.borrow(), ["local", "agy"], "the local route ran once, before agy");
        reset_gates();
    }

    /// Plan E through the whole routing: a failed OAuth route is replaced by
    /// the bound account only with Tiers 2 and 3 both on and a matching post
    /// marker; with either off the marker is not even read.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn bound_substitution_in_the_tiers_needs_both_gates() {
        let _guard = GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let oauth_terminal = || Err(ProviderFetchFailure::terminal("oauth terminal"));
        for (remote, captured) in [(true, false), (false, true)] {
            set_gates(false, remote, captured);
            let calls = TierCalls::default();
            let result =
                tiered_fetch(&calls, Err(AgyFailure::NotFound), LocalAttempt::RouteMiss, oauth_terminal(), true, Some("m"), false)
                    .await;
            assert!(result.is_err(), "remote {remote}, captured {captured}");
            assert_eq!(calls.marker.get(), 0, "remote {remote}, captured {captured}");
        }
        set_gates(false, true, true);
        let calls = TierCalls::default();
        let fetched =
            tiered_fetch(&calls, Err(AgyFailure::NotFound), LocalAttempt::RouteMiss, oauth_terminal(), true, Some("m"), false)
                .await
                .expect("the bound account substitutes");
        assert_eq!(fetched.source, "oauth");
        assert_eq!(fetched.agy_login_marker.as_deref(), Some("m"));
        assert_eq!(calls.counts(), (1, 0, 0, 1, 1, 1));
        // A changed login at the decision point: no substitution.
        let calls = TierCalls::default();
        let shown = terminal_display(
            tiered_fetch(&calls, Err(AgyFailure::NotFound), LocalAttempt::RouteMiss, oauth_terminal(), true, Some("other"), false)
                .await,
        );
        assert_eq!(shown, "oauth terminal");
        reset_gates();
    }

    /// Every gate defaults to off, and every malformed input turns it off.
    #[test]
    fn gates_default_off_and_fail_closed() {
        // A runtime check (not `const`), so flipping a default fails a test
        // rather than the build.
        assert!(!std::hint::black_box(REMOTE_FALLBACK_DEFAULT), "remote routes default to off");
        assert!(!std::hint::black_box(LOCAL_IDE_RPC_DEFAULT), "local IDE RPC defaults to off");
        assert!(!std::hint::black_box(CAPTURED_ACCOUNTS_DEFAULT), "captured accounts default to off");
        let _guard = GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        type Setter = fn(Option<&[u8]>) -> Result<Value, String>;
        let gates: [(Setter, fn() -> bool, &str); 3] = [
            (set_remote_fallback, remote_fallback_allowed, REMOTE_FALLBACK_INVALID_JSON),
            (set_local_ide_rpc, local_ide_rpc_allowed, LOCAL_IDE_RPC_INVALID_JSON),
            (
                set_captured_accounts_enabled,
                captured_accounts_allowed,
                CAPTURED_ACCOUNTS_ENABLED_INVALID_JSON,
            ),
        ];
        for (set, allowed, code) in gates {
            for bad in [&b"{"[..], b"[]", br#"{"allowed":"yes"}"#, br#"{}"#, b"\xff"] {
                set(Some(br#"{"allowed":true}"#)).unwrap();
                assert!(allowed());
                assert_eq!(set(Some(bad)).unwrap_err(), code);
                assert!(!allowed());
            }
            set(Some(br#"{"allowed":true}"#)).unwrap();
            assert_eq!(set(None).unwrap(), json!({ "allowed": false }));
            assert!(!allowed());
        }
        reset_gates();
    }

    /// Tier 3 off (the default): capture, automatic capture and a captured
    /// fetch answer their fixed refusal before the IO seam is touched: no
    /// Credential Manager call, no scan, no request. Control: with the gate
    /// on the same fake is reached.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_captured_gate_blocks_every_entry_point_before_any_io() {
        let _guard = GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reset_gates();
        assert!(!captured_accounts_allowed());
        let io = super::captured_test_support::FakeIo::new("tier3-gate");
        let cache = super::captured_test_support::new_token_cache();
        assert_eq!(capture_gated(&io, &cache).await, Err(CaptureError::Disabled));
        assert_eq!(auto_capture_gated(&io, &cache, &[]).await, Err(CaptureError::Disabled));
        let shown = terminal_display(
            fetch_captured_gated(&io, &cache, &captured_key("sub-a"), "a@example.com", Utc::now()).await,
        );
        assert_eq!(shown, CAPTURED_ACCOUNTS_DISABLED_ERROR);
        assert!(shown.contains("Multi-account capture & polling"));
        assert!(io.events.borrow().is_empty(), "{:?}", io.events.borrow());
        assert!(io.cred_calls.borrow().is_empty());
        assert_eq!((io.network_calls(), io.artifact_calls.get()), (0, 0));
        assert_eq!(CaptureError::Disabled.code(), "captured_accounts_disabled");

        // Control: on, the fake's (absent) agy login is read.
        set_captured_accounts_enabled(Some(br#"{"allowed":true}"#)).unwrap();
        assert_eq!(capture_gated(&io, &cache).await, Err(CaptureError::AgyNotSignedIn));
        assert!(!io.cred_calls.borrow().is_empty());
        reset_gates();
    }

    /// The "in use" signals are existence checks on the three fixed places; a
    /// bare profile has none.
    #[test]
    fn antigravity_in_use_reads_only_existence() {
        let root = std::env::temp_dir().join(format!(
            "tokenbar-antigravity-in-use-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let creds = root.join("gemini").join("oauth_creds.json");
        let local_app_data = root.join("LocalAppData");
        let program_files = root.join("ProgramFiles");
        let bin = root.join("bin");
        std::fs::create_dir_all(creds.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let path_env = bin.clone().into_os_string();
        let in_use = |creds: Option<&Path>, path: Option<&std::ffi::OsStr>| {
            antigravity_in_use_with(
                creds,
                Some(local_app_data.as_os_str()),
                Some(program_files.as_os_str()),
                path,
            )
        };

        assert!(!in_use(Some(&creds), Some(&path_env)), "a bare profile");
        std::fs::write(&creds, b"").unwrap();
        assert!(in_use(Some(&creds), Some(&path_env)), "the shared creds file");
        assert!(!in_use(None, Some(&path_env)));

        let ide = program_files
            .join("Antigravity")
            .join("resources/bin/language_server.exe");
        std::fs::create_dir_all(ide.parent().unwrap()).unwrap();
        std::fs::write(&ide, b"").unwrap();
        assert!(in_use(None, None), "the IDE where the client scan looks");
        std::fs::remove_file(&ide).unwrap();
        assert!(!in_use(None, None));

        std::fs::write(bin.join("agy.exe"), b"").unwrap();
        assert!(in_use(None, Some(&path_env)), "agy.exe where the agy route looks");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn orchestration_local_success_and_primary_terminal_do_not_call_later_routes() {
        let primary_calls = std::cell::Cell::new(0);
        let secondary_calls = std::cell::Cell::new(0);
        let local = fetch_with(
            || async { LocalAttempt::Success(orchestration_fetched("cli")) },
            || async {
                primary_calls.set(primary_calls.get() + 1);
                PrimaryAttempt::<()>::FinalFailure(ProviderFetchFailure::terminal("unexpected"))
            },
            |_: ()| async {
                secondary_calls.set(secondary_calls.get() + 1);
                Ok(orchestration_fetched("secondary"))
            },
        )
        .await
        .unwrap();
        assert_eq!(local.source, "cli");
        assert_eq!(primary_calls.get(), 0);
        assert_eq!(secondary_calls.get(), 0);

        let failure = fetch_with(
            || async { LocalAttempt::RouteMiss },
            || async {
                PrimaryAttempt::<()>::FinalFailure(ProviderFetchFailure::terminal("primary 401"))
            },
            |_: ()| async {
                secondary_calls.set(secondary_calls.get() + 1);
                Ok(orchestration_fetched("secondary"))
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            failure,
            ProviderFetchFailure::Terminal { ref display } if display == "primary 401"
        ));
        assert_eq!(secondary_calls.get(), 0);
    }

    #[tokio::test]
    async fn orchestration_primary_forbidden_uses_secondary_result() {
        let success = fetch_with(
            || async { LocalAttempt::RouteMiss },
            || async { PrimaryAttempt::Forbidden(()) },
            |()| async { Ok(orchestration_fetched("secondary")) },
        )
        .await
        .unwrap();
        assert_eq!(success.source, "secondary");

        let transient = fetch_with(
            || async { LocalAttempt::RouteMiss },
            || async { PrimaryAttempt::Forbidden(()) },
            |()| async { Err(orchestration_transient("secondary transient")) },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            transient,
            ProviderFetchFailure::Transient { ref display, .. }
                if display == "secondary transient"
        ));

        let terminal = fetch_with(
            || async { LocalAttempt::RouteMiss },
            || async { PrimaryAttempt::Forbidden(()) },
            |()| async { Err(ProviderFetchFailure::terminal("secondary terminal")) },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            terminal,
            ProviderFetchFailure::Terminal { ref display }
                if display == "secondary terminal"
        ));
    }

    #[tokio::test]
    async fn orchestration_schema_and_transient_precedence_is_fail_closed() {
        let schema_recovered = fetch_with(
            || async { LocalAttempt::RouteMiss },
            || async {
                PrimaryAttempt::SchemaContradiction {
                    context: (),
                    failure: ProviderFetchFailure::terminal("primary schema"),
                }
            },
            |()| async { Ok(orchestration_fetched("secondary")) },
        )
        .await
        .unwrap();
        assert_eq!(schema_recovered.source, "secondary");

        let schema_stays_terminal = fetch_with(
            || async { LocalAttempt::RouteMiss },
            || async {
                PrimaryAttempt::SchemaContradiction {
                    context: (),
                    failure: ProviderFetchFailure::terminal("primary schema"),
                }
            },
            |()| async { Err(orchestration_transient("secondary transient")) },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            schema_stays_terminal,
            ProviderFetchFailure::Terminal { ref display } if display == "primary schema"
        ));

        let transient_recovered = fetch_with(
            || async { LocalAttempt::RouteMiss },
            || async { PrimaryAttempt::Transient(()) },
            |()| async { Ok(orchestration_fetched("secondary")) },
        )
        .await
        .unwrap();
        assert_eq!(transient_recovered.source, "secondary");

        let transient_then_terminal = fetch_with(
            || async { LocalAttempt::RouteMiss },
            || async { PrimaryAttempt::Transient(()) },
            |()| async { Err(ProviderFetchFailure::terminal("secondary terminal")) },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            transient_then_terminal,
            ProviderFetchFailure::Terminal { ref display }
                if display == "secondary terminal"
        ));

        let both_transient = fetch_with(
            || async { LocalAttempt::RouteMiss },
            || async { PrimaryAttempt::Transient(()) },
            |()| async { Err(orchestration_transient("secondary transient")) },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            both_transient,
            ProviderFetchFailure::Transient { ref display, .. }
                if display == "secondary transient"
        ));
    }

    fn checkpoint_at(
        target: Option<RefreshCheckpoint>,
    ) -> impl FnMut(RefreshCheckpoint) -> Result<(), ProviderFetchFailure> {
        move |checkpoint| {
            if Some(checkpoint) == target {
                Err(ProviderFetchFailure::terminal("injected crash"))
            } else {
                Ok(())
            }
        }
    }

    async fn test_refresh_response(
        refresh_token: String,
        _attempt_binding: ProviderCacheBinding,
    ) -> Result<Value, ProviderFetchFailure> {
        assert_eq!(refresh_token, "antigravity-old-refresh");
        Ok(json!({
            "access_token": "antigravity-new-access",
            "refresh_token": "antigravity-new-refresh",
            "expires_in": 3600
        }))
    }

    fn setup_refresh(tag: &str) -> (TestRefreshScope, PathBuf, AccountScope, Vec<u8>, String) {
        let scope = TestRefreshScope::new("antigravity", tag);
        let path = scope.root().join("antigravity/oauth_creds.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&json!({
                "access_token": "antigravity-old-access",
                "refresh_token": "antigravity-old-refresh",
                "expiry_date": 0
            }))
            .unwrap(),
        )
        .unwrap();
        let location = remote_scope_location(&path).unwrap();
        let old_scope = scope
            .resolve_current("google-oauth-creds", &location, b"antigravity-old-refresh")
            .unwrap();
        let metadata = scope.metadata_bytes();
        (scope, path, old_scope, metadata, location)
    }

    async fn run_refresh(
        scope: &TestRefreshScope,
        path: &Path,
        crash: Option<RefreshCheckpoint>,
    ) -> Result<(Value, String, AccountScope, Option<ProviderCacheBinding>), ProviderFetchFailure>
    {
        let now = DateTime::parse_from_rfc3339("2026-07-17T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        refresh_access_token_with(
            path,
            now,
            scope,
            test_refresh_response,
            |creds| write_creds_atomic(path, creds),
            checkpoint_at(crash),
        )
        .await
    }

    fn stored_refresh_token(path: &Path) -> String {
        let credentials = load_remote_credentials(path).unwrap();
        std::str::from_utf8(remote_refresh_marker(&credentials).unwrap())
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn refresh_rejects_concurrent_account_switch_without_touching_b() {
        const B_BYTES: &[u8] = br#"{
  "access_token": "account-b-access",
  "refresh_token": "account-b-refresh",
  "id_token": "account-b-id",
  "expiry_date": 4102444800000,
  "sibling": {"writer": "b", "revision": 2}
}
"#;
        let (scope, path, _, before, _) = setup_refresh("antigravity-target-switch");
        let request_path = path.clone();
        let now = DateTime::parse_from_rfc3339("2026-07-17T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let failure = refresh_access_token_with(
            &path,
            now,
            &scope,
            move |refresh_token, _attempt_binding| async move {
                assert_eq!(refresh_token, "antigravity-old-refresh");
                std::fs::write(&request_path, B_BYTES).unwrap();
                Ok(json!({
                    "access_token": "antigravity-new-access",
                    "refresh_token": "antigravity-new-refresh"
                }))
            },
            |_| -> std::io::Result<()> {
                panic!("target mismatch must not reach credential persistence")
            },
            checkpoint_at(None),
        )
        .await
        .unwrap_err();

        assert!(matches!(failure, ProviderFetchFailure::Terminal { .. }));
        let stored_bytes = std::fs::read(&path).unwrap();
        assert_eq!(stored_bytes, B_BYTES);
        assert!(!String::from_utf8_lossy(&stored_bytes).contains("antigravity-new"));
        let stored = load_remote_credentials(&path).unwrap();
        assert_eq!(stored["access_token"], "account-b-access");
        assert_eq!(stored["refresh_token"], "account-b-refresh");
        assert_eq!(stored["id_token"], "account-b-id");
        assert_eq!(stored["sibling"]["writer"], "b");
        assert_eq!(scope.metadata_bytes(), before);
        scope.cleanup();
    }

    #[tokio::test]
    async fn refresh_patches_unchanged_target_and_preserves_current_root_siblings() {
        let (scope, path, old_scope, _, location) = setup_refresh("antigravity-target-unchanged");
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&json!({
                "access_token": "antigravity-old-access",
                "refresh_token": "antigravity-old-refresh",
                "id_token": "antigravity-old-id",
                "expiry_date": 0,
                "stale_only": "must-not-return"
            }))
            .unwrap(),
        )
        .unwrap();
        let current = json!({
            "access_token": "concurrent-access",
            "refresh_token": "antigravity-old-refresh",
            "id_token": "concurrent-id",
            "expiry_date": 0,
            "token_type": "current-writer",
            "sibling": {"writer": "antigravity-cli", "revision": 2},
            "unrelated": [1, 2, 3]
        });
        let current_bytes = serde_json::to_vec_pretty(&current).unwrap();
        let request_path = path.clone();
        let now = DateTime::parse_from_rfc3339("2026-07-17T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let (refreshed, access_token, scope_outcome, cache_binding) = refresh_access_token_with(
            &path,
            now,
            &scope,
            move |refresh_token, _attempt_binding| async move {
                assert_eq!(refresh_token, "antigravity-old-refresh");
                std::fs::write(&request_path, current_bytes).unwrap();
                Ok(json!({
                    "access_token": "antigravity-new-access",
                    "refresh_token": "antigravity-new-refresh",
                    "id_token": "antigravity-new-id",
                    "expires_in": 3600,
                    "token_type": "provider-response"
                }))
            },
            |credentials| write_creds_atomic(&path, credentials),
            checkpoint_at(None),
        )
        .await
        .unwrap();

        assert_eq!(access_token, "antigravity-new-access");
        assert_eq!(scope_outcome, old_scope);
        assert_eq!(
            cache_binding,
            Some(ProviderCacheBinding::primary(old_scope.clone()))
        );
        let stored = load_remote_credentials(&path).unwrap();
        assert_eq!(refreshed, stored);
        assert_eq!(stored["access_token"], "antigravity-new-access");
        assert_eq!(stored["refresh_token"], "antigravity-new-refresh");
        assert_eq!(stored["id_token"], "antigravity-new-id");
        assert_eq!(
            stored["expiry_date"].as_f64(),
            Some(now.timestamp_millis() as f64 + 3_600_000.0)
        );
        assert_eq!(stored["token_type"], "current-writer");
        assert_eq!(stored["sibling"]["writer"], "antigravity-cli");
        assert_eq!(stored["sibling"]["revision"], 2);
        assert_eq!(stored["unrelated"], json!([1, 2, 3]));
        assert!(stored.get("stale_only").is_none());
        assert_eq!(
            scope
                .resolve_current("google-oauth-creds", &location, b"antigravity-new-refresh",)
                .unwrap(),
            old_scope
        );
        scope.cleanup();
    }

    #[tokio::test]
    async fn refresh_rejects_concurrent_logout_removal_and_malformed_root_without_restoring_a() {
        const LOGGED_OUT_BYTES: &[u8] = br#"{
  "sibling": {"writer": "logout", "revision": 2}
}
"#;
        const MALFORMED_BYTES: &[u8] = b"{not-json";
        let cases: [(&str, Option<&[u8]>); 3] = [
            ("logout", Some(LOGGED_OUT_BYTES)),
            ("removed", None),
            ("malformed", Some(MALFORMED_BYTES)),
        ];

        for (case, current_bytes) in cases {
            let (scope, path, _, before, _) = setup_refresh(&format!("antigravity-target-{case}"));
            let request_path = path.clone();
            let now = DateTime::parse_from_rfc3339("2026-07-17T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc);

            let failure = refresh_access_token_with(
                &path,
                now,
                &scope,
                move |refresh_token, _attempt_binding| async move {
                    assert_eq!(refresh_token, "antigravity-old-refresh");
                    if let Some(bytes) = current_bytes {
                        std::fs::write(&request_path, bytes).unwrap();
                    } else {
                        std::fs::remove_file(&request_path).unwrap();
                    }
                    Ok(json!({
                        "access_token": "antigravity-new-access",
                        "refresh_token": "antigravity-new-refresh"
                    }))
                },
                |_| -> std::io::Result<()> {
                    panic!("missing or malformed target must not reach credential persistence")
                },
                checkpoint_at(None),
            )
            .await
            .unwrap_err();

            assert!(matches!(failure, ProviderFetchFailure::Terminal { .. }));
            assert_eq!(scope.metadata_bytes(), before);
            if let Some(expected) = current_bytes {
                let stored = std::fs::read(&path).unwrap();
                assert_eq!(stored, expected);
                assert!(!String::from_utf8_lossy(&stored).contains("antigravity-new"));
            } else {
                assert!(!path.exists());
            }
            scope.cleanup();
        }
    }

    #[tokio::test]
    async fn refresh_crash_boundaries_and_scope_gate_use_production_sequence() {
        for boundary in [
            RefreshCheckpoint::Reloaded,
            RefreshCheckpoint::NetworkReturned,
            RefreshCheckpoint::MetadataHandled,
            RefreshCheckpoint::CredentialsPersisted,
        ] {
            let (scope, path, old_scope, before, location) = setup_refresh("antigravity-crash");
            let failure = run_refresh(&scope, &path, Some(boundary))
                .await
                .unwrap_err();
            assert!(matches!(
                failure,
                ProviderFetchFailure::Terminal { ref display } if display == "injected crash"
            ));
            assert_eq!(
                stored_refresh_token(&path),
                if boundary == RefreshCheckpoint::CredentialsPersisted {
                    "antigravity-new-refresh"
                } else {
                    "antigravity-old-refresh"
                }
            );
            if matches!(
                boundary,
                RefreshCheckpoint::Reloaded | RefreshCheckpoint::NetworkReturned
            ) {
                assert_eq!(scope.metadata_bytes(), before);
            } else {
                assert_ne!(scope.metadata_bytes(), before);
                assert_eq!(
                    scope
                        .resolve_current(
                            "google-oauth-creds",
                            &location,
                            b"antigravity-old-refresh",
                        )
                        .unwrap(),
                    old_scope
                );
                assert_eq!(
                    scope
                        .resolve_current(
                            "google-oauth-creds",
                            &location,
                            b"antigravity-new-refresh",
                        )
                        .unwrap(),
                    old_scope
                );
            }
            scope.cleanup();
        }

        let (scope, path, old_scope, before, location) = setup_refresh("antigravity-metadata-fail");
        scope.fail_metadata_save();
        let failure = run_refresh(&scope, &path, None).await.unwrap_err();
        assert!(matches!(failure, ProviderFetchFailure::Terminal { .. }));
        assert_eq!(scope.metadata_bytes(), before);
        assert_eq!(stored_refresh_token(&path), "antigravity-old-refresh");
        assert_eq!(
            scope
                .resolve_current("google-oauth-creds", &location, b"antigravity-old-refresh")
                .unwrap(),
            old_scope
        );
        scope.cleanup();

        let (scope, path, old_scope, _, location) = setup_refresh("antigravity-save-fail");
        let now = DateTime::parse_from_rfc3339("2026-07-17T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let (refreshed, access_token, scope_outcome, cache_binding) = refresh_access_token_with(
            &path,
            now,
            &scope,
            test_refresh_response,
            |_| Err(std::io::Error::other("injected save failure")),
            checkpoint_at(None),
        )
        .await
        .unwrap();
        assert_eq!(access_token, "antigravity-new-access");
        assert_eq!(remote_access_token(&refreshed).unwrap(), access_token);
        assert_eq!(scope_outcome, old_scope);
        assert_eq!(cache_binding, None);
        assert_eq!(stored_refresh_token(&path), "antigravity-old-refresh");
        assert_eq!(
            scope
                .resolve_current("google-oauth-creds", &location, b"antigravity-new-refresh")
                .unwrap(),
            old_scope
        );
        scope.cleanup();

        let (scope, path, old_scope, _, location) = setup_refresh("antigravity-success");
        let (_, _, scope_outcome, cache_binding) = run_refresh(&scope, &path, None).await.unwrap();
        assert_eq!(scope_outcome, old_scope);
        assert_eq!(
            cache_binding,
            Some(ProviderCacheBinding::primary(old_scope.clone()))
        );
        assert_eq!(
            scope
                .resolve_current("google-oauth-creds", &location, b"antigravity-new-refresh")
                .unwrap(),
            old_scope
        );
        scope.cleanup();
    }

    #[tokio::test]
    async fn refresh_transient_uses_lock_reloaded_binding_not_outer_binding() {
        let (scope, path, inner_scope, _, location) = setup_refresh("antigravity-lock-binding");
        let outer_scope = scope
            .resolve_current("google-oauth-creds", &location, b"outer-refresh-a")
            .unwrap();
        assert_ne!(outer_scope, inner_scope);
        let expected = ProviderCacheBinding::primary(inner_scope);
        let request_expected = expected.clone();
        let now = DateTime::parse_from_rfc3339("2026-07-17T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let failure = refresh_access_token_with(
            &path,
            now,
            &scope,
            move |refresh_token, attempt_binding| async move {
                assert_eq!(refresh_token, "antigravity-old-refresh");
                assert_eq!(attempt_binding, request_expected);
                Err(ProviderFetchFailure::transient(
                    "Antigravity token refresh failed. Retrying automatically.",
                    Some(attempt_binding),
                    crate::agent_usage::SafeTransportDiagnostic::from_facts(
                        TransportErrorFacts::synthetic(true, false, TransportPhase::Request, None),
                    ),
                ))
            },
            |credentials| write_creds_atomic(&path, credentials),
            checkpoint_at(None),
        )
        .await
        .unwrap_err();

        match failure {
            ProviderFetchFailure::Transient {
                attempt_binding, ..
            } => assert_eq!(attempt_binding, Some(expected)),
            ProviderFetchFailure::Terminal { .. } => panic!("timeout must remain transient"),
        }
        scope.cleanup();
    }

    // ── agy CLI route ───────────────────────────────────────────────────────

    /// Shape measured from `agy --print /usage --output-format json` on Windows
    /// (2026-09-23). The Gemini buckets carry the measured values; the brief
    /// that relayed the measurement elided the second group's buckets, so
    /// those two are illustrative (ids as on macOS).
    const AGY_WINDOWS_USAGE: &[u8] = br#"{
        "status": "SUCCESS",
        "response": "usage",
        "command": {
            "name": "usage",
            "data": {
                "description": "Quota usage",
                "groups": [
                    {
                        "name": "Gemini Models",
                        "description": "Gemini quota",
                        "buckets": [
                            {"id": "gemini-weekly", "name": "Weekly Limit Remaining", "description": "Weekly", "window": "weekly", "remaining_fraction": 0.8521391749382019, "reset_time": "2026-09-23T14:09:40Z"},
                            {"id": "gemini-5h", "name": "Five Hour Limit Remaining", "window": "5h", "remaining_fraction": 1, "reset_time": "2026-09-23T18:30:15Z"}
                        ]
                    },
                    {
                        "name": "Claude and GPT models",
                        "description": "Third-party quota",
                        "buckets": [
                            {"id": "3p-weekly", "name": "Weekly Limit Remaining", "window": "weekly", "remaining_fraction": 1, "reset_time": "2026-09-28T13:14:23Z"},
                            {"id": "3p-5h", "name": "Five Hour Limit Remaining", "window": "5h", "remaining_fraction": 1, "reset_time": "2026-09-23T18:30:15Z"}
                        ]
                    }
                ]
            }
        }
    }"#;

    /// agy `/usage` with a weekly bucket in use, an unused 5h bucket whose
    /// reset is Google's now (13:30:15Z) plus five hours, and a 5h bucket in
    /// use with a fixed reset.
    const AGY_ROLLING_5H_USAGE: &[u8] = br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
        {"name":"Gemini Models","buckets":[
          {"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.8,"reset_time":"2026-10-08T18:46:28Z"},
          {"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1,"reset_time":"2026-10-04T18:30:15Z"}
        ]},
        {"name":"Claude and GPT models","buckets":[
          {"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.6,"reset_time":"2026-10-04T16:00:00Z"}
        ]}]}}}"#;

    fn agy_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-09-23T06:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn parses_agy_usage_json_into_quota_windows() {
        let fetched = parse_agy_usage(AGY_WINDOWS_USAGE, agy_now()).unwrap();
        assert_eq!(fetched.source, "agy");
        assert!(fetched.identity.is_none());
        assert!(fetched.cache_binding.is_none());
        assert_eq!(fetched.windows.len(), 4);
        assert_eq!(
            fetched.windows[0].label_for_test(),
            "Gemini Models · Weekly Limit Remaining"
        );
        assert!((fetched.windows[0].remaining_for_test() - 85.21391749382019).abs() < 1e-9);
        assert_eq!(
            fetched.windows[0].pace_window_key_for_test(),
            Some("agy.gemini-weekly.v1")
        );
        assert_eq!(
            fetched.windows[2].label_for_test(),
            "Claude and GPT models · Weekly Limit Remaining"
        );
        let wire = serde_json::to_value(&fetched.windows[1]).unwrap();
        assert_eq!(wire["cardId"], "agy.gemini-5h.v1");
        let third_wire = serde_json::to_value(&fetched.windows[2]).unwrap();
        assert_eq!(third_wire["cardId"], "agy.3p-weekly.v1");
        // Only a bucket in use whose cycle has started declares a duration:
        // gemini-weekly (0.85). The fraction-1 buckets (both 5h, and 3p-weekly)
        // get none. Fraction-1 buckets were measured to be either rolling or
        // in a fixed chained phase; in this fixture the 3p-weekly reset is
        // fixed (about 2 days into its cycle: reset 2026-09-28T13:14:23Z minus 7 d, capture about 09-23T13:30:15Z). Either way they stay
        // LearningDuration until used.
        let durations: Vec<Option<i64>> = fetched
            .windows
            .iter()
            .map(|w| w.duration_seconds_for_test())
            .collect();
        assert_eq!(durations, [Some(7 * 86_400), None, None, None]);
        // Control: the same fixture without the `window` field leaves the
        // duration to be observed, as before.
        let without = std::str::from_utf8(AGY_WINDOWS_USAGE)
            .unwrap()
            .replace(r#""window": "weekly", "#, "")
            .replace(r#""window": "5h", "#, "");
        assert!(!without.contains(r#""window""#));
        let fetched = parse_agy_usage(without.as_bytes(), agy_now()).unwrap();
        assert!(fetched
            .windows
            .iter()
            .all(|w| w.duration_seconds_for_test().is_none()));
    }

    #[test]
    fn agy_usage_window_field_sets_the_duration() {
        let now = DateTime::parse_from_rfc3339("2026-10-03T06:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        // agy 1.2.16 `/usage` shape, measured on macOS 2026-10-03.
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

    /// macOS 71ccaff8 shape: an unused bucket's reset rolls with Google's
    /// clock, so it gets no contract at any skew; one in use keeps its.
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
        // [weekly in use, 5h unused and rolling, 5h in use]
        for offset in [-1, 0, 1] {
            assert_eq!(
                at(google_now + chrono::Duration::seconds(offset)),
                [Some(7 * 86_400), None, Some(5 * 3_600)],
                "clock offset {offset}s"
            );
        }
        // In use but read before its cycle start by this clock (a declared
        // window longer than the real one): none, or `valid_evidence` would
        // reject it as InvalidEvidence. 3p-5h resets 16:00, starts 11:00.
        let early = DateTime::parse_from_rfc3339("2026-10-04T10:59:59Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(at(early)[2], None, "3p-5h before its 11:00 cycle start");
        assert_eq!(at(early)[0], Some(7 * 86_400));
    }

    #[test]
    fn a_bucket_declares_a_duration_only_in_use_and_once_started() {
        let now = agy_now();
        let window = 5 * 3_600;
        let duration = |fraction: f64, reset_offset: Option<i64>, name: Option<&str>| {
            agy_bucket_window(
                "5h".to_string(),
                fraction,
                reset_offset.map(|o| now + chrono::Duration::seconds(o)),
                now,
                "agy.x.v1".to_string(),
                name,
            )
            .unwrap()
            .duration_seconds_for_test()
        };
        // In use: the cycle must have begun by now (`<=`, as the engine).
        assert_eq!(duration(0.5, Some(window - 1), Some("5h")), Some(window));
        assert_eq!(duration(0.5, Some(60), Some("5h")), Some(window));
        assert_eq!(duration(0.5, Some(window), Some("5h")), Some(window));
        assert_eq!(duration(0.5, Some(window + 1), Some("5h")), None);
        // Unused: never, whatever the reset.
        assert_eq!(duration(1.0, Some(60), Some("5h")), None);
        assert_eq!(duration(1.0, Some(window - 1), Some("5h")), None);
        // Case and whitespace of the window name do not matter.
        assert_eq!(duration(0.5, Some(60), Some(" 5H ")), Some(window));
        assert_eq!(duration(0.5, Some(60), Some("Weekly")), Some(7 * 86_400));
        // No reset, unknown window.
        assert_eq!(duration(0.5, None, Some("5h")), None);
        assert_eq!(duration(0.5, Some(60), Some("monthly")), None);
    }

    /// Measured on the Windows test machine, 2026-10-04/05, agy 1.2.16
    /// (5-min `/usage` samples, 91 of them). Unused buckets roll (fraction 1,
    /// reset = capture + window). First use fixes the reset at first use +
    /// window; no in-use segment ever rolled. After a 5h reset passes the
    /// bucket reads fraction 1 with the reset CHAINED to previous reset + 5h
    /// and fixed for ~30 min, then (22:07:50Z) rolls again with the reset
    /// jumping forward to 2026-10-05T03:07:52Z. The chained phase must not
    /// declare: its fixed reset is later abandoned (the 22:07:50Z jump), so a
    /// contract there would describe a cycle that does not complete (an
    /// inference from the measured jump, not itself measured). Fraction < 1 is
    /// the gate that separates it from the fixed in-use cycles.
    #[test]
    fn measured_agy_1_2_16_reset_phases_declare_only_when_in_use() {
        let at = |now: &str, id: &str, window: &str, fraction: f64, reset: &str| {
            let now = DateTime::parse_from_rfc3339(now).unwrap().with_timezone(&Utc);
            let body = format!(
                r#"{{"status":"SUCCESS","command":{{"name":"usage","data":{{"groups":[
                {{"name":"G","buckets":[{{"id":"{id}","name":"B","window":"{window}","remaining_fraction":{fraction},"reset_time":"{reset}"}}]}}]}}}}}}"#
            );
            parse_agy_usage(body.as_bytes(), now).unwrap().windows[0].duration_seconds_for_test()
        };
        // (a) chained phase: fraction 1, reset fixed at previous reset + 5h,
        // cycle started by our clock.
        assert_eq!(
            at("2026-10-04T21:47:00Z", "gemini-5h", "5h", 1.0, "2026-10-05T02:32:24Z"),
            None
        );
        // (b) in use, fixed resets (gemini-5h, gemini-weekly, 3p-weekly).
        let t = "2026-10-04T18:00:00Z";
        assert_eq!(at(t, "gemini-5h", "5h", 0.9995, "2026-10-04T21:32:24Z"), Some(18_000));
        assert_eq!(at(t, "gemini-weekly", "weekly", 0.9991, "2026-10-09T23:43:14Z"), Some(604_800));
        assert_eq!(at(t, "3p-weekly", "weekly", 0.9817, "2026-10-11T16:33:07Z"), Some(604_800));
        // (c) just back to rolling after the chained phase: reset jumped to
        // capture + 5h.
        assert_eq!(
            at("2026-10-04T22:07:50Z", "gemini-5h", "5h", 1.0, "2026-10-05T03:07:52Z"),
            None
        );
        // (d) before first use, rolling. (c) and (d) are stopped by the
        // cycle-start check (reset - 5h is after now), not the in-use gate.
        assert_eq!(
            at("2026-10-04T16:03:32Z", "gemini-5h", "5h", 1.0, "2026-10-04T21:03:38Z"),
            None
        );
        // (e) rolling, local clock 3 s ahead of the server (reset = now + 5h
        // - 3 s): the cycle "has started", so only the in-use gate stops it.
        assert_eq!(
            at("2026-10-04T16:03:32Z", "gemini-5h", "5h", 1.0, "2026-10-04T21:03:29Z"),
            None
        );
    }

    /// A non-string `window` costs only its own bucket the duration; the
    /// response still parses.
    #[test]
    fn a_non_string_window_does_not_fail_the_usage_response() {
        let now = DateTime::parse_from_rfc3339("2026-10-03T06:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let body = br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"G","buckets":[
              {"id":"a","name":"A","window":5,"remaining_fraction":0.5,"reset_time":"2026-10-03T07:43:34Z"},
              {"id":"b","name":"B","window":{"seconds":18000},"remaining_fraction":0.5,"reset_time":"2026-10-03T07:43:34Z"},
              {"id":"c","name":"C","window":"5h","remaining_fraction":0.5,"reset_time":"2026-10-03T07:43:34Z"}
            ]}]}}}"#;
        let durations: Vec<Option<i64>> = parse_agy_usage(body, now)
            .unwrap()
            .windows
            .iter()
            .map(|w| w.duration_seconds_for_test())
            .collect();
        assert_eq!(durations, [None, None, Some(5 * 3_600)]);
    }

    /// The measured phases (see the `/usage` test above) on the path where
    /// the duration actually survives: the captured account's
    /// `retrieveUserQuotaSummary`.
    #[test]
    fn measured_reset_phases_through_the_quota_summary() {
        let at = |now: &str, id: &str, window: &str, fraction: f64, reset: &str| {
            let now = DateTime::parse_from_rfc3339(now).unwrap().with_timezone(&Utc);
            let body = json!({ "groups": [{ "displayName": "G", "buckets": [
                { "bucketId": id, "displayName": "B", "remainingFraction": fraction,
                  "resetTime": reset, "window": window }
            ]}]});
            windows_from_quota_summary(&body.to_string(), now)[0].duration_seconds_for_test()
        };
        // Windows test machine, 2026-10-04/05, agy 1.2.16.
        // In use, fixed resets: contract.
        let t = "2026-10-04T18:00:00Z";
        assert_eq!(at(t, "gemini-5h", "5h", 0.9995, "2026-10-04T21:32:24Z"), Some(18_000));
        assert_eq!(at(t, "gemini-weekly", "weekly", 0.9991, "2026-10-09T23:43:14Z"), Some(604_800));
        assert_eq!(at(t, "3p-weekly", "weekly", 0.9817, "2026-10-11T16:33:07Z"), Some(604_800));
        // Chained phase, just back to rolling, before first use: none.
        assert_eq!(at("2026-10-04T21:47:00Z", "gemini-5h", "5h", 1.0, "2026-10-05T02:32:24Z"), None);
        assert_eq!(at("2026-10-04T22:07:50Z", "gemini-5h", "5h", 1.0, "2026-10-05T03:07:52Z"), None);
        assert_eq!(at("2026-10-04T16:03:32Z", "gemini-5h", "5h", 1.0, "2026-10-04T21:03:38Z"), None);
        // (c) and (d) above are stopped by the cycle-start check; this one,
        // rolling with the local clock 3 s ahead, only by the in-use gate.
        assert_eq!(at("2026-10-04T16:03:32Z", "gemini-5h", "5h", 1.0, "2026-10-04T21:03:29Z"), None);
    }

    #[test]
    fn rejects_agy_usage_without_valid_windows() {
        let now = Utc::now();
        let body = br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"bad","remaining_fraction":2.0}]}]}}}"#;
        assert!(parse_agy_usage(body, now).is_err());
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

    /// Counting fakes for one gated poll. `last_written` is what the credential
    /// read returns (`None` = absent); `unreadable` makes the read fail.
    #[derive(Default)]
    pub(super) struct AgyFakes {
        last_written: std::cell::Cell<Option<u64>>,
        unreadable: std::cell::Cell<bool>,
        resolves: std::cell::Cell<bool>,
        pub(super) credential_reads: std::cell::Cell<u32>,
        dns_probes: std::cell::Cell<u32>,
        pub(super) runs: std::cell::Cell<u32>,
    }

    impl AgyFakes {
        pub(super) fn signed_in(last_written: u64) -> Self {
            let fakes = Self::default();
            fakes.last_written.set(Some(last_written));
            fakes.resolves.set(true);
            fakes
        }

        /// `run` executes when (and only when) the runner is called, so it may
        /// change `last_written` the way agy rewriting its credential would.
        async fn poll(
            &self,
            latch: &AgyLatch,
            executable: Option<PathBuf>,
            run: impl FnOnce() -> Result<Vec<u8>, AgyRunFailure>,
        ) -> Result<Fetched, AgyFailure> {
            fetch_agy_cli_gated(
                agy_now(),
                executable,
                || {
                    self.credential_reads.set(self.credential_reads.get() + 1);
                    if self.unreadable.get() {
                        Err(CredentialUnreadable)
                    } else {
                        Ok(self.last_written.get())
                    }
                },
                latch,
                || {
                    self.dns_probes.set(self.dns_probes.get() + 1);
                    let resolves = self.resolves.get();
                    async move { resolves }
                },
                |_executable| {
                    self.runs.set(self.runs.get() + 1);
                    let result = run();
                    async move { result }
                },
            )
            .await
        }

        pub(super) async fn poll_with(
            &self,
            latch: &AgyLatch,
            run: impl FnOnce() -> Result<Vec<u8>, AgyRunFailure>,
        ) -> Result<Fetched, AgyFailure> {
            self.poll(latch, Some(std::env::temp_dir().join("agy.exe")), run)
                .await
        }
    }

    pub(super) fn agy_success() -> Result<Vec<u8>, AgyRunFailure> {
        Ok(AGY_WINDOWS_USAGE.to_vec())
    }

    /// The card carries the marker of the login it was fetched under: agy's
    /// credential as read BEFORE the run, not as the run left it.
    #[tokio::test]
    async fn agy_card_carries_the_login_marker_read_before_the_run() {
        let fakes = AgyFakes::signed_in(1);
        let fetched = fakes
            .poll_with(&AgyLatch::new(), || {
                fakes.last_written.set(Some(2));
                agy_success()
            })
            .await
            .expect("a parsed run is a card");
        assert_eq!(fetched.agy_login_marker.as_deref(), Some("1"));
        assert_eq!(fetched.agy_login_marker, agy_login_marker(Ok(Some(1))));
    }

    #[tokio::test]
    async fn agy_not_found_never_touches_the_credential() {
        let fakes = AgyFakes::signed_in(1);
        let latch = AgyLatch::new();
        let result = fakes.poll(&latch, None, agy_success).await;
        assert_eq!(result.unwrap_err(), AgyFailure::NotFound);
        assert_eq!(fakes.credential_reads.get(), 0);
        assert_eq!(fakes.runs.get(), 0);
    }

    #[tokio::test]
    async fn agy_without_a_readable_credential_is_never_spawned() {
        let latch = AgyLatch::new();

        let absent = AgyFakes::signed_in(1);
        absent.last_written.set(None);
        let result = absent.poll_with(&latch, agy_success).await;
        assert_eq!(result.unwrap_err(), AgyFailure::NotSignedIn);
        assert_eq!(absent.runs.get(), 0, "credential absent must not spawn agy");
        assert_eq!(absent.dns_probes.get(), 0);

        let unreadable = AgyFakes::signed_in(1);
        unreadable.unreadable.set(true);
        let result = unreadable.poll_with(&latch, agy_success).await;
        assert_eq!(result.unwrap_err(), AgyFailure::NotSignedIn);
        assert_eq!(unreadable.runs.get(), 0, "a failed read must fail closed");

        // Control: the same latch and runner do spawn with a credential, so
        // the zeros above are the gate and not a dead runner.
        let control = AgyFakes::signed_in(1);
        assert!(control.poll_with(&latch, agy_success).await.is_ok());
        assert_eq!(control.runs.get(), 1);
    }

    #[tokio::test]
    async fn agy_dns_refusal_does_not_spawn_and_does_not_latch() {
        let fakes = AgyFakes::signed_in(1);
        let latch = AgyLatch::new();
        fakes.resolves.set(false);
        let refused = fakes.poll_with(&latch, agy_success).await;
        assert_eq!(refused.unwrap_err(), AgyFailure::Offline);
        assert_eq!(
            fakes.runs.get(),
            0,
            "an unresolvable endpoint must not spawn agy"
        );

        fakes.resolves.set(true);
        assert!(fakes.poll_with(&latch, agy_success).await.is_ok());
        assert_eq!(
            fakes.runs.get(),
            1,
            "a refusal must not pause the next poll"
        );
    }

    #[tokio::test]
    async fn agy_failed_run_pauses_the_route_until_the_credential_changes() {
        let fakes = AgyFakes::signed_in(1);
        let latch = AgyLatch::new();
        let failed = fakes.poll_with(&latch, || Err(AgyRunFailure::Failed)).await;
        assert_eq!(failed.unwrap_err(), AgyFailure::Paused);
        assert_eq!(fakes.runs.get(), 1);

        let paused = fakes.poll_with(&latch, agy_success).await;
        assert_eq!(paused.unwrap_err(), AgyFailure::Paused);
        assert_eq!(fakes.runs.get(), 1, "a latched route must not spawn agy");
        assert_eq!(fakes.dns_probes.get(), 1, "the latch is checked before DNS");

        // Re-armed by a new credential state; a success clears the latch, so
        // the old state no longer blocks either.
        fakes.last_written.set(Some(2));
        assert!(fakes.poll_with(&latch, agy_success).await.is_ok());
        assert_eq!(fakes.runs.get(), 2);
        fakes.last_written.set(Some(1));
        assert!(fakes.poll_with(&latch, agy_success).await.is_ok());
        assert_eq!(fakes.runs.get(), 3, "success must clear the latch");
    }

    #[tokio::test]
    async fn agy_latch_keys_on_the_credential_as_the_failed_run_left_it() {
        let fakes = AgyFakes::signed_in(1);
        let latch = AgyLatch::new();
        let failed = fakes
            .poll_with(&latch, || {
                fakes.last_written.set(Some(2));
                Err(AgyRunFailure::Failed)
            })
            .await;
        assert_eq!(failed.unwrap_err(), AgyFailure::Paused);
        let paused = fakes.poll_with(&latch, agy_success).await;
        assert_eq!(paused.unwrap_err(), AgyFailure::Paused);
        assert_eq!(
            fakes.runs.get(),
            1,
            "a rewrite during the failed run must not re-arm"
        );

        fakes.last_written.set(Some(3));
        assert!(fakes.poll_with(&latch, agy_success).await.is_ok());
        assert_eq!(fakes.runs.get(), 2, "a later credential change re-arms");

        // A run that removes the credential: while it is gone the gate closes
        // the route; if the same credential comes back it is still latched.
        let removed = AgyFakes::signed_in(7);
        let latch = AgyLatch::new();
        let _ = removed
            .poll_with(&latch, || {
                removed.last_written.set(None);
                Err(AgyRunFailure::Failed)
            })
            .await;
        removed.last_written.set(Some(7));
        let paused = removed.poll_with(&latch, agy_success).await;
        assert_eq!(paused.unwrap_err(), AgyFailure::Paused);
        assert_eq!(removed.runs.get(), 1);
    }

    #[tokio::test]
    async fn agy_exit_zero_without_usable_usage_latches() {
        for body in [
            &b"Authentication required. Please visit the URL to log in"[..],
            br#"{"status":"ERROR"}"#,
            br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[]}}}"#,
        ] {
            let fakes = AgyFakes::signed_in(1);
            let latch = AgyLatch::new();
            let failed = fakes.poll_with(&latch, || Ok(body.to_vec())).await;
            assert_eq!(failed.unwrap_err(), AgyFailure::Paused);
            let paused = fakes.poll_with(&latch, agy_success).await;
            assert_eq!(paused.unwrap_err(), AgyFailure::Paused);
            assert_eq!(fakes.runs.get(), 1);
        }
    }

    #[tokio::test]
    async fn agy_spawn_that_created_no_process_does_not_latch() {
        let fakes = AgyFakes::signed_in(1);
        let latch = AgyLatch::new();
        let failed = fakes
            .poll_with(&latch, || Err(AgyRunFailure::NotStarted))
            .await;
        assert_eq!(failed.unwrap_err(), AgyFailure::NotStarted);
        assert!(fakes.poll_with(&latch, agy_success).await.is_ok());
        assert_eq!(fakes.runs.get(), 2);
    }

    async fn tier1_off() -> LocalAttempt {
        panic!("Tier 1 is off: the local route must not run")
    }

    async fn tier2_off() -> PrimaryAttempt<()> {
        panic!("Tier 2 is off: the OAuth route must not run")
    }

    async fn tier2_secondary_off(_: ()) -> Result<Fetched, ProviderFetchFailure> {
        panic!("Tier 2 is off: the OAuth route must not run")
    }

    fn marker_off() -> Option<String> {
        panic!("Tiers 2 and 3 are off: the marker must not be read")
    }

    /// What the card shows for an agy outcome with every gate off: the real
    /// routing, with every other route panicking if reached. The caller holds
    /// `GATES_TEST_LOCK` and has reset the gates.
    async fn shown_with_gates_off<AgyFuture>(
        agy: impl FnOnce() -> AgyFuture,
    ) -> Result<Fetched, ProviderFetchFailure>
    where
        AgyFuture: std::future::Future<Output = Result<Fetched, AgyFailure>>,
    {
        fetch_tiers(agy, tier1_off, || true, tier2_off, tier2_secondary_off, None, marker_off).await
    }

    /// The gated agy leg through the routing (gates off): a latched route
    /// names the pause without spawning; an absent credential is "not signed
    /// in" without spawning; the failing run itself already reports the
    /// pause; a working agy is the card.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_agy_leg_failures_reach_the_card() {
        let _guard = GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reset_gates();

        let fakes = AgyFakes::signed_in(1);
        let latch = AgyLatch::new();
        latch.set(Some((1, false)));
        let paused = shown_with_gates_off(|| fakes.poll_with(&latch, agy_success)).await;
        assert_eq!(
            terminal_display(paused),
            "Antigravity CLI quota check paused after a failed attempt. Restart Syrtis, or sign in to agy again, to retry."
        );
        assert_eq!(fakes.runs.get(), 0);

        let absent = AgyFakes::signed_in(1);
        absent.last_written.set(None);
        let latch = AgyLatch::new();
        let shown = shown_with_gates_off(|| absent.poll_with(&latch, agy_success)).await;
        assert_eq!(terminal_display(shown), ANTIGRAVITY_CLI_NOT_SIGNED_IN_ERROR);
        assert_eq!(absent.runs.get(), 0);

        let missing = AgyFakes::signed_in(1);
        let shown = shown_with_gates_off(|| missing.poll(&latch, None, agy_success)).await;
        assert_eq!(terminal_display(shown), ANTIGRAVITY_CLI_REQUIRED_ERROR);
        assert_eq!(missing.credential_reads.get(), 0);

        let failing = AgyFakes::signed_in(1);
        let failed = shown_with_gates_off(|| failing.poll_with(&latch, || Err(AgyRunFailure::Failed))).await;
        assert_eq!(terminal_display(failed), AGY_PAUSED_MESSAGE);

        let working = AgyFakes::signed_in(5);
        let fetched = shown_with_gates_off(|| working.poll_with(&latch, agy_success)).await.unwrap();
        assert_eq!(fetched.source, "agy");
    }

    /// A run that timed out (agy waiting for a browser sign-in, measured on a
    /// Windows host) latches like any failure, but says so: the card names the
    /// timeout and the likely sign-in wait instead of a generic failure. No
    /// timed re-arm: later polls on the same credential still do not spawn.
    /// A re-login (new `LastWritten`) re-arms. Control: a non-timeout failure
    /// keeps the generic paused message.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn a_timed_out_agy_run_latches_and_names_the_timeout() {
        let _guard = GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reset_gates();
        let fakes = AgyFakes::signed_in(7);
        let latch = AgyLatch::new();

        let first = fakes.poll_with(&latch, || Err(AgyRunFailure::TimedOut)).await;
        assert_eq!(first.unwrap_err(), AgyFailure::TimedOut);
        assert_eq!(fakes.runs.get(), 1);

        let shown = shown_with_gates_off(|| fakes.poll_with(&latch, agy_success)).await;
        assert_eq!(terminal_display(shown), AGY_TIMED_OUT_MESSAGE);
        assert_eq!(fakes.runs.get(), 1, "the same credential is not respawned after a timeout");

        // A re-login rewrites the credential and re-arms the route.
        fakes.last_written.set(Some(8));
        assert!(fakes.poll_with(&latch, agy_success).await.is_ok());
        assert_eq!(fakes.runs.get(), 2);

        // Control: a non-timeout failure keeps the generic pause.
        let failed = shown_with_gates_off(|| fakes.poll_with(&latch, || Err(AgyRunFailure::Failed))).await;
        assert_eq!(terminal_display(failed), AGY_PAUSED_MESSAGE);
        let still = shown_with_gates_off(|| fakes.poll_with(&latch, agy_success)).await;
        assert_eq!(terminal_display(still), AGY_PAUSED_MESSAGE);
    }

    #[test]
    fn agy_discovery_prefers_the_installer_location_then_one_absolute_exact_path_entry() {
        let root = std::env::temp_dir().join("agy-discovery-fixture");
        let local_app_data = root.join("LocalAppData");
        let installed = local_app_data.join("agy").join("bin").join("agy.exe");
        let tools = root.join("tools");
        let second = root.join("second");
        let shims = root.join("shims");
        let existing = [
            installed.clone(),
            tools.join("agy.exe"),
            second.join("agy.exe"),
            shims.join("agy.cmd"),
            shims.join("agy.bat"),
            // What empty, `.` and relative entries (and a relative
            // LOCALAPPDATA) would resolve to, present so skipping is observable.
            PathBuf::from("agy.exe"),
            Path::new(".").join("agy.exe"),
            Path::new("relative").join("agy.exe"),
            Path::new("LocalAppData")
                .join("agy")
                .join("bin")
                .join("agy.exe"),
        ];
        let is_file = |candidate: &Path| existing.iter().any(|file| file == candidate);
        let sep = if cfg!(windows) { ";" } else { ":" };
        let path_of = |dirs: &[&str]| std::ffi::OsString::from(dirs.join(sep));
        let untrusted = ["", "", ".", "relative", shims.to_str().unwrap()];
        let with_tools = path_of(
            &[
                &untrusted[..],
                &[tools.to_str().unwrap(), second.to_str().unwrap()],
            ]
            .concat(),
        );

        assert_eq!(
            agy_executable_from(Some(local_app_data.as_os_str()), Some(&with_tools), is_file),
            Some(installed.clone()),
            "the installer location wins over PATH"
        );
        assert_eq!(
            agy_executable_from(None, Some(&with_tools), is_file),
            Some(tools.join("agy.exe")),
            "only the first absolute PATH entry with agy.exe"
        );
        assert_eq!(
            agy_executable_from(
                Some(root.join("elsewhere").as_os_str()),
                Some(&with_tools),
                is_file
            ),
            Some(tools.join("agy.exe")),
            "a missing installer location falls back to PATH"
        );
        assert_eq!(
            agy_executable_from(
                Some(std::ffi::OsStr::new("LocalAppData")),
                Some(&with_tools),
                is_file
            ),
            Some(tools.join("agy.exe")),
            "a relative LOCALAPPDATA is not trusted"
        );
        assert_eq!(
            agy_executable_from(None, Some(&path_of(&untrusted)), is_file),
            None,
            "empty, `.`, relative entries and .cmd/.bat shims never match"
        );
        assert_eq!(agy_executable_from(None, None, is_file), None);
    }

    /// P2-1: one candidate rule for the installer location and PATH alike. A
    /// UNC or `\\?\UNC\` candidate is refused from its string, before any
    /// system call (the host is also `.invalid`, as a second guard). A symlink (a reparse point) is refused without being followed,
    /// and a refused installer location falls through to the next PATH entry,
    /// whose real file is accepted. Fixtures are temp files the test creates.
    #[cfg(windows)]
    #[test]
    fn agy_candidates_must_pass_the_trust_rule() {
        use crate::agent_storage_windows::{set_owner_for_test, TestOwner};
        for unc in [
            r"\\agy-test.invalid\share\agy\bin\agy.exe",
            r"\\?\UNC\agy-test.invalid\share\agy\bin\agy.exe",
        ] {
            assert!(!agy_candidate_trusted(Path::new(unc)), "{unc}");
        }
        let unc_path = std::ffi::OsString::from(r"\\agy-test.invalid\share\bin");
        assert_eq!(agy_executable_from(None, Some(&unc_path), agy_candidate_trusted), None);

        let root = std::env::temp_dir().join(format!("tb-agy-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let local_app_data = root.join("LocalAppData");
        let installed = local_app_data.join("agy").join("bin").join("agy.exe");
        let tools = root.join("tools");
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&tools).unwrap();
        let real = tools.join("agy.exe");
        std::fs::write(&real, b"MZ").unwrap();
        set_owner_for_test(&real, TestOwner::CurrentUser).unwrap();
        assert!(agy_candidate_trusted(&real), "control: the user's own file");

        std::os::windows::fs::symlink_file(&real, &installed).unwrap();
        assert!(installed.is_file(), "the existence check follows the link");
        assert!(!agy_candidate_trusted(&installed), "a symlink is refused");
        assert_eq!(
            agy_executable_from(
                Some(local_app_data.as_os_str()),
                Some(tools.as_os_str()),
                agy_candidate_trusted
            ),
            Some(real.clone()),
            "the refused installer location falls through to PATH"
        );
        assert_eq!(
            agy_executable_from(Some(local_app_data.as_os_str()), None, agy_candidate_trusted),
            None,
            "a refused candidate is not found"
        );
        // The in-use check stays an existence check: the link still counts.
        assert!(antigravity_in_use_with(None, Some(local_app_data.as_os_str()), None, None));
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Fakes for every captured-account boundary: Credential Manager, the
/// artifacts, the token endpoint, the scope store and the quota calls. Shared
/// with `agent_usage`'s tests, which compose captured accounts into cards.
///
/// The fake checks Credential Manager calls against the Win32 numbers
/// themselves (`1` = `CRED_TYPE_GENERIC`, `2` = `CRED_PERSIST_LOCAL_MACHINE`)
/// and the literal target prefix, never against this module's constants, so a
/// changed constant is caught rather than mirrored.
#[cfg(test)]
pub(crate) mod captured_test_support {
    use super::*;
    use crate::agent_account_scope::test_support::TestRefreshScope;
    use std::cell::{Cell, RefCell};

    pub(crate) const AUD: &str = "111111111111-agy.apps.googleusercontent.com";
    pub(crate) const OTHER: &str = "222222222222-other.apps.googleusercontent.com";
    pub(crate) const PREFIX: &str = "com.nyanako.tokenbar.antigravity-account:";
    pub(crate) const WIN32_CRED_TYPE_GENERIC: u32 = 1;
    pub(crate) const WIN32_CRED_PERSIST_LOCAL_MACHINE: u32 = 2;

    pub(crate) fn secret(fill: char) -> String {
        format!("GOCSPX-{}", fill.to_string().repeat(28))
    }

    pub(crate) fn jwt(claims: Value) -> String {
        format!(
            "e30.{}.sig",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string())
        )
    }

    /// agy's Windows blob: raw UTF-8 JSON, the shape the device probe saw.
    pub(crate) fn agy_item(refresh_token: &str, claims: Option<Value>) -> Vec<u8> {
        let mut login = json!({
            "token": {
                "access_token": "ya29.stored",
                "token_type": "Bearer",
                "refresh_token": refresh_token,
                "expiry": "2026-10-02T00:00:00Z",
            },
            "auth_method": "oauth",
        });
        if let Some(claims) = claims {
            login["id_token"] = Value::String(jwt(claims));
        }
        login.to_string().into_bytes()
    }

    pub(crate) fn stored_value(
        refresh_token: &str,
        client_id: &str,
        client_secret: &str,
    ) -> Vec<u8> {
        encode_stored(&StoredCredential {
            refresh_token: refresh_token.to_string(),
            client: OAuthClient {
                id: client_id.to_string(),
                secret: client_secret.to_string(),
            },
        })
    }

    /// `(refresh_token, client_id, client_secret)` of a stored blob.
    pub(crate) fn decode_value(value: &[u8]) -> (String, String, String) {
        let stored = decode_stored(value).expect("a decodable stored value");
        (stored.refresh_token, stored.client.id, stored.client.secret)
    }

    pub(crate) fn token_ok(access_token: &str, extra: Value) -> (u16, String) {
        let mut body =
            json!({ "access_token": access_token, "expires_in": 3599, "token_type": "Bearer" });
        if let (Some(body), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            body.extend(extra.clone());
        }
        (200, body.to_string())
    }

    type TokenFn = Box<dyn Fn(&OAuthClient, &str) -> Result<(u16, String), ProviderFetchFailure>>;

    /// One recorded write: `(target, type, persist, blob)`.
    pub(crate) type Write = (String, u32, u32, Vec<u8>);

    /// How agy's credential read ends when it is not simply found or absent.
    #[derive(Clone, Copy)]
    pub(crate) enum AgyRead {
        NotFound,
        Failed,
    }

    pub(crate) struct FakeIo {
        pub agy_item: Option<Vec<u8>>,
        /// When set, agy's read ends this way instead of following `agy_item`.
        pub agy_read: Option<AgyRead>,
        /// The target `agy_item` / `agy_read` answer for; agy's other targets
        /// are absent. Defaults to the current agy's target.
        pub agy_target: &'static str,
        pub agy_last_written: Result<Option<u64>, ()>,
        pub artifacts: Vec<Vec<u8>>,
        /// The fake Credential Manager: key (target minus prefix) → blob.
        pub items: RefCell<BTreeMap<String, Vec<u8>>>,
        pub write_fails: bool,
        pub token: TokenFn,
        pub cred_calls: RefCell<Vec<CredCall>>,
        /// Every boundary crossing in order, without secrets: `read <target>`,
        /// `write <target>`, `delete <target>`, `scan`, `token`, `quota`.
        pub events: RefCell<Vec<String>>,
        /// `(client_id, client_secret, refresh_token)` per token request.
        pub token_calls: RefCell<Vec<(String, String, String)>>,
        pub artifact_calls: Cell<usize>,
        pub quota_calls: Cell<usize>,
        /// When set, `quota` fails terminally with this display text.
        pub quota_terminal: Option<&'static str>,
        pub scope: TestRefreshScope,
        /// What `registered_accounts` lists.
        pub registered_accounts: Vec<CapturedAccount>,
        /// Keys `is_registered` answers false for; every other key is
        /// registered, so tests that never remove need not list theirs.
        pub unregistered: RefCell<std::collections::BTreeSet<String>>,
        /// A Remove (registry drop, then credential delete: the C# order)
        /// that lands while the token request for this key is in flight.
        pub remove_during_token_post: Option<String>,
        /// A Remove that lands while the write-back for this key is in
        /// flight, before the written item is stored.
        pub remove_during_write: Option<String>,
        /// Holds the first token request or quota call made with `credential`
        /// until released, so a test can act while a poll is in flight.
        pub pause: RefCell<Option<Pause>>,
        /// When set, `quota` fails with a rejected login for this access token.
        pub quota_rejects: RefCell<Option<&'static str>>,
    }

    #[derive(Clone)]
    pub(crate) struct Pause {
        /// The refresh token (token request) or access token (quota call).
        pub credential: &'static str,
        pub entered: std::rc::Rc<tokio::sync::Notify>,
        pub release: std::rc::Rc<tokio::sync::Notify>,
    }

    impl FakeIo {
        pub(crate) fn new(tag: &str) -> Self {
            Self {
                agy_item: None,
                agy_read: None,
                agy_target: "gemini:antigravity-unified",
                agy_last_written: Ok(None),
                artifacts: Vec::new(),
                items: RefCell::new(BTreeMap::new()),
                write_fails: false,
                token: Box::new(|_, _| Ok(token_ok("ya29.fresh", json!({})))),
                cred_calls: RefCell::new(Vec::new()),
                events: RefCell::new(Vec::new()),
                token_calls: RefCell::new(Vec::new()),
                artifact_calls: Cell::new(0),
                quota_calls: Cell::new(0),
                quota_terminal: None,
                scope: TestRefreshScope::new("antigravity", tag),
                registered_accounts: Vec::new(),
                unregistered: RefCell::new(std::collections::BTreeSet::new()),
                remove_during_token_post: None,
                remove_during_write: None,
                pause: RefCell::new(None),
                quota_rejects: RefCell::new(None),
            }
        }

        async fn pause_for(&self, credential: &str) {
            let pause = self
                .pause
                .borrow_mut()
                .take_if(|pause| pause.credential == credential);
            if let Some(pause) = pause {
                pause.entered.notify_one();
                pause.release.notified().await;
            }
        }

        /// What Remove does, in its order: the registry first, then the item.
        fn simulate_remove(&self, key: &str) {
            self.unregistered.borrow_mut().insert(key.to_string());
            self.items.borrow_mut().remove(key);
        }

        pub(crate) fn writes(&self) -> Vec<Write> {
            self.cred_calls
                .borrow()
                .iter()
                .filter_map(|call| match call {
                    CredCall::Write {
                        target,
                        cred_type,
                        persist,
                        blob,
                    } => Some((target.clone(), *cred_type, *persist, blob.clone())),
                    _ => None,
                })
                .collect()
        }

        pub(crate) fn reads_of_captured_items(&self) -> usize {
            self.cred_calls
                .borrow()
                .iter()
                .filter(|call| {
                    matches!(call, CredCall::Read { target, .. } if target.starts_with(PREFIX))
                })
                .count()
        }

        pub(crate) fn network_calls(&self) -> usize {
            self.token_calls.borrow().len() + self.quota_calls.get()
        }

        fn event(&self, event: String) {
            self.events.borrow_mut().push(event);
        }
    }

    impl Drop for FakeIo {
        fn drop(&mut self) {
            self.scope.cleanup();
        }
    }

    fn ok(blob: Vec<u8>) -> CredOutcome {
        CredOutcome::Ok(SecretBytes(blob))
    }

    impl CapturedIo for FakeIo {
        fn credential(&self, call: CredCall) -> CredOutcome {
            self.cred_calls.borrow_mut().push(call.clone());
            match call {
                CredCall::Read { target, cred_type } => {
                    assert_eq!(cred_type, WIN32_CRED_TYPE_GENERIC, "read of {target}");
                    self.event(format!("read {target}"));
                    if AGY_CREDENTIAL_TARGETS.contains(&target.as_str()) {
                        if target != self.agy_target {
                            return CredOutcome::NotFound;
                        }
                        return match (self.agy_read, &self.agy_item) {
                            (Some(AgyRead::NotFound), _) | (None, None) => CredOutcome::NotFound,
                            (Some(AgyRead::Failed), _) => CredOutcome::Failed,
                            (None, Some(item)) => ok(item.clone()),
                        };
                    }
                    let key = target
                        .strip_prefix(PREFIX)
                        .unwrap_or_else(|| panic!("read outside the prefix: {target}"));
                    match self.items.borrow().get(key) {
                        Some(blob) => ok(blob.clone()),
                        None => CredOutcome::NotFound,
                    }
                }
                CredCall::Write {
                    target,
                    cred_type,
                    persist,
                    blob,
                } => {
                    assert_eq!(cred_type, WIN32_CRED_TYPE_GENERIC, "write of {target}");
                    assert_eq!(
                        persist, WIN32_CRED_PERSIST_LOCAL_MACHINE,
                        "write of {target}"
                    );
                    self.event(format!("write {target}"));
                    let key = target
                        .strip_prefix(PREFIX)
                        .unwrap_or_else(|| panic!("write outside the prefix: {target}"));
                    if self.write_fails {
                        return CredOutcome::Failed;
                    }
                    if self.remove_during_write.as_deref() == Some(key) {
                        self.simulate_remove(key);
                    }
                    self.items.borrow_mut().insert(key.to_string(), blob);
                    ok(Vec::new())
                }
                CredCall::Delete { target, cred_type } => {
                    assert_eq!(cred_type, WIN32_CRED_TYPE_GENERIC, "delete of {target}");
                    self.event(format!("delete {target}"));
                    let key = target
                        .strip_prefix(PREFIX)
                        .unwrap_or_else(|| panic!("delete outside the prefix: {target}"));
                    match self.items.borrow_mut().remove(key) {
                        Some(_) => ok(Vec::new()),
                        None => CredOutcome::NotFound,
                    }
                }
            }
        }

        fn agy_last_written(&self) -> Result<Option<u64>, CredentialUnreadable> {
            self.agy_last_written.map_err(|()| CredentialUnreadable)
        }

        async fn client_artifacts(&self) -> Vec<Vec<u8>> {
            self.artifact_calls.set(self.artifact_calls.get() + 1);
            self.event("scan".to_string());
            self.artifacts.clone()
        }

        async fn token_post(
            &self,
            client: &OAuthClient,
            refresh_token: &str,
            _binding: Option<ProviderCacheBinding>,
        ) -> Result<(u16, String), ProviderFetchFailure> {
            self.event("token".to_string());
            if let Some(key) = &self.remove_during_token_post {
                self.simulate_remove(key);
            }
            self.token_calls.borrow_mut().push((
                client.id.clone(),
                client.secret.clone(),
                refresh_token.to_string(),
            ));
            self.pause_for(refresh_token).await;
            (self.token)(client, refresh_token)
        }

        fn scopes(
            &self,
            key: &str,
        ) -> (
            Result<AccountScope, AccountScopeError>,
            Result<HistoryScope, AccountScopeError>,
        ) {
            captured_scopes(
                key,
                |provider, kind, id| self.scope.resolve_authoritative(provider, kind, id),
                |provider, authoritative| self.scope.resolve_history(provider, authoritative),
            )
        }

        fn registered_accounts(&self) -> Vec<CapturedAccount> {
            self.registered_accounts.clone()
        }

        fn is_registered(&self, key: &str) -> bool {
            !self.unregistered.borrow().contains(key)
        }

        async fn quota(
            &self,
            access_token: String,
            account_scope: AccountScope,
            history_scope: Result<HistoryScope, AccountScopeError>,
            now: DateTime<Utc>,
        ) -> Result<Fetched, ProviderFetchFailure> {
            self.event("quota".to_string());
            self.quota_calls.set(self.quota_calls.get() + 1);
            self.pause_for(&access_token).await;
            if *self.quota_rejects.borrow() == Some(access_token.as_str()) {
                return Err(ProviderFetchFailure::terminal(ANTIGRAVITY_AUTH_EXPIRED));
            }
            if let Some(display) = self.quota_terminal {
                return Err(ProviderFetchFailure::terminal(display));
            }
            let window = quota_window(
                "Gemini".to_string(),
                0.5,
                Some(now + chrono::Duration::hours(1)),
                now,
                "agy.test.v1".to_string(),
                Some("agy.test.v1".to_string()),
            )
            .expect("a valid window");
            Ok(Fetched {
                source: "oauth".to_string(),
                identity: Some(remote_identity(Some("Paid".to_string()))),
                account_scope: Ok(account_scope.clone()),
                history_scope,
                cache_binding: Some(ProviderCacheBinding::primary(account_scope)),
                windows: vec![window],
                agy_login_marker: None,
                summary_fallback: None,
            })
        }
    }

    pub(crate) fn new_token_cache() -> CapturedTokenCache {
        std::sync::Mutex::new(CapturedTokenCacheState::default())
    }

    pub(crate) fn cached_keys(cache: &CapturedTokenCache) -> Vec<String> {
        lock_tokens(cache).tokens.keys().cloned().collect()
    }
}

#[cfg(test)]
mod captured_account_tests {
    use super::captured_test_support::*;
    use super::*;

    fn claims(sub: &str, aud: &str, email: &str) -> Value {
        json!({ "sub": sub, "aud": aud, "email": email })
    }

    /// Newer agy keeps its login under `gemini:antigravity-unified`; the read
    /// tries that first and falls back to the older target.
    #[test]
    fn agy_blob_falls_back_to_the_older_target() {
        let mut io = FakeIo::new("agy-legacy-target");
        io.agy_target = "gemini:antigravity";
        io.agy_item = Some(b"legacy".to_vec());
        assert!(matches!(read_agy_blob(&io), CredOutcome::Ok(ref b) if b.0 == b"legacy"));
        assert_eq!(
            *io.events.borrow(),
            ["read gemini:antigravity-unified", "read gemini:antigravity"]
        );
    }

    #[test]
    fn agy_blob_prefers_the_unified_target_and_stops_there() {
        let mut io = FakeIo::new("agy-unified-target");
        io.agy_item = Some(b"unified".to_vec());
        assert!(matches!(read_agy_blob(&io), CredOutcome::Ok(ref b) if b.0 == b"unified"));
        assert_eq!(*io.events.borrow(), ["read gemini:antigravity-unified"]);
    }

    /// A failed read of the current target is not papered over by an older,
    /// possibly stale login.
    #[test]
    fn agy_blob_failed_unified_read_does_not_fall_back() {
        let mut io = FakeIo::new("agy-unified-failed");
        io.agy_read = Some(AgyRead::Failed);
        assert!(matches!(read_agy_blob(&io), CredOutcome::Failed));
        assert_eq!(*io.events.borrow(), ["read gemini:antigravity-unified"]);
    }

    #[test]
    fn agy_blob_absent_everywhere_is_not_found() {
        let io = FakeIo::new("agy-absent");
        assert!(matches!(read_agy_blob(&io), CredOutcome::NotFound));
    }

    #[test]
    fn last_written_uses_the_first_existing_target() {
        let mut seen = Vec::new();
        let got: Result<Option<u64>, ()> = first_existing_target(AGY_CREDENTIAL_TARGETS, |target| {
            seen.push(target.to_string());
            Ok(if target == "gemini:antigravity" {
                Some(7)
            } else {
                None
            })
        });
        assert_eq!(got, Ok(Some(7)));
        assert_eq!(seen, ["gemini:antigravity-unified", "gemini:antigravity"]);

        let got: Result<Option<u64>, ()> = first_existing_target(AGY_CREDENTIAL_TARGETS, |t| {
            if t == "gemini:antigravity-unified" {
                Err(())
            } else {
                Ok(Some(1))
            }
        });
        assert_eq!(got, Err(()));

        let got: Result<Option<u64>, ()> =
            first_existing_target(AGY_CREDENTIAL_TARGETS, |_| Ok(None));
        assert_eq!(got, Ok(None));
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-02T06:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    /// One artifact naming the token's client and another, with ONE secret:
    /// `preferred_client` pairs that secret with the LAST id (OTHER), so a
    /// positional pick would refresh with the wrong client.
    fn artifacts_where_positional_pick_differs() -> Vec<Vec<u8>> {
        vec![
            format!("ide\0{AUD}\0{OTHER}\0{}\0", secret('a')).into_bytes(),
            format!("agy\0{OTHER}\0{}\0", secret('b')).into_bytes(),
        ]
    }

    #[test]
    fn parses_the_windows_agy_login_and_nothing_else() {
        let login = parse_agy_login(&agy_item(
            "1//rt-a",
            Some(claims("sub-a", AUD, "a@example.com")),
        ))
        .unwrap_or_else(|_| panic!("parse"));
        assert_eq!(login.refresh_token, "1//rt-a");
        let stored = login
            .stored_id
            .as_ref()
            .expect("the old format's stored id_token");
        assert_eq!(stored.sub, "sub-a");
        assert_eq!(stored.aud, AUD);
        assert_eq!(login.email.as_deref(), Some("a@example.com"));

        // macOS's go-keyring form is not a Windows blob.
        let mac_form = format!(
            "go-keyring-base64:{}",
            base64::engine::general_purpose::STANDARD.encode(agy_item(
                "1//rt-a",
                Some(claims("sub-a", AUD, "a@example.com"))
            ))
        );
        assert_eq!(
            parse_agy_login(mac_form.as_bytes()).err(),
            Some(CaptureError::AgyLoginUnreadable)
        );
        assert_eq!(
            parse_agy_login(&agy_item("", Some(claims("s", AUD, "e")))).err(),
            Some(CaptureError::AgyLoginUnreadable),
            "without a refresh token"
        );
        // UTF-16 (what a wide-string reader would see) is not accepted either.
        let utf16: Vec<u8> = String::from_utf8(agy_item("1//rt-a", Some(claims("s", AUD, "e"))))
            .unwrap()
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            parse_agy_login(&utf16).err(),
            Some(CaptureError::AgyLoginUnreadable)
        );
    }

    #[tokio::test]
    async fn capture_without_sub_or_aud_fails_without_write() {
        for claims in [
            Some(json!({ "aud": AUD, "email": "a@example.com" })),
            Some(json!({ "sub": "sub-a", "email": "a@example.com" })),
            None,
        ] {
            let mut io = FakeIo::new("capture-missing-identity");
            io.agy_item = Some(agy_item("1//rt-a", claims));
            io.artifacts = artifacts_where_positional_pick_differs();
            assert_eq!(
                capture_with(&io, &new_token_cache()).await.err(),
                Some(CaptureError::AgyLoginMissingIdentity)
            );
            assert_eq!(*io.events.borrow(), ["read gemini:antigravity-unified"]);
            assert!(io.writes().is_empty());
            assert_eq!(io.network_calls(), 0);
        }
    }

    /// Acceptance 1 and 8: exactly one write, to the prefixed 64-hex target,
    /// `CRED_TYPE_GENERIC` + `CRED_PERSIST_LOCAL_MACHINE`, the JSON shape, and
    /// only after the refresh with the `aud`-named client succeeded.
    #[tokio::test]
    async fn capture_writes_one_generic_local_machine_credential_after_an_aud_matched_refresh() {
        let ids = scan_client_ids(&artifacts_where_positional_pick_differs()[0]);
        let secrets = scan_client_secrets(&artifacts_where_positional_pick_differs()[0]);
        assert_eq!(
            preferred_client(&ids, &secrets)
                .map(|client| client.0)
                .as_deref(),
            Some(OTHER),
            "the fixture must make the positional pick differ from aud"
        );

        let mut io = FakeIo::new("capture-by-aud");
        io.agy_item = Some(agy_item(
            "1//rt-a",
            Some(claims("sub-a", AUD, "a@example.com")),
        ));
        io.artifacts = artifacts_where_positional_pick_differs();
        let issuing = secret('a');
        io.token = Box::new(move |client, _| {
            if client.id == AUD && client.secret == issuing {
                Ok(token_ok(
                    "ya29.a",
                    json!({ "id_token": jwt(json!({ "sub": "sub-a", "aud": AUD })) }),
                ))
            } else {
                Ok((401, r#"{"error":"invalid_client"}"#.to_string()))
            }
        });
        let account = capture_with(&io, &new_token_cache()).await.unwrap();
        assert_eq!(account.key, captured_key("sub-a"));
        assert!(account.key.len() == 64 && account.key.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(account.label, "a@example.com");
        assert_eq!(
            *io.token_calls.borrow(),
            vec![(AUD.to_string(), secret('a'), "1//rt-a".to_string())]
        );

        let target = format!("{PREFIX}{}", account.key);
        assert_eq!(
            *io.events.borrow(),
            [
                "read gemini:antigravity-unified".to_string(),
                "scan".to_string(),
                "token".to_string(),
                format!("write {target}"),
            ],
            "the write comes only after the refresh succeeded"
        );
        let writes = io.writes();
        assert_eq!(writes.len(), 1);
        let (written_target, cred_type, persist, blob) = &writes[0];
        assert_eq!(written_target, &target);
        assert_eq!(*cred_type, WIN32_CRED_TYPE_GENERIC);
        assert_eq!(*persist, WIN32_CRED_PERSIST_LOCAL_MACHINE);
        let value: Value = serde_json::from_slice(blob).expect("UTF-8 JSON blob");
        assert_eq!(
            value,
            json!({ "refresh_token": "1//rt-a", "client_id": AUD, "client_secret": secret('a') })
        );
    }

    #[tokio::test]
    async fn capture_tries_the_next_secret_only_for_a_wrong_client() {
        let artifact = format!("ide\0{AUD}\0{}\0{}\0", secret('a'), secret('b')).into_bytes();

        let mut io = FakeIo::new("capture-fallthrough");
        io.agy_item = Some(agy_item(
            "1//rt-a",
            Some(claims("sub-a", AUD, "a@example.com")),
        ));
        io.artifacts = vec![artifact.clone()];
        let second = secret('b');
        io.token = Box::new(move |client, _| {
            if client.secret == second {
                Ok(google_answer("sub-a", AUD, None))
            } else {
                Ok((401, r#"{"error":"unauthorized_client"}"#.to_string()))
            }
        });
        let account = capture_with(&io, &new_token_cache()).await.unwrap();
        assert_eq!(io.token_calls.borrow().len(), 2);
        assert_eq!(
            decode_value(&io.items.borrow()[&account.key]).2,
            secret('b')
        );

        let mut io = FakeIo::new("capture-wrong-client-fallthrough");
        io.agy_item = Some(agy_item(
            "1//rt-a",
            Some(claims("sub-a", AUD, "a@example.com")),
        ));
        io.artifacts = vec![artifact.clone()];
        let second = secret('b');
        io.token = Box::new(move |client, _| {
            if client.secret == second {
                Ok(google_answer("sub-a", AUD, None))
            } else {
                Ok((401, r#"{"error":"invalid_client"}"#.to_string()))
            }
        });
        capture_with(&io, &new_token_cache()).await.unwrap();
        assert_eq!(
            io.token_calls.borrow().len(),
            2,
            "invalid_client falls through"
        );

        let mut io = FakeIo::new("capture-stops");
        io.agy_item = Some(agy_item(
            "1//rt-a",
            Some(claims("sub-a", AUD, "a@example.com")),
        ));
        io.artifacts = vec![artifact];
        io.token = Box::new(|_, _| Ok((400, r#"{"error":"invalid_grant"}"#.to_string())));
        assert_eq!(
            capture_with(&io, &new_token_cache()).await.err(),
            Some(CaptureError::RefreshRejected)
        );
        assert_eq!(io.token_calls.borrow().len(), 1, "any other error stops");
        assert!(io.writes().is_empty());
    }

    /// Acceptance 8: `agy.exe` is a candidate (path lookup only) and the first
    /// one, and the `aud` match finds a client that only agy.exe carries.
    #[tokio::test]
    async fn the_aud_client_is_found_in_agy_exe_among_the_artifacts() {
        let root = std::env::temp_dir().join("captured-artifacts-fixture");
        let local = root.join("LocalAppData");
        let program_files = root.join("ProgramFiles");
        let agy = local.join("agy").join("bin").join("agy.exe");
        let is_file = |candidate: &Path| candidate == agy;
        let candidates = windows_captured_artifact_candidates(
            Some(local.as_os_str()),
            Some(program_files.as_os_str()),
            None,
            is_file,
        );
        assert_eq!(
            candidates,
            [
                agy.clone(),
                local
                    .join("Programs")
                    .join("Antigravity")
                    .join("resources/bin/language_server.exe"),
                program_files
                    .join("Antigravity")
                    .join("resources/bin/language_server.exe"),
            ],
            "agy.exe first, then the IDE binaries in their usual order"
        );

        // The artifacts in production order (agy.exe, then the IDE). The IDE
        // binary carries another client only; agy.exe carries aud's.
        let artifacts = vec![
            format!("agy.exe\0{AUD}\0{}\0", secret('g')).into_bytes(),
            format!("ide\0{OTHER}\0{}\0", secret('o')).into_bytes(),
        ];
        let mut io = FakeIo::new("capture-agy-exe");
        io.agy_item = Some(agy_item(
            "1//rt-a",
            Some(claims("sub-a", AUD, "a@example.com")),
        ));
        io.artifacts = artifacts.clone();
        io.token = Box::new(|client, _| Ok(google_answer("sub-a", &client.id, None)));
        let account = capture_with(&io, &new_token_cache()).await.unwrap();
        assert_eq!(
            *io.token_calls.borrow(),
            vec![(AUD.to_string(), secret('g'), "1//rt-a".to_string())]
        );
        assert_eq!(decode_value(&io.items.borrow()[&account.key]).1, AUD);

        // agy 1.4.x (no aud): the first request uses agy.exe's client, and the
        // search stops there when it succeeds.
        let mut io = FakeIo::new("capture-agy-exe-agy14");
        io.agy_item = Some(agy14_item("1//rt-n", LOCAL_EMAIL));
        io.artifacts = artifacts;
        io.token = Box::new(|client, _| {
            Ok(if client.id == AUD {
                google_answer("g-sub", AUD, Some(LOCAL_EMAIL))
            } else {
                oauth_error(401, "unauthorized_client")
            })
        });
        let account = capture_with(&io, &new_token_cache()).await.unwrap();
        assert_eq!(
            io.token_calls.borrow().first(),
            Some(&(AUD.to_string(), secret('g'), "1//rt-n".to_string())),
            "the first token_post uses agy.exe's client"
        );
        assert_eq!(io.token_calls.borrow().len(), 1);
        assert_eq!(account.key, captured_key("g-sub"));
    }

    #[tokio::test]
    async fn capture_rejects_a_refresh_for_another_account() {
        for (id_token, expected) in [
            (
                Value::String(jwt(json!({ "sub": "sub-b", "aud": AUD }))),
                CaptureError::AccountMismatch,
            ),
            // No usable answer about the account is not "another account".
            (
                Value::String("not-a-jwt".to_string()),
                CaptureError::InvalidCredentialFormat,
            ),
            (Value::Null, CaptureError::InvalidCredentialFormat),
        ] {
            let mut io = FakeIo::new("capture-mismatch");
            io.agy_item = Some(agy_item(
                "1//rt-a",
                Some(claims("sub-a", AUD, "a@example.com")),
            ));
            io.artifacts = artifacts_where_positional_pick_differs();
            let id_token = id_token.clone();
            io.token = Box::new(move |_, _| {
                Ok(token_ok("ya29.a", json!({ "id_token": id_token.clone() })))
            });
            assert_eq!(capture_with(&io, &new_token_cache()).await.err(), Some(expected));
            assert!(io.writes().is_empty());
            assert!(io.items.borrow().is_empty());
        }
    }

    /// Acceptance 3: every captured builder refuses a non-hex key before any
    /// call, every target it builds is under the Syrtis prefix, and the only
    /// call ever naming agy's credential is a read.
    #[test]
    fn credential_calls_name_only_the_syrtis_prefix_and_agy_only_for_a_read() {
        let key = captured_key("sub-a");
        let value = stored_value("1//rt-a", AUD, &secret('a'));
        let bad_keys = [
            String::new(),
            format!("{} ", &key[..63]),
            format!("{}\0", &key[..63]),
            key.to_uppercase(),
            key[..63].to_string(),
            format!("{key}0"),
            "gemini:antigravity".to_string(),
            "gemini:antigravity-unified".to_string(),
            format!("../{}", &key[..61]),
        ];
        for bad in &bad_keys {
            assert!(write_item_call(bad, value.clone()).is_none(), "{bad:?}");
            assert!(read_item_call(bad).is_none(), "{bad:?}");
            assert!(delete_item_call(bad).is_none(), "{bad:?}");
        }
        assert!(write_item_call(&key, Vec::new()).is_none(), "empty blob");
        assert!(
            write_item_call(&key, vec![b'x'; 2561]).is_none(),
            "over 2560 bytes"
        );
        assert!(write_item_call(&key, vec![b'x'; 2560]).is_some());

        let target = format!("{PREFIX}{key}");
        let calls = [
            read_item_call(&key).unwrap(),
            write_item_call(&key, value.clone()).unwrap(),
            delete_item_call(&key).unwrap(),
        ];
        for call in &calls {
            let (CredCall::Read {
                target: t,
                cred_type,
            }
            | CredCall::Write {
                target: t,
                cred_type,
                ..
            }
            | CredCall::Delete {
                target: t,
                cred_type,
            }) = call;
            assert_eq!(t, &target);
            assert_eq!(*cred_type, WIN32_CRED_TYPE_GENERIC);
        }
        assert!(matches!(
            &calls[1],
            CredCall::Write { persist, .. } if *persist == WIN32_CRED_PERSIST_LOCAL_MACHINE
        ));
        let agy_reads: Vec<CredCall> = agy_read_calls().collect();
        assert_eq!(agy_reads.len(), 2);
        for (call, expected) in agy_reads
            .iter()
            .zip(["gemini:antigravity-unified", "gemini:antigravity"])
        {
            assert!(matches!(
                call,
                CredCall::Read { target, cred_type }
                    if target == expected && *cred_type == WIN32_CRED_TYPE_GENERIC
            ));
        }
    }

    /// Acceptance 3: a malformed key reaches no Credential Manager call and no
    /// network, from remove or from a poll.
    #[tokio::test]
    async fn malformed_key_reaches_no_credential_call() {
        let io = FakeIo::new("malformed-key");
        let cache = new_token_cache();
        for bad in [
            "a b",
            "a\"b",
            "a\nb",
            "ZZ",
            "gemini:antigravity",
            "gemini:antigravity-unified",
            "",
        ] {
            assert_eq!(
                remove_with(&io, &cache, bad).err(),
                Some(CaptureError::InvalidKey)
            );
            assert!(fetch_captured_with(&io, &cache, bad, "label", now())
                .await
                .is_err());
        }
        assert!(io.cred_calls.borrow().is_empty());
        assert_eq!(io.network_calls(), 0);
    }

    #[tokio::test]
    async fn polls_within_a_token_lifetime_refresh_once_and_never_write() {
        let mut io = FakeIo::new("polls");
        let key = captured_key("sub-a");
        io.items
            .borrow_mut()
            .insert(key.clone(), stored_value("1//rt-a", AUD, &secret('a')));
        // Google echoing the same refresh token is not a rotation.
        io.token = Box::new(|_, _| Ok(token_ok("ya29.a", json!({ "refresh_token": "1//rt-a" }))));
        let cache = new_token_cache();
        for minutes in [0, 10, 20, 30, 40, 54] {
            let fetched = fetch_captured_with(
                &io,
                &cache,
                &key,
                "a@example.com",
                now() + chrono::Duration::minutes(minutes),
            )
            .await
            .unwrap();
            assert_eq!(
                fetched.identity.as_ref().and_then(|id| id.email.as_deref()),
                Some("a@example.com")
            );
        }
        assert_eq!(io.token_calls.borrow().len(), 1);
        assert_eq!(io.reads_of_captured_items(), 1);
        assert!(io.writes().is_empty());
        assert_eq!(io.quota_calls.get(), 6);

        // Inside the five-minute margin the token is refreshed again.
        fetch_captured_with(
            &io,
            &cache,
            &key,
            "a",
            now() + chrono::Duration::minutes(56),
        )
        .await
        .unwrap();
        assert_eq!(io.token_calls.borrow().len(), 2);
        assert!(io.writes().is_empty());
    }

    #[tokio::test]
    async fn a_rotated_refresh_token_is_written_once_to_its_own_credential() {
        let mut io = FakeIo::new("rotation");
        let key_a = captured_key("sub-a");
        let key_b = captured_key("sub-b");
        let stored_b = stored_value("1//rt-b", AUD, &secret('b'));
        io.items
            .borrow_mut()
            .insert(key_a.clone(), stored_value("1//rt-a", AUD, &secret('a')));
        io.items
            .borrow_mut()
            .insert(key_b.clone(), stored_b.clone());
        io.token = Box::new(|_, refresh_token| {
            if refresh_token == "1//rt-a" {
                Ok(token_ok("ya29.a", json!({ "refresh_token": "1//rt-a2" })))
            } else {
                Ok(token_ok("ya29.other", json!({})))
            }
        });
        let cache = new_token_cache();
        fetch_captured_with(&io, &cache, &key_a, "a", now())
            .await
            .unwrap();
        fetch_captured_with(&io, &cache, &key_b, "b", now())
            .await
            .unwrap();

        let writes = io.writes();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].0, format!("{PREFIX}{key_a}"));
        let items = io.items.borrow();
        assert_eq!(
            decode_value(&items[&key_a]),
            ("1//rt-a2".to_string(), AUD.to_string(), secret('a'))
        );
        assert_eq!(
            items[&key_b], stored_b,
            "the other account's credential is untouched"
        );
    }

    /// Item 13 (S17): the migration probe names only a validated captured
    /// target, and an invalid key is absent without any call.
    #[test]
    fn the_presence_probe_names_only_the_captured_target() {
        let key = captured_key("sub-a");
        let seen = std::cell::RefCell::new(Vec::<String>::new());
        let answer = captured_item_presence_with(&key, |target| {
            seen.borrow_mut().push(target.to_string());
            ItemPresence::Present
        });
        assert_eq!(answer, ItemPresence::Present);
        assert_eq!(*seen.borrow(), [format!("{PREFIX}{key}")]);
        for bad in ["", "gemini:antigravity", "gemini:antigravity-unified", "ZZ", &key[..63]] {
            let answer = captured_item_presence_with(bad, |_| panic!("probed {bad:?}"));
            assert_eq!(answer, ItemPresence::Absent);
        }
        assert_eq!(ItemPresence::Failed.code(), "failed");
    }

    /// S10 / slice W item 16b: a Remove (registry drop, then delete) while
    /// the token request is in flight. The write-back must not recreate the
    /// item, and the access token must not stay cached.
    #[tokio::test]
    async fn a_remove_during_the_token_request_leaves_no_item() {
        let mut io = FakeIo::new("remove-during-refresh");
        let key = captured_key("sub-a");
        io.items
            .borrow_mut()
            .insert(key.clone(), stored_value("1//rt-a", AUD, &secret('a')));
        io.token = Box::new(|_, _| Ok(token_ok("ya29.a", json!({ "refresh_token": "1//rt-a2" }))));
        io.remove_during_token_post = Some(key.clone());
        let cache = new_token_cache();

        let _ = fetch_captured_with(&io, &cache, &key, "a", now()).await;

        assert!(
            io.writes().is_empty(),
            "the write-back ran for a removed account"
        );
        assert!(
            !io.items.borrow().contains_key(&key),
            "the removed account's credential is back"
        );
        assert!(
            cached_keys(&cache).is_empty(),
            "the removed account's access token was cached"
        );
    }

    /// S10 / item 16b: a Remove that lands between the registration check and
    /// the write. The re-check after the write deletes the item again.
    #[tokio::test]
    async fn a_remove_during_the_write_back_is_undone_by_the_recheck() {
        let mut io = FakeIo::new("remove-during-write");
        let key = captured_key("sub-a");
        io.items
            .borrow_mut()
            .insert(key.clone(), stored_value("1//rt-a", AUD, &secret('a')));
        io.token = Box::new(|_, _| Ok(token_ok("ya29.a", json!({ "refresh_token": "1//rt-a2" }))));
        io.remove_during_write = Some(key.clone());
        let cache = new_token_cache();

        let _ = fetch_captured_with(&io, &cache, &key, "a", now()).await;

        assert_eq!(
            io.writes().len(),
            1,
            "fixture: the write-back started before the remove"
        );
        assert!(
            !io.items.borrow().contains_key(&key),
            "the write-back left the removed account's credential"
        );
        assert!(cached_keys(&cache).is_empty());
    }

    /// Acceptance 7: the scopes come from the temp store only.
    #[test]
    fn captured_accounts_get_their_own_scopes() {
        let io = FakeIo::new("scopes");
        assert!(io.scope.root().starts_with(std::env::temp_dir()));
        let key_a = captured_key("sub-a");
        let key_b = captured_key("sub-b");
        assert_ne!(key_a, key_b);
        assert!(valid_captured_key(&key_a) && !key_a.contains("sub"));

        let (account_a, history_a) = io.scopes(&key_a);
        let (account_b, history_b) = io.scopes(&key_b);
        let (account_a, history_a) = (account_a.unwrap(), history_a.unwrap());
        let (account_b, history_b) = (account_b.unwrap(), history_b.unwrap());
        assert_ne!(account_a, account_b);
        assert_ne!(history_a, history_b);

        let primary_history = io.scope.resolve_history("antigravity", None).unwrap();
        let primary_account = io
            .scope
            .resolve_current(
                "google-oauth-creds",
                "/x/.gemini/oauth_creds.json\0refresh_token",
                b"1//rt-a",
            )
            .unwrap();
        for history in [&history_a, &history_b] {
            assert_ne!(*history, primary_history);
        }
        for account in [&account_a, &account_b] {
            assert_ne!(*account, primary_account);
        }

        // Stable across polls: the same key resolves to the same scopes.
        let (again_account, again_history) = io.scopes(&key_a);
        assert_eq!(again_account.unwrap(), account_a);
        assert_eq!(again_history.unwrap(), history_a);
    }

    /// Acceptance 3: remove deletes exactly its own target, makes no network
    /// call, and drops the cached access token.
    #[tokio::test]
    async fn remove_deletes_only_its_own_target_and_drops_the_cached_token() {
        let io = FakeIo::new("remove");
        let key = captured_key("sub-a");
        let other = captured_key("sub-b");
        io.items
            .borrow_mut()
            .insert(key.clone(), stored_value("1//rt-a", AUD, &secret('a')));
        io.items
            .borrow_mut()
            .insert(other.clone(), stored_value("1//rt-b", AUD, &secret('b')));
        let cache = new_token_cache();
        fetch_captured_with(&io, &cache, &key, "a", now())
            .await
            .unwrap();
        assert_eq!(cached_keys(&cache), vec![key.clone()]);
        let network_before = io.network_calls();
        io.events.borrow_mut().clear();

        remove_with(&io, &cache, &key).unwrap();
        assert_eq!(*io.events.borrow(), [format!("delete {PREFIX}{key}")]);
        assert_eq!(
            io.network_calls(),
            network_before,
            "remove makes no network call"
        );
        assert_eq!(io.artifact_calls.get(), 0);
        assert_eq!(
            io.items.borrow().keys().cloned().collect::<Vec<_>>(),
            vec![other],
            "only that credential is gone"
        );
        assert!(cached_keys(&cache).is_empty());
        // Already gone counts as removed.
        remove_with(&io, &cache, &key).unwrap();

        // A later poll no longer has a token for the removed account.
        let failure = fetch_captured_with(&io, &cache, &key, "a", now())
            .await
            .unwrap_err();
        assert!(matches!(
            failure,
            ProviderFetchFailure::Terminal { ref display } if display == CAPTURED_ITEM_MISSING
        ));
    }

    /// A Code Assist 401 on a captured account asks for a new capture, not
    /// for an Antigravity re-login, which would sign in the wrong account.
    /// Other terminal failures pass through unchanged.
    #[tokio::test]
    async fn a_captured_401_asks_for_a_new_capture() {
        let key = captured_key("sub-a");
        for (from, to) in [
            (ANTIGRAVITY_AUTH_EXPIRED, CAPTURED_AUTH_EXPIRED),
            ("some other failure", "some other failure"),
        ] {
            let mut io = FakeIo::new("captured-401");
            io.items
                .borrow_mut()
                .insert(key.clone(), stored_value("1//rt-a", AUD, &secret('a')));
            io.quota_terminal = Some(from);
            let failure = fetch_captured_with(&io, &new_token_cache(), &key, "a", now())
                .await
                .unwrap_err();
            assert!(
                matches!(failure, ProviderFetchFailure::Terminal { ref display } if display == to),
                "{from} -> {to}"
            );
        }
    }

    /// Google accepted the token behind a placeholder answer, so the next poll
    /// reuses it instead of asking for another. Any other terminal failure
    /// still drops it.
    #[tokio::test]
    async fn a_placeholder_answer_keeps_the_access_token() {
        let key = captured_key("sub-a");
        for (text, kept) in [(ANTIGRAVITY_PLACEHOLDER_QUOTA, true), ("some other failure", false)] {
            let mut io = FakeIo::new("captured-placeholder");
            io.items
                .borrow_mut()
                .insert(key.clone(), stored_value("1//rt-a", AUD, &secret('a')));
            io.quota_terminal = Some(text);
            let cache = new_token_cache();
            let failure = fetch_captured_with(&io, &cache, &key, "a", now())
                .await
                .unwrap_err();
            assert!(
                matches!(failure, ProviderFetchFailure::Terminal { ref display } if display == text)
            );
            assert_eq!(cached_keys(&cache) == [key.clone()], kept, "{text}");
        }
    }

    /// Acceptance 5: every capture failure is a fixed code: seeded with
    /// sentinel token, sub, email and error_description values, none of them
    /// reaches the FFI JSON.
    #[tokio::test]
    async fn capture_failures_carry_no_secret_or_identity() {
        const SENTINELS: [&str; 6] = [
            "SENTINELTOKEN",
            "SENTINELSUB",
            "SENTINELMAIL",
            "SENTINELDESC",
            "SENTINELOTHERSUB",
            "GOCSPX-",
        ];
        let login = || {
            agy_item(
                "1//SENTINELTOKEN",
                Some(claims("SENTINELSUB", AUD, "SENTINELMAIL@example.com")),
            )
        };
        let mut cases: Vec<FakeIo> = Vec::new();

        cases.push(FakeIo::new("sentinel-absent"));
        let mut io = FakeIo::new("sentinel-unreadable");
        io.agy_item = Some(b"{\"token\":\"SENTINELTOKEN\"".to_vec());
        cases.push(io);
        let mut io = FakeIo::new("sentinel-identity");
        io.agy_item = Some(agy_item(
            "1//SENTINELTOKEN",
            Some(json!({ "sub": "SENTINELSUB", "email": "SENTINELMAIL@example.com" })),
        ));
        cases.push(io);
        let mut io = FakeIo::new("sentinel-client");
        io.agy_item = Some(login());
        cases.push(io);
        let mut io = FakeIo::new("sentinel-rejected");
        io.agy_item = Some(login());
        io.artifacts = artifacts_where_positional_pick_differs();
        io.token = Box::new(|_, _| {
            Ok((
                400,
                r#"{"error":"invalid_grant","error_description":"SENTINELDESC 1//SENTINELTOKEN"}"#
                    .to_string(),
            ))
        });
        cases.push(io);
        let mut io = FakeIo::new("sentinel-wrong-client");
        io.agy_item = Some(login());
        io.artifacts = artifacts_where_positional_pick_differs();
        io.token = Box::new(|_, _| {
            Ok((
                401,
                r#"{"error":"invalid_client","error_description":"SENTINELDESC"}"#.to_string(),
            ))
        });
        cases.push(io);
        let mut io = FakeIo::new("sentinel-transient");
        io.agy_item = Some(login());
        io.artifacts = artifacts_where_positional_pick_differs();
        io.token = Box::new(|_, _| {
            Err(ProviderFetchFailure::transient(
                "SENTINELDESC",
                None,
                SafeTransportDiagnostic::server_error(503),
            ))
        });
        cases.push(io);
        let mut io = FakeIo::new("sentinel-mismatch");
        io.agy_item = Some(login());
        io.artifacts = artifacts_where_positional_pick_differs();
        io.token = Box::new(|_, _| {
            Ok(token_ok(
                "ya29.SENTINELTOKEN",
                json!({ "id_token": jwt(json!({ "sub": "SENTINELOTHERSUB", "aud": AUD })) }),
            ))
        });
        cases.push(io);
        let mut io = FakeIo::new("sentinel-write");
        io.agy_item = Some(login());
        io.artifacts = artifacts_where_positional_pick_differs();
        io.token = Box::new(|_, _| {
            Ok(token_ok(
                "ya29.SENTINELTOKEN",
                json!({ "id_token": jwt(json!({ "sub": "SENTINELSUB", "aud": AUD })) }),
            ))
        });
        io.write_fails = true;
        cases.push(io);

        // agy 1.4.x's format: `id_token_email` instead of an id_token.
        let login14 = || agy14_item("1//SENTINELTOKEN", "SENTINELMAIL@example.com");
        let mut io = FakeIo::new("sentinel14-identity");
        io.agy_item = Some(agy14_item("1//SENTINELTOKEN", ""));
        cases.push(io);
        let mut io = FakeIo::new("sentinel14-client");
        io.agy_item = Some(login14());
        cases.push(io);
        for (tag, error) in [
            ("sentinel14-rejected", "invalid_grant"),
            ("sentinel14-wrong-client", "invalid_client"),
        ] {
            let mut io = FakeIo::new(tag);
            io.agy_item = Some(login14());
            io.artifacts = agy14_artifacts();
            io.token = Box::new(move |_, _| {
                Ok((
                    400,
                    json!({ "error": error, "error_description": "SENTINELDESC 1//SENTINELTOKEN" })
                        .to_string(),
                ))
            });
            cases.push(io);
        }
        for (tag, google_email, write_fails) in [
            ("sentinel14-mismatch", "SENTINELOTHERSUB@example.com", false),
            ("sentinel14-write", "sentinelmail@EXAMPLE.com", true),
        ] {
            let mut io = FakeIo::new(tag);
            io.agy_item = Some(login14());
            io.artifacts = agy14_artifacts();
            io.token = Box::new(move |client, _| {
                Ok(google_answer("SENTINELSUB", &client.id, Some(google_email)))
            });
            io.write_fails = write_fails;
            cases.push(io);
        }
        let mut io = FakeIo::new("sentinel14-no-id-token");
        io.agy_item = Some(login14());
        io.artifacts = agy14_artifacts();
        io.token = Box::new(|_, _| Ok(token_ok("ya29.SENTINELTOKEN", json!({}))));
        cases.push(io);

        let mut codes = Vec::new();
        for io in &cases {
            let error = capture_with(io, &new_token_cache()).await.expect_err("every case fails");
            let ffi = json!({ "ok": false, "err": error.code() }).to_string();
            let debug = format!("{error:?}");
            for sentinel in SENTINELS {
                assert!(
                    !ffi.contains(sentinel) && !debug.contains(sentinel),
                    "{ffi}"
                );
            }
            codes.push(error.code());
        }
        assert_eq!(
            codes,
            vec![
                "agy_not_signed_in",
                "agy_login_unreadable",
                "agy_login_missing_identity",
                "oauth_client_not_found",
                "refresh_rejected",
                "oauth_client_rejected",
                "refresh_unreachable",
                "account_mismatch",
                "keychain_write_failed",
                "agy_login_missing_identity",
                "oauth_client_not_found",
                "refresh_rejected",
                "oauth_client_rejected",
                "account_mismatch",
                "keychain_write_failed",
                "invalid_credential_format",
            ]
        );

        // The automatic path's own codes carry nothing either, and neither
        // does a successful outcome's FFI shape beyond the key and label.
        let mut io = FakeIo::new("sentinel-auto-mismatch");
        io.agy_item = Some(login());
        io.artifacts = artifacts_where_positional_pick_differs();
        io.token = Box::new(|_, _| {
            Ok(token_ok(
                "ya29.SENTINELTOKEN",
                json!({ "id_token": jwt(json!({ "sub": "SENTINELOTHERSUB", "aud": AUD })) }),
            ))
        });
        let error = auto_capture_with(&io, &new_token_cache(), &[]).await.unwrap_err();
        assert_eq!(error.code(), "account_mismatch");
        for sentinel in SENTINELS {
            assert!(!format!("{error:?}").contains(sentinel));
        }
    }

    /// An account listed under refresh token `1//rt-old`, while agy is signed
    /// in to the same account with `1//rt-new`. Google rotates the old one.
    fn recaptured_io(tag: &str) -> (FakeIo, String) {
        let mut io = FakeIo::new(tag);
        let key = captured_key("sub-a");
        io.items
            .borrow_mut()
            .insert(key.clone(), stored_value("1//rt-old", AUD, &secret('a')));
        io.agy_item = Some(agy_item(
            "1//rt-new",
            Some(claims("sub-a", AUD, "a@example.com")),
        ));
        io.artifacts = artifacts_where_positional_pick_differs();
        io.token = Box::new(|_, refresh_token| {
            Ok(if refresh_token == "1//rt-new" {
                let id_token = jwt(claims("sub-a", AUD, "a@example.com"));
                token_ok("ya29.new", json!({ "id_token": id_token }))
            } else {
                token_ok("ya29.old", json!({ "refresh_token": "1//rt-rotated" }))
            })
        });
        (io, key)
    }

    async fn recapture(io: &FakeIo, cache: &CapturedTokenCache, auto: bool) {
        if auto {
            assert!(matches!(
                auto_capture_with(io, cache, &[]).await,
                Ok(AutoCaptured::Captured(_))
            ));
        } else {
            capture_with(io, cache).await.expect("the capture succeeds");
        }
    }

    fn cached_token(cache: &CapturedTokenCache, key: &str) -> Option<String> {
        let state = lock_tokens(cache);
        state.tokens.get(key).map(|cached| cached.access_token.clone())
    }

    fn cache_token(cache: &CapturedTokenCache, key: &str, access_token: &str) {
        lock_tokens(cache).tokens.insert(
            key.to_string(),
            CachedToken {
                access_token: access_token.to_string(),
                expires_at: now() + chrono::Duration::hours(1),
            },
        );
    }

    fn pause_at(io: &FakeIo, credential: &'static str) -> Pause {
        let pause = Pause {
            credential,
            entered: Default::default(),
            release: Default::default(),
        };
        *io.pause.borrow_mut() = Some(pause.clone());
        pause
    }

    /// Port of macOS c0f37a90: capturing a listed account again drops its old
    /// access token, and only its own.
    #[tokio::test]
    async fn recapture_clears_the_cached_access_token_of_that_key() {
        for auto in [false, true] {
            let (io, key) = recaptured_io("recapture-clears");
            let other = captured_key("sub-b");
            let cache = new_token_cache();
            cache_token(&cache, &key, "ya29.old");
            cache_token(&cache, &other, "ya29.other");
            recapture(&io, &cache, auto).await;
            assert_eq!(cached_token(&cache, &key), None, "auto={auto}");
            assert_eq!(cached_token(&cache, &other).as_deref(), Some("ya29.other"));
        }
    }

    /// Port of macOS 1884485e: a poll that was refreshing the old login while
    /// the account was captured again neither caches its token nor writes its
    /// rotated refresh token over the new one.
    #[tokio::test]
    async fn a_poll_overtaken_by_a_recapture_changes_nothing() {
        for auto in [false, true] {
            let (io, key) = recaptured_io("recapture-overtakes");
            let cache = new_token_cache();
            let pause = pause_at(&io, "1//rt-old");
            let (fetched, ()) = tokio::join!(
                fetch_captured_with(&io, &cache, &key, "a@example.com", now()),
                async {
                    pause.entered.notified().await;
                    recapture(&io, &cache, auto).await;
                    pause.release.notify_one();
                }
            );
            assert_eq!(fetched.unwrap().windows.len(), 1, "auto={auto}");
            assert_eq!(cached_token(&cache, &key), None, "auto={auto}");
            assert_eq!(
                decode_value(&io.items.borrow()[&key]).0,
                "1//rt-new",
                "auto={auto}: the old login was written back"
            );
            fetch_captured_with(&io, &cache, &key, "a@example.com", now())
                .await
                .unwrap();
            assert_eq!(cached_token(&cache, &key).as_deref(), Some("ya29.new"));
        }
    }

    /// Port of macOS 1884485e: a rejection of the old access token that arrives
    /// after a newer one is cached does not drop the newer one. Control: a
    /// rejection of the cached token does.
    #[tokio::test]
    async fn a_late_rejection_keeps_the_token_of_the_recaptured_login() {
        for auto in [false, true] {
            let (io, key) = recaptured_io("recapture-late-401");
            let cache = new_token_cache();
            cache_token(&cache, &key, "ya29.old");
            *io.quota_rejects.borrow_mut() = Some("ya29.old");
            let pause = pause_at(&io, "ya29.old");
            let poll = || fetch_captured_with(&io, &cache, &key, "a@example.com", now());
            let (stale, ()) = tokio::join!(poll(), async {
                pause.entered.notified().await;
                recapture(&io, &cache, auto).await;
                poll().await.expect("the new login works");
                pause.release.notify_one();
            });
            assert!(stale.is_err(), "auto={auto}");
            assert_eq!(cached_token(&cache, &key).as_deref(), Some("ya29.new"));

            *io.quota_rejects.borrow_mut() = Some("ya29.new");
            assert!(poll().await.is_err());
            assert_eq!(cached_token(&cache, &key), None, "auto={auto}");
        }
    }

    #[test]
    fn registry_accepts_only_hex_keys_and_reports_by_index() {
        let _guard = CAPTURED_ACCOUNTS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key_a = captured_key("sub-a");
        let key_b = captured_key("sub-b");
        let raw = json!([
            { "key": key_a, "label": "a@example.com" },
            { "key": "sub-raw value", "label": "x" },
            { "key": key_a, "label": "dup" },
            { "label": "no key" },
            "not an object",
            { "key": key_b, "label": "b@example.com" },
        ])
        .to_string();
        let result = set_captured_accounts_from_json(&raw).unwrap();
        assert_eq!(result["registeredCount"], 2);
        assert_eq!(
            result["rejected"],
            json!([
                { "index": 1, "reason": "invalid key" },
                { "index": 2, "reason": "duplicate key" },
                { "index": 3, "reason": "invalid entry" },
                { "index": 4, "reason": "invalid entry" },
            ])
        );
        assert!(
            !result.to_string().contains("sub-raw"),
            "a rejected key is never echoed"
        );
        assert_eq!(
            captured_accounts(),
            vec![
                CapturedAccount {
                    key: key_a.clone(),
                    label: "a@example.com".to_string()
                },
                CapturedAccount {
                    key: key_b,
                    label: "b@example.com".to_string()
                },
            ]
        );

        assert_eq!(
            set_captured_accounts_from_json("{not json SENTINEL").unwrap_err(),
            "invalid_accounts_json"
        );
        assert_eq!(
            captured_accounts().len(),
            2,
            "malformed JSON changes nothing"
        );
        set_captured_accounts_from_json("[]").unwrap();
        assert!(captured_accounts().is_empty());
    }

    // ── automatic capture ──

    fn auto_io(tag: &str) -> FakeIo {
        let mut io = FakeIo::new(tag);
        io.agy_item = Some(agy_item(
            "1//rt-a",
            Some(claims("sub-a", AUD, "stored@example.com")),
        ));
        io.artifacts = artifacts_where_positional_pick_differs();
        io.token = Box::new(|_, _| {
            Ok(token_ok(
                "ya29.a",
                json!({ "id_token": jwt(json!({ "sub": "sub-a", "aud": AUD, "email": "fresh@example.com" })) }),
            ))
        });
        io
    }

    #[tokio::test]
    async fn auto_capture_writes_once_after_the_refresh() {
        let io = auto_io("auto-captured");
        let key = captured_key("sub-a");
        assert_eq!(
            auto_capture_with(&io, &new_token_cache(), &[]).await,
            Ok(AutoCaptured::Captured(CapturedAccount {
                key: key.clone(),
                label: "fresh@example.com".to_string(),
            })),
            "the label is Google's answer, not the stored id_token"
        );
        let writes = io.writes();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].0, format!("{PREFIX}{key}"));
        assert_eq!(writes[0].1, WIN32_CRED_TYPE_GENERIC);
        assert_eq!(writes[0].2, WIN32_CRED_PERSIST_LOCAL_MACHINE);
        assert_eq!(io.token_calls.borrow().len(), 1);
        assert_eq!(
            io.events.borrow().last().unwrap(),
            &format!("write {PREFIX}{key}")
        );
        assert_eq!(decode_value(&io.items.borrow()[&key]).0, "1//rt-a");
    }

    /// Acceptance 2: a removed key makes no request and no write.
    #[tokio::test]
    async fn auto_capture_skips_a_removed_key_before_any_request() {
        let key = captured_key("sub-a");
        let other = captured_key("sub-b");
        let io = auto_io("auto-removed");
        assert_eq!(
            auto_capture_with(&io, &new_token_cache(), &[other.clone(), key.clone()]).await,
            Ok(AutoCaptured::SkippedRemoved)
        );
        assert_eq!(io.network_calls(), 0);
        assert_eq!(io.artifact_calls.get(), 0);
        assert!(io.writes().is_empty());
        assert_eq!(io.reads_of_captured_items(), 0);

        // Control: another account's removal does not skip this one.
        let io = auto_io("auto-removed-control");
        assert!(matches!(
            auto_capture_with(&io, &new_token_cache(), &[other]).await,
            Ok(AutoCaptured::Captured(_))
        ));
        assert_eq!(io.writes().len(), 1);
    }

    /// Acceptance 2: an identical stored refresh token is `Unchanged` with no
    /// scan, request or write.
    #[tokio::test]
    async fn auto_capture_of_a_stored_token_does_nothing() {
        let key = captured_key("sub-a");
        let io = auto_io("auto-unchanged");
        io.items
            .borrow_mut()
            .insert(key.clone(), stored_value("1//rt-a", AUD, &secret('a')));
        assert_eq!(
            auto_capture_with(&io, &new_token_cache(), &[]).await,
            Ok(AutoCaptured::Unchanged(CapturedAccount {
                key: key.clone(),
                label: "stored@example.com".to_string(),
            }))
        );
        assert_eq!(io.artifact_calls.get(), 0, "no client scan");
        assert_eq!(io.network_calls(), 0, "no request");
        assert!(io.writes().is_empty(), "no write");

        // Control: a different stored token is a new login and is captured.
        let io = auto_io("auto-unchanged-control");
        io.items
            .borrow_mut()
            .insert(key.clone(), stored_value("1//rt-old", AUD, &secret('a')));
        assert!(matches!(
            auto_capture_with(&io, &new_token_cache(), &[]).await,
            Ok(AutoCaptured::Captured(_))
        ));
        assert_eq!(io.writes().len(), 1);
        assert_eq!(decode_value(&io.items.borrow()[&key]).0, "1//rt-a");
    }

    /// Acceptance 1 and WIN-P9 S2 G1: both paths require Google's
    /// `id_token`. Another account's is `AccountMismatch`; no usable one says
    /// nothing about the account (`InvalidCredentialFormat`). Nothing is
    /// written either way. Before S2 the manual path wrote without one.
    #[tokio::test]
    async fn auto_capture_requires_googles_id_token_for_the_same_sub() {
        for (tag, extra, expected) in [
            (
                "auto-no-id-token",
                json!({}),
                CaptureError::InvalidCredentialFormat,
            ),
            (
                "auto-other-sub",
                json!({ "id_token": jwt(json!({ "sub": "sub-b", "aud": AUD })) }),
                CaptureError::AccountMismatch,
            ),
            (
                "auto-bad-id-token",
                json!({ "id_token": "not-a-jwt" }),
                CaptureError::InvalidCredentialFormat,
            ),
        ] {
            let mut io = auto_io(tag);
            let extra = extra.clone();
            io.token = Box::new(move |_, _| Ok(token_ok("ya29.a", extra.clone())));
            assert_eq!(auto_capture_with(&io, &new_token_cache(), &[]).await, Err(expected), "{tag}");
            assert!(io.writes().is_empty(), "{tag}");
            assert!(io.items.borrow().is_empty(), "{tag}");
        }
        let mut io = auto_io("manual-no-id-token");
        io.token = Box::new(|_, _| Ok(token_ok("ya29.a", json!({}))));
        assert_eq!(
            capture_with(&io, &new_token_cache()).await.err(),
            Some(CaptureError::InvalidCredentialFormat)
        );
        assert!(io.writes().is_empty());
        assert!(io.items.borrow().is_empty());
    }

    /// Acceptance 2: agy not found is `not_signed_in`, any other read failure
    /// is `paused`; neither reaches the network or a write.
    #[tokio::test]
    async fn auto_capture_pauses_on_any_agy_read_but_success_or_not_found() {
        let mut io = auto_io("auto-paused");
        io.agy_read = Some(AgyRead::Failed);
        assert_eq!(auto_capture_with(&io, &new_token_cache(), &[]).await, Err(CaptureError::Paused));
        assert_eq!(io.network_calls(), 0);
        assert!(io.writes().is_empty());

        let mut io = auto_io("auto-not-signed-in");
        io.agy_read = Some(AgyRead::NotFound);
        assert_eq!(
            auto_capture_with(&io, &new_token_cache(), &[]).await,
            Err(CaptureError::NotSignedIn)
        );
        assert_eq!(io.cred_calls.borrow().len(), 2, "both agy targets, nothing else");
        assert_eq!(io.network_calls(), 0);
        assert_eq!(
            [
                CaptureError::Paused.code(),
                CaptureError::NotSignedIn.code()
            ],
            ["paused", "not_signed_in"]
        );

        // The manual path reports either as not signed in.
        for read in [AgyRead::Failed, AgyRead::NotFound] {
            let mut io = auto_io("manual-agy-read");
            io.agy_read = Some(read);
            assert_eq!(
                capture_with(&io, &new_token_cache()).await.err(),
                Some(CaptureError::AgyNotSignedIn)
            );
        }
    }

    // ── agy 1.4.x login format: no stored id_token (WIN-P9 S2, AGY14-M port) ──

    const LOCAL_EMAIL: &str = "fresh@example.com";
    /// Google's spelling of the same address: the comparison ignores ASCII case.
    const GOOGLE_EMAIL: &str = "Fresh@Example.COM";

    /// agy 1.4.x's Windows credential (agy 1.4.8, measured 2026-11-05 on a
    /// Windows device by a structure-only probe): raw UTF-8 JSON with
    /// `token`, `auth_method` and `id_token_email`, and no `id_token` key.
    fn agy14_login(refresh_token: &str, id_token_email: &str) -> Value {
        json!({
            "token": {
                "access_token": "ya29.stored",
                "token_type": "Bearer",
                "refresh_token": refresh_token,
                "expiry": "2026-11-05T00:00:00Z",
                "expires_in": 3599,
            },
            "auth_method": "oauth2.0",
            "id_token_email": id_token_email,
        })
    }

    fn agy14_item(refresh_token: &str, id_token_email: &str) -> Vec<u8> {
        agy14_login(refresh_token, id_token_email)
            .to_string()
            .into_bytes()
    }

    /// Two candidate clients, OTHER first, then AUD, sharing one secret.
    fn agy14_artifacts() -> Vec<Vec<u8>> {
        vec![format!("ls\0{OTHER}\0{AUD}\0{}\0", secret('a')).into_bytes()]
    }

    fn google_answer(sub: &str, aud: &str, email: Option<&str>) -> (u16, String) {
        let mut claims = json!({ "sub": sub, "aud": aud });
        if let Some(email) = email {
            claims["email"] = json!(email);
        }
        token_ok("ya29.a", json!({ "id_token": jwt(claims) }))
    }

    fn oauth_error(status: u16, code: &str) -> (u16, String) {
        (status, json!({ "error": code }).to_string())
    }

    /// The macOS F3 shape: the first candidate is not the issuing client
    /// (`unauthorized_client`), the second (AUD) succeeds and Google's
    /// `id_token` names `g-sub`, `aud` = AUD and the email in another case.
    fn agy14_io(tag: &str) -> FakeIo {
        let mut io = FakeIo::new(tag);
        io.agy_item = Some(agy14_item("1//rt-n", LOCAL_EMAIL));
        io.artifacts = agy14_artifacts();
        io.token = Box::new(|client, _| {
            Ok(if client.id == AUD {
                google_answer("g-sub", AUD, Some(GOOGLE_EMAIL))
            } else {
                oauth_error(401, "unauthorized_client")
            })
        });
        io
    }

    /// Test list 1, 12a: keyed by Google's `sub`, labelled with Google's
    /// email, the succeeding client stored. Google's email differs from
    /// `id_token_email` only in case, so a case-sensitive compare fails here.
    #[tokio::test]
    async fn agy14_capture_keys_by_googles_sub_and_labels_with_googles_email() {
        let io = agy14_io("agy14-capture");
        assert_eq!(
            capture_with(&io, &new_token_cache()).await,
            Ok(CapturedAccount {
                key: captured_key("g-sub"),
                label: GOOGLE_EMAIL.to_string(),
            }),
            "Google's email must match id_token_email ASCII case-insensitively"
        );
        assert_eq!(io.writes().len(), 1);
        let items = io.items.borrow();
        assert_eq!(items.len(), 1);
        assert_eq!(
            decode_value(&items[&captured_key("g-sub")]),
            ("1//rt-n".to_string(), AUD.to_string(), secret('a')),
            "the client that succeeded is stored, with agy's refresh token"
        );
    }

    /// Test list 2: Google's email other than `id_token_email`, or missing,
    /// is `AccountMismatch` with no write. Control: the matching email writes
    /// once.
    #[tokio::test]
    async fn agy14_capture_rejects_another_or_missing_google_email() {
        for (google_email, expected) in [
            (
                Some("other@example.com"),
                Err(CaptureError::AccountMismatch),
            ),
            (None, Err(CaptureError::AccountMismatch)),
            (
                Some(LOCAL_EMAIL),
                Ok(CapturedAccount {
                    key: captured_key("g-sub"),
                    label: LOCAL_EMAIL.to_string(),
                }),
            ),
        ] {
            let mut io = agy14_io("agy14-email");
            io.token =
                Box::new(move |client, _| Ok(google_answer("g-sub", &client.id, google_email)));
            let writes_expected = usize::from(expected.is_ok());
            assert_eq!(capture_with(&io, &new_token_cache()).await, expected, "{google_email:?}");
            assert_eq!(io.writes().len(), writes_expected, "{google_email:?}");
            assert_eq!(io.items.borrow().len(), writes_expected, "{google_email:?}");
        }
    }

    /// Test list 3: a response with no usable `id_token` (absent, not a JWT,
    /// no or empty `sub`) is `InvalidCredentialFormat` with no write.
    /// Control: a complete one writes once.
    #[tokio::test]
    async fn agy14_capture_requires_a_usable_id_token() {
        let full = jwt(json!({ "sub": "g-sub", "aud": AUD, "email": LOCAL_EMAIL }));
        for (tag, extra, expected_err) in [
            (
                "absent",
                json!({}),
                Some(CaptureError::InvalidCredentialFormat),
            ),
            (
                "not-a-jwt",
                json!({ "id_token": "not-a-jwt" }),
                Some(CaptureError::InvalidCredentialFormat),
            ),
            (
                "no-sub",
                json!({ "id_token": jwt(json!({ "aud": AUD, "email": LOCAL_EMAIL })) }),
                Some(CaptureError::InvalidCredentialFormat),
            ),
            (
                "empty-sub",
                json!({ "id_token": jwt(json!({ "sub": "", "aud": AUD, "email": LOCAL_EMAIL })) }),
                Some(CaptureError::InvalidCredentialFormat),
            ),
            ("control", json!({ "id_token": full }), None),
        ] {
            let mut io = agy14_io(&format!("agy14-id-token-{tag}"));
            io.token = Box::new(move |client, _| {
                Ok(if client.id == AUD {
                    token_ok("ya29.a", extra.clone())
                } else {
                    oauth_error(401, "invalid_client")
                })
            });
            let outcome = capture_with(&io, &new_token_cache()).await;
            assert_eq!(outcome.as_ref().err().copied(), expected_err, "{tag}");
            let writes = usize::from(expected_err.is_none());
            assert_eq!(io.writes().len(), writes, "{tag}");
            assert_eq!(io.items.borrow().len(), writes, "{tag}");
        }
    }

    /// Test list 4, 12b and WIN-P9 S2 G1: on BOTH capture paths (manual and
    /// automatic) and BOTH login formats, Google's `aud` other than the
    /// client that refreshed (or none) is `AccountMismatch`, and a response
    /// with no usable `id_token` is `InvalidCredentialFormat`, each with zero
    /// writes. On the old format another `sub` than the stored one is
    /// `AccountMismatch`; on agy 1.4.x (no stored `sub`) the key is Google's
    /// `sub`. Control: a complete answer writes once under
    /// `captured_key(Google's sub)`.
    #[tokio::test]
    async fn response_checks_hold_on_both_capture_paths_and_formats() {
        let answer = |sub: &str, aud: Option<&str>| {
            let mut claims = json!({ "sub": sub, "email": LOCAL_EMAIL });
            if let Some(aud) = aud {
                claims["aud"] = json!(aud);
            }
            json!({ "id_token": jwt(claims) })
        };
        for (format, item) in [
            ("agy14", agy14_item("1//rt-n", LOCAL_EMAIL)),
            (
                "old",
                agy_item("1//rt-n", Some(claims("g-sub", AUD, LOCAL_EMAIL))),
            ),
        ] {
            let other_sub = if format == "old" {
                Err(CaptureError::AccountMismatch)
            } else {
                Ok(captured_key("other-sub"))
            };
            for (case, extra, expected) in [
                (
                    "aud-other",
                    answer("g-sub", Some(OTHER)),
                    Err(CaptureError::AccountMismatch),
                ),
                (
                    "aud-missing",
                    answer("g-sub", None),
                    Err(CaptureError::AccountMismatch),
                ),
                (
                    "no-id-token",
                    json!({}),
                    Err(CaptureError::InvalidCredentialFormat),
                ),
                (
                    "not-a-jwt",
                    json!({ "id_token": "not-a-jwt" }),
                    Err(CaptureError::InvalidCredentialFormat),
                ),
                ("other-sub", answer("other-sub", Some(AUD)), other_sub),
                ("control", answer("g-sub", Some(AUD)), Ok(captured_key("g-sub"))),
            ] {
                for auto in [false, true] {
                    let tag = format!("{format} {case} auto={auto}");
                    let mut io = FakeIo::new("response-checks");
                    io.agy_item = Some(item.clone());
                    io.artifacts = agy14_artifacts();
                    let extra = extra.clone();
                    io.token = Box::new(move |client, _| {
                        Ok(if client.id == AUD {
                            token_ok("ya29.a", extra.clone())
                        } else {
                            oauth_error(401, "invalid_client")
                        })
                    });
                    let outcome = if auto {
                        auto_capture_with(&io, &new_token_cache(), &[]).await.map(|outcome| match outcome {
                            AutoCaptured::Captured(account) => account.key,
                            other => panic!("{tag}: {other:?}"),
                        })
                    } else {
                        capture_with(&io, &new_token_cache()).await.map(|account| account.key)
                    };
                    assert_eq!(outcome, expected, "{tag}");
                    let writes = usize::from(expected.is_ok());
                    assert_eq!(io.writes().len(), writes, "{tag}");
                    assert_eq!(io.items.borrow().len(), writes, "{tag}");
                    assert!(!io.token_calls.borrow().is_empty(), "{tag}: a refresh ran");
                }
            }
        }
    }

    /// Test list 5 and 6: the first candidate refuses (macOS F3 measured
    /// `unauthorized_client`, then `invalid_client`; RFC 6749 also allows
    /// `invalid_grant` for a client mismatch; any other refusal, such as a
    /// 401 `deleted_client`, goes on too). The search goes on in scan order
    /// and the second client is stored.
    #[tokio::test]
    async fn agy14_capture_tries_every_candidate_in_order() {
        for (status, first) in [
            (401, "unauthorized_client"),
            (401, "invalid_client"),
            (400, "invalid_grant"),
            (401, "deleted_client"),
        ] {
            let mut io = agy14_io(&format!("agy14-search-{first}"));
            io.token = Box::new(move |client, _| {
                Ok(if client.id == AUD {
                    google_answer("g-sub", AUD, Some(LOCAL_EMAIL))
                } else {
                    oauth_error(status, first)
                })
            });
            let account = capture_with(&io, &new_token_cache()).await;
            assert_eq!(
                account.as_ref().map(|account| account.key.clone()),
                Ok(captured_key("g-sub")),
                "{first}"
            );
            assert_eq!(
                *io.token_calls.borrow(),
                vec![
                    (OTHER.to_string(), secret('a'), "1//rt-n".to_string()),
                    (AUD.to_string(), secret('a'), "1//rt-n".to_string()),
                ],
                "{first}"
            );
            assert_eq!(
                decode_value(&io.items.borrow()[&captured_key("g-sub")]).1,
                AUD,
                "{first}: the second client is stored"
            );
        }
    }

    /// Test list 7: no candidate succeeds. `RefreshRejected` only when one
    /// said `invalid_grant`; otherwise `OAuthClientRejected`. Another code
    /// does not end the search. Nothing is written.
    #[tokio::test]
    async fn agy14_capture_without_a_successful_candidate_writes_nothing() {
        for (tag, answers, expected, calls) in [
            (
                "wrong-clients",
                ["unauthorized_client", "invalid_client"],
                CaptureError::OAuthClientRejected,
                2,
            ),
            (
                "grant-then-client",
                ["invalid_grant", "invalid_client"],
                CaptureError::RefreshRejected,
                2,
            ),
            (
                "client-then-grant",
                ["invalid_client", "invalid_grant"],
                CaptureError::RefreshRejected,
                2,
            ),
            (
                "other-continues",
                ["deleted_client", "invalid_client"],
                CaptureError::OAuthClientRejected,
                2,
            ),
            (
                "other-then-grant",
                ["invalid_request", "invalid_grant"],
                CaptureError::RefreshRejected,
                2,
            ),
        ] {
            let mut io = agy14_io(&format!("agy14-none-{tag}"));
            io.token = Box::new(move |client, _| {
                Ok(oauth_error(400, answers[usize::from(client.id == AUD)]))
            });
            assert_eq!(capture_with(&io, &new_token_cache()).await.err(), Some(expected), "{tag}");
            assert_eq!(io.token_calls.borrow().len(), calls, "{tag}");
            assert!(io.writes().is_empty(), "{tag}");
            assert!(io.items.borrow().is_empty(), "{tag}");
        }
    }

    /// Test list 8 (macOS security review F1): agy 1.4.x's login names its
    /// account only in Google's answer, so a removed account is skipped after
    /// the candidate search (each client in turn until one succeeds: two
    /// requests with this fixture) and before the write. The removed check
    /// comes before the aud and email checks, so a removed account whose
    /// Google email differs is still `SkippedRemoved`, never a mismatch.
    /// Controls: not removed, the differing email is `AccountMismatch` and
    /// the matching one is written.
    #[tokio::test]
    async fn agy14_auto_capture_skips_a_removed_key_after_the_candidate_search() {
        let key = captured_key("g-sub");
        for (tag, google_email, removed, expected) in [
            (
                "removed-other-email",
                "someone-else@example.com",
                true,
                Ok(AutoCaptured::SkippedRemoved),
            ),
            (
                "removed-same-email",
                LOCAL_EMAIL,
                true,
                Ok(AutoCaptured::SkippedRemoved),
            ),
            (
                "kept-other-email",
                "someone-else@example.com",
                false,
                Err(CaptureError::AccountMismatch),
            ),
            (
                "kept-same-email",
                LOCAL_EMAIL,
                false,
                Ok(AutoCaptured::Captured(CapturedAccount {
                    key: key.clone(),
                    label: LOCAL_EMAIL.to_string(),
                })),
            ),
        ] {
            let mut io = agy14_io(&format!("agy14-auto-{tag}"));
            io.token = Box::new(move |client, _| {
                Ok(if client.id == AUD {
                    google_answer("g-sub", AUD, Some(google_email))
                } else {
                    oauth_error(401, "unauthorized_client")
                })
            });
            let removed_keys = if removed {
                vec![key.clone()]
            } else {
                vec![captured_key("sub-other")]
            };
            assert_eq!(auto_capture_with(&io, &new_token_cache(), &removed_keys).await, expected, "{tag}");
            assert_eq!(
                io.token_calls.borrow().len(),
                2,
                "{tag}: each candidate until one succeeds"
            );
            let writes = usize::from(matches!(expected, Ok(AutoCaptured::Captured(_))));
            assert_eq!(io.writes().len(), writes, "{tag}");
            assert_eq!(io.items.borrow().len(), writes, "{tag}");
        }
    }

    /// Review round 3, item 1: only a JSON object carrying an OAuth `error`
    /// code moves the agy 1.4.x search to the next candidate. A proxy or
    /// captive-portal page (not a JSON object, or a non-2xx object without
    /// `error`) stops it as `RefreshUnreachable`, and a 2xx without
    /// `access_token` stops it as `InvalidCredentialFormat`; neither sends
    /// agy's refresh token to a further client. Control: a JSON
    /// `deleted_client` goes on and the second candidate is captured.
    #[tokio::test]
    async fn agy14_search_stops_on_an_answer_that_is_not_oauth() {
        for (tag, status, body, expected) in [
            (
                "proxy-403-html",
                403,
                "<html><body>Access denied by proxy</body></html>",
                Err(CaptureError::RefreshUnreachable),
            ),
            (
                "portal-200-html",
                200,
                "<html>Sign in to the network</html>",
                Err(CaptureError::RefreshUnreachable),
            ),
            ("200-array", 200, "[]", Err(CaptureError::RefreshUnreachable)),
            (
                "400-object-without-error",
                400,
                r#"{"message":"blocked"}"#,
                Err(CaptureError::RefreshUnreachable),
            ),
            (
                "200-without-access-token",
                200,
                r#"{"token_type":"Bearer"}"#,
                Err(CaptureError::InvalidCredentialFormat),
            ),
            (
                "deleted-client",
                401,
                r#"{"error":"deleted_client"}"#,
                Ok(captured_key("g-sub")),
            ),
        ] {
            for auto in [false, true] {
                let tag = format!("{tag} auto={auto}");
                let mut io = agy14_io("agy14-not-oauth");
                io.token = Box::new(move |client, _| {
                    Ok(if client.id == AUD {
                        google_answer("g-sub", AUD, Some(LOCAL_EMAIL))
                    } else {
                        (status, body.to_string())
                    })
                });
                let outcome = if auto {
                    auto_capture_with(&io, &new_token_cache(), &[]).await.map(|outcome| match outcome {
                        AutoCaptured::Captured(account) => account.key,
                        other => panic!("{tag}: {other:?}"),
                    })
                } else {
                    capture_with(&io, &new_token_cache()).await.map(|account| account.key)
                };
                assert_eq!(outcome, expected, "{tag}");
                let calls = if expected.is_ok() { 2 } else { 1 };
                assert_eq!(io.token_calls.borrow().len(), calls, "{tag}");
                assert_eq!(
                    io.token_calls.borrow()[0].0,
                    OTHER,
                    "{tag}: the first candidate answered"
                );
                let writes = usize::from(expected.is_ok());
                assert_eq!(io.writes().len(), writes, "{tag}");
                assert_eq!(io.items.borrow().len(), writes, "{tag}");
            }
        }
    }

    /// A transport failure on the first agy 1.4.x candidate stops the search
    /// as `RefreshUnreachable`: no further token request, no write, on both
    /// capture paths.
    #[tokio::test]
    async fn agy14_search_stops_on_a_transport_failure() {
        for auto in [false, true] {
            let mut io = agy14_io("agy14-transport");
            io.token = Box::new(|client, _| {
                if client.id == AUD {
                    Ok(google_answer("g-sub", AUD, Some(LOCAL_EMAIL)))
                } else {
                    Err(ProviderFetchFailure::transient(
                        "unreachable",
                        None,
                        SafeTransportDiagnostic::server_error(503),
                    ))
                }
            });
            let error = if auto {
                auto_capture_with(&io, &new_token_cache(), &[]).await.err()
            } else {
                capture_with(&io, &new_token_cache()).await.err()
            };
            assert_eq!(error, Some(CaptureError::RefreshUnreachable), "auto={auto}");
            assert_eq!(io.token_calls.borrow().len(), 1, "auto={auto}");
            assert_eq!(io.token_calls.borrow()[0].0, OTHER, "auto={auto}");
            assert!(io.writes().is_empty(), "auto={auto}");
            assert!(io.items.borrow().is_empty(), "auto={auto}");
        }
    }

    /// Review round 3, item 2: the removed check on Google's `sub` is for agy
    /// 1.4.x only. An old-format login (stored `sub-a`, not removed) whose
    /// refresh answer names another account, one the user removed, stays
    /// `AccountMismatch` and writes nothing. Control: the same answer for a
    /// 1.4.x login is `SkippedRemoved`.
    #[tokio::test]
    async fn the_response_sub_removed_check_is_for_agy14_only() {
        let removed = captured_key("g-removed");
        for (format, item, expected) in [
            (
                "old",
                agy_item("1//rt-n", Some(claims("sub-a", AUD, LOCAL_EMAIL))),
                Err(CaptureError::AccountMismatch),
            ),
            (
                "agy14",
                agy14_item("1//rt-n", LOCAL_EMAIL),
                Ok(AutoCaptured::SkippedRemoved),
            ),
        ] {
            let mut io = agy14_io(&format!("removed-sub-{format}"));
            io.agy_item = Some(item);
            io.token = Box::new(|client, _| {
                Ok(if client.id == AUD {
                    google_answer("g-removed", AUD, Some(LOCAL_EMAIL))
                } else {
                    oauth_error(401, "unauthorized_client")
                })
            });
            assert_eq!(
                auto_capture_with(&io, &new_token_cache(), std::slice::from_ref(&removed)).await,
                expected,
                "{format}"
            );
            assert!(!io.token_calls.borrow().is_empty(), "{format}: a refresh ran");
            assert!(io.writes().is_empty(), "{format}");
            assert!(io.items.borrow().is_empty(), "{format}");
        }
    }

    /// Test list 9: a registered account's credential already holding agy's
    /// refresh token is `Unchanged` with no scan and no request, found
    /// without knowing the key in advance. Controls: a different stored token
    /// refreshes and writes; a matching credential whose key the user removed
    /// is not answered from, so the refresh happens and the removal still
    /// holds.
    #[tokio::test]
    async fn agy14_auto_capture_finds_a_stored_token_among_registered_accounts() {
        let key = captured_key("g-sub");
        let other = captured_key("sub-other");
        let register = |io: &mut FakeIo, token: &str| {
            io.registered_accounts = vec![
                CapturedAccount {
                    key: other.clone(),
                    label: "other@example.com".to_string(),
                },
                CapturedAccount {
                    key: key.clone(),
                    label: GOOGLE_EMAIL.to_string(),
                },
            ];
            let mut items = io.items.borrow_mut();
            items.insert(
                other.clone(),
                stored_value("1//rt-other", AUD, &secret('a')),
            );
            items.insert(key.clone(), stored_value(token, AUD, &secret('a')));
        };

        let mut io = agy14_io("agy14-auto-unchanged");
        register(&mut io, "1//rt-n");
        assert_eq!(
            auto_capture_with(&io, &new_token_cache(), &[]).await,
            Ok(AutoCaptured::Unchanged(CapturedAccount {
                key: key.clone(),
                label: LOCAL_EMAIL.to_string(),
            }))
        );
        assert_eq!(io.token_calls.borrow().len(), 0, "no request");
        assert_eq!(io.artifact_calls.get(), 0, "no client scan");
        assert!(io.writes().is_empty(), "no write");
        assert_eq!(
            io.reads_of_captured_items(),
            2,
            "both registered credentials read"
        );

        let mut io = agy14_io("agy14-auto-unchanged-control");
        register(&mut io, "1//rt-old");
        assert!(matches!(
            auto_capture_with(&io, &new_token_cache(), &[]).await,
            Ok(AutoCaptured::Captured(_))
        ));
        assert_eq!(
            io.token_calls.borrow().len(),
            2,
            "a different token refreshes"
        );
        assert_eq!(io.writes().len(), 1);
        assert_eq!(decode_value(&io.items.borrow()[&key]).0, "1//rt-n");

        let mut io = agy14_io("agy14-auto-unchanged-removed");
        register(&mut io, "1//rt-n");
        assert_eq!(
            auto_capture_with(&io, &new_token_cache(), std::slice::from_ref(&key)).await,
            Ok(AutoCaptured::SkippedRemoved)
        );
        assert_eq!(
            io.reads_of_captured_items(),
            1,
            "the removed key is not read"
        );
        assert!(io.writes().is_empty());
    }

    /// Test list 10: only an ABSENT `id_token` takes the new path. Both
    /// fields: the old path (stored `aud`'s client only, stored `sub`'s key,
    /// the stored id_token's email). A present but malformed `id_token`, or
    /// neither field (or an empty `id_token_email`), is
    /// `AgyLoginMissingIdentity` before any scan or request.
    #[tokio::test]
    async fn agy14_only_an_absent_id_token_takes_the_new_path() {
        let mut both = agy14_login("1//rt-n", "zzz@example.com");
        both["id_token"] = json!(jwt(claims("sub-a", AUD, "a@example.com")));
        let mut io = agy14_io("agy14-both");
        io.agy_item = Some(both.to_string().into_bytes());
        io.token = Box::new(|client, _| Ok(google_answer("sub-a", &client.id, None)));
        assert_eq!(
            capture_with(&io, &new_token_cache()).await,
            Ok(CapturedAccount {
                key: captured_key("sub-a"),
                label: "a@example.com".to_string(),
            })
        );
        assert_eq!(
            *io.token_calls.borrow(),
            vec![(AUD.to_string(), secret('a'), "1//rt-n".to_string())],
            "only the stored aud's client"
        );

        let mut malformed: Vec<(&str, Value)> = Vec::new();
        for (tag, id_token) in [
            ("not-a-jwt", json!("not-a-jwt")),
            ("empty", json!("")),
            ("null", Value::Null),
            ("no-sub", json!(jwt(json!({ "aud": AUD })))),
        ] {
            let mut login = agy14_login("1//rt-n", LOCAL_EMAIL);
            login["id_token"] = id_token;
            malformed.push((tag, login));
        }
        let mut neither = agy14_login("1//rt-n", LOCAL_EMAIL);
        neither.as_object_mut().unwrap().remove("id_token_email");
        malformed.push(("neither", neither));
        malformed.push(("empty-email", agy14_login("1//rt-n", "  ")));

        for (tag, login) in malformed {
            for auto in [false, true] {
                let mut io = agy14_io(&format!("agy14-malformed-{tag}"));
                io.agy_item = Some(login.to_string().into_bytes());
                let error = if auto {
                    auto_capture_with(&io, &new_token_cache(), &[]).await.err()
                } else {
                    capture_with(&io, &new_token_cache()).await.err()
                };
                assert_eq!(
                    error,
                    Some(CaptureError::AgyLoginMissingIdentity),
                    "{tag} auto={auto}"
                );
                assert_eq!(io.token_calls.borrow().len(), 0, "{tag} auto={auto}");
                assert_eq!(io.artifact_calls.get(), 0, "{tag} auto={auto}");
                assert!(io.writes().is_empty(), "{tag} auto={auto}");
            }
        }
    }

    /// Acceptance 9. The FFI marker (`login_marker_with`, which
    /// `tb_antigravity_login_marker` calls through `SystemCapturedIo`) and
    /// `agy_login_marker` are one function, and so is the marker the agy
    /// route stamps on its card (`fetch_agy_cli_gated`).
    #[tokio::test]
    async fn agy_login_marker_is_one_function_for_every_path() {
        const FILETIME: u64 = 134_037_498_000_000_000;
        let mut io = FakeIo::new("marker");
        io.agy_last_written = Ok(Some(FILETIME));
        let ffi_path = login_marker_with(&io);
        let function = agy_login_marker(Ok(Some(FILETIME)));
        assert_eq!(
            ffi_path.as_deref().map(str::as_bytes),
            Some(b"134037498000000000".as_slice())
        );
        assert_eq!(ffi_path, function);

        io.agy_last_written = Ok(None);
        assert_eq!(login_marker_with(&io).as_deref(), Some("absent"));
        io.agy_last_written = Err(());
        assert_eq!(login_marker_with(&io), None);
        assert!(
            io.cred_calls.borrow().is_empty(),
            "the marker reads no blob"
        );
        assert_eq!(io.network_calls(), 0);

        // The agy route, driven through its seam with the same `LastWritten`.
        io.agy_last_written = Ok(Some(FILETIME));
        let fakes = super::tests::AgyFakes::signed_in(FILETIME);
        let card = fakes
            .poll_with(&AgyLatch::new(), super::tests::agy_success)
            .await
            .expect("a parsed run is a card");
        assert_eq!(card.agy_login_marker, function);
        assert_eq!(card.agy_login_marker, login_marker_with(&io));
    }

    #[test]
    fn quota_summary_maps_like_the_agy_route() {
        // A chosen clock, not a measured capture instant: at it the in-use
        // buckets are past their cycle start.
        let now = DateTime::parse_from_rfc3339("2026-10-02T07:58:14Z")
            .unwrap()
            .with_timezone(&Utc);
        let body = json!({
            "groups": [
                { "displayName": "Gemini Models", "buckets": [
                    { "bucketId": "gemini-weekly", "displayName": "Weekly Limit Remaining",
                      "remainingFraction": 0.968718, "resetTime": "2026-10-08T18:46:28Z", "window": "weekly" },
                    { "bucketId": "gemini-5h", "displayName": "Five Hour Limit Remaining",
                      "remainingFraction": 0.8799, "resetTime": "2026-10-02T11:20:43Z", "window": "5h" }
                ]},
                { "displayName": "Claude and GPT models", "buckets": [
                    { "bucketId": "3p-weekly", "displayName": "Weekly Limit Remaining",
                      "remainingFraction": 1, "resetTime": "2026-10-09T07:58:14Z", "window": "weekly" },
                    { "displayName": "No id is skipped", "remainingFraction": 1 },
                    { "bucketId": "3p-5h", "displayName": "Five Hour Limit Remaining", "window": "5h" }
                ]}
            ]
        });
        let windows = windows_from_quota_summary(&body.to_string(), now);
        // The same buckets as agy's `/usage` JSON on Windows.
        let agy = json!({ "status": "SUCCESS", "command": { "name": "usage", "data": { "groups": [
            { "name": "Gemini Models", "buckets": [
                { "id": "gemini-weekly", "name": "Weekly Limit Remaining", "window": "weekly",
                  "remaining_fraction": 0.968718, "reset_time": "2026-10-08T18:46:28Z" },
                { "id": "gemini-5h", "name": "Five Hour Limit Remaining", "window": "5h",
                  "remaining_fraction": 0.8799, "reset_time": "2026-10-02T11:20:43Z" } ] },
            { "name": "Claude and GPT models", "buckets": [
                { "id": "3p-weekly", "name": "Weekly Limit Remaining", "window": "weekly",
                  "remaining_fraction": 1.0, "reset_time": "2026-10-09T07:58:14Z" } ] }
        ] } } });
        let agy_windows = parse_agy_usage(agy.to_string().as_bytes(), now)
            .unwrap()
            .windows;
        assert_eq!(
            serde_json::to_value(&windows).unwrap(),
            serde_json::to_value(&agy_windows).unwrap(),
            "a captured card reads exactly like the agy route's"
        );
        assert_eq!(
            windows[0].label_for_test(),
            "Gemini Models · Weekly Limit Remaining"
        );
        assert_eq!(
            windows[1].pace_window_key_for_test(),
            Some("agy.gemini-5h.v1")
        );
        // The declared window becomes the duration only for a bucket in use
        // whose cycle has started: gemini-weekly (0.97, start 10-01) and
        // gemini-5h (0.88, reset 11:20, start 06:20 <= now). 3p-weekly is
        // unused (fraction 1): no contract.
        let durations: Vec<Option<i64>> = windows
            .iter()
            .map(|w| w.duration_seconds_for_test())
            .collect();
        assert_eq!(durations, [Some(7 * 86_400), Some(5 * 3_600), None]);
        assert!(windows_from_quota_summary("not json", now).is_empty());
        assert!(windows_from_quota_summary("{}", now).is_empty());
    }

    /// Port of macOS d1674a3b: the local server's grouped summary replaces the
    /// per-model quotas and keeps the identity. The summary is the shape
    /// measured on the Windows test machine (2026-10-29), descriptions left
    /// out.
    #[test]
    fn local_summary_replaces_per_model_effort_variants() {
        let now = DateTime::parse_from_rfc3339("2026-10-29T08:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let body = json!({ "response": { "groups": [
            { "displayName": "Gemini Models", "buckets": [
                { "bucketId": "gemini-weekly", "displayName": "Weekly Limit Remaining",
                  "window": "weekly", "remainingFraction": 0.99982035, "resetTime": "2026-11-04T09:32:38Z" },
                { "bucketId": "gemini-5h", "displayName": "Five Hour Limit Remaining",
                  "window": "5h", "remainingFraction": 1, "resetTime": "2026-10-29T06:01:37Z" }
            ]},
            { "displayName": "Claude and GPT models", "buckets": [
                { "bucketId": "3p-weekly", "displayName": "Weekly Limit Remaining",
                  "window": "weekly", "remainingFraction": 0.999894, "resetTime": "2026-10-30T00:36:49Z" },
                { "bucketId": "3p-5h", "displayName": "Five Hour Limit Remaining",
                  "window": "5h", "remainingFraction": 1, "resetTime": "2026-10-29T06:01:37Z" }
            ]},
            { "displayName": "Gemini 4 Argon", "buckets": [
                { "bucketId": "gemini-argon-wtu-weekly", "displayName": "Gemini 4 Argon Weekly Limit",
                  "window": "weekly", "remainingFraction": 0.1598688, "resetTime": "2026-10-31T15:50:17Z" }
            ]}
        ]}});
        for summary in [body.to_string(), body["response"].to_string()] {
            let status = parse_user_status(&local_user_status_with_effort_variants(), now).unwrap();
            assert_eq!(status.windows.len(), 3, "fixture: one row per variant");
            let fetched = local_quota_result(Some(summary), status, now).unwrap();
            assert_eq!(
                fetched.identity.as_ref().unwrap().email.as_deref(),
                Some("local@example.com")
            );
            let keys: Vec<_> = fetched
                .windows
                .iter()
                .map(|w| w.pace_window_key_for_test().unwrap())
                .collect();
            assert_eq!(keys, THREE_GROUP_IDS);
            // In use with its cycle started (reset 11-04, start 10-28): the
            // 7-day contract pace reads.
            assert_eq!(
                fetched.windows[0].duration_seconds_for_test(),
                Some(7 * 86_400)
            );
        }
    }

    #[test]
    fn local_model_quotas_remain_the_fallback_when_the_summary_is_unusable() {
        let now = summary_now();
        let status = || parse_user_status(&local_user_status_with_effort_variants(), now).unwrap();
        for summary in [None, Some("{}"), Some("not json")] {
            let fetched = local_quota_result(summary.map(str::to_string), status(), now).unwrap();
            let keys: Vec<_> = fetched
                .windows
                .iter()
                .map(|w| w.pace_window_key_for_test().unwrap().to_string())
                .collect();
            assert_eq!(keys.len(), 3, "{keys:?}");
            assert!(keys.iter().all(|key| key.starts_with("model.")), "{keys:?}");
        }
        let mut empty = status();
        empty.windows.clear();
        assert!(local_quota_result(None, empty, now).is_err());
    }

    /// The local IDE's three visible Gemini 3.8 Flash effort variants. They
    /// share one 5-hour bucket, which is why the grouped summary must win.
    fn local_user_status_with_effort_variants() -> String {
        json!({
            "userStatus": {
                "email": "local@example.com",
                "userTier": { "name": "Pro" },
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {
                            "label": "Gemini 3.8 Flash (High)",
                            "modelOrAlias": { "model": "gemini-3.8-flash-high" },
                            "quotaInfo": {
                                "remainingFraction": 0.99,
                                "resetTime": "2026-11-04T12:28:00Z"
                            }
                        },
                        {
                            "label": "Gemini 3.8 Flash (Medium)",
                            "modelOrAlias": { "model": "gemini-3.8-flash" },
                            "quotaInfo": {
                                "remainingFraction": 0.99,
                                "resetTime": "2026-11-04T12:28:00Z"
                            }
                        },
                        {
                            "label": "Gemini 3.8 Flash (Low)",
                            "modelOrAlias": { "model": "gemini-3.8-flash-low" },
                            "quotaInfo": {
                                "remainingFraction": 0.99,
                                "resetTime": "2026-11-04T12:28:00Z"
                            }
                        }
                    ]
                }
            }
        })
        .to_string()
    }

    /// S1 (WIN-P9): a `disabled` bucket and an id outside
    /// `[A-Za-z0-9._-]{1,64}` are dropped from the local server's answer as
    /// from Code Assist's. The id becomes a card id and a history key.
    #[test]
    fn local_quota_summary_drops_disabled_buckets_and_unsafe_ids() {
        let now = DateTime::parse_from_rfc3339("2026-10-29T08:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let body = json!({ "response": { "groups": [
            { "displayName": "Gemini Models", "buckets": [
                { "bucketId": "gemini-weekly", "displayName": "Weekly Limit Remaining",
                  "window": "weekly", "remainingFraction": 0.9, "resetTime": "2026-11-04T09:32:38Z" },
                { "bucketId": "off-weekly", "displayName": "Weekly Limit Remaining", "disabled": true,
                  "window": "weekly", "remainingFraction": 0.5, "resetTime": "2026-11-04T09:32:38Z" },
                { "bucketId": "a/b-weekly", "displayName": "Weekly Limit Remaining",
                  "window": "weekly", "remainingFraction": 0.5, "resetTime": "2026-11-04T09:32:38Z" }
            ]}
        ]}});
        let keys: Vec<_> = windows_from_quota_summary(&body.to_string(), now)
            .iter()
            .map(|w| w.pace_window_key_for_test().map(str::to_string))
            .collect();
        assert_eq!(keys, [Some("agy.gemini-weekly.v1".to_string())]);
    }

    /// The three groups and five buckets `agy /usage` printed on the
    /// maintainer's Mac on 2026-11-04, in the summary API's field names
    /// (ported from the Mac test; the Windows device check is separate).
    fn three_group_summary() -> Value {
        json!({ "groups": [
            { "displayName": "Gemini Models", "buckets": [
                { "bucketId": "gemini-weekly", "displayName": "Weekly Limit Remaining",
                  "remainingFraction": 0.9, "resetTime": "2026-11-08T18:46:28Z", "window": "weekly" },
                { "bucketId": "gemini-5h", "displayName": "Five Hour Limit Remaining",
                  "remainingFraction": 0.8, "resetTime": "2026-11-04T11:20:43Z", "window": "5h" }
            ]},
            { "displayName": "Claude and GPT models", "buckets": [
                { "bucketId": "3p-weekly", "displayName": "Weekly Limit Remaining",
                  "remainingFraction": 0.7, "resetTime": "2026-11-09T07:58:14Z", "window": "weekly" },
                { "bucketId": "3p-5h", "displayName": "Five Hour Limit Remaining",
                  "remainingFraction": 0.6, "resetTime": "2026-11-04T12:00:00Z", "window": "5h" }
            ]},
            { "displayName": "Gemini 4 Argon", "buckets": [
                { "bucketId": "gemini-argon-wtu-weekly", "displayName": "Gemini 4 Argon Weekly Limit",
                  "remainingFraction": 0.5, "resetTime": "2026-11-10T00:00:00Z", "window": "weekly" }
            ]}
        ]})
    }

    fn summary_card_ids(body: &Value, now: DateTime<Utc>) -> Vec<String> {
        windows_from_quota_summary(&body.to_string(), now)
            .iter()
            .map(|w| w.pace_window_key_for_test().unwrap().to_string())
            .collect()
    }

    const THREE_GROUP_IDS: [&str; 5] = [
        "agy.gemini-weekly.v1",
        "agy.gemini-5h.v1",
        "agy.3p-weekly.v1",
        "agy.3p-5h.v1",
        "agy.gemini-argon-wtu-weekly.v1",
    ];

    fn summary_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-04T08:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn quota_summary_keeps_every_measured_group_including_argon() {
        let now = summary_now();
        let windows = windows_from_quota_summary(&three_group_summary().to_string(), now);
        assert_eq!(summary_card_ids(&three_group_summary(), now), THREE_GROUP_IDS);
        assert_eq!(
            windows[4].label_for_test(),
            "Gemini 4 Argon · Gemini 4 Argon Weekly Limit"
        );
    }

    #[test]
    fn quota_summary_accepts_codexbar_envelopes_and_rejects_error_codes() {
        let now = summary_now();
        let root = three_group_summary();
        let groups = root["groups"].clone();
        for body in [
            root.clone(),
            json!({ "response": { "groups": groups.clone() } }),
            json!({ "summary": { "groups": groups.clone() } }),
            json!({ "code": 0, "groups": groups.clone() }),
            json!({ "code": "OK", "response": { "groups": groups.clone() } }),
            json!({ "code": "success", "groups": groups.clone() }),
            json!({ "code": "0", "groups": groups.clone() }),
            json!({ "code": null, "groups": groups.clone() }),
        ] {
            assert_eq!(summary_card_ids(&body, now), THREE_GROUP_IDS, "{body}");
        }
        for body in [
            json!({ "code": 7, "groups": groups.clone() }),
            json!({ "code": "PERMISSION_DENIED", "response": { "groups": groups.clone() } }),
            json!({ "code": true, "groups": groups.clone() }),
        ] {
            assert!(summary_card_ids(&body, now).is_empty(), "{body}");
        }
    }

    #[test]
    fn quota_summary_reads_field_aliases_remaining_wrappers_and_skips_disabled() {
        let now = summary_now();
        let body = json!({ "groups": [
            { "name": "Gemini Models", "buckets": [
                { "id": "by-id", "name": "Weekly Limit Remaining", "remainingFraction": 0.9 },
                { "bucketId": "wrapped", "displayName": "Five Hour Limit Remaining",
                  "remaining": { "remainingFraction": 0.4 } },
                { "bucketId": "oneof", "remaining": { "case": "remainingFraction", "value": 0.3 } },
                { "bucketId": "other-case", "remaining": { "case": "unlimited", "value": 0.3 } },
                { "bucketId": "off", "disabled": true, "remainingFraction": 0.2 },
                { "bucketId": "off-wrapped", "disabled": true, "remaining": { "remainingFraction": 0.2 } },
                { "bucketId": "on", "disabled": false, "remainingFraction": 0.1 }
            ]}
        ]});
        let windows = windows_from_quota_summary(&body.to_string(), now);
        let rows: Vec<(&str, Option<&str>)> = windows
            .iter()
            .map(|w| (w.label_for_test(), w.pace_window_key_for_test()))
            .collect();
        assert_eq!(
            rows,
            [
                ("Gemini Models · Weekly Limit Remaining", Some("agy.by-id.v1")),
                ("Gemini Models · Five Hour Limit Remaining", Some("agy.wrapped.v1")),
                ("Gemini Models · Limit", Some("agy.oneof.v1")),
                ("Gemini Models · Limit", Some("agy.on.v1")),
            ]
        );
        assert!((windows[1].remaining_for_test() - 40.0).abs() < 0.01);
        assert!((windows[2].remaining_for_test() - 30.0).abs() < 0.01);
    }

    #[test]
    fn quota_summary_skips_a_disallowed_bucket_id() {
        let now = summary_now();
        let long = "a".repeat(65);
        let max = "b".repeat(64);
        let body = json!({ "groups": [ { "displayName": "G", "buckets": [
            { "bucketId": "ok.id_1-x", "remainingFraction": 0.5 },
            { "bucketId": "has space", "remainingFraction": 0.5 },
            { "bucketId": "../escape", "remainingFraction": 0.5 },
            { "bucketId": "ünicode", "remainingFraction": 0.5 },
            { "bucketId": "back\\slash", "remainingFraction": 0.5 },
            { "bucketId": long, "remainingFraction": 0.5 },
            { "bucketId": max, "remainingFraction": 0.5 },
            { "id": "a/b", "remainingFraction": 0.5 }
        ]}]});
        assert_eq!(
            summary_card_ids(&body, now),
            ["agy.ok.id_1-x.v1".to_string(), format!("agy.{max}.v1")]
        );
    }

    #[test]
    fn code_assist_url_maps_only_the_summary_to_the_daily_host() {
        let host = |method| {
            reqwest::Url::parse(&code_assist_url(method))
                .unwrap()
                .host_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(host("retrieveUserQuotaSummary"), "daily-cloudcode-pa.googleapis.com");
        for method in ["loadCodeAssist", "fetchAvailableModels", "retrieveUserQuota"] {
            assert_eq!(host(method), "cloudcode-pa.googleapis.com", "{method}");
        }
        assert_eq!(
            code_assist_url("retrieveUserQuotaSummary"),
            "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary"
        );
    }

    #[test]
    fn code_assist_request_sends_the_hub_user_agent_to_the_mapped_host() {
        let client = antigravity_http_client(CAPTURED_CLIENT_UNAVAILABLE).unwrap();
        #[cfg(target_arch = "x86_64")]
        let expected = "antigravity/hub/2.23.0 windows/amd64";
        #[cfg(target_arch = "aarch64")]
        let expected = "antigravity/hub/2.23.0 windows/arm64";
        for (method, expected_host) in [
            ("retrieveUserQuotaSummary", "daily-cloudcode-pa.googleapis.com"),
            ("loadCodeAssist", "cloudcode-pa.googleapis.com"),
            ("fetchAvailableModels", "cloudcode-pa.googleapis.com"),
            ("retrieveUserQuota", "cloudcode-pa.googleapis.com"),
        ] {
            let request = code_assist_request(&client, method, "token", &json!({}))
                .build()
                .unwrap();
            let agent = request.headers()[reqwest::header::USER_AGENT]
                .to_str()
                .unwrap();
            assert_eq!(agent, expected, "{method}");
            assert_eq!(request.url().host_str(), Some(expected_host), "{method}");
        }
    }

    fn test_account_scope(tag: &str) -> AccountScope {
        crate::agent_account_scope::test_support::TestRefreshScope::new("antigravity", tag)
            .resolve_authoritative("antigravity", AuthoritativeIdKind::OpaqueId, "sub-test")
            .unwrap()
    }

    #[tokio::test]
    async fn quota_summary_sends_one_daily_host_request_and_never_retries() {
        let now = summary_now();
        let context = RemoteContext {
            client: antigravity_http_client(CAPTURED_CLIENT_UNAVAILABLE).unwrap(),
            access_token: "token".to_string(),
            project: Some("project".to_string()),
            plan: None,
            account_scope: test_account_scope("qsum-summary"),
            cache_binding: None,
            summary_fallback: None,
        };
        let seen = std::cell::RefCell::new(Vec::new());
        let record = |request: &reqwest::Request| {
            assert_eq!(request.timeout(), Some(&QUOTA_SUMMARY_TIMEOUT));
            seen.borrow_mut().push((
                request.url().host_str().unwrap_or_default().to_string(),
                request.url().path().to_string(),
                request.headers()[reqwest::header::USER_AGENT]
                    .to_str()
                    .unwrap()
                    .to_string(),
            ));
        };

        // Daily host answers: its groups become the windows.
        let windows = match fetch_quota_summary_with(&context, now, |request| {
            record(&request);
            async { Ok(three_group_summary().to_string()) }
        })
        .await
        {
            QuotaSummaryOutcome::Success(windows) => windows,
            other => panic!("expected Success, got {other:?}"),
        };
        assert_eq!(windows.len(), 5);
        assert_eq!(
            *seen.borrow(),
            [(
                "daily-cloudcode-pa.googleapis.com".to_string(),
                "/v1internal:retrieveUserQuotaSummary".to_string(),
                CODE_ASSIST_USER_AGENT.to_string(),
            )]
        );

        // 403 route miss and non-401 terminal status fall back with a
        // secret-free diagnostic, and still make no retry to the stable host.
        for (failure, expected) in [
            (
                CodeAssistPostFailure::Forbidden,
                SafeQuotaSummaryFallback {
                    reason: QuotaSummaryFallbackReason::Forbidden,
                    status: Some(403),
                    has_project: true,
                },
            ),
            (
                CodeAssistPostFailure::RejectedStatus {
                    status: 404,
                    failure: ProviderFetchFailure::terminal("not found"),
                },
                SafeQuotaSummaryFallback {
                    reason: QuotaSummaryFallbackReason::RejectedStatus,
                    status: Some(404),
                    has_project: true,
                },
            ),
        ] {
            seen.borrow_mut().clear();
            let result = fetch_quota_summary_with(&context, now, |request| {
                record(&request);
                async move { Err(failure) }
            })
            .await;
            assert!(
                matches!(result, QuotaSummaryOutcome::Fallback(diag) if diag == expected),
                "expected Fallback({expected:?}), got {result:?}"
            );
            assert_eq!(seen.borrow().len(), 1);
            assert_eq!(seen.borrow()[0].0, "daily-cloudcode-pa.googleapis.com");
        }

        // Transient errors and 401 auth expiration must propagate as Failed
        // instead of silently downgrading the card to per-model catalog rows.
        for failure in [
            CodeAssistPostFailure::Failure(ProviderFetchFailure::transient(
                "Antigravity retrieveUserQuotaSummary request failed. Retrying automatically.",
                None,
                SafeTransportDiagnostic::server_error(503),
            )),
            CodeAssistPostFailure::Failure(ProviderFetchFailure::terminal(
                ANTIGRAVITY_AUTH_EXPIRED,
            )),
        ] {
            seen.borrow_mut().clear();
            let result = fetch_quota_summary_with(&context, now, |request| {
                record(&request);
                async move { Err(failure) }
            })
            .await;
            assert!(
                matches!(result, QuotaSummaryOutcome::Failed(_)),
                "transient/401 must propagate as Failed, got {result:?}"
            );
            assert_eq!(seen.borrow().len(), 1);
        }

        // Body-level fallback classification distinguishes invalid JSON,
        // non-OK code, empty groups, and missing project id.
        let mut no_project_context = context;
        no_project_context.project = None;
        for (body, reason) in [
            ("not json", QuotaSummaryFallbackReason::InvalidJson),
            (r#"{"code": 7, "groups": []}"#, QuotaSummaryFallbackReason::NonOkCode),
            (r#"{"groups": []}"#, QuotaSummaryFallbackReason::EmptyGroups),
        ] {
            let result = fetch_quota_summary_with(&no_project_context, now, |_request| async move {
                Ok(body.to_string())
            })
            .await;
            assert!(
                matches!(
                    result,
                    QuotaSummaryOutcome::Fallback(SafeQuotaSummaryFallback {
                        reason: actual,
                        status: None,
                        has_project: false,
                    }) if actual == reason
                ),
                "body {body:?}: expected {reason:?}, got {result:?}"
            );
        }
    }

    // ── loopback servers for the route and redirect tests ──

    /// A loopback HTTP listener. Each connection is answered with
    /// `reply(request)` after the full request (head and `content-length`
    /// body) is recorded, so the record is complete when the client's call
    /// returns. It keeps accepting until dropped, so a redirect target can
    /// still record a followed redirect; drop stops the accept loop and joins
    /// the thread, so neither the thread nor the socket outlives the test.
    struct Loopback {
        origin: String,
        seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Loopback {
        fn serve(reply: impl Fn(&str) -> Vec<u8> + Send + 'static) -> Self {
            use std::io::{Read as _, Write as _};
            use std::sync::atomic::Ordering;
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let origin = format!("http://{}", listener.local_addr().unwrap());
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (log, stopped) = (seen.clone(), stop.clone());
            let thread = std::thread::spawn(move || {
                while !stopped.load(Ordering::SeqCst) {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                            continue;
                        }
                        Err(_) => break,
                    };
                    // An accepted socket may inherit the listener's
                    // non-blocking mode (platform-dependent); reads block.
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 4096];
                    let complete = |request: &[u8]| {
                        let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
                            return false;
                        };
                        let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        request.len() >= end + 4 + length
                    };
                    while !complete(request.as_slice()) && request.len() < 65_536 {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => request.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let request = String::from_utf8_lossy(&request).into_owned();
                    let answer = reply(request.as_str());
                    log.lock().unwrap().push(request);
                    let _ = stream.write_all(&answer);
                }
            });
            Self {
                origin,
                seen,
                stop,
                thread: Some(thread),
            }
        }

        fn requests(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Drop for Loopback {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn http_reply(status: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    /// The request line's path, e.g. `/v1internal:loadCodeAssist`.
    fn request_path(request: &str) -> &str {
        request.split(' ').nth(1).unwrap_or_default()
    }

    /// `(origin, elsewhere)`: the origin 307s every request to `elsewhere`,
    /// which answers `200 {}`, so a followed redirect would succeed and be
    /// recorded there.
    fn redirect_trap() -> (Loopback, Loopback) {
        let elsewhere = Loopback::serve(|_| http_reply("200 OK", "{}"));
        let location = format!("{}/stolen", elsewhere.origin);
        let origin = Loopback::serve(move |_| {
            format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes()
        });
        (origin, elsewhere)
    }

    /// Points this thread's Google URLs (`google_url`) at a loopback origin
    /// until dropped. `#[tokio::test]` runs the future on the test's thread.
    struct LoopbackRoute;

    impl LoopbackRoute {
        fn set(origin: &str) -> Self {
            TEST_LOOPBACK_ORIGIN.with(|cell| *cell.borrow_mut() = Some(origin.to_string()));
            Self
        }
    }

    impl Drop for LoopbackRoute {
        fn drop(&mut self) {
            TEST_LOOPBACK_ORIGIN.with(|cell| *cell.borrow_mut() = None);
        }
    }

    fn sends_hub_user_agent(request: &str) -> bool {
        request.to_ascii_lowercase().contains(&format!(
            "user-agent: {}",
            CODE_ASSIST_USER_AGENT.to_ascii_lowercase()
        ))
    }

    // ── primary route: summary first, catalog as the fallback ──

    const SUMMARY_PATH: &str = "/v1internal:retrieveUserQuotaSummary";
    const CATALOG_PATH: &str = "/v1internal:fetchAvailableModels";
    const USER_QUOTA_PATH: &str = "/v1internal:retrieveUserQuota";

    fn catalog_body() -> String {
        json!({ "models": {
            "gemini-3-pro": { "displayName": "Gemini 3 Pro", "quotaInfo": { "remainingFraction": 0.5 } }
        }})
        .to_string()
    }

    fn user_quota_body() -> String {
        json!({ "buckets": [
            { "modelId": "gemini-3-pro", "remainingFraction": 0.4 }
        ]})
        .to_string()
    }

    fn loopback_context(tag: &str) -> RemoteContext {
        RemoteContext {
            client: antigravity_http_client(CAPTURED_CLIENT_UNAVAILABLE).unwrap(),
            access_token: "token".to_string(),
            project: Some("project".to_string()),
            plan: None,
            account_scope: test_account_scope(tag),
            cache_binding: None,
            summary_fallback: None,
        }
    }

    fn quota_card_ids(attempt: PrimaryQuotaAttempt) -> Vec<String> {
        let PrimaryQuotaAttempt::Success(windows) = attempt else {
            panic!("the primary quota attempt did not succeed");
        };
        windows
            .iter()
            .map(|w| w.pace_window_key_for_test().unwrap_or_default().to_string())
            .collect()
    }

    /// The summary answers: its `agy.<bucket>.v1` cards are the primary's,
    /// and the catalog is never asked.
    #[tokio::test]
    async fn primary_reads_the_summary_first_and_skips_the_catalog() {
        let server = Loopback::serve(|request| match request_path(request) {
            SUMMARY_PATH => http_reply("200 OK", &three_group_summary().to_string()),
            CATALOG_PATH => http_reply("200 OK", &catalog_body()),
            _ => http_reply("404 Not Found", "{}"),
        });
        let _route = LoopbackRoute::set(&server.origin);
        let mut context = loopback_context("qsum-primary-summary");
        let attempt = primary_quota(&mut context, summary_now()).await;
        assert_eq!(context.summary_fallback, None);
        assert_eq!(quota_card_ids(attempt), THREE_GROUP_IDS);
        let paths: Vec<String> = server
            .requests()
            .iter()
            .map(|request| request_path(request).to_string())
            .collect();
        assert_eq!(paths, [SUMMARY_PATH], "the catalog must not be called");
    }

    /// `retrieveUserQuotaSummary` for an account Cloud Code has no plan for,
    /// as three projects reported it (`ANTIGRAVITY_PLACEHOLDER_QUOTA`).
    fn placeholder_summary() -> Value {
        json!({ "groups": [{ "displayName": "All Models", "buckets": [
            { "bucketId": "gemini-4-carbon-high", "displayName": "Gemini 4 Carbon (High)", "remainingFraction": 1 },
            { "bucketId": "gemini-4-neon-high", "displayName": "Gemini 4 Neon (High)", "remainingFraction": 1 },
            { "bucketId": "gemini-4-argon-low", "displayName": "Gemini 4 Argon (Low)", "remainingFraction": 1 }
        ]}]})
    }

    /// `(answer, plan, is it the placeholder)`. Each measured answer differs
    /// from the placeholder in one thing.
    fn placeholder_cases() -> Vec<(Value, Option<String>, bool)> {
        let mut used = placeholder_summary();
        used["groups"][0]["buckets"][1]["remainingFraction"] = json!(0.9);
        let mut resets = placeholder_summary();
        resets["groups"][0]["buckets"][1]["resetTime"] = json!("2026-11-04T05:00:00Z");
        vec![
            (placeholder_summary(), None, true),
            (placeholder_summary(), Some("Google AI Pro".to_string()), false),
            (used, None, false),
            (resets, None, false),
        ]
    }

    /// A placeholder is an error and never a full card, on the primary and the
    /// captured route alike; a measured answer still becomes the card.
    #[tokio::test]
    async fn a_placeholder_quota_is_refused_on_both_routes() {
        let now = summary_now();
        for (answer, plan, refused) in placeholder_cases() {
            let case = format!("{answer} plan={plan:?}");
            let body = answer.to_string();
            let server = Loopback::serve(move |request| match request_path(request) {
                SUMMARY_PATH => http_reply("200 OK", &body),
                _ => http_reply("404 Not Found", "{}"),
            });
            let _route = LoopbackRoute::set(&server.origin);
            let context = |tag: &str| RemoteContext {
                plan: plan.clone(),
                ..loopback_context(tag)
            };
            let primary = match run_oauth_primary(context("placeholder-primary"), now).await {
                PrimaryAttempt::Success(fetched) => Ok(fetched),
                PrimaryAttempt::FinalFailure(failure) => Err(failure),
                _ => panic!("unexpected attempt: {case}"),
            };
            let captured = fetch_captured_remote_quota(
                context("placeholder-captured"),
                Err(AccountScopeError::NoTrustedEvidence),
                now,
            )
            .await;
            for result in [primary, captured] {
                match result {
                    Ok(fetched) => {
                        assert!(!refused, "{case}");
                        assert_eq!(fetched.windows.len(), 3, "{case}");
                    }
                    Err(ProviderFetchFailure::Terminal { display }) => {
                        assert!(refused, "{case}");
                        assert_eq!(display, ANTIGRAVITY_PLACEHOLDER_QUOTA, "{case}");
                    }
                    Err(other) => panic!("{case}: {other:?}"),
                }
            }
            assert_eq!(server.requests().len(), 2, "one summary request per route: {case}");
        }
    }

    /// The summary declines (403, or a non-OK `code`): the catalog path runs
    /// and carries a secret-free fallback diagnostic.
    #[tokio::test]
    async fn primary_falls_back_to_the_catalog_when_the_summary_misses() {
        let error_code = json!({ "code": 7, "groups": three_group_summary()["groups"].clone() });
        for (summary, expected) in [
            (
                http_reply("403 Forbidden", "{}"),
                SafeQuotaSummaryFallback {
                    reason: QuotaSummaryFallbackReason::Forbidden,
                    status: Some(403),
                    has_project: true,
                },
            ),
            (
                http_reply("200 OK", &error_code.to_string()),
                SafeQuotaSummaryFallback {
                    reason: QuotaSummaryFallbackReason::NonOkCode,
                    status: None,
                    has_project: true,
                },
            ),
        ] {
            let server = Loopback::serve(move |request| match request_path(request) {
                SUMMARY_PATH => summary.clone(),
                CATALOG_PATH => http_reply("200 OK", &catalog_body()),
                _ => http_reply("404 Not Found", "{}"),
            });
            let _route = LoopbackRoute::set(&server.origin);
            let mut context = loopback_context("qsum-primary-fallback");
            let attempt = primary_quota(&mut context, summary_now()).await;
            assert_eq!(context.summary_fallback, Some(expected));
            assert_eq!(quota_card_ids(attempt), ["model.gemini-3-pro.v1"]);
            let paths: Vec<String> = server
                .requests()
                .iter()
                .map(|request| request_path(request).to_string())
                .collect();
            assert_eq!(paths, [SUMMARY_PATH, CATALOG_PATH]);
        }
    }

    /// When `retrieveUserQuotaSummary` returns 403 and `fetchAvailableModels`
    /// also returns 403, `fetch_with` falls through to `fetch_oauth_secondary`
    /// (`retrieveUserQuota`) and must still preserve `summary_fallback`.
    #[tokio::test]
    async fn primary_preserves_summary_fallback_across_secondary_user_quota() {
        let server = Loopback::serve(|request| match request_path(request) {
            SUMMARY_PATH => http_reply("403 Forbidden", "{}"),
            CATALOG_PATH => http_reply("403 Forbidden", "{}"),
            USER_QUOTA_PATH => http_reply("200 OK", &user_quota_body()),
            _ => http_reply("404 Not Found", "{}"),
        });
        let _route = LoopbackRoute::set(&server.origin);
        let now = summary_now();
        let context = loopback_context("qsum-primary-secondary-fallback");
        let fetched = fetch_with(
            || async { LocalAttempt::RouteMiss },
            || run_oauth_primary(context, now),
            |context| fetch_oauth_secondary(context, now),
        )
        .await
        .expect("secondary retrieveUserQuota should succeed");
        assert_eq!(
            fetched.summary_fallback,
            Some(SafeQuotaSummaryFallback {
                reason: QuotaSummaryFallbackReason::Forbidden,
                status: Some(403),
                has_project: true,
            })
        );
        let paths: Vec<String> = server
            .requests()
            .iter()
            .map(|request| request_path(request).to_string())
            .collect();
        assert_eq!(paths, [SUMMARY_PATH, CATALOG_PATH, USER_QUOTA_PATH]);
    }

    /// Transient 5xx and 401 auth errors on `retrieveUserQuotaSummary` must
    /// fail directly with their exact failure kind instead of silently
    /// downgrading to per-model catalog rows (on both primary and captured
    /// remote routes).
    #[tokio::test]
    async fn primary_and_captured_do_not_downgrade_to_catalog_on_summary_transient_or_401() {
        for (reply, expect_transient) in [
            (http_reply("500 Internal Server Error", "{}"), true),
            (http_reply("401 Unauthorized", "{}"), false),
        ] {
            let server = Loopback::serve(move |request| match request_path(request) {
                SUMMARY_PATH => reply.clone(),
                CATALOG_PATH => http_reply("200 OK", &catalog_body()),
                USER_QUOTA_PATH => http_reply("200 OK", &user_quota_body()),
                _ => http_reply("404 Not Found", "{}"),
            });
            let _route = LoopbackRoute::set(&server.origin);
            let mut primary_ctx = loopback_context("qsum-primary-no-downgrade");
            let attempt = primary_quota(&mut primary_ctx, summary_now()).await;
            let PrimaryQuotaAttempt::Terminal(primary_err) = attempt else {
                panic!("summary 5xx/401 must not fall back to fetchAvailableModels");
            };
            if expect_transient {
                assert!(
                    matches!(primary_err, ProviderFetchFailure::Transient { .. }),
                    "expected Transient failure on 500, got {primary_err:?}"
                );
            } else {
                assert!(
                    matches!(
                        primary_err,
                        ProviderFetchFailure::Terminal { ref display, .. }
                            if display.contains(ANTIGRAVITY_AUTH_EXPIRED)
                    ),
                    "expected ANTIGRAVITY_AUTH_EXPIRED on 401, got {primary_err:?}"
                );
            }

            let captured_ctx = loopback_context("qsum-captured-no-downgrade");
            let captured_err = fetch_captured_remote_quota(
                captured_ctx,
                Err(AccountScopeError::NoTrustedEvidence),
                summary_now(),
            )
            .await
            .expect_err("captured summary 5xx/401 must not fall back to catalog");
            if expect_transient {
                assert!(
                    matches!(captured_err, ProviderFetchFailure::Transient { .. }),
                    "expected Transient failure on captured 500, got {captured_err:?}"
                );
            } else {
                assert!(
                    matches!(
                        captured_err,
                        ProviderFetchFailure::Terminal { ref display, .. }
                            if display.contains(ANTIGRAVITY_AUTH_EXPIRED)
                    ),
                    "expected ANTIGRAVITY_AUTH_EXPIRED on captured 401, got {captured_err:?}"
                );
            }

            let paths: Vec<String> = server
                .requests()
                .iter()
                .map(|request| request_path(request).to_string())
                .collect();
            assert_eq!(
                paths,
                [SUMMARY_PATH, SUMMARY_PATH],
                "catalog/userQuota must not be called for either primary or captured"
            );
        }
    }

    // ── redirect policy, one loopback test per call site ──

    /// The primary's Code Assist client (`load_remote_context`): a 307 must not
    /// carry the bearer or body to its `Location`, and the request on the wire
    /// carries the hub User-Agent.
    #[tokio::test]
    async fn primary_bearer_request_is_never_redirected() {
        let (origin, elsewhere) = redirect_trap();
        let _route = LoopbackRoute::set(&origin.origin);
        let result = load_remote_context(
            "SENTINEL-BEARER".to_string(),
            test_account_scope("qsum-redirect-primary"),
            None,
        )
        .await;
        assert!(
            matches!(result, Err(ProviderFetchFailure::Terminal { .. })),
            "a 3xx must end as a terminal non-2xx"
        );
        let seen = origin.requests();
        assert_eq!(seen.len(), 1);
        assert!(
            seen[0].starts_with("POST /v1internal:loadCodeAssist "),
            "{}",
            seen[0].lines().next().unwrap_or_default()
        );
        // Control: the bearer did reach the origin, so the empty record below
        // is about the redirect, not a request that was never sent.
        assert!(seen[0].contains("SENTINEL-BEARER"));
        assert!(
            sends_hub_user_agent(&seen[0]),
            "the hub User-Agent was not sent"
        );
        assert!(elsewhere.requests().is_empty(), "the redirect was followed");
    }

    /// The primary's oauth2 refresh (`post_token_refresh`): a 307 must not
    /// re-send the form body (refresh token, client secret) to its `Location`,
    /// and the refresh carries no hub User-Agent.
    #[tokio::test]
    async fn primary_refresh_post_is_never_redirected_and_sends_no_hub_user_agent() {
        let (origin, elsewhere) = redirect_trap();
        let _route = LoopbackRoute::set(&origin.origin);
        let result = post_token_refresh(
            &("client-id".to_string(), "client-secret".to_string()),
            "SENTINEL-REFRESH",
            ProviderCacheBinding::primary(test_account_scope("qsum-redirect-refresh")),
        )
        .await;
        assert!(
            matches!(result, Err(ProviderFetchFailure::Terminal { .. })),
            "a 3xx must end as a terminal non-2xx"
        );
        let seen = origin.requests();
        assert_eq!(seen.len(), 1);
        assert!(
            seen[0].starts_with("POST /token "),
            "{}",
            seen[0].lines().next().unwrap_or_default()
        );
        // Control: the body reached the origin.
        assert!(seen[0].contains("SENTINEL-REFRESH"));
        assert!(
            !seen[0].to_ascii_lowercase().contains("antigravity/hub"),
            "the refresh carried the Code Assist User-Agent"
        );
        assert!(elsewhere.requests().is_empty(), "the redirect was followed");
    }

    /// A captured account's token and Code Assist requests
    /// (`SystemCapturedIo`): neither follows a 307, and only the Code Assist
    /// request carries the hub User-Agent.
    #[tokio::test]
    async fn captured_requests_are_never_redirected() {
        let (origin, elsewhere) = redirect_trap();
        let _route = LoopbackRoute::set(&origin.origin);
        let io = SystemCapturedIo;
        let client = OAuthClient {
            id: "client-id".to_string(),
            secret: "client-secret".to_string(),
        };
        let (status, _) = io
            .token_post(&client, "SENTINEL-REFRESH", None)
            .await
            .expect("a 307 is an answer, not a transport failure");
        assert_eq!(status, 307);
        let result = io
            .quota(
                "SENTINEL-BEARER".to_string(),
                test_account_scope("qsum-redirect-captured"),
                Err(AccountScopeError::NoTrustedEvidence),
                summary_now(),
            )
            .await;
        assert!(
            matches!(result, Err(ProviderFetchFailure::Terminal { .. })),
            "a 3xx must end as a terminal non-2xx"
        );
        let seen = origin.requests();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].starts_with("POST /token "));
        assert!(seen[0].contains("SENTINEL-REFRESH"));
        assert!(
            !seen[0].to_ascii_lowercase().contains("antigravity/hub"),
            "the captured refresh carried the Code Assist User-Agent"
        );
        assert!(seen[1].starts_with("POST /v1internal:loadCodeAssist "));
        assert!(seen[1].contains("SENTINEL-BEARER"));
        assert!(
            sends_hub_user_agent(&seen[1]),
            "the hub User-Agent was not sent"
        );
        assert!(elsewhere.requests().is_empty(), "the redirect was followed");
    }
}

/// Plan E (a failed OAuth primary takes the bound captured account's OAuth
/// result). Every seam is injected: the marker reader, the captured result and
/// the OAuth attempt, so no test reads Credential Manager or reaches Google.
#[cfg(test)]
mod plan_e_tests {
    use super::captured_test_support::FakeIo;
    use super::*;
    use std::cell::{Cell, RefCell};

    const MARKER: &str = "134037498000000000";
    const OTHER_MARKER: &str = "134037498000000001";

    fn account(sub: &str) -> CapturedAccount {
        CapturedAccount {
            key: captured_key(sub),
            label: format!("{sub}@example.com"),
        }
    }

    fn binding_for(account: &CapturedAccount, marker: &str) -> AntigravityBinding {
        AntigravityBinding {
            key: account.key.clone(),
            marker: marker.to_string(),
        }
    }

    fn no_read() -> Option<String> {
        panic!("the marker must not be read for plan E here")
    }

    /// A live marker reader returning `answers` in order and counting reads.
    struct Reader {
        answers: RefCell<Vec<Option<String>>>,
        reads: Cell<u32>,
    }

    impl Reader {
        fn new(answers: &[Option<&str>]) -> Self {
            Self {
                answers: RefCell::new(
                    answers.iter().rev().map(|a| a.map(str::to_string)).collect(),
                ),
                reads: Cell::new(0),
            }
        }

        fn read(&self) -> Option<String> {
            self.reads.set(self.reads.get() + 1);
            self.answers.borrow_mut().pop().expect("an unexpected marker read")
        }
    }

    /// The captured account's own result, as `fetch_captured_with` returns it:
    /// `oauth`, the key's scopes, a cache binding and one window.
    async fn captured_ok(io: &FakeIo, key: &str) -> Fetched {
        let (account_scope, history_scope) = io.scopes(key);
        io.quota(
            "ya29.test".to_string(),
            account_scope.expect("a test scope"),
            history_scope,
            Utc::now(),
        )
        .await
        .expect("the fake quota answers")
    }

    fn terminal() -> Result<Fetched, ProviderFetchFailure> {
        Err(ProviderFetchFailure::terminal("primary terminal"))
    }

    fn gates_lock() -> std::sync::MutexGuard<'static, ()> {
        GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Tiers 2 and 3 as given, through their setters (caller holds the lock).
    fn set_remote_and_captured(remote: bool, captured: bool) {
        let json = |on: bool| if on { &br#"{"allowed":true}"#[..] } else { &br#"{"allowed":false}"#[..] };
        set_remote_fallback(Some(json(remote))).unwrap();
        set_captured_accounts_enabled(Some(json(captured))).unwrap();
    }

    fn reset_remote_and_captured() {
        set_remote_fallback(None).unwrap();
        set_captured_accounts_enabled(None).unwrap();
    }

    /// T1, T10 (engine side), T16: binding holds, pre == bound == post,
    /// captured Ok, Tiers 2 and 3 on. The failed OAuth primary is replaced by
    /// the captured result relabelled, and the marker is read exactly twice
    /// (pre and post).
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn t1_a_bound_account_replaces_a_failed_oauth_route_while_the_login_holds() {
        let _gates = gates_lock();
        set_remote_and_captured(true, true);
        let io = FakeIo::new("plan-e-t1");
        let a = account("sub-a");
        let reader = Reader::new(&[Some(MARKER), Some(MARKER)]);
        let (bound, marker_pre) =
            bound_account(Some(&binding_for(&a, MARKER)), std::slice::from_ref(&a), || reader.read())
                .expect("conditions 1-3 hold");
        assert_eq!(bound, a);
        let captured = captured_ok(&io, &a.key).await;
        assert!(captured.cache_binding.is_some());
        let expected_history = captured.history_scope.clone();
        let oauth = BoundOAuth::from_raw(a.key.clone(), marker_pre, &Ok(captured));

        let primary = fetch_oauth_with_bound(|| async { terminal() }, Some(oauth), || reader.read())
            .await
            .expect("the substitution is a card");

        assert_eq!(reader.reads.get(), 2, "one pre and one post read");
        assert_eq!(primary.source, "oauth");
        assert_eq!(primary.agy_login_marker.as_deref(), Some(MARKER));
        assert!(primary.cache_binding.is_none(), "T16: no last-good binding");
        assert_eq!(primary.history_scope, expected_history);
        assert_eq!(primary.windows.len(), 1);
        reset_remote_and_captured();
    }

    /// T2, T10: agy switched accounts between the pre and the post read: the
    /// OAuth route's own failure stands.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn t2_a_marker_change_during_the_fetch_keeps_the_oauth_result() {
        let _gates = gates_lock();
        set_remote_and_captured(true, true);
        let io = FakeIo::new("plan-e-t2");
        let a = account("sub-a");
        let reader = Reader::new(&[Some(MARKER), Some(OTHER_MARKER)]);
        let (_, marker_pre) =
            bound_account(Some(&binding_for(&a, MARKER)), std::slice::from_ref(&a), || reader.read())
                .expect("conditions 1-3 hold");
        let oauth = Some(BoundOAuth::from_raw(a.key.clone(), marker_pre, &Ok(captured_ok(&io, &a.key).await)));
        let primary = fetch_oauth_with_bound(|| async { terminal() }, oauth, || reader.read()).await;
        assert!(matches!(primary, Err(ProviderFetchFailure::Terminal { ref display }) if display == "primary terminal"));
        assert_eq!(reader.reads.get(), 2);
        reset_remote_and_captured();
    }

    /// An unreadable live marker at the decision point never matches.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn an_unreadable_post_marker_fails_closed() {
        let _gates = gates_lock();
        set_remote_and_captured(true, true);
        let io = FakeIo::new("plan-e-post-unreadable");
        let a = account("sub-a");
        let oauth = Some(BoundOAuth::from_raw(a.key.clone(), MARKER.to_string(), &Ok(captured_ok(&io, &a.key).await)));
        let primary = fetch_oauth_with_bound(|| async { terminal() }, oauth, || None).await;
        assert!(primary.is_err());
        reset_remote_and_captured();
    }

    /// macOS #605: the substitution needs Tier 2 AND Tier 3, each re-read at
    /// the decision point; with either off the post marker is not read.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn the_substitution_needs_both_gates() {
        let _gates = gates_lock();
        let io = FakeIo::new("plan-e-gates");
        let a = account("sub-a");
        let captured = captured_ok(&io, &a.key).await;
        for (remote, captured_on) in [(true, false), (false, true), (false, false)] {
            set_remote_and_captured(remote, captured_on);
            let oauth = Some(BoundOAuth::from_raw(a.key.clone(), MARKER.to_string(), &Ok(captured.clone())));
            let primary = fetch_oauth_with_bound(|| async { terminal() }, oauth, no_read).await;
            assert!(primary.is_err(), "remote {remote}, captured {captured_on}");
        }
        // Control: both on, the same offer substitutes.
        set_remote_and_captured(true, true);
        let oauth = Some(BoundOAuth::from_raw(a.key.clone(), MARKER.to_string(), &Ok(captured)));
        let primary = fetch_oauth_with_bound(|| async { terminal() }, oauth, || Some(MARKER.to_string())).await;
        assert_eq!(primary.unwrap().source, "oauth");
        reset_remote_and_captured();
    }

    /// T3: the live marker before the fetch is not the bound one (agy is on
    /// another login, or it is absent or unreadable): no substitution.
    #[test]
    fn t3_a_pre_fetch_marker_other_than_the_bound_one_binds_nothing() {
        let a = account("sub-a");
        let binding = binding_for(&a, MARKER);
        for live in [Some(OTHER_MARKER), Some("absent"), None] {
            let reader = Reader::new(&[live]);
            assert_eq!(bound_account(Some(&binding), std::slice::from_ref(&a), || reader.read()), None);
            assert_eq!(reader.reads.get(), 1);
        }
    }

    /// T4: the bound key is not a registered captured account; the marker is
    /// not read.
    #[test]
    fn t4_a_bound_key_that_is_not_registered_is_ignored_without_a_marker_read() {
        let a = account("sub-a");
        let b = account("sub-b");
        assert_eq!(bound_account(Some(&binding_for(&a, MARKER)), &[b], no_read), None);
        assert_eq!(bound_account(Some(&binding_for(&a, MARKER)), &[], no_read), None);
    }

    /// T5: the captured fetch failed, or answered without a window: nothing to
    /// substitute, but the account is still known, so agy's own result can
    /// continue its history. A result with a window is the other way round.
    #[tokio::test]
    async fn t5_a_failed_or_empty_captured_result_offers_only_the_identity() {
        let io = FakeIo::new("plan-e-t5");
        let a = account("sub-a");
        let mut empty = captured_ok(&io, &a.key).await;
        empty.windows.clear();
        for (raw, has_quota) in [
            (Err(ProviderFetchFailure::terminal(ANTIGRAVITY_PLACEHOLDER_QUOTA)), false),
            (Ok(empty), false),
            (Ok(captured_ok(&io, &a.key).await), true),
        ] {
            let offer = BoundOAuth::from_raw(a.key.clone(), MARKER.to_string(), &raw);
            assert_eq!(offer.identity_without_quota().is_none(), has_quota);
            assert_eq!(offer.substitute(Some(MARKER.to_string())).is_some(), has_quota);
        }
    }

    /// The login can change between the marker and the run. The account the run
    /// names decides, and never gets its reading into the other one's history.
    #[tokio::test]
    async fn a_run_under_another_login_leaves_the_bound_account_alone() {
        let scopes = crate::agent_account_scope::test_support::TestRefreshScope::new("antigravity", "agy-run-switched");
        let io = FakeIo::new("plan-e-run-switched");
        let a = CapturedAccount { label: "a@example.com".to_string(), ..account("sub-a") };
        let captured = captured_ok(&io, &a.key).await;
        let scope_of = |kind: AuthoritativeIdKind, id: &str| scopes.resolve_history("antigravity", Some((kind, id))).unwrap();
        let of_a = scope_of(AuthoritativeIdKind::OpaqueId, &a.key);
        let of_b = scope_of(AuthoritativeIdKind::Email, "b@example.com");
        // (account of the run, A's own card has its quota, label of A, history, marker kept)
        for (run, has_quota, label, history, marker_kept) in [
            (Some("A@example.com"), false, "a@example.com", Some(&of_a), true),
            (Some("A@example.com"), true, "a@example.com", None, true),
            (None, false, "a@example.com", Some(&of_a), true),
            (Some("b@example.com"), false, "a@example.com", Some(&of_b), false),
            (Some("b@example.com"), true, "a@example.com", Some(&of_b), false),
            // A label that is no address cannot contradict the run.
            (Some("b@example.com"), false, "Work", Some(&of_a), true),
        ] {
            let case = format!("run={run:?} has_quota={has_quota} label={label}");
            let mut agy = captured.clone();
            agy.identity = run_identity(run.map(str::to_string));
            agy.agy_login_marker = Some(MARKER.to_string());
            agy.account_scope = Err(AccountScopeError::NoTrustedEvidence);
            agy.history_scope = Err(AccountScopeError::NoTrustedEvidence);
            let raw = if has_quota {
                Ok(captured.clone())
            } else {
                Err(ProviderFetchFailure::terminal(ANTIGRAVITY_PLACEHOLDER_QUOTA))
            };
            let identity = BoundOAuth::from_raw(a.key.clone(), MARKER.to_string(), &raw).identity_without_quota();
            assign_history(
                &mut agy,
                Some(&a.key),
                identity,
                &[CapturedAccount { label: label.to_string(), ..a.clone() }],
                |provider, kind, id| scopes.resolve_authoritative(provider, kind, id),
                |provider, id| scopes.resolve_history(provider, id),
            );
            assert_eq!(agy.history_scope.as_ref().ok().map(|s| s.as_str()), history.map(|s| s.as_str()), "{case}");
            assert_eq!(agy.account_scope.is_ok(), history.is_some(), "{case}");
            assert_eq!(agy.agy_login_marker.is_some(), marker_kept, "{case}");
        }
        scopes.cleanup();
    }

    /// #667: the account that the log of agy's run names owns the reading, in
    /// the history the local IDE route keeps for the same address. Not when a
    /// stored account answers for that login, and never half of it.
    #[tokio::test]
    async fn the_account_of_the_run_owns_agys_reading_when_no_stored_account_does() {
        let scopes = crate::agent_account_scope::test_support::TestRefreshScope::new("antigravity", "agy-run-account");
        let io = FakeIo::new("plan-e-run-account");
        let captured = captured_ok(&io, &account("sub-a").key).await;
        let run = |email: Option<&str>| {
            let mut fetched = captured.clone();
            fetched.source = "agy".to_string();
            fetched.identity = run_identity(email.map(str::to_string));
            fetched.account_scope = Err(AccountScopeError::NoTrustedEvidence);
            fetched.history_scope = Err(AccountScopeError::NoTrustedEvidence);
            fetched
        };
        let stored = |label: &str| {
            vec![CapturedAccount { key: account("sub-b").key, label: label.to_string() }]
        };
        let adopt = |mut fetched: Fetched, stored: &[CapturedAccount]| {
            adopt_run_account(
                &mut fetched,
                stored,
                |provider, kind, id| scopes.resolve_authoritative(provider, kind, id),
                |provider, id| scopes.resolve_history(provider, id),
            );
            fetched
        };
        let ide = resolve_local_history_scope_with(
            Some(&AgentIdentity { email: Some("user@example.com".to_string()), plan: None }),
            |provider, id| scopes.resolve_history(provider, id),
        )
        .expect("a scope for the address");

        for others in [Vec::new(), stored("other@example.com")] {
            let named = adopt(run(Some("User@Example.com")), &others);
            assert_eq!(named.history_scope.expect("recorded").as_str(), ide.as_str());
            assert!(named.account_scope.is_ok());
            let shown = named.identity.expect("the card shows the account");
            assert_eq!((shown.email.as_deref(), shown.plan), (Some("User@Example.com"), None));
        }

        for (case, fetched, others) in [
            ("no account in the log", run(None), Vec::new()),
            ("a stored account with that address", run(Some("user@example.com")), stored(" User@Example.com ")),
        ] {
            let left = adopt(fetched, &others);
            assert!(left.account_scope.is_err() && left.history_scope.is_err(), "{case}");
        }

        // The bound account's scopes, set before, stay.
        let mut bound = run(Some("user@example.com"));
        bound.account_scope = captured.account_scope.clone();
        bound.history_scope = captured.history_scope.clone();
        let bound = adopt(bound, &[]);
        assert_eq!(bound.history_scope, captured.history_scope);
        assert_eq!(bound.account_scope, captured.account_scope);

        let mut half = run(Some("user@example.com"));
        adopt_run_account(
            &mut half,
            &[],
            |_, _, _| Err(AccountScopeError::NoTrustedEvidence),
            |provider, id| scopes.resolve_history(provider, id),
        );
        assert!(half.account_scope.is_err() && half.history_scope.is_err());
        scopes.cleanup();
    }

    /// agy's result gets the scopes the captured card records under, so its
    /// readings continue that series; its values, source and marker stay. Any
    /// doubt about whose login it was read under leaves it without identity.
    #[tokio::test]
    async fn an_agy_result_continues_the_bound_accounts_history() {
        let io = FakeIo::new("plan-e-identity");
        let a = account("sub-a");
        let captured = captured_ok(&io, &a.key).await;
        assert!(captured.account_scope.is_ok() && captured.history_scope.is_ok());
        let unresolved = || Err(AccountScopeError::NoTrustedEvidence);
        // (marker of the run, account scope, history scope, adopted)
        for (run, account_scope, history_scope, adopted) in [
            (MARKER, captured.account_scope.clone(), captured.history_scope.clone(), true),
            (OTHER_MARKER, captured.account_scope.clone(), captured.history_scope.clone(), false),
            (MARKER, unresolved(), captured.history_scope.clone(), false),
            (MARKER, captured.account_scope.clone(), Err(AccountScopeError::NoTrustedEvidence), false),
        ] {
            let mut agy = captured.clone();
            agy.source = "agy".to_string();
            agy.agy_login_marker = Some(run.to_string());
            agy.account_scope = unresolved();
            agy.history_scope = Err(AccountScopeError::NoTrustedEvidence);
            let failed = Err(ProviderFetchFailure::terminal(ANTIGRAVITY_PLACEHOLDER_QUOTA));
            BoundOAuth::from_raw(a.key.clone(), MARKER.to_string(), &failed)
                .identity_without_quota()
                .expect("the account is known")
                .adopt(
                    &mut agy,
                    |provider, kind, key| {
                        assert_eq!((provider, key), ("antigravity", a.key.as_str()));
                        assert!(matches!(kind, AuthoritativeIdKind::OpaqueId));
                        account_scope
                    },
                    |provider, id| {
                        assert_eq!(provider, "antigravity");
                        assert!(matches!(id, Some((AuthoritativeIdKind::OpaqueId, key)) if key == a.key));
                        history_scope
                    },
                );
            let case = format!("run={run} adopted={adopted}");
            if adopted {
                assert_eq!(agy.account_scope, captured.account_scope, "{case}");
                assert_eq!(agy.history_scope, captured.history_scope, "{case}");
            } else {
                assert!(agy.account_scope.is_err() && agy.history_scope.is_err(), "{case}");
            }
            assert_eq!(agy.source, "agy");
            assert_eq!(agy.agy_login_marker.as_deref(), Some(run));
            assert_eq!(agy.windows.len(), captured.windows.len());
        }
    }

    /// T6: the OAuth route succeeded: it wins, with no substitution and no
    /// post read.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn t6_an_oauth_route_that_succeeds_wins() {
        let _gates = gates_lock();
        set_remote_and_captured(true, true);
        let io = FakeIo::new("plan-e-t6");
        let a = account("sub-a");
        let oauth = Some(BoundOAuth::from_raw(a.key.clone(), MARKER.to_string(), &Ok(captured_ok(&io, &a.key).await)));
        let mut earlier = captured_ok(&io, &account("sub-local").key).await;
        earlier.source = "oauth-creds".to_string();
        let primary = fetch_oauth_with_bound(|| async { Ok(earlier) }, oauth, no_read)
            .await
            .unwrap();
        assert_eq!(primary.source, "oauth-creds");
        assert_eq!(primary.agy_login_marker, None);
        reset_remote_and_captured();
    }

    /// T6b / T14: the OAuth route ended in a Transient failure. It comes back
    /// unchanged (so that route's own last-good still serves), with no
    /// substitution and no marker read. Windows keeps this rule from before
    /// #605 (macOS's `fetch_oauth_with_bound` substitutes any failure).
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn t6b_t14_a_transient_oauth_failure_is_not_substituted() {
        let _gates = gates_lock();
        set_remote_and_captured(true, true);
        let io = FakeIo::new("plan-e-t6b");
        let a = account("sub-a");
        let oauth = Some(BoundOAuth::from_raw(a.key.clone(), MARKER.to_string(), &Ok(captured_ok(&io, &a.key).await)));
        let transient = ProviderFetchFailure::transient(
            "primary transient",
            None,
            SafeTransportDiagnostic::server_error(503),
        );
        let result = fetch_oauth_with_bound(|| async { Err(transient) }, oauth, no_read).await;
        match result {
            Err(ProviderFetchFailure::Transient { display, .. }) => {
                assert_eq!(display, "primary transient")
            }
            other => panic!("expected the transient failure unchanged, got {other:?}"),
        }
        reset_remote_and_captured();
    }

    /// T7 (regression guard): no binding, no marker read, today's route.
    #[test]
    fn t7_no_binding_reads_nothing() {
        assert_eq!(bound_account(None, &[account("sub-a")], no_read), None);
    }

    /// T13: a binding whose marker names no single login write never binds,
    /// even forced past the setter; nor does a malformed key.
    #[test]
    fn t13_a_marker_naming_no_login_never_binds() {
        let a = account("sub-a");
        for marker in ["absent", "present", "", "0", "00134037498000000000", "+1", "18446744073709551616"] {
            assert_eq!(
                bound_account(Some(&binding_for(&a, marker)), std::slice::from_ref(&a), no_read),
                None,
                "{marker:?}"
            );
        }
        let bad_key = AntigravityBinding {
            key: a.key.to_uppercase(),
            marker: MARKER.to_string(),
        };
        let registered = CapturedAccount {
            key: bad_key.key.clone(),
            label: String::new(),
        };
        assert_eq!(bound_account(Some(&bad_key), &[registered], no_read), None);
        assert!(valid_login_marker(MARKER));
        assert!(valid_login_marker(&u64::MAX.to_string()));
    }

    /// T11, T13: the setter. Every bad input clears the stored binding first
    /// and answers one fixed code, never echoing the input; NULL and
    /// `{"key":null}` clear with ok.
    #[test]
    fn t11_t13_the_binding_setter_clears_on_every_bad_input() {
        let _guard = CAPTURED_ACCOUNTS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let a = account("sub-a");
        let valid = format!(r#"{{"key":"{}","marker":"{MARKER}"}}"#, a.key);
        let set = set_antigravity_binding;

        assert_eq!(set(Some(valid.as_bytes())).unwrap(), json!({ "bound": true }));
        assert!(antigravity_binding() == Some(binding_for(&a, MARKER)));

        let cases: Vec<(Vec<u8>, &str)> = vec![
            (b"{not json SENTINEL".to_vec(), "invalid_binding_json"),
            (vec![b'"', 0xff, 0xfe, b'"'], "invalid_binding_json"),
            (b"null".to_vec(), "invalid_binding_json"),
            (b"[]".to_vec(), "invalid_binding_json"),
            (b"{}".to_vec(), "invalid_binding_json"),
            (format!(r#"{{"key":7,"marker":"{MARKER}"}}"#).into_bytes(), "invalid_binding_json"),
            (format!(r#"{{"key":"{}","marker":7}}"#, a.key).into_bytes(), "invalid_binding_json"),
            (format!(r#"{{"key":null,"marker":"{MARKER}"}}"#).into_bytes(), "invalid_key"),
            (format!(r#"{{"key":"SENTINEL","marker":"{MARKER}"}}"#).into_bytes(), "invalid_key"),
            (format!(r#"{{"key":"{}"}}"#, a.key).into_bytes(), "invalid_marker"),
            (format!(r#"{{"key":"{}","marker":""}}"#, a.key).into_bytes(), "invalid_marker"),
            (format!(r#"{{"key":"{}","marker":"absent"}}"#, a.key).into_bytes(), "invalid_marker"),
            (format!(r#"{{"key":"{}","marker":"present"}}"#, a.key).into_bytes(), "invalid_marker"),
            (format!(r#"{{"key":"{}","marker":"SENTINEL1"}}"#, a.key).into_bytes(), "invalid_marker"),
        ];
        for (raw, code) in cases {
            set(Some(valid.as_bytes())).unwrap();
            assert_eq!(set(Some(&raw)), Err(code.to_string()), "{}", String::from_utf8_lossy(&raw));
            assert!(antigravity_binding().is_none(), "cleared: {}", String::from_utf8_lossy(&raw));
        }

        for clear in [None, Some(&br#"{"key":null}"#[..])] {
            set(Some(valid.as_bytes())).unwrap();
            assert_eq!(set(clear).unwrap(), json!({ "bound": false }));
            assert!(antigravity_binding().is_none());
        }
    }

    /// The setter's "cleared" is what the fetch reads: after a refused input
    /// the next fetch finds no binding, so nothing is substituted.
    #[test]
    fn t11_a_refused_binding_leaves_the_next_fetch_unbound() {
        let _guard = CAPTURED_ACCOUNTS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let a = account("sub-a");
        let valid = format!(r#"{{"key":"{}","marker":"{MARKER}"}}"#, a.key);
        set_antigravity_binding(Some(valid.as_bytes())).unwrap();
        let reader = Reader::new(&[Some(MARKER)]);
        assert!(bound_account(antigravity_binding().as_ref(), std::slice::from_ref(&a), || reader.read()).is_some());
        let refused = format!(r#"{{"key":"{}","marker":"absent"}}"#, a.key);
        assert!(set_antigravity_binding(Some(refused.as_bytes())).is_err());
        assert_eq!(bound_account(antigravity_binding().as_ref(), &[a], no_read), None);
        set_antigravity_binding(None).unwrap();
    }
}
