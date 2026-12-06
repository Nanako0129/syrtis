//! Cursor subscription quota (plan / remaining / reset). Windows port of
//! macOS Syrtis #602 (`agent_cursor.rs`), plan `port/plan.md` slice A1.
//!
//! Separate from Cursor usage sync and from Grok Bot's sand weekly meter.
//! Off by default: `tb_set_cursor_quota` turns it on, and `fetch_all_with`
//! checks that switch before anything else, so while it is off no Cursor
//! login database is read, no key is used and nothing is requested. It is
//! checked again before each account and each request: switched off during
//! a poll, the poll sends nothing more and returns no rows.
//! `agent_usage::run_with` reads it once more where the Cursor rows join the
//! other providers', so rows fetched while it was on are not published once
//! it is off. Switching it off also drops every Cursor last-good card (R6).
//!
//! When on, it reads the same local Cursor logins as the sync, with the
//! sync's readers (R1): the default profile with `read_login_default` and,
//! only while Cursor sync is on, every added sync profile with
//! `read_login_added` (fixed drive, handle-first). A plaintext token needs
//! only the quota switch. A sealed token (`cursor-safe-storage:`) is opened
//! only through `cursor_sync::open_sealed_for_quota` (D2, R2), which takes the
//! profile (an added one by its id and the root its login was read from),
//! never a database path, and opens `Local State` only while Cursor sync is
//! on, that profile is still configured with that same id and root and the
//! "cursor" consent is given, all read immediately before `Local State` is
//! opened; `Local State` is found from the configured root; no key is cached.
//! Any of those off gives that account a `NEEDS_KEY_MESSAGE` row. A session
//! that came from a sealed token re-reads the same gate, the same id and
//! root included, before each request (R9). This module never reads `Local
//! State` or DPAPI itself.
//!
//! The token then goes, as the `WorkosCursorSessionToken` cookie (built by
//! the sync's `cookie_value`, wiped on drop), only to the cursor.com
//! dashboard endpoints below, over https with redirects refused (R7). The
//! session's token is wiped when the session drops. Every error text is a
//! fixed string. Credentials are never logged or persisted by Syrtis.
//!
//! Difference from macOS (R8): the account key that leaves this module (the
//! FFI `accountKey`, the last-good slot, the history-scope owner) is the
//! installation digest of the Cursor user id (`ACCOUNT_KEY_DOMAIN`), never
//! the raw `user_…` id, as the sync keeps `sub` off the FFI.

use crate::agent_account_scope::{
    self, AccountScope, AccountScopeError, AuthoritativeIdKind, HistoryScope,
};
use crate::agent_quota_duration::DurationEvidence;
use crate::agent_usage::{
    provider_http_client_builder, read_response_body, AgentIdentity, ProviderCacheBinding,
    ProviderFetchFailure, ResponseReadFailure, TransportErrorFacts, TransportPhase, UsageWindow,
};
use crate::cursor_desktop::{self, CursorLogin, DriveType, StoredToken};
use crate::cursor_sync::{self, QuotaLogin, QuotaSealError};
use chrono::{DateTime, TimeZone, Utc};
use reqwest::header::HeaderValue;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub(crate) const WEEKLY_WINDOW_KEY: &str = "weekly.v1";
pub(crate) const CYCLE_WINDOW_KEY: &str = "cycle.v1";

/// Production base of every quota request. Tests pass a loopback base.
const BASE_URL: &str = "https://cursor.com";
const PLAN_INFO_PATH: &str = "/api/dashboard/get-plan-info";
const PERIOD_USAGE_PATH: &str = "/api/dashboard/get-current-period-usage";
const USAGE_STATUS_PATH: &str = "/api/dashboard/v2/usage-status?scope=user";
const USAGE_SUMMARY_PATH: &str = "/api/usage-summary";
const AUTH_ME_PATH: &str = "/api/auth/me";
const ORIGIN: &str = "https://cursor.com";

/// The domain of `installation_digest_hex` for a Cursor account's key (R8).
/// Not the sync's file-name domain, so the two digests of one user differ.
const ACCOUNT_KEY_DOMAIN: &str = "cursor-quota-account";

/// Display string of a sealed login the quota path may not open (sync off,
/// profile not configured with the id and root it was read from, or no
/// "cursor" consent). The outcome adapter maps
/// it to `source: "cursor-needs-key"`; the app shows its own sentences. Same
/// text as macOS.
pub(crate) const NEEDS_KEY_MESSAGE: &str = "Cursor sign-in is encrypted and no key is held.";

