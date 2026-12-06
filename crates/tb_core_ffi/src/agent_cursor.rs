//! Cursor subscription quota (plan / remaining / reset).
//!
//! Separate from Cursor usage sync and from Grok Bot's sand weekly meter.
//! Off by default: `tb_set_cursor_quota` turns it on, and `fetch_all_with`
//! checks that switch before anything else, so while it is off no Cursor
//! login database is read, no key is used and nothing is requested. It is
//! checked again before each account and each request: switched off during
//! a poll, the poll sends nothing more and returns no rows.
//!
//! When on, it reads the same local Cursor logins as sync: the default
//! profile with `read_login_resolved` and every added sync profile with
//! `read_login_checked`, as the sync does. A sealed token
//! (`cursor-safe-storage:`) is opened only with the key Cursor sync already
//! holds in memory (`cursor_sync::open_with_held_key`); this module never
//! reads the Keychain. No held key (or no "cursor" consent) gives that
//! account a `NEEDS_KEY_MESSAGE` row. The token then goes, as the
//! `WorkosCursorSessionToken` cookie, only to the cursor.com dashboard
//! endpoints below. Credentials are never logged or persisted by Syrtis.

use crate::agent_account_scope::{
    self, AccountScope, AccountScopeError, AuthoritativeIdKind, HistoryScope,
};
use crate::agent_quota_duration::DurationEvidence;
use crate::agent_usage::{
    provider_http_client_builder, read_response_body, AgentIdentity, ProviderCacheBinding,
    ProviderFetchFailure, ResponseReadFailure, TransportErrorFacts, TransportPhase, UsageWindow,
};
use crate::cursor_desktop::{self, CursorLogin, StoredToken};
use crate::cursor_sync::{self, HeldKeyError};
use chrono::{DateTime, TimeZone, Utc};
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

/// Display string of a sealed login the held key could not open because
/// there is none (sync off, not yet read, or no consent). The outcome
/// adapter maps it to `source: "cursor-needs-key"`; Swift shows its own line.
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
/// `QUOTA_PAYLOAD_INVALID`.
pub(crate) fn set_quota_from_json(raw: Option<&str>) -> Result<Value, String> {
    apply_quota(&QUOTA_ENABLED, raw)
}

/// `set_quota_from_json` on a given switch, so tests never turn the
/// process's switch on (a parallel test polling providers would then read
/// the real Cursor login).
fn apply_quota(switch: &AtomicBool, raw: Option<&str>) -> Result<Value, String> {
    let enabled = raw
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|value| value.get("enabled")?.as_bool());
    switch.store(enabled == Some(true), Ordering::SeqCst);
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

/// One account's row: its account key (`None` = the primary row) and its
/// result. The key is decided before the fetch, so a failed fetch keeps it.
pub(crate) type CursorAccount = (Option<String>, Result<CursorAccountData, ProviderFetchFailure>);

struct Session {
    user_id: String,
    access_token: String,
    db_path: PathBuf,
}

/// One Cursor login database: the profile id (`default` or a sync profile
/// id), its path, and whether it is an added profile (read with the
/// owner/symlink checks).
#[derive(Clone)]
struct LoginDb {
    id: String,
    path: PathBuf,
    added: bool,
}

type Scopes = (AccountScope, Result<HistoryScope, AccountScopeError>);
type LoginReader = dyn Fn(&LoginDb) -> Result<Option<CursorLogin>, &'static str> + Send + Sync;
type SealedOpener = dyn Fn(&[u8]) -> Result<String, HeldKeyError> + Send + Sync;
type ScopeResolver = dyn Fn(&Session) -> Result<Scopes, ProviderFetchFailure> + Send + Sync;

/// Everything `fetch_all_with` depends on. Production: `Seam::production`;
/// tests count login-DB reads, key-source calls and requests through it.
#[derive(Clone)]
struct Seam {
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    base_url: String,
    login_dbs: Arc<dyn Fn() -> Vec<LoginDb> + Send + Sync>,
    read_login: Arc<LoginReader>,
    open_sealed: Arc<SealedOpener>,
    scopes: Arc<ScopeResolver>,
}

impl Seam {
    fn production() -> Self {
        Self {
            enabled: Arc::new(quota_enabled),
            base_url: BASE_URL.to_string(),
            login_dbs: Arc::new(login_dbs),
            read_login: Arc::new(read_login),
            open_sealed: Arc::new(cursor_sync::open_with_held_key),
            scopes: Arc::new(|session| {
                let scope = resolve_scope(session)?;
                let history = agent_account_scope::resolve_history_scope(
                    "cursor",
                    Some((AuthoritativeIdKind::OpaqueId, &session.user_id)),
                );
                Ok((scope, history))
            }),
        }
    }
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
                let key = multi.then(|| session.user_id.clone());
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
    /// A sealed login with no held key, by its account (stored user id, or
    /// the profile id when the database names none).
    NeedsKey(String),
}

