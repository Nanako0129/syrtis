//! Cursor subscription quota (plan / remaining / reset).
//!
//! Separate from Cursor usage sync and from Grok Bot's sand weekly meter.
//! Reads the same local Cursor logins as sync (`state.vscdb` + optional
//! sealed Safe Storage), then queries cursor.com dashboard endpoints.
//! Credentials are read-only and never logged or persisted by Syrtis.

use crate::agent_account_scope::{
    self, AccountScope, AccountScopeError, AuthoritativeIdKind, HistoryScope,
};
use crate::agent_quota_duration::DurationEvidence;
use crate::agent_usage::{
    provider_http_client_builder, read_response_body, AgentIdentity, ProviderCacheBinding,
    ProviderFetchFailure, ResponseReadFailure, TransportErrorFacts, TransportPhase, UsageWindow,
};
use crate::cursor_desktop::{self, CursorLogin, StoredToken};
use crate::cursor_sync;
use crate::keychain_consent;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) const WEEKLY_WINDOW_KEY: &str = "weekly.v1";
pub(crate) const CYCLE_WINDOW_KEY: &str = "cycle.v1";

const PLAN_INFO_URL: &str = "https://cursor.com/api/dashboard/get-plan-info";
const PERIOD_USAGE_URL: &str = "https://cursor.com/api/dashboard/get-current-period-usage";
const USAGE_STATUS_URL: &str = "https://cursor.com/api/dashboard/v2/usage-status?scope=user";
const USAGE_SUMMARY_URL: &str = "https://cursor.com/api/usage-summary";
const AUTH_ME_URL: &str = "https://cursor.com/api/auth/me";
const ORIGIN: &str = "https://cursor.com";

/// Display string the outcome adapter maps to `source: "keychain-consent"`.
pub(crate) const KEYCHAIN_CONSENT_MESSAGE: &str = "Cursor Keychain consent required.";

/// Display string mapped to `source: "keychain-denied"` after an OS Deny.
pub(crate) const KEYCHAIN_DENIED_MESSAGE: &str =
    "Cannot access the Cursor login in Keychain. Allow access to Cursor Safe Storage, then refresh.";

#[derive(Debug)]
pub(crate) struct CursorAccountData {
    pub identity: Option<AgentIdentity>,
    pub account_key: Option<String>,
    pub account_scope: Result<AccountScope, AccountScopeError>,
    pub history_scope: Result<HistoryScope, AccountScopeError>,
    pub cache_binding: Option<ProviderCacheBinding>,
    pub windows: Vec<UsageWindow>,
}

struct Session {
    user_id: String,
    access_token: String,
    db_path: PathBuf,
}

/// One signed-in Cursor account ready to query, or a consent gate for a sealed
/// login that cannot be opened yet.
enum ResolvedLogin {
    Session(Session),
    NeedsConsent,
    Denied,
}

/// Discover default + sync-registered profile databases, resolve tokens
/// (consent-gated for sealed), dedupe by JWT user id, and fetch each account.
pub(crate) async fn fetch_all() -> Vec<Result<CursorAccountData, ProviderFetchFailure>> {
    let resolved = match tokio::task::spawn_blocking(resolve_logins).await {
        Ok(v) => v,
        Err(_) => {
            return vec![Err(ProviderFetchFailure::terminal(
                "Could not read the Cursor login.",
            ))]
        }
    };

    let mut sessions = Vec::new();
    let mut needs_consent = false;
    let mut denied = false;
    for item in resolved {
        match item {
            ResolvedLogin::Session(session) => sessions.push(session),
            ResolvedLogin::NeedsConsent => needs_consent = true,
            ResolvedLogin::Denied => denied = true,
        }
    }

    if sessions.is_empty() {
        if denied {
            return vec![Err(ProviderFetchFailure::terminal(
                KEYCHAIN_DENIED_MESSAGE,
            ))];
        }
        if needs_consent {
            return vec![Err(ProviderFetchFailure::terminal(
                KEYCHAIN_CONSENT_MESSAGE,
            ))];
        }
        return Vec::new();
    }

    // When several Cursor accounts are signed in, every card needs a stable
    // account_key so the rows stay distinct; the UI shows identity.email.
    let multi = sessions.len() > 1;
    let mut out = Vec::with_capacity(sessions.len());
    for session in sessions {
        let account_key = multi.then(|| session.user_id.clone());
        out.push(fetch_account(session, account_key).await);
    }
    out
}