/// Internal marker of a fetch the switch stopped mid-poll. `fetch_all_with`
/// turns it into the off state (no rows); it is never published.
const SWITCHED_OFF: &str = "Cursor quota was switched off.";

/// The Cursor quota switch (`tb_set_cursor_quota`). In-memory, off at every
/// launch: the caller re-applies the user's stored choice.
static QUOTA_ENABLED: AtomicBool = AtomicBool::new(false);

/// The error a bad or NULL `tb_set_cursor_quota` payload returns.
pub(crate) const QUOTA_PAYLOAD_INVALID: &str = "cursor_quota_invalid";

/// Apply `{"enabled":bool}`. Fail-closed: anything else (NULL, bad UTF-8,
/// bad JSON, a missing or non-bool `enabled`) turns the switch off and is
/// `QUOTA_PAYLOAD_INVALID`. Every call, on or off, clears the Cursor
/// last-good cards (R6).
pub(crate) fn set_quota_from_json(raw: Option<&str>) -> Result<Value, String> {
    apply_quota(&QUOTA_ENABLED, raw, &|| {
        crate::agent_usage::clear_provider_last_good("cursor")
    })
}

/// `set_quota_from_json` on a given switch and last-good clear, so tests
/// never turn the process's switch on (a parallel test polling providers
/// would then read the real Cursor login).
fn apply_quota(
    switch: &AtomicBool,
    raw: Option<&str>,
    clear_last_good: &dyn Fn(),
) -> Result<Value, String> {
    let enabled = raw
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|value| value.get("enabled")?.as_bool());
    let on = enabled == Some(true);
    switch.store(on, Ordering::SeqCst);
    // On as well as off: a poll that passed its last switch check just
    // before an "off" can write its card back after that clear, and the next
    // "on" must not show it.
    clear_last_good();
    match enabled {
        Some(enabled) => Ok(serde_json::json!({ "enabled": enabled })),
        None => Err(QUOTA_PAYLOAD_INVALID.to_string()),
    }
}

pub(crate) fn quota_enabled() -> bool {
    QUOTA_ENABLED.load(Ordering::SeqCst)
}

#[derive(Debug)]
pub(crate) struct CursorAccountData {
    pub identity: Option<AgentIdentity>,
    pub account_scope: Result<AccountScope, AccountScopeError>,
    pub history_scope: Result<HistoryScope, AccountScopeError>,
    pub cache_binding: Option<ProviderCacheBinding>,
    pub windows: Vec<UsageWindow>,
}

/// One account's row: its account key (`None` = the primary row; otherwise
/// an `ACCOUNT_KEY_DOMAIN` digest) and its result. The key is decided before
/// the fetch, so a failed fetch keeps it.
pub(crate) type CursorAccount = (Option<String>, Result<CursorAccountData, ProviderFetchFailure>);

/// An opened login. No `Debug`: it holds the token, which is wiped on drop.
struct Session {
    /// The token's own Cursor user id: the cookie and the scope marker only.
    user_id: String,
    /// `ACCOUNT_KEY_DOMAIN` digest of `user_id`: everything that leaves.
    account: String,
    access_token: String,
    db_path: PathBuf,
    /// The login it was unsealed from, re-checked before each request (R9);
    /// `None` for a plaintext token.
    sealed_from: Option<LoginDb>,
}

impl Drop for Session {
    fn drop(&mut self) {
        cursor_desktop::wipe_str(&mut self.access_token);
    }
}

/// One Cursor login database: the profile id (`default` or a sync profile
/// id), its database, and for an added profile its root.
#[derive(Clone, Debug)]
struct LoginDb {
    id: String,
    path: PathBuf,
    /// `None` = the default profile (`read_login_default`); `Some(root)` = an
    /// added sync profile (`read_login_added(root, …)`).
    root: Option<PathBuf>,
}

impl LoginDb {
    /// How `cursor_sync` names this login: by profile, never by database
    /// path. An added profile is named by its id and the root this database
    /// was read from, so the open and every R9 re-check require that same
    /// (id, root) to still be configured.
    fn quota_login(&self) -> QuotaLogin<'_> {
        match &self.root {
            None => QuotaLogin::Default,
            Some(root) => QuotaLogin::Added {
                id: &self.id,
                root: root.as_path(),
            },
        }
    }
}