struct ResolvedLogins {
    logins: Vec<Resolved>,
    /// Distinct accounts among every login found.
    accounts: usize,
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
        let Ok(Some(login)) = (seam.read_login)(&db) else {
            continue;
        };
        let stored = login.stored_user_id().unwrap_or(&db.id).to_string();
        let token = match cursor_desktop::stored_token(&login.access_token) {
            StoredToken::Plain => Ok(login.access_token.clone()),
            StoredToken::Sealed(blob) => (seam.open_sealed)(&blob),
            StoredToken::Refused(_) => Err(HeldKeyError::Unopened),
        };
        match token {
            Ok(token) => match open_session(&login, token, &db.path) {
                Some(session) => {
                    note(&session.user_id);
                    let seen = logins
                        .iter()
                        .any(|l| matches!(l, Resolved::Session(s) if s.user_id == session.user_id));
                    if !seen {
                        logins.push(Resolved::Session(session));
                    }
                }
                None => note(&stored),
            },
            Err(HeldKeyError::NoKey) => {
                note(&stored);
                logins.push(Resolved::NeedsKey(stored));
            }
            Err(HeldKeyError::Unopened) => note(&stored),
        }
    }
    // A sealed login whose account another profile opened is that account:
    // one row. Repeated sealed logins of one account: one row.
    let mut kept: Vec<String> = Vec::new();
    let opened: Vec<String> = logins
        .iter()
        .filter_map(|l| match l {
            Resolved::Session(s) => Some(s.user_id.clone()),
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

/// The default profile, plus every added sync profile while Cursor sync is on.
fn login_dbs() -> Vec<LoginDb> {
    let mut out = vec![LoginDb {
        id: "default".into(),
        path: cursor_desktop::state_db_path(),
        added: false,
    }];
    let config = cursor_sync::config();
    if config.enabled {
        for profile in &config.profiles {
            out.push(LoginDb {
                id: profile.id.clone(),
                path: profile.root.join("User/globalStorage/state.vscdb"),
                added: true,
            });
        }
    }
    out
}

/// Read as the sync reads: an added profile with the owner/symlink checks,
/// the default profile following a symlink.
fn read_login(db: &LoginDb) -> Result<Option<CursorLogin>, &'static str> {
    if db.added {
        cursor_desktop::read_login_checked(&db.path)
    } else {
        cursor_desktop::read_login_resolved(&db.path)
    }
}

/// A usable session from an opened token: a Cursor JWT, not expiring within
/// a minute, whose user agrees with the stored ids (S-1).
fn open_session(login: &CursorLogin, token: String, db: &Path) -> Option<Session> {
    let (user_id, exp) = jwt_user_exp(&token)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    if exp <= now + 60.0 {
        return None;
    }
    let agrees = [&login.glass_user_id, &login.profile_user_id]
        .into_iter()
        .flatten()
        .all(|stored| stored == &user_id);
    agrees.then(|| Session {
        user_id,
        access_token: token,
        db_path: db.to_path_buf(),
    })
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

async fn fetch_account(
    seam: &Seam,
    session: Session,
) -> Result<CursorAccountData, ProviderFetchFailure> {
    let (scope, history) = (seam.scopes)(&session)?;
    let binding = Some(ProviderCacheBinding::primary(scope.clone()));

    let client = provider_http_client_builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| {
            ProviderFetchFailure::terminal("Cursor usage client could not be created.")
        })?;

    let cookie = format!(
        "WorkosCursorSessionToken={}%3A%3A{}",
        session.user_id, session.access_token
    );
    let url = |path: &str| format!("{}{path}", seam.base_url);
    // Checked before every request, so turning the switch off during a
    // poll stops this account's remaining requests.
    let still_on = || {
        if (seam.enabled)() {
            Ok(())
        } else {
            Err(ProviderFetchFailure::terminal(SWITCHED_OFF))
        }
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

fn resolve_scope(session: &Session) -> Result<AccountScope, ProviderFetchFailure> {
    let location = agent_account_scope::canonical_file_location(&session.db_path, None)
        .map_err(|_| ProviderFetchFailure::terminal("Cursor account identity could not be verified."))?;
    let marker = serde_json::json!([&session.user_id, &session.access_token]).to_string();
    agent_account_scope::resolve_credential("cursor", "cursor-dashboard", &location, marker.as_bytes())
        .map_err(|_| ProviderFetchFailure::terminal("Cursor account identity could not be verified."))
}

async fn dashboard_post(
    client: &reqwest::Client,
    url: &str,
    cookie: &str,
    binding: Option<ProviderCacheBinding>,
) -> Result<String, ProviderFetchFailure> {
    let response = client
        .post(url)
        .header(reqwest::header::ORIGIN, ORIGIN)
        .header(reqwest::header::REFERER, "https://cursor.com/dashboard")
        .header(reqwest::header::COOKIE, cookie)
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
    cookie: &str,
    binding: Option<ProviderCacheBinding>,
) -> Result<String, ProviderFetchFailure> {
    let response = client
        .get(url)
        .header(reqwest::header::ORIGIN, ORIGIN)
        .header(reqwest::header::REFERER, "https://cursor.com/dashboard")
        .header(reqwest::header::COOKIE, cookie)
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

const LOGIN_EXPIRED_MESSAGE: &str =
    "Cursor login expired. Open Cursor and sign in again, then refresh.";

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
        // cursor.com answers a session it no longer accepts with a redirect
        // to its sign-in page (307 on the dashboard POSTs, measured
        // 2026-12-06); the client never follows redirects, so the 3xx itself
        // is the refusal, as in `cursor_sync::refusal`.
        ResponseReadFailure::Terminal(300..=399 | 401 | 403) => ProviderFetchFailure::terminal(
            LOGIN_EXPIRED_MESSAGE,
        ),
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
    let reset = timestamp_rfc3339(summary.get("billingCycleEnd")).or(plan.billing_cycle_end);
    if reset.is_some_and(|reset| reset <= now) {
        return Err(
            "Cursor reported a billing cycle that has already ended. Open Cursor, then refresh."
                .to_string(),
        );
    }

    let duration = reset.and_then(|reset| {
        timestamp_rfc3339(summary.get("billingCycleStart"))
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

fn timestamp_rfc3339(value: Option<&Value>) -> Option<DateTime<Utc>> {
    timestamp_value(value)
}

fn utc_from_millis(ms: i64) -> Option<DateTime<Utc>> {
    let secs = ms.div_euclid(1000);
    let nsecs = (ms.rem_euclid(1000) * 1_000_000) as u32;
    Utc.timestamp_opt(secs, nsecs).single()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn ts(ms: i64) -> DateTime<Utc> {
        utc_from_millis(ms).unwrap()
    }

    fn plan_info_for_test(
        plan_name: &str,
        weekly: bool,
        merged: bool,
        included_resets_at: Option<DateTime<Utc>>,
        billing_cycle_end: Option<DateTime<Utc>>,
    ) -> PlanInfo {
        PlanInfo {
            plan_name: plan_name.to_string(),
            weekly,
            merged,
            included_resets_at,
            billing_cycle_end,
        }
    }

    #[test]
    fn free_summary_percent_with_zero_limit() {
        let now = Utc.with_ymd_and_hms(2026, 11, 29, 10, 0, 0).unwrap();
        let plan = plan_info_for_test(
            "Free",
            false,
            false,
            None,
            Some(Utc.with_ymd_and_hms(2026, 12, 24, 9, 11, 24).unwrap()),
        );
        let summary = r#"{
            "billingCycleStart": "2026-11-24T09:11:24.855Z",
            "billingCycleEnd": "2026-12-24T09:11:24.855Z",
            "membershipType": "free",
            "individualUsage": {
                "plan": {
                    "enabled": true,
                    "used": 0,
                    "limit": 0,
                    "remaining": 0,
                    "totalPercentUsed": 3.5,
                    "autoPercentUsed": 7.0,
                    "apiPercentUsed": 0
                }
            }
        }"#;
        let mapped = map_cycle(&plan, summary, now).unwrap();
        assert_eq!(mapped.plan_name, "Free");
        assert_eq!(mapped.windows.len(), 1);
        let w = &mapped.windows[0];
        assert_eq!(w.pace_window_key_for_test(), Some(CYCLE_WINDOW_KEY));
        assert!((w.remaining_for_test() - 96.5).abs() < 1e-9);
        assert!(w.resets_at_for_test().is_some());
    }

    #[test]
    fn weekly_prefers_period_percent_over_zero_summary() {
        let now = Utc.with_ymd_and_hms(2026, 11, 29, 10, 0, 0).unwrap();
        let reset = ts(1796204833442);
        let start = ts(1795600033442);
        let plan = plan_info_for_test("Premium", true, true, Some(reset), None);
        let period = format!(
            r#"{{
                "billingCycleStart": "{}",
                "billingCycleEnd": "{}",
                "displayMessage": "You've used 51% of your included usage",
                "planUsage": {{ "totalPercentUsed": 50.985915492957744, "autoPercentUsed": 50.985915492957744 }}
            }}"#,
            start.timestamp_millis(),
            reset.timestamp_millis()
        );
        // usage-status cents give a different ratio (1000/4615 = 21.67%), so
        // a mapper preferring cents over the period percent fails here.
        // (map_weekly takes no usage-summary input at all.)
        let status = r#"{
            "availability": "available",
            "weeklyIncludedUsage": {
                "usedCents": 1000,
                "budgetCents": 4615,
                "periodStart": "2026-11-25T09:47:13.442Z",
                "resetsAt": "2026-12-02T09:47:13.442Z"
            }
        }"#;
        let mapped = map_weekly(&plan, &period, status, now).unwrap();
        assert_eq!(mapped.plan_name, "Premium");
        let w = &mapped.windows[0];
        assert_eq!(w.pace_window_key_for_test(), Some(WEEKLY_WINDOW_KEY));
        assert!((w.remaining_for_test() - (100.0 - 50.985915492957744)).abs() < 1e-9);
    }

    #[test]
    fn weekly_falls_back_to_cents_when_period_percent_missing() {
        let now = Utc.with_ymd_and_hms(2026, 11, 29, 10, 0, 0).unwrap();
        let reset = Utc.with_ymd_and_hms(2026, 12, 2, 9, 45, 29).unwrap();
        let plan = plan_info_for_test("Plus", true, true, Some(reset), None);
        let period = r#"{"planUsage":{}}"#;
        let status = r#"{
            "weeklyIncludedUsage": {
                "usedCents": 1042,
                "budgetCents": 1040,
                "periodStart": "2026-11-25T09:45:29.810Z",
                "resetsAt": "2026-12-02T09:45:29.810Z"
            }
        }"#;
        let mapped = map_weekly(&plan, period, status, now).unwrap();
        let w = &mapped.windows[0];
        assert_eq!(w.pace_window_key_for_test(), Some(WEEKLY_WINDOW_KEY));
        // Over budget clamps to 100 used → 0 remaining.
        assert!((w.remaining_for_test() - 0.0).abs() < 1e-9);
        // ...and the out-of-range reading is invalid for pace, not a 100% sample.
        let wire = serde_json::to_value(w).unwrap();
        assert_eq!(wire["paceStatus"]["state"], "unavailable");
        assert_eq!(wire["paceStatus"]["reason"], "invalidEvidence");
    }

    /// No reset in any response keeps the card, with pace `missingReset`
    /// (contract `recurringQuotaMissingReset`). The expired-reset tests are
    /// the control: a reset that is present but past is still refused.
    #[test]
    fn missing_reset_keeps_the_card_as_missing_reset() {
        let now = Utc.with_ymd_and_hms(2026, 11, 29, 10, 0, 0).unwrap();
        let weekly = plan_info_for_test("Premium", true, true, None, None);
        let period = r#"{"planUsage":{"totalPercentUsed":40.0}}"#;
        let cycle = plan_info_for_test("Free", false, false, None, None);
        let summary = r#"{"individualUsage":{"plan":{"totalPercentUsed":40.0}}}"#;
        for mapped in [
            map_weekly(&weekly, period, "{}", now).unwrap(),
            map_cycle(&cycle, summary, now).unwrap(),
        ] {
            let w = &mapped.windows[0];
            assert!((w.remaining_for_test() - 60.0).abs() < 1e-9);
            assert_eq!(w.resets_at_for_test(), None);
            let wire = serde_json::to_value(w).unwrap();
            assert_eq!(wire["paceStatus"]["state"], "unavailable");
            assert_eq!(wire["paceStatus"]["reason"], "missingReset");
        }
    }

    #[test]
    fn cycle_rejects_ended_billing_cycle() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 0, 0, 0).unwrap();
        let plan = plan_info_for_test("Free", false, false, None, None);
        let summary = r#"{"billingCycleEnd":"2026-12-01T00:00:00Z","individualUsage":{"plan":{"totalPercentUsed":10.0}}}"#;
        assert!(map_cycle(&plan, summary, now).is_err());
    }

    #[test]
    fn weekly_rejects_expired_reset() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 0, 0, 0).unwrap();
        let plan = plan_info_for_test(
            "Premium",
            true,
            true,
            Some(Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap()),
            None,
        );
        let period = r#"{
            "billingCycleEnd": "1764547200000",
            "planUsage": { "totalPercentUsed": 10.0 }
        }"#;
        let status = "{}";
        assert!(map_weekly(&plan, period, status, now).is_err());
    }

    #[test]
    fn is_weekly_accepts_enum_name_and_number() {
        assert!(is_weekly_period(Some(&Value::String(
            "INCLUDED_USAGE_PERIOD_WEEKLY".into()
        ))));
        assert!(is_weekly_period(Some(&Value::Number(2.into()))));
        assert!(!is_weekly_period(Some(&Value::String(
            "INCLUDED_USAGE_PERIOD_MONTHLY".into()
        ))));
    }

    #[test]
    fn auth_me_email_requires_at_sign() {
        assert_eq!(
            parse_auth_me_email(r#"{"email":"a@example.com","sub":"user_x"}"#).as_deref(),
            Some("a@example.com")
        );
        assert_eq!(parse_auth_me_email(r#"{"email":"not-an-email"}"#), None);
        assert_eq!(parse_auth_me_email(r#"{"email":""}"#), None);
        assert_eq!(parse_auth_me_email("{}"), None);
    }

    // --- quota switch, held key, identity (plan pr602 S5) -----------------

    use std::io::{Read as _, Write as _};
    use std::sync::atomic::AtomicUsize;

    const USER_A: &str = "user_CANARYuser0123456789AB";
    const USER_B: &str = "user_OTHERuser01234567890CD";
    const USER_C: &str = "user_THIRDuser01234567890EF";
    // Same fixture as `cursor_sync::tests` (derivation documented there):
    // `SEALED_B64` is `SEALED_JWT` (user USER_A, exp 2100) sealed with the
    // Safe Storage key derived from `SAFE_STORAGE_PASSWORD`.
    const SEALED_JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJhdXRoMHx1c2VyX0NBTkFSWXVzZXIwMTIzNDU2Nzg5QUIiLCJ0eXBlIjoic2Vzc2lvbiIsImV4cCI6NDEwMjQ0NDgwMH0.CANARYsignatureXYZ";
    const SAFE_STORAGE_PASSWORD: &str = "test-cursor-safe-storage-password";
    const SEALED_B64: &str = "djEw8+TB1Z9KP2LSnhnAOkoG/rZDMNM60WA8aBrDF0Lq8b14ETjZU4oAM+GymBTJs96k6GThmCKnEb/p0ZUgRWybj9Rib1g/ETjaK1eV89hF9gFgNu5njPzKseH2vAwHut3sNkaXvPaj8914JEU6bGWqafewhtl0WpfESqAMUcBhkpx/K8NnNPDYgsoK1K2uDDwX";

    #[cfg(target_os = "macos")]
    fn sealed() -> String {
        format!("cursor-safe-storage:v1:{SEALED_B64}")
    }

    fn jwt(user: &str, exp: f64) -> String {
        use base64::Engine as _;
        let claims = serde_json::json!({ "sub": format!("auth0|{user}"), "type": "session", "exp": exp });
        let encode = |v: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
        format!("{}.{}.sig", encode(r#"{"alg":"HS256"}"#), encode(&claims.to_string()))
    }

    fn live(user: &str) -> String {
        jwt(user, 4102444800.0)
    }

    /// A `state.vscdb` holding `token` (JSON-quoted, as Cursor stores it) for `user`.
    fn login_db(dir: &Path, token: &str, user: &str) -> LoginDb {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("state.vscdb");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT)")
            .unwrap();
        for (key, value) in [
            ("cursorAuth/accessToken", format!("\"{token}\"")),
            ("glass.lastSignedInAuthId", format!("glass-{user}")),
        ] {
            conn.execute(
                "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
                rusqlite::params![key, value],
            )
            .unwrap();
        }
        LoginDb {
            id: dir.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            added: false,
        }
    }

    /// Loopback stand-in for cursor.com: answers a monthly plan for every
    /// account, 401 to any request whose cookie names `refuse`. Counts requests.
    fn serve(refuse: Option<&'static str>) -> (String, Arc<AtomicUsize>) {
        serve_with(move |head, path| {
            if refuse.is_some_and(|user| head.contains(user)) {
                ("401 Unauthorized", "{}".to_string())
            } else if path.starts_with(PLAN_INFO_PATH) {
                ("200 OK", r#"{"planInfo":{"planName":"Pro","includedUsagePeriod":"INCLUDED_USAGE_PERIOD_MONTHLY"}}"#.to_string())
            } else if path.starts_with(USAGE_SUMMARY_PATH) {
                ("200 OK", r#"{"billingCycleStart":"2099-01-01T00:00:00Z","billingCycleEnd":"2099-02-01T00:00:00Z","individualUsage":{"plan":{"totalPercentUsed":12.5}}}"#.to_string())
            } else {
                ("404 Not Found", "{}".to_string())
            }
        })
    }

    /// The loopback server answering each request with `route(head, path)`.
    fn serve_with(
        route: impl Fn(&str, &str) -> (&'static str, String) + Send + 'static,
    ) -> (String, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                count.fetch_add(1, Ordering::SeqCst);
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let (status, body) = route(&head, &path);
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        (base, hits)
    }

    struct Counts {
        reads: Arc<AtomicUsize>,
        keys: Arc<AtomicUsize>,
    }

    fn seam(enabled: bool, base: &str, dbs: Vec<LoginDb>) -> (Seam, Counts) {
        let reads = Arc::new(AtomicUsize::new(0));
        let keys = Arc::new(AtomicUsize::new(0));
        let (r, k) = (reads.clone(), keys.clone());
        let seam = Seam {
            enabled: Arc::new(move || enabled),
            base_url: base.to_string(),
            login_dbs: Arc::new(move || dbs.clone()),
            read_login: Arc::new(move |db| {
                r.fetch_add(1, Ordering::SeqCst);
                read_login(db)
            }),
            open_sealed: Arc::new(move |blob| {
                k.fetch_add(1, Ordering::SeqCst);
                cursor_sync::open_with_held_key(blob)
            }),
            // Hermetic: never the installation's scope store.
            scopes: Arc::new(|session| {
                Ok((
                    AccountScope::for_test(&session.user_id),
                    Ok(HistoryScope::for_test(&session.user_id)),
                ))
            }),
        };
        (seam, Counts { reads, keys })
    }

    fn run(seam: Seam) -> Vec<CursorAccount> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fetch_all_with(seam))
    }

    /// The sync's lock, then the consent registry's (the order `cursor_sync`
    /// tests take them), with a clean registry and no held key.
    #[cfg(target_os = "macos")]
    fn sealed_lock() -> (
        std::sync::MutexGuard<'static, ()>,
        std::sync::MutexGuard<'static, ()>,
    ) {
        let guards = (
            cursor_sync::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner()),
            crate::keychain_consent::TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner()),
        );
        crate::keychain_consent::reset_for_test();
        cursor_sync::reset_sealed_for_test();
        guards
    }

    /// Consent granted and the key already held, as after a sync round.
    #[cfg(target_os = "macos")]
    fn grant_and_hold_key() {
        crate::keychain_consent::set_from_json(r#"{"cursor":true}"#).unwrap();
        cursor_sync::hold_key_for_test(SAFE_STORAGE_PASSWORD.as_bytes());
    }

    fn keys(rows: &[CursorAccount]) -> Vec<Option<&str>> {
        rows.iter().map(|(key, _)| key.as_deref()).collect()
    }

    /// B6' (a): switch off, with everything a request would need in place (a
    /// sealed token, the key held, consent given) → no login read, no key
    /// use, no request. Control: the same fixture with the switch on uses the
    /// key and reaches the server.
    #[cfg(target_os = "macos")]
    #[test]
    fn switch_off_reads_nothing_uses_no_key_and_sends_nothing() {
        let _guard = sealed_lock();
        grant_and_hold_key();
        let tmp = tempfile::tempdir().unwrap();
        let db = login_db(&tmp.path().join("default"), &sealed(), USER_A);

        let (base, hits) = serve(None);
        let (off, counts) = seam(false, &base, vec![db.clone()]);
        assert!(run(off).is_empty());
        assert_eq!(counts.reads.load(Ordering::SeqCst), 0, "login DB read while off");
        assert_eq!(counts.keys.load(Ordering::SeqCst), 0, "key used while off");
        assert_eq!(hits.load(Ordering::SeqCst), 0, "request sent while off");

        let (base, hits) = serve(None);
        let (on, counts) = seam(true, &base, vec![db]);
        let rows = run(on);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].1.is_ok(), "{:?}", rows[0].1.as_ref().err());
        assert!(counts.reads.load(Ordering::SeqCst) > 0);
        assert!(counts.keys.load(Ordering::SeqCst) > 0, "control never used the key");
        assert!(hits.load(Ordering::SeqCst) > 0, "control sent nothing");
    }

    /// B5 (b): a held key with the consent revoked opens nothing (the key
    /// is still cached, so only the consent check stops it). Control: with
    /// consent the same key opens the token.
    #[cfg(target_os = "macos")]
    #[test]
    fn held_key_without_consent_opens_nothing() {
        let _guard = sealed_lock();
        let blob = match cursor_desktop::stored_token(&sealed()) {
            StoredToken::Sealed(blob) => blob,
            other => panic!("{other:?}"),
        };
        cursor_sync::hold_key_for_test(SAFE_STORAGE_PASSWORD.as_bytes());
        assert_eq!(
            cursor_sync::open_with_held_key(&blob),
            Err(HeldKeyError::NoKey)
        );
        assert!(cursor_sync::sealed_key_cached_for_test());

        crate::keychain_consent::set_from_json(r#"{"cursor":true}"#).unwrap();
        assert_eq!(cursor_sync::open_with_held_key(&blob).as_deref(), Ok(SEALED_JWT));
    }

    /// No key held (consent given): the sealed account gets its own NeedsKey
    /// row; nothing is sent for it.
    #[cfg(target_os = "macos")]
    #[test]
    fn no_held_key_is_needs_key_and_sends_nothing() {
        let _guard = sealed_lock();
        crate::keychain_consent::set_from_json(r#"{"cursor":true}"#).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = login_db(&tmp.path().join("default"), &sealed(), USER_A);
        let (base, hits) = serve(None);
        let (on, _) = seam(true, &base, vec![db]);
        let rows = run(on);
        assert_eq!(keys(&rows), [None]);
        assert!(matches!(&rows[0].1, Err(ProviderFetchFailure::Terminal { display }) if display == NEEDS_KEY_MESSAGE));
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    /// (c) A failed fetch keeps its account key, and one account failing (at
    /// the server, or at resolve time) does not change another's key.
    #[test]
    fn identity_is_stable_when_one_account_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let a = login_db(&tmp.path().join("a"), &live(USER_A), USER_A);
        let b = login_db(&tmp.path().join("b"), &live(USER_B), USER_B);

        let (base, _) = serve(None);
        let rows = run(seam(true, &base, vec![a.clone(), b.clone()]).0);
        assert_eq!(keys(&rows), [Some(USER_A), Some(USER_B)]);
        assert!(rows.iter().all(|(_, r)| r.is_ok()));

        let (base, _) = serve(Some(USER_B));
        let rows = run(seam(true, &base, vec![a.clone(), b]).0);
        assert_eq!(keys(&rows), [Some(USER_A), Some(USER_B)]);
        assert!(rows[0].1.is_ok());
        assert!(rows[1].1.is_err());

        // B's token expired: no row for B, and A keeps its key.
        let expired = login_db(&tmp.path().join("c"), &jwt(USER_B, 1.0), USER_B);
        let (base, _) = serve(None);
        let rows = run(seam(true, &base, vec![a, expired]).0);
        assert_eq!(keys(&rows), [Some(USER_A)]);
    }

    /// A session cursor.com redirects to its sign-in page (307, not followed)
    /// reads as an expired login, like 401. Control: another status the
    /// dashboard is not known to use for a refusal keeps its code.
    #[test]
    fn a_redirected_session_reads_as_an_expired_login() {
        let message = |status: &'static str| {
            let tmp = tempfile::tempdir().unwrap();
            let a = login_db(&tmp.path().join("a"), &live(USER_A), USER_A);
            let (base, _) = serve_with(move |_, _| (status, "{}".to_string()));
            let rows = run(seam(true, &base, vec![a]).0);
            match &rows[0].1 {
                Err(ProviderFetchFailure::Terminal { display }) => display.clone(),
                other => panic!("{status}: {other:?}"),
            }
        };
        assert_eq!(message("307 Temporary Redirect"), LOGIN_EXPIRED_MESSAGE);
        assert_eq!(message("401 Unauthorized"), LOGIN_EXPIRED_MESSAGE);
        assert_eq!(message("404 Not Found"), "Cursor usage API returned 404.");
    }

    /// Switched off after the first request of a two-account poll: nothing
    /// more is sent and the poll publishes no rows (not error rows). Control:
    /// left on, the same poll sends every request and returns both rows.
    #[test]
    fn switch_off_mid_poll_stops_the_remaining_requests() {
        let tmp = tempfile::tempdir().unwrap();
        let a = login_db(&tmp.path().join("a"), &live(USER_A), USER_A);
        let b = login_db(&tmp.path().join("b"), &live(USER_B), USER_B);

        let (base, hits) = serve(None);
        let rows = run(seam(true, &base, vec![a.clone(), b.clone()]).0);
        assert_eq!(keys(&rows), [Some(USER_A), Some(USER_B)]);
        // Monthly plan: plan-info, auth/me, usage-summary per account.
        assert_eq!(hits.load(Ordering::SeqCst), 6);

        let (base, hits) = serve(None);
        let (mut flips, _) = seam(true, &base, vec![a, b]);
        let seen = hits.clone();
        // On until the server has received the first request.
        flips.enabled = Arc::new(move || seen.load(Ordering::SeqCst) == 0);
        let rows = run(flips);
        assert!(rows.is_empty(), "{:?}", keys(&rows));
        assert_eq!(hits.load(Ordering::SeqCst), 1, "requests sent after switch-off");
    }

    /// A weekly plan whose usage-status endpoint fails (500) still gets its
    /// window when the period response has the percent and both dates.
    /// Control: the same failure with no percent in the period fails the
    /// account, so usage-status is still consulted as the fallback.
    #[test]
    fn usage_status_failure_does_not_hide_a_complete_period() {
        let weekly_server = |period: &'static str| {
            serve_with(move |_, path| {
                if path.starts_with(PLAN_INFO_PATH) {
                    ("200 OK", r#"{"planInfo":{"planName":"Pro","includedUsagePeriod":"INCLUDED_USAGE_PERIOD_WEEKLY"}}"#.to_string())
                } else if path.starts_with(PERIOD_USAGE_PATH) {
                    ("200 OK", period.to_string())
                } else if path.starts_with("/api/dashboard/v2/usage-status") {
                    ("500 Internal Server Error", "{}".to_string())
                } else {
                    ("404 Not Found", "{}".to_string())
                }
            })
        };
        let tmp = tempfile::tempdir().unwrap();
        let a = login_db(&tmp.path().join("a"), &live(USER_A), USER_A);

        let (base, complete_hits) = weekly_server(
            r#"{"billingCycleStart":"4099000000000","billingCycleEnd":"4099600000000","planUsage":{"totalPercentUsed":30.0}}"#,
        );
        let rows = run(seam(true, &base, vec![a.clone()]).0);
        let data = rows[0].1.as_ref().expect("complete period must not need usage-status");
        assert_eq!(data.windows[0].pace_window_key_for_test(), Some(WEEKLY_WINDOW_KEY));
        assert!((data.windows[0].remaining_for_test() - 70.0).abs() < 1e-9);

        let (base, incomplete_hits) = weekly_server(
            r#"{"billingCycleStart":"4099000000000","billingCycleEnd":"4099600000000","planUsage":{}}"#,
        );
        let rows = run(seam(true, &base, vec![a]).0);
        assert!(rows[0].1.is_err(), "control: missing percent needs usage-status");
        // The control makes exactly one more request than the complete case:
        // the usage-status fallback, which the complete case never sends.
        assert_eq!(
            incomplete_hits.load(Ordering::SeqCst),
            complete_hits.load(Ordering::SeqCst) + 1,
            "usage-status is requested only when the period lacks data"
        );
    }

    /// (c) A sealed account with no held key keeps its own row beside an
    /// account whose session opened.
    #[cfg(target_os = "macos")]
    #[test]
    fn needs_key_row_beside_a_working_account() {
        let _guard = sealed_lock();
        let tmp = tempfile::tempdir().unwrap();
        let a = login_db(&tmp.path().join("a"), &live(USER_C), USER_C);
        let sealed_db = login_db(&tmp.path().join("s"), &sealed(), USER_A);
        let (base, _) = serve(None);
        let rows = run(seam(true, &base, vec![a, sealed_db]).0);
        assert_eq!(keys(&rows), [Some(USER_C), Some(USER_A)]);
        assert!(rows[0].1.is_ok());
        assert!(matches!(&rows[1].1, Err(ProviderFetchFailure::Terminal { display }) if display == NEEDS_KEY_MESSAGE));
    }

    /// (d) The setter is fail-closed: anything but `{"enabled":bool}` turns
    /// the switch off with the fixed error.
    #[test]
    fn quota_setter_is_fail_closed() {
        let switch = AtomicBool::new(false);
        for (raw, ok, on) in [
            (Some(r#"{"enabled":true}"#), true, true),
            (Some(r#"{"enabled":false}"#), true, false),
            (None, false, false),
            (Some(""), false, false),
            (Some("not json"), false, false),
            (Some("{}"), false, false),
            (Some(r#"{"enabled":"true"}"#), false, false),
            (Some(r#"{"enabled":1}"#), false, false),
            (Some(r#"{"enabled":null}"#), false, false),
            (Some("[true]"), false, false),
            (Some("true"), false, false),
        ] {
            switch.store(true, Ordering::SeqCst);
            let result = apply_quota(&switch, raw);
            assert_eq!(result.is_ok(), ok, "{raw:?}");
            if !ok {
                assert_eq!(result.unwrap_err(), QUOTA_PAYLOAD_INVALID, "{raw:?}");
            }
            assert_eq!(switch.load(Ordering::SeqCst), on, "{raw:?}");
        }
    }

    /// The process starts with the switch off. No test turns it on (they use
    /// `apply_quota` on their own switch or a `Seam`), so this holds in any order.
    #[test]
    fn quota_switch_starts_off() {
        assert!(!quota_enabled());
    }

    #[test]
    fn display_email_rejects_blank_and_non_addresses() {
        assert_eq!(display_email(Some("  b@example.com ")).as_deref(), Some("b@example.com"));
        assert_eq!(display_email(Some("user_01ABC")), None);
        assert_eq!(display_email(Some("")), None);
        assert_eq!(display_email(None), None);
    }
}