fn resolve_logins() -> Vec<ResolvedLogin> {
    let mut out = Vec::new();
    let mut seen_users = HashSet::new();
    let mut key_cache: Option<cursor_desktop::Key> = None;

    for (_id, db) in login_dbs() {
        match open_login(&db, &mut key_cache) {
            Ok(Some(session)) => {
                if seen_users.insert(session.user_id.clone()) {
                    out.push(ResolvedLogin::Session(session));
                }
            }
            Ok(None) => {}
            Err(LoginOpen::NeedsConsent) => out.push(ResolvedLogin::NeedsConsent),
            Err(LoginOpen::Denied) => out.push(ResolvedLogin::Denied),
            Err(LoginOpen::Other) => {}
        }
    }
    out
}

fn login_dbs() -> Vec<(String, PathBuf)> {
    let mut out = vec![("default".into(), cursor_desktop::state_db_path())];
    let config = cursor_sync::config();
    if config.enabled {
        for profile in &config.profiles {
            out.push((
                profile.id.clone(),
                profile.root.join("User/globalStorage/state.vscdb"),
            ));
        }
    }
    out
}

enum LoginOpen {
    NeedsConsent,
    Denied,
    Other,
}

fn open_login(
    db: &Path,
    key_cache: &mut Option<cursor_desktop::Key>,
) -> Result<Option<Session>, LoginOpen> {
    let login = match cursor_desktop::read_login_resolved(db) {
        Ok(Some(login)) => login,
        Ok(None) => return Ok(None),
        Err(_) => return Err(LoginOpen::Other),
    };
    let plaintext = match resolve_token(&login, key_cache) {
        Ok(token) => token,
        Err(LoginOpen::NeedsConsent) => return Err(LoginOpen::NeedsConsent),
        Err(LoginOpen::Denied) => return Err(LoginOpen::Denied),
        Err(LoginOpen::Other) => return Err(LoginOpen::Other),
    };
    let (user_id, exp) = match jwt_user_exp(&plaintext) {
        Some(v) => v,
        None => return Err(LoginOpen::Other),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    if exp <= now + 60.0 {
        return Err(LoginOpen::Other);
    }
    // Soft check: refuse when a stored glass/profile id disagrees (S-1).
    for stored in [&login.glass_user_id, &login.profile_user_id]
        .into_iter()
        .flatten()
    {
        if stored != &user_id {
            return Err(LoginOpen::Other);
        }
    }
    Ok(Some(Session {
        user_id,
        access_token: plaintext,
        db_path: db.to_path_buf(),
    }))
}

fn resolve_token(
    login: &CursorLogin,
    key_cache: &mut Option<cursor_desktop::Key>,
) -> Result<String, LoginOpen> {
    match cursor_desktop::stored_token(&login.access_token) {
        StoredToken::Plain => Ok(login.access_token.clone()),
        StoredToken::Sealed(blob) => {
            if !keychain_consent::allowed("cursor") {
                return Err(LoginOpen::NeedsConsent);
            }
            #[cfg(target_os = "macos")]
            {
                if key_cache.is_none() {
                    use crate::macos_safe_storage::{cursor_keychain_fetch, read_cursor_key};
                    let key = read_cursor_key(&cursor_keychain_fetch).map_err(|e| {
                        use crate::macos_safe_storage::KeychainError;
                        match e {
                            KeychainError::Denied => LoginOpen::Denied,
                            KeychainError::NotFound | KeychainError::Other => LoginOpen::Other,
                        }
                    })?;
                    *key_cache = Some(key);
                }
                let key = key_cache.as_ref().ok_or(LoginOpen::Other)?;
                cursor_desktop::unseal(&blob, key).map_err(|_| LoginOpen::Other)
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = blob;
                Err(LoginOpen::Other)
            }
        }
        StoredToken::Refused(_) => Err(LoginOpen::Other),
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

async fn fetch_account(
    session: Session,
    account_key: Option<String>,
) -> Result<CursorAccountData, ProviderFetchFailure> {
    let scope = resolve_scope(&session)?;
    let binding = Some(ProviderCacheBinding::primary(scope.clone()));
    let history = agent_account_scope::resolve_history_scope(
        "cursor",
        Some((AuthoritativeIdKind::OpaqueId, &session.user_id)),
    );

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

    let plan_body = dashboard_post(&client, PLAN_INFO_URL, &cookie, binding.clone()).await?;
    let plan = parse_plan_info(&plan_body).map_err(ProviderFetchFailure::terminal)?;

    // Best-effort: email is display-only. Prefer auth/me; fall back to the
    // access-token JWT so multi-account cards still show a login address when
    // the profile endpoint blips. A failure must not hide the quota.
    let email = match dashboard_get(&client, AUTH_ME_URL, &cookie, binding.clone()).await {
        Ok(body) => parse_auth_me_email(&body),
        Err(_) => None,
    }
    .or_else(|| jwt_email(&session.access_token));

    let now = Utc::now();
    let mapped = if plan.weekly || plan.merged {
        let period = dashboard_post(&client, PERIOD_USAGE_URL, &cookie, binding.clone()).await?;
        let status = dashboard_get(&client, USAGE_STATUS_URL, &cookie, binding.clone()).await?;
        map_weekly(&plan, &period, &status, now).map_err(ProviderFetchFailure::terminal)?
    } else {
        let summary = dashboard_get(&client, USAGE_SUMMARY_URL, &cookie, binding.clone()).await?;
        map_cycle(&plan, &summary, now).map_err(ProviderFetchFailure::terminal)?
    };

    Ok(CursorAccountData {
        identity: Some(AgentIdentity {
            email,
            plan: Some(mapped.plan_name),
        }),
        account_key,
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
        ResponseReadFailure::Terminal(401 | 403) => ProviderFetchFailure::terminal(
            "Cursor login expired. Open Cursor and sign in again, then refresh.",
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
    // Over-budget (Plus probe: 1042/1040) clamps for display via from_used_percent.
    if !used.is_finite() || used < 0.0 {
        return Err("Cursor returned an invalid weekly usage percentage.".to_string());
    }

    let reset = period_reset(&period)
        .or(timestamp_value(
            weekly.and_then(|w| w.get("resetsAt")),
        ))
        .or(plan.included_resets_at)
        .ok_or_else(|| "Cursor omitted the weekly reset time.".to_string())?;
    if reset <= now {
        return Err(
            "Cursor reported a quota reset that has already passed. Open Cursor, then refresh."
                .to_string(),
        );
    }

    let start = period_start(&period)
        .or(timestamp_value(
            weekly.and_then(|w| w.get("periodStart")),
        ))
        .filter(|start| *start < reset);
    let duration = start
        .map(|start| DurationEvidence::provider(reset.timestamp(), (reset - start).num_seconds()));

    let window = UsageWindow::from_used_percent("Weekly".to_string(), used, Some(reset), now, None)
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

    let reset = timestamp_rfc3339(summary.get("billingCycleEnd"))
        .or(plan.billing_cycle_end)
        .ok_or_else(|| "Cursor omitted the billing cycle end.".to_string())?;
    if reset <= now {
        return Err(
            "Cursor reported a billing cycle that has already ended. Open Cursor, then refresh."
                .to_string(),
        );
    }

    let start = timestamp_rfc3339(summary.get("billingCycleStart")).filter(|start| *start < reset);
    let duration = start
        .map(|start| DurationEvidence::provider(reset.timestamp(), (reset - start).num_seconds()));

    let window =
        UsageWindow::from_used_percent("Billing cycle".to_string(), used, Some(reset), now, None)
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
        // Summary-shaped zeros must not be consulted by map_weekly.
        let status = r#"{
            "availability": "available",
            "weeklyIncludedUsage": {
                "usedCents": 2353,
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

    #[test]
    fn display_email_rejects_blank_and_non_addresses() {
        assert_eq!(display_email(Some("  b@example.com ")).as_deref(), Some("b@example.com"));
        assert_eq!(display_email(Some("user_01ABC")), None);
        assert_eq!(display_email(Some("")), None);
        assert_eq!(display_email(None), None);
    }
}