type Scopes = (AccountScope, Result<HistoryScope, AccountScopeError>);
type LoginReader = dyn Fn(&LoginDb) -> Result<Option<CursorLogin>, &'static str> + Send + Sync;
type SealedOpener = dyn Fn(&LoginDb, &[u8]) -> Result<String, QuotaSealError> + Send + Sync;
type SealedGate = dyn Fn(&LoginDb) -> bool + Send + Sync;
type AccountKey = dyn Fn(&str) -> Option<String> + Send + Sync;
type ScopeResolver = dyn Fn(&Session) -> Result<Scopes, ProviderFetchFailure> + Send + Sync;

/// Everything `fetch_all_with` depends on. Production: `Seam::production`;
/// tests count login-DB reads, `Local State` opens and requests through it.
#[derive(Clone)]
struct Seam {
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    base_url: String,
    /// Production: true. Tests: false, for the loopback server.
    https_only: bool,
    login_dbs: Arc<dyn Fn() -> Vec<LoginDb> + Send + Sync>,
    read_login: Arc<LoginReader>,
    open_sealed: Arc<SealedOpener>,
    /// R9: the sealed gate again, before each request of a sealed session.
    sealed_allowed: Arc<SealedGate>,
    account_key: Arc<AccountKey>,
    scopes: Arc<ScopeResolver>,
}

impl Seam {
    fn production() -> Self {
        Self {
            enabled: Arc::new(quota_enabled),
            base_url: BASE_URL.to_string(),
            https_only: true,
            login_dbs: Arc::new(login_dbs),
            read_login: Arc::new(read_login),
            open_sealed: Arc::new(|db: &LoginDb, blob: &[u8]| {
                cursor_sync::open_sealed_for_quota(db.quota_login(), blob)
            }),
            sealed_allowed: Arc::new(|db: &LoginDb| cursor_sync::quota_seal_allowed(db.quota_login())),
            account_key: Arc::new(account_key),
            scopes: Arc::new(production_scopes),
        }
    }
}

/// R8: the installation digest of a Cursor user id (or, for a login naming
/// none, of its profile id). `None` when the installation key is unavailable.
fn account_key(id: &str) -> Option<String> {
    installation_digest(ACCOUNT_KEY_DOMAIN, id.as_bytes())
}

/// The per-installation keyed digest (`agent_account_scope`'s installation
/// key, created on first use).
#[cfg(not(test))]
fn installation_digest(domain: &str, value: &[u8]) -> Option<String> {
    agent_account_scope::installation_digest_hex(domain, value).ok()
}

/// Tests: the same keyed digest with a fixed key, so no test reaches the
/// per-user scope store (which would create the installation key on the
/// machine running them). ponytail: the one production line above is
/// therefore never executed by a test; it is the call every other
/// `installation_digest_hex` user makes.
#[cfg(test)]
fn installation_digest(domain: &str, value: &[u8]) -> Option<String> {
    agent_account_scope::keyed_digest_hex(&[9u8; 32], domain, value).ok()
}

fn production_scopes(session: &Session) -> Result<Scopes, ProviderFetchFailure> {
    let scope = resolve_scope(session)?;
    let history = agent_account_scope::resolve_history_scope(
        "cursor",
        Some((AuthoritativeIdKind::OpaqueId, history_owner(session))),
    );
    Ok((scope, history))
}

/// The history scope's owner id: the account digest, not the raw user id (R8).
fn history_owner(session: &Session) -> &str {
    &session.account
}

pub(crate) async fn fetch_all() -> Vec<CursorAccount> {
    fetch_all_with(Seam::production()).await
}

/// Every signed-in Cursor account's row, in login order; empty while the
/// switch is off or when no login exists.
async fn fetch_all_with(seam: Seam) -> Vec<CursorAccount> {
    // First, before any listing or read (plan pr602 B6'): off means no
    // `state.vscdb` read, no key use and no request.
    if !(seam.enabled)() {
        return Vec::new();
    }
    let resolver = seam.clone();
    let resolved = match tokio::task::spawn_blocking(move || resolve_logins(&resolver)).await {
        Ok(v) => v,
        Err(_) => {
            return vec![(
                None,
                Err(ProviderFetchFailure::terminal("Could not read the Cursor login.")),
            )]
        }
    };

    // Keyed rows whenever more than one account was found, counted over every
    // login (opened, needing a key, or unusable), so one account failing does
    // not turn another's row from keyed to primary. The UI shows the email.
    let multi = resolved.accounts > 1;
    let mut out = Vec::with_capacity(resolved.logins.len());
    for login in resolved.logins {
        // Switched off mid-poll: send nothing more and publish what off
        // publishes (no rows), not error rows for the accounts left.
        if !(seam.enabled)() {
            return Vec::new();
        }
        match login {
            Resolved::Session(session) => {
                let key = multi.then(|| session.account.clone());
                let result = fetch_account(&seam, session).await;
                if matches!(&result, Err(ProviderFetchFailure::Terminal { display }) if display == SWITCHED_OFF)
                {
                    return Vec::new();
                }
                out.push((key, result));
            }
            Resolved::NeedsKey(account) => out.push((
                multi.then_some(account),
                Err(ProviderFetchFailure::terminal(NEEDS_KEY_MESSAGE)),
            )),
        }
    }
    // Switched off while the last request was in flight: still the off state.
    if !(seam.enabled)() {
        return Vec::new();
    }
    out
}

enum Resolved {
    Session(Session),
    /// A sealed login the gate refused, by its account key (digest of the
    /// stored user id, or of the profile id when the database names none).
    NeedsKey(String),
}

struct ResolvedLogins {
    logins: Vec<Resolved>,
    /// Distinct accounts among every login found.
    accounts: usize,
}

/// One login database's result.
enum LoginResult {
    Opened(Session),
    NeedsKey(String),
    /// Counted as an account, no row (unreadable token, expired, mismatch).
    Unopened(String),
    /// No account key (installation key unavailable): neither counted nor
    /// shown. ponytail: the same failure fails every provider's scope.
    Unkeyed,
}

fn resolve_logins(seam: &Seam) -> ResolvedLogins {
    let mut accounts: Vec<String> = Vec::new();
    let mut logins: Vec<Resolved> = Vec::new();
    let mut note = |account: &str| {
        if !accounts.iter().any(|a| a == account) {
            accounts.push(account.to_string());
        }
    };
    for db in (seam.login_dbs)() {
        let Ok(Some(mut login)) = (seam.read_login)(&db) else {
            continue;
        };
        let result = resolve_login(seam, &db, &login);
        // The row's token (plaintext, or the sealed envelope) is not kept.
        cursor_desktop::wipe_str(&mut login.access_token);
        match result {
            LoginResult::Opened(session) => {
                note(&session.account);
                let seen = logins
                    .iter()
                    .any(|l| matches!(l, Resolved::Session(s) if s.account == session.account));
                if !seen {
                    logins.push(Resolved::Session(session));
                }
            }
            LoginResult::NeedsKey(account) => {
                note(&account);
                logins.push(Resolved::NeedsKey(account));
            }
            LoginResult::Unopened(account) => note(&account),
            LoginResult::Unkeyed => {}
        }
    }
    // A sealed login whose account another profile opened is that account:
    // one row. Repeated sealed logins of one account: one row.
    let mut kept: Vec<String> = Vec::new();
    let opened: Vec<String> = logins
        .iter()
        .filter_map(|l| match l {
            Resolved::Session(s) => Some(s.account.clone()),
            Resolved::NeedsKey(_) => None,
        })
        .collect();
    logins.retain(|l| match l {
        Resolved::Session(_) => true,
        Resolved::NeedsKey(account) => {
            let keep = !opened.contains(account) && !kept.contains(account);
            kept.push(account.clone());
            keep
        }
    });
    ResolvedLogins {
        logins,
        accounts: accounts.len(),
    }
}

fn resolve_login(seam: &Seam, db: &LoginDb, login: &CursorLogin) -> LoginResult {
    let Some(stored) = (seam.account_key)(login.stored_user_id().unwrap_or(&db.id)) else {
        return LoginResult::Unkeyed;
    };
    let (token, sealed_from) = match cursor_desktop::stored_token(&login.access_token) {
        StoredToken::Plain => (login.access_token.clone(), None),
        StoredToken::Sealed(blob) => match (seam.open_sealed)(db, &blob) {
            Ok(token) => (token, Some(db.clone())),
            Err(QuotaSealError::NeedsKey) => return LoginResult::NeedsKey(stored),
            Err(QuotaSealError::Unopened) => return LoginResult::Unopened(stored),
        },
        StoredToken::Refused(_) => return LoginResult::Unopened(stored),
    };
    match open_session(seam, login, token, &db.path, sealed_from) {
        Some(session) => LoginResult::Opened(session),
        None => LoginResult::Unopened(stored),
    }
}

/// The default profile, plus every added sync profile while Cursor sync is
/// on (R1).
fn login_dbs() -> Vec<LoginDb> {
    login_dbs_from(cursor_desktop::state_db_path(), &cursor_sync::config())
}

fn login_dbs_from(default: Option<PathBuf>, config: &cursor_sync::Config) -> Vec<LoginDb> {
    let mut out: Vec<LoginDb> = default
        .into_iter()
        .map(|path| LoginDb {
            id: "default".into(),
            path,
            root: None,
        })
        .collect();
    if config.enabled {
        out.extend(config.profiles.iter().map(|profile| LoginDb {
            id: profile.id.clone(),
            path: cursor_desktop::profile_db_path(&profile.root),
            root: Some(profile.root.clone()),
        }));
    }
    out
}

/// Read as the sync reads (R1): the default profile with
/// `read_login_default`, an added one with `read_login_added` (fixed drive,
/// handle-first). Never `cursor_desktop::read_login` (Grok Bot's reader).
fn read_login(db: &LoginDb) -> Result<Option<CursorLogin>, &'static str> {
    read_login_with(db, &cursor_desktop::drive_type)
}

fn read_login_with(
    db: &LoginDb,
    drive_type: &DriveType<'_>,
) -> Result<Option<CursorLogin>, &'static str> {
    match &db.root {
        None => cursor_desktop::read_login_default(&db.path),
        Some(root) => cursor_desktop::read_login_added(root, drive_type),
    }
}

/// A usable session from an opened token: a Cursor JWT, not expiring within
/// a minute, whose user agrees with the stored ids (S-1). The token is wiped
/// when no session takes it.
fn open_session(
    seam: &Seam,
    login: &CursorLogin,
    mut token: String,
    db: &Path,
    sealed_from: Option<LoginDb>,
) -> Option<Session> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let user_id = jwt_user_exp(&token)
        .filter(|(_, exp)| *exp > now + 60.0)
        .map(|(user_id, _)| user_id)
        .filter(|user_id| {
            [&login.glass_user_id, &login.profile_user_id]
                .into_iter()
                .flatten()
                .all(|stored| stored == user_id)
        });
    let account = user_id.as_deref().and_then(|user| (seam.account_key)(user));
    match (user_id, account) {
        (Some(user_id), Some(account)) => Some(Session {
            user_id,
            account,
            access_token: token,
            db_path: db.to_path_buf(),
            sealed_from,
        }),
        _ => {
            cursor_desktop::wipe_str(&mut token);
            None
        }
    }
}

fn jwt_user_exp(token: &str) -> Option<(String, f64)> {
    let claims = cursor_desktop::jwt_claims(token)?;
    let sub = claims.get("sub")?.as_str()?;
    let user = sub.rsplit('|').next().filter(|s| !s.is_empty())?;
    if !user
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return None;
    }
    let exp = claims.get("exp").and_then(|v| v.as_f64()).unwrap_or(0.0);
    Some((user.to_string(), exp))
}

/// The cookie header, built by the sync's `cookie_value` (one allocation,
/// wiped when it drops here) and marked sensitive.
fn session_cookie(session: &Session) -> Result<HeaderValue, ProviderFetchFailure> {
    let value = cursor_sync::cookie_value(&session.user_id, &session.access_token);
    let mut cookie = HeaderValue::from_str(&value.0)
        .map_err(|_| ProviderFetchFailure::terminal("Cursor sign-in could not be used."))?;
    cookie.set_sensitive(true);
    Ok(cookie)
}

async fn fetch_account(
    seam: &Seam,
    session: Session,
) -> Result<CursorAccountData, ProviderFetchFailure> {
    let (scope, history) = (seam.scopes)(&session)?;
    let binding = Some(ProviderCacheBinding::primary(scope.clone()));

    let client = provider_http_client_builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .https_only(seam.https_only)
        .build()
        .map_err(|_| {
            ProviderFetchFailure::terminal("Cursor usage client could not be created.")
        })?;

    let cookie = session_cookie(&session)?;
    let url = |path: &str| format!("{}{path}", seam.base_url);
    // Checked before every request, so turning the switch off during a
    // poll stops this account's remaining requests. A session unsealed from
    // `Local State` also needs its gate still open (R9); closed, that
    // account becomes its needs-key row and sends nothing more.
    let still_on = || {
        if !(seam.enabled)() {
            return Err(ProviderFetchFailure::terminal(SWITCHED_OFF));
        }
        if session
            .sealed_from
            .as_ref()
            .is_some_and(|db| !(seam.sealed_allowed)(db))
        {
            return Err(ProviderFetchFailure::terminal(NEEDS_KEY_MESSAGE));
        }
        Ok(())
    };

    still_on()?;
    let plan_body = dashboard_post(&client, &url(PLAN_INFO_PATH), &cookie, binding.clone()).await?;
    let plan = parse_plan_info(&plan_body).map_err(ProviderFetchFailure::terminal)?;

    // Best-effort: email is display-only. Prefer auth/me; fall back to the
    // access-token JWT so multi-account cards still show a login address when
    // the profile endpoint blips. A failure must not hide the quota.
    still_on()?;
    let email = match dashboard_get(&client, &url(AUTH_ME_PATH), &cookie, binding.clone()).await {
        Ok(body) => parse_auth_me_email(&body),
        Err(_) => None,
    }
    .or_else(|| jwt_email(&session.access_token));

    let mapped = if plan.weekly || plan.merged {
        still_on()?;
        let period =
            dashboard_post(&client, &url(PERIOD_USAGE_PATH), &cookie, binding.clone()).await?;
        // usage-status is only the fallback: not requested (so its failure
        // cannot fail the account) when the period has the percent and dates.
        let status = if period_is_complete(&period) {
            String::new()
        } else {
            still_on()?;
            dashboard_get(&client, &url(USAGE_STATUS_PATH), &cookie, binding.clone()).await?
        };
        map_weekly(&plan, &period, &status, Utc::now()).map_err(ProviderFetchFailure::terminal)?
    } else {
        still_on()?;
        let summary =
            dashboard_get(&client, &url(USAGE_SUMMARY_PATH), &cookie, binding.clone()).await?;
        map_cycle(&plan, &summary, Utc::now()).map_err(ProviderFetchFailure::terminal)?
    };

    Ok(CursorAccountData {
        identity: Some(AgentIdentity {
            email,
            plan: Some(mapped.plan_name),
        }),
        account_scope: Ok(scope),
        history_scope: history,
        cache_binding: binding,
        windows: mapped.windows,
    })
}

fn parse_auth_me_email(body: &str) -> Option<String> {
    let payload: Value = serde_json::from_str(body).ok()?;
    display_email(payload.get("email").and_then(Value::as_str))
}

fn jwt_email(token: &str) -> Option<String> {
    let claims = cursor_desktop::jwt_claims(token)?;
    display_email(claims.get("email").and_then(Value::as_str))
}

fn display_email(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && s.contains('@'))
        .map(str::to_string)
}

/// The cache-binding scope of this login. The marker holds the token; its
/// String is wiped once the scope is derived (only a keyed digest of it is
/// stored).
fn resolve_scope(session: &Session) -> Result<AccountScope, ProviderFetchFailure> {
    let unverified =
        || ProviderFetchFailure::terminal("Cursor account identity could not be verified.");
    let location = agent_account_scope::canonical_file_location(&session.db_path, None)
        .map_err(|_| unverified())?;
    let mut marker = serde_json::json!([&session.user_id, &session.access_token]).to_string();
    let scope = agent_account_scope::resolve_credential(
        "cursor",
        "cursor-dashboard",
        &location,
        marker.as_bytes(),
    );
    cursor_desktop::wipe_str(&mut marker);
    scope.map_err(|_| unverified())
}

async fn dashboard_post(
    client: &reqwest::Client,
    url: &str,
    cookie: &HeaderValue,
    binding: Option<ProviderCacheBinding>,
) -> Result<String, ProviderFetchFailure> {
    let response = client
        .post(url)
        .header(reqwest::header::ORIGIN, ORIGIN)
        .header(reqwest::header::REFERER, "https://cursor.com/dashboard")
        .header(reqwest::header::COOKIE, cookie.clone())
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::USER_AGENT, "TokenBar")
        .body("{}")
        .send()
        .await
        .map_err(|error| {
            ProviderFetchFailure::from_send_error(
                "Cursor usage request failed. Retrying automatically.",
                binding.clone(),
                &error,
            )
        })?;
    read_dashboard_body(response, binding).await
}

async fn dashboard_get(
    client: &reqwest::Client,
    url: &str,
    cookie: &HeaderValue,
    binding: Option<ProviderCacheBinding>,
) -> Result<String, ProviderFetchFailure> {
    let response = client
        .get(url)
        .header(reqwest::header::ORIGIN, ORIGIN)
        .header(reqwest::header::REFERER, "https://cursor.com/dashboard")
        .header(reqwest::header::COOKIE, cookie.clone())
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, "TokenBar")
        .send()
        .await
        .map_err(|error| {
            ProviderFetchFailure::from_send_error(
                "Cursor usage request failed. Retrying automatically.",
                binding.clone(),
                &error,
            )
        })?;
    read_dashboard_body(response, binding).await
}

async fn read_dashboard_body(
    response: reqwest::Response,
    binding: Option<ProviderCacheBinding>,
) -> Result<String, ProviderFetchFailure> {
    let status = response.status().as_u16();
    read_response_body(status, false, || async {
        response.text().await.map_err(|error| {
            TransportErrorFacts::from_reqwest(&error, TransportPhase::ResponseBody)
        })
    })
    .await
    .map_err(|failure| match failure {
        ResponseReadFailure::Transient(diagnostic) => ProviderFetchFailure::transient(
            "Cursor usage request failed. Retrying automatically.",
            binding,
            diagnostic,
        ),
        // A redirect is how cursor.com answers a dashboard request whose
        // session it no longer accepts (measured 2026-12-06: 307 to the
        // sign-in page, on a PC whose Cursor login had expired); the sync
        // reads it the same way (`cursor_sync::refusal`). Never followed.
        ResponseReadFailure::Terminal(401 | 403 | 300..=399) => ProviderFetchFailure::terminal(
            "Cursor login expired. Open Cursor and sign in again, then refresh.",
        ),
        // Only the numeric status: nothing from the response or the request.
        ResponseReadFailure::Terminal(code) => {
            ProviderFetchFailure::terminal(format!("Cursor usage API returned {code}."))
        }
    })
}

#[derive(Debug)]
struct PlanInfo {
    plan_name: String,
    weekly: bool,
    merged: bool,
    included_resets_at: Option<DateTime<Utc>>,
    billing_cycle_end: Option<DateTime<Utc>>,
}

fn parse_plan_info(body: &str) -> Result<PlanInfo, String> {
    let payload: Value = serde_json::from_str(body)
        .map_err(|_| "Cursor plan response could not be decoded.".to_string())?;
    let plan = payload
        .get("planInfo")
        .and_then(Value::as_object)
        .ok_or_else(|| "Cursor omitted plan information.".to_string())?;
    let plan_name = plan
        .get("planName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Cursor")
        .to_string();
    let weekly = is_weekly_period(plan.get("includedUsagePeriod"));
    let merged = payload
        .get("isMerged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(PlanInfo {
        plan_name,
        weekly,
        merged,
        included_resets_at: timestamp_value(plan.get("includedUsageResetsAt")),
        billing_cycle_end: timestamp_value(plan.get("billingCycleEnd")),
    })
}

fn is_weekly_period(value: Option<&Value>) -> bool {
    match value {
        Some(Value::String(s)) => {
            let upper = s.to_ascii_uppercase();
            upper.contains("WEEKLY") || upper == "2"
        }
        Some(Value::Number(n)) => n.as_u64() == Some(2),
        _ => false,
    }
}

struct MappedQuota {
    plan_name: String,
    windows: Vec<UsageWindow>,
}

/// Weekly / merged: period usage % preferred; weekly cents as fallback.
fn map_weekly(
    plan: &PlanInfo,
    period_body: &str,
    status_body: &str,
    now: DateTime<Utc>,
) -> Result<MappedQuota, String> {
    let period: Value = serde_json::from_str(period_body)
        .map_err(|_| "Cursor period usage response could not be decoded.".to_string())?;
    let status: Value = serde_json::from_str(status_body).unwrap_or(Value::Null);

    let mut used = period
        .pointer("/planUsage/totalPercentUsed")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite());

    let weekly = status.get("weeklyIncludedUsage");
    let cents_used = weekly
        .and_then(|w| w.get("usedCents"))
        .and_then(json_f64);
    let cents_budget = weekly
        .and_then(|w| w.get("budgetCents"))
        .and_then(json_f64)
        .filter(|b| *b > 0.0);

    if used.is_none() {
        if let (Some(u), Some(b)) = (cents_used, cents_budget) {
            used = Some((u / b) * 100.0);
        }
    }

    let used = used.ok_or_else(|| {
        "Cursor omitted weekly usage. Open Cursor's dashboard, then refresh.".to_string()
    })?;
    // Over budget (Plus probe: 1042/1040) displays clamped to 100% used, and
    // from_provider_used_percent marks the reading invalidEvidence for pace.
    if !used.is_finite() || used < 0.0 {
        return Err("Cursor returned an invalid weekly usage percentage.".to_string());
    }

    // No reset anywhere keeps the card with pace `missingReset`; a reset
    // that has already passed is still refused.
    let reset = period_reset(&period)
        .or(timestamp_value(
            weekly.and_then(|w| w.get("resetsAt")),
        ))
        .or(plan.included_resets_at);
    if reset.is_some_and(|reset| reset <= now) {
        return Err(
            "Cursor reported a quota reset that has already passed. Open Cursor, then refresh."
                .to_string(),
        );
    }

    let duration = reset.and_then(|reset| {
        period_start(&period)
            .or(timestamp_value(
                weekly.and_then(|w| w.get("periodStart")),
            ))
            .filter(|start| *start < reset)
            .map(|start| DurationEvidence::provider(reset.timestamp(), (reset - start).num_seconds()))
    });

    let window = UsageWindow::from_provider_used_percent("Weekly".to_string(), used, reset, now)
        .with_identity(
            WEEKLY_WINDOW_KEY,
            Some(WEEKLY_WINDOW_KEY.to_string()),
            duration,
            None,
        );

    Ok(MappedQuota {
        plan_name: plan.plan_name.clone(),
        windows: vec![window],
    })
}

/// Old / Free monthly cycle: trust summary percents even when limit is 0.
fn map_cycle(
    plan: &PlanInfo,
    summary_body: &str,
    now: DateTime<Utc>,
) -> Result<MappedQuota, String> {
    let summary: Value = serde_json::from_str(summary_body)
        .map_err(|_| "Cursor usage summary could not be decoded.".to_string())?;

    let plan_obj = summary.pointer("/individualUsage/plan");
    let used = plan_obj
        .and_then(|p| p.get("totalPercentUsed"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or_else(|| {
            "Cursor omitted included usage. Open Cursor's dashboard, then refresh.".to_string()
        })?;

    let plan_name = plan.plan_name.clone();

    // No cycle end keeps the card with pace `missingReset`; an ended cycle
    // is still refused.
    let reset = timestamp_value(summary.get("billingCycleEnd")).or(plan.billing_cycle_end);
    if reset.is_some_and(|reset| reset <= now) {
        return Err(
            "Cursor reported a billing cycle that has already ended. Open Cursor, then refresh."
                .to_string(),
        );
    }

    let duration = reset.and_then(|reset| {
        timestamp_value(summary.get("billingCycleStart"))
            .filter(|start| *start < reset)
            .map(|start| DurationEvidence::provider(reset.timestamp(), (reset - start).num_seconds()))
    });

    let window =
        UsageWindow::from_provider_used_percent("Billing cycle".to_string(), used, reset, now)
            .with_identity(
                CYCLE_WINDOW_KEY,
                Some(CYCLE_WINDOW_KEY.to_string()),
                duration,
                None,
            );

    Ok(MappedQuota {
        plan_name,
        windows: vec![window],
    })
}

/// The period response alone gives `map_weekly` everything it takes from
/// usage-status: a finite percent, the reset and the start.
fn period_is_complete(period_body: &str) -> bool {
    let Ok(period) = serde_json::from_str::<Value>(period_body) else {
        return false;
    };
    period
        .pointer("/planUsage/totalPercentUsed")
        .and_then(Value::as_f64)
        .is_some_and(f64::is_finite)
        && period_reset(&period).is_some()
        && period_start(&period).is_some()
}

fn period_reset(period: &Value) -> Option<DateTime<Utc>> {
    timestamp_value(period.get("billingCycleEnd"))
}

fn period_start(period: &Value) -> Option<DateTime<Utc>> {
    timestamp_value(period.get("billingCycleStart"))
}

fn json_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn timestamp_value(value: Option<&Value>) -> Option<DateTime<Utc>> {
    match value? {
        Value::Number(n) => {
            let ms = n.as_i64().or_else(|| n.as_f64().map(|f| f as i64))?;
            utc_from_millis(ms)
        }
        Value::String(s) => {
            if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
                return Some(dt.with_timezone(&Utc));
            }
            let ms: i64 = s.parse().ok()?;
            utc_from_millis(ms)
        }
        _ => None,
    }
}

fn utc_from_millis(ms: i64) -> Option<DateTime<Utc>> {
    let secs = ms.div_euclid(1000);
    let nsecs = (ms.rem_euclid(1000) * 1_000_000) as u32;
    Utc.timestamp_opt(secs, nsecs).single()
}

#[cfg(test)]
mod tests;
