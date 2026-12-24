//! Factory (Droid) subscription quota from `/api/billing/limits`, and the
//! Factory API key it is read with. Ported from macOS `agent_factory.rs` and
//! `FactoryAPIKey.swift`.
//!
//! Factory's documented Analytics API (`/api/v1/analytics/cost/me/query`) is
//! Enterprise-only and reports consumption without an allowance, so it cannot
//! draw a quota card. `/api/billing/limits` is not in Factory's public
//! documentation; Factory's published Windows CLI package (1.40.0) names the
//! same path. It accepts a Factory API key and reports, per tier (`standard`,
//! `core`), a five-hour, weekly and monthly window as a used-percent with a
//! `windowEnd`. Each present window maps to one `UsageWindow`.
//!
//! The key is not taken from Droid's own sign-in, on either platform. Droid
//! keeps that sign-in encrypted, its storage is undocumented, and nothing here
//! looks for it: no file under the user's `.factory` folder, no `Factory CLI`
//! credential and no `FACTORY_API_KEY` is read. Instead the user pastes a
//! Factory API key into Settings → Accounts → Factory, which stores it as one
//! Syrtis-owned generic credential, [`CREDENTIAL_TARGET`], in Windows
//! Credential Manager (macOS: the login Keychain). With no such credential the
//! provider is absent and no card is published.
//!
//! Every Credential Manager call here names that one target. The Win32 calls
//! are `agent_antigravity`'s (`system_credential`), which zero the blob they
//! are handed. Errors are fixed texts or codes: no key, Win32 error or
//! response body.
//!
//! Window rules follow `agent_opencode_go.rs` and `provider-quota-pace.md`: an
//! out-of-range or non-finite percent and an already-expired `windowEnd` drop
//! only that window; a tier or window that fails to decode never poisons its
//! siblings; a response with no usable window is terminal. The five-hour and
//! weekly windows carry a contract duration; the monthly window follows the
//! billing cycle, whose length varies, so pace learns it.

use crate::agent_account_scope::{AccountScope, AccountScopeError};
use crate::agent_antigravity::{
    CredCall, CredOutcome, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
};
use crate::agent_kiro::ResolveCredential;
use crate::agent_quota_duration::DurationEvidence;
use crate::agent_usage::{
    parse_datetime, provider_http_client_builder, read_response_body,
    request_after_verified_binding, AgentIdentity, ProviderCacheBinding, ProviderFetchFailure,
    ResponseReadFailure, TransportErrorFacts, TransportPhase, UsageWindow,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer};
use serde_json::{value::RawValue, Value};
use std::ffi::{c_char, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub(crate) const LIMITS_URL: &str = "https://api.factory.ai/api/billing/limits";

/// The credential Settings writes and the card reads: the macOS Keychain
/// service name, and the name the Settings text quotes (Credential Manager
/// lists a generic credential by its target).
pub(crate) const CREDENTIAL_TARGET: &str = "com.nyanako.tokenbar.factory-api-key";

/// The bound of the macOS Keychain read. `CredReadW` opens no prompt and
/// normally takes milliseconds, but the combined quota poll waits for every
/// provider, so a stalled Credential Manager must not hold it.
const CREDENTIAL_READ_TIMEOUT: Duration = Duration::from_secs(25);
/// The macOS bound for a Settings action (`FactoryAPIKey.securityTimeout`).
const SETTINGS_CALL_TIMEOUT: Duration = Duration::from_secs(10);

const KEY_UNREADABLE: &str = "Factory API key could not be read from Windows Credential Manager.";

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

// ── the stored key ──

pub(crate) struct FactoryCredential {
    request_token: String,
}

#[cfg(test)]
impl FactoryCredential {
    pub(crate) fn for_test(key: &str) -> Self {
        Self {
            request_token: key.to_string(),
        }
    }
}

pub(crate) enum FactoryCredentialLoad {
    Absent,
    Terminal(String),
    Present(FactoryCredential),
}

fn read_call() -> CredCall {
    CredCall::Read {
        target: CREDENTIAL_TARGET.to_string(),
        cred_type: CRED_TYPE_GENERIC,
    }
}

/// `None` unless the key is well formed, so nothing else can be stored.
fn write_call(key: &str) -> Option<CredCall> {
    let key = key.trim();
    is_well_formed(key).then(|| CredCall::Write {
        target: CREDENTIAL_TARGET.to_string(),
        cred_type: CRED_TYPE_GENERIC,
        // This PC only: never the persistence that roams with a domain profile.
        persist: CRED_PERSIST_LOCAL_MACHINE,
        blob: key.as_bytes().to_vec(),
    })
}

fn delete_call() -> CredCall {
    CredCall::Delete {
        target: CREDENTIAL_TARGET.to_string(),
        cred_type: CRED_TYPE_GENERIC,
    }
}

/// The characters a Factory API key uses, as macOS checks them
/// (`^[A-Za-z0-9_-]{20,256}$`).
fn is_well_formed(key: &str) -> bool {
    (20..=256).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// This app ships on Windows only; elsewhere (the macOS-side test loop) there
/// is no stored key and nothing can be stored.
#[cfg(not(windows))]
fn system_vault(call: CredCall) -> CredOutcome {
    match call {
        CredCall::Read { .. } => CredOutcome::NotFound,
        CredCall::Write { .. } | CredCall::Delete { .. } => CredOutcome::Failed,
    }
}

#[cfg(windows)]
use crate::agent_antigravity::system_credential as system_vault;

/// Read the API key. A missing credential is `Absent` (the user has not set
/// Factory up); any other failure is terminal so the card says why instead of
/// silently vanishing.
pub(crate) async fn factory_credential() -> FactoryCredentialLoad {
    credential_from_vault(system_vault, CREDENTIAL_READ_TIMEOUT).await
}

/// Off the async threads and bounded; split from [`factory_credential`] so
/// tests drive it with a stand-in instead of the real Credential Manager. A
/// read that does not finish in time is terminal (the call itself cannot be
/// cancelled; its answer is dropped, which zeroes it).
async fn credential_from_vault(
    vault: impl FnOnce(CredCall) -> CredOutcome + Send + 'static,
    limit: Duration,
) -> FactoryCredentialLoad {
    let unreadable = || FactoryCredentialLoad::Terminal(KEY_UNREADABLE.to_string());
    let read = tokio::task::spawn_blocking(move || vault(read_call()));
    let blob = match tokio::time::timeout(limit, read).await {
        Ok(Ok(CredOutcome::Ok(blob))) => blob,
        Ok(Ok(CredOutcome::NotFound)) => return FactoryCredentialLoad::Absent,
        Ok(Ok(CredOutcome::Failed)) | Ok(Err(_)) | Err(_) => return unreadable(),
    };
    let Ok(key) = std::str::from_utf8(&blob) else {
        return unreadable();
    };
    let key = key.trim();
    if key.is_empty() {
        return FactoryCredentialLoad::Absent;
    }
    // Settings stores nothing else, so another value was put there by some
    // other program (Credential Manager's own editor writes UTF-16): not sent.
    if !is_well_formed(key) {
        return unreadable();
    }
    FactoryCredentialLoad::Present(FactoryCredential {
        request_token: key.to_string(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyStatus {
    Absent,
    Present,
    /// Credential Manager failed for a reason other than a missing item.
    Unreadable,
}

impl KeyStatus {
    fn code(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Present => "present",
            Self::Unreadable => "unreadable",
        }
    }
}

/// Existence only: the blob is zeroed when the outcome is dropped here.
fn key_status(vault: &dyn Fn(CredCall) -> CredOutcome) -> KeyStatus {
    match vault(read_call()) {
        CredOutcome::Ok(_) => KeyStatus::Present,
        CredOutcome::NotFound => KeyStatus::Absent,
        CredOutcome::Failed => KeyStatus::Unreadable,
    }
}

/// Saves `key` (replacing any stored one). Success needs both the write to
/// have worked and the credential to be there afterwards.
fn store_key(vault: &dyn Fn(CredCall) -> CredOutcome, key: &str) -> Result<(), &'static str> {
    let call = write_call(key).ok_or("invalid_key")?;
    let written = matches!(vault(call), CredOutcome::Ok(_));
    if written && key_status(vault) == KeyStatus::Present {
        Ok(())
    } else {
        Err("credential_write_failed")
    }
}

/// Deletes the stored key and reports whether it is gone afterwards.
fn remove_key(vault: &dyn Fn(CredCall) -> CredOutcome) -> Result<(), &'static str> {
    let _ = vault(delete_call());
    if key_status(vault) == KeyStatus::Absent {
        Ok(())
    } else {
        Err("credential_delete_failed")
    }
}

/// Run a Settings action off the caller's thread and stop waiting after
/// `limit`. An action that has not started by then never runs. One that has
/// cannot be cancelled: it may still take effect, and the next status check
/// shows it.
fn bounded<T: Send + 'static>(
    limit: Duration,
    action: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    bounded_on(&crate::RUNTIME, limit, action)
}

/// One change of the stored key at a time. A save or removal that was given up
/// on may still be running, and would take effect on top of a later one, so
/// the later one is refused until the first has ended.
static CHANGING: AtomicBool = AtomicBool::new(false);

struct Changing(&'static AtomicBool);

impl Drop for Changing {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// [`bounded_on`] for an action that changes the stored key; `None` also when
/// another change has not ended.
fn change_on<T: Send + 'static>(
    runtime: &tokio::runtime::Runtime,
    changing: &'static AtomicBool,
    limit: Duration,
    action: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if changing.swap(true, Ordering::SeqCst) {
        return None;
    }
    // Moves into the action: released when it has run, or when it is dropped
    // without running.
    let held = Changing(changing);
    bounded_on(runtime, limit, move || {
        let _held = held;
        action()
    })
}

fn bounded_on<T: Send + 'static>(
    runtime: &tokio::runtime::Runtime,
    limit: Duration,
    action: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    // Whichever side sets it first decides: the action runs, or never will.
    let claimed = Arc::new(AtomicBool::new(false));
    let claim = claimed.clone();
    runtime.block_on(async move {
        let task = tokio::task::spawn_blocking(move || {
            (!claim.swap(true, Ordering::SeqCst)).then(action)
        });
        match tokio::time::timeout(limit, task).await {
            Ok(done) => done.ok().flatten(),
            Err(_) => {
                claimed.swap(true, Ordering::SeqCst);
                None
            }
        }
    })
}

/// Whether the Factory API key is stored on this PC. Success data is
/// `{"status":"present"|"absent"|"unreadable"}`; the key never crosses.
/// Blocking (at most 10 s): call off the UI thread.
#[no_mangle]
pub extern "C" fn tb_factory_key_status() -> *mut c_char {
    crate::guarded("tb_factory_key_status", || {
        let status = bounded(SETTINGS_CALL_TIMEOUT, || key_status(&system_vault))
            .unwrap_or(KeyStatus::Unreadable);
        crate::envelope(Ok(serde_json::json!({ "status": status.code() })))
    })
}

/// Store the Factory API key the Droid quota card uses, replacing any stored
/// one, as the generic credential `com.nyanako.tokenbar.factory-api-key`
/// (persist local machine). Surrounding whitespace is dropped; the rest must be
/// 20 to 256 of `[A-Za-z0-9_-]`, otherwise `invalid_key` and Credential Manager
/// is not called. Success data is `{"stored":true}`; the other error is
/// `credential_write_failed`, which after 10 s also covers a write that had
/// started and may still finish; one that had not started never runs, and
/// until the started one has ended the next save or removal gets the same
/// kind of error. The key is never echoed. Blocking (at most 10 s): call off the UI thread.
///
/// # Safety
/// `key` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_factory_key_store(key: *const c_char) -> *mut c_char {
    crate::guarded("tb_factory_key_store", || {
        let key = (!key.is_null())
            .then(|| unsafe { CStr::from_ptr(key) }.to_str().ok())
            .flatten();
        let result = match key {
            // Refused here as well, so a bad key never leaves this thread.
            Some(key) if is_well_formed(key.trim()) => {
                let key = key.to_string();
                change_on(
                    &crate::RUNTIME,
                    &CHANGING,
                    SETTINGS_CALL_TIMEOUT,
                    move || store_key(&system_vault, &key),
                )
                .unwrap_or(Err("credential_write_failed"))
            }
            _ => Err("invalid_key"),
        };
        crate::envelope(
            result
                .map(|()| serde_json::json!({ "stored": true }))
                .map_err(str::to_string),
        )
    })
}

/// Delete the stored Factory API key. A key that is already gone counts as
/// removed; nothing is revoked at Factory. Success data is `{"removed":true}`,
/// the error `credential_delete_failed`. Blocking (at most 10 s): call off the
/// UI thread.
#[no_mangle]
pub extern "C" fn tb_factory_key_remove() -> *mut c_char {
    crate::guarded("tb_factory_key_remove", || {
        crate::envelope(
            change_on(&crate::RUNTIME, &CHANGING, SETTINGS_CALL_TIMEOUT, || {
                remove_key(&system_vault)
            })
            .unwrap_or(Err("credential_delete_failed"))
                .map(|()| serde_json::json!({ "removed": true }))
                .map_err(str::to_string),
        )
    })
}

// ── the billing response ──

pub(crate) struct FactoryData {
    pub identity: Option<AgentIdentity>,
    pub account_scope: Result<AccountScope, AccountScopeError>,
    pub cache_binding: ProviderCacheBinding,
    pub windows: Vec<UsageWindow>,
}

#[derive(Debug, Deserialize)]
struct LimitsResponse {
    // A non-bool value is read as absent so it cannot fail the whole decode
    // when the tiers are usable.
    #[serde(
        default,
        rename = "hasActiveSubscription",
        deserialize_with = "deserialize_optional_bool"
    )]
    has_active_subscription: Option<bool>,
    #[serde(default)]
    limits: Option<Tiers>,
}

/// Each tier is kept raw so a malformed tier drops alone.
#[derive(Debug, Default, Deserialize)]
struct Tiers {
    #[serde(default)]
    standard: Option<Box<RawValue>>,
    #[serde(default)]
    core: Option<Box<RawValue>>,
}

/// Each window is kept raw so a malformed window drops alone.
#[derive(Debug, Default, Deserialize)]
struct TierWindows {
    #[serde(default, rename = "fiveHour")]
    five_hour: Option<Box<RawValue>>,
    #[serde(default)]
    weekly: Option<Box<RawValue>>,
    #[serde(default)]
    monthly: Option<Box<RawValue>>,
}

#[derive(Debug, Deserialize)]
struct Window {
    #[serde(default, rename = "usedPercent")]
    used_percent: Option<f64>,
    // Absent or `null` for a window with no activity yet (kept, no reset).
    // Kept raw so a present value that is not a datetime string can drop the
    // window instead of passing as an idle one; see `map_window`.
    #[serde(default, rename = "windowEnd")]
    window_end: Option<Value>,
}

fn deserialize_optional_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Option::<Value>::deserialize(deserializer)? {
        Some(Value::Bool(value)) => Some(value),
        _ => None,
    })
}

/// Reads the clock after the response arrives (see `agent_opencode_go::fetch`):
/// the expired-window test compares against the present.
///
/// Windows: `limits_url` and `resolve_credential` come from the caller
/// (`agent_usage::droid::DroidDeps`), whose only non-test value is
/// [`LIMITS_URL`] and `agent_account_scope::resolve_credential`. Redirects are
/// not followed, so that URL is the only place contacted; a redirect answer is
/// terminal like any other non-2xx status.
pub(crate) async fn fetch(
    credential: FactoryCredential,
    limits_url: &str,
    resolve_credential: &ResolveCredential,
) -> Result<FactoryData, ProviderFetchFailure> {
    let verified = resolve_credential(
        "factory",
        "syrtis-credential-manager",
        CREDENTIAL_TARGET,
        credential.request_token.as_bytes(),
    )
    .map(|account_scope| {
        let cache_binding = ProviderCacheBinding::primary(account_scope.clone());
        (account_scope, cache_binding)
    })
    .map_err(|_| ProviderFetchFailure::terminal("Factory account identity could not be verified."));
    let (account_scope, cache_binding, response) =
        request_after_verified_binding(verified, |(account_scope, cache_binding)| async move {
            let client = provider_http_client_builder()
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| {
                    ProviderFetchFailure::terminal("Factory usage client could not be created.")
                })?;
            let response = client
                .get(limits_url)
                .header(
                    reqwest::header::AUTHORIZATION,
                    format!("Bearer {}", credential.request_token),
                )
                .header(reqwest::header::ACCEPT, "application/json")
                .send()
                .await
                .map_err(|error| {
                    ProviderFetchFailure::from_send_error(
                        "Factory usage request failed. Retrying automatically.",
                        Some(cache_binding.clone()),
                        &error,
                    )
                })?;
            Ok((account_scope, cache_binding, response))
        })
        .await?;
    let status = response.status().as_u16();
    let body = read_response_body(status, false, || async {
        response.text().await.map_err(|error| {
            TransportErrorFacts::from_reqwest(&error, TransportPhase::ResponseBody)
        })
    })
    .await
    .map_err(|failure| match failure {
        ResponseReadFailure::Transient(diagnostic) => ProviderFetchFailure::transient(
            "Factory usage request failed. Retrying automatically.",
            Some(cache_binding.clone()),
            diagnostic,
        ),
        ResponseReadFailure::Terminal(401 | 403) => {
            ProviderFetchFailure::terminal("Factory API key is invalid or lacks access.")
        }
        ResponseReadFailure::Terminal(status) => ProviderFetchFailure::terminal(format!(
            "Factory billing API rejected the request (status {status})."
        )),
    })?;
    let windows = decode_limits_response(&body, Utc::now())?;
    Ok(FactoryData {
        identity: None,
        account_scope: Ok(account_scope),
        cache_binding,
        windows,
    })
}

pub(crate) fn decode_limits_response(
    body: &str,
    now: DateTime<Utc>,
) -> Result<Vec<UsageWindow>, ProviderFetchFailure> {
    let response: LimitsResponse = serde_json::from_str(body).map_err(|_| {
        ProviderFetchFailure::terminal("Factory billing response could not be decoded.")
    })?;
    let windows = response
        .limits
        .as_ref()
        .map(|tiers| map_tiers(tiers, now))
        .unwrap_or_default();
    if windows.is_empty() {
        if response.has_active_subscription == Some(false) {
            return Err(ProviderFetchFailure::terminal(
                "This Factory account has no active subscription.",
            ));
        }
        // A 200 with no usable window is more likely a malformed payload than
        // real zero usage; do not present a healthy 0% card for it.
        return Err(ProviderFetchFailure::terminal(
            "Factory billing API returned no usable quota windows.",
        ));
    }
    Ok(windows)
}

/// Standard before Core, and within a tier the shortest window first.
fn map_tiers(tiers: &Tiers, now: DateTime<Utc>) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    for (raw, tier_label, tier_key) in [
        (&tiers.standard, "Standard", "standard"),
        (&tiers.core, "Core", "core"),
    ] {
        let Some(tier) = raw.as_deref().and_then(decode_object::<TierWindows>) else {
            continue;
        };
        for (raw, label, key, contract_seconds) in [
            (&tier.five_hour, "5h", "five_hour", Some(5 * HOUR)),
            (&tier.weekly, "Weekly", "weekly", Some(7 * DAY)),
            (&tier.monthly, "Monthly", "monthly", None),
        ] {
            let card_id = format!("{tier_key}.{key}.v1");
            let label = format!("{tier_label} {label}");
            if let Some(window) = map_window(raw.as_deref(), label, card_id, contract_seconds, now)
            {
                windows.push(window);
            }
        }
    }
    windows
}

/// Only a JSON object is one of this payload's structs: a derived struct also
/// decodes from an array, taking its fields by position.
fn decode_object<T: serde::de::DeserializeOwned>(raw: &RawValue) -> Option<T> {
    if !raw.get().trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str(raw.get()).ok()
}

fn map_window(
    raw: Option<&RawValue>,
    label: String,
    card_id: String,
    contract_seconds: Option<i64>,
    now: DateTime<Utc>,
) -> Option<UsageWindow> {
    let window: Window = decode_object(raw?)?;
    let percent = window.used_percent?;
    // Absent or `null` is an idle window: kept, no reset. Anything else must be
    // a parseable datetime, or the window is invalid evidence and drops.
    let resets_at = match window.window_end {
        None | Some(Value::Null) => None,
        Some(Value::String(end)) => Some(parse_datetime(&end)?),
        Some(_) => return None,
    };
    // An expired window end is invalid evidence (provider-quota-pace.md):
    // drop it rather than emit a card dated to a cycle that already ended.
    if resets_at.is_some_and(|reset| reset <= now) {
        return None;
    }
    UsageWindow::try_from_provider_used_percent(label, percent, resets_at, now).map(|window| {
        window.with_identity(
            card_id.clone(),
            Some(card_id),
            None,
            contract_seconds.map(DurationEvidence::contract),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        // 2026-11-13T05:00:00Z, shortly before the windows in `LIVE_SHAPE` end.
        Utc.timestamp_opt(1_794_546_000, 0).single().unwrap()
    }

    /// The response shape the live endpoint returned on 2026-11-13, with every
    /// value replaced by an illustrative one.
    const LIVE_SHAPE: &str = r#"{
        "usesTokenRateLimitsBilling": true,
        "hasActiveSubscription": true,
        "limits": {
            "standard": {
                "fiveHour": {"usedPercent": 30, "windowEnd": "2026-11-13T08:00:00.000Z", "secondsRemaining": 10800},
                "weekly":   {"usedPercent": 15, "windowEnd": "2026-11-17T00:00:00.000Z", "secondsRemaining": 327600},
                "monthly":  {"usedPercent": 20, "windowEnd": "2026-12-01T00:00:00.000Z", "secondsRemaining": 1537200}
            },
            "core": {
                "fiveHour": {"usedPercent": 0, "windowEnd": null, "secondsRemaining": null},
                "weekly":   {"usedPercent": 45, "windowEnd": "2026-11-15T00:00:00.000Z", "secondsRemaining": 154800},
                "monthly":  {"usedPercent": 60, "windowEnd": "2026-11-25T00:00:00.000Z", "secondsRemaining": 1018800}
            }
        },
        "overagePreference": "fixture",
        "canManageOverage": true,
        "extraUsageBalanceCents": 0,
        "extraUsageAllowed": true
    }"#;

    #[test]
    fn maps_both_tiers_standard_first_and_shortest_window_first() {
        let windows = decode_limits_response(LIVE_SHAPE, now()).unwrap();
        let labels: Vec<_> = windows.iter().map(|w| w.label_for_test()).collect();
        assert_eq!(
            labels,
            [
                "Standard 5h",
                "Standard Weekly",
                "Standard Monthly",
                "Core 5h",
                "Core Weekly",
                "Core Monthly"
            ]
        );
        let keys: Vec<_> = windows
            .iter()
            .map(|w| w.pace_window_key_for_test())
            .collect();
        assert_eq!(
            keys,
            [
                Some("standard.five_hour.v1"),
                Some("standard.weekly.v1"),
                Some("standard.monthly.v1"),
                Some("core.five_hour.v1"),
                Some("core.weekly.v1"),
                Some("core.monthly.v1"),
            ]
        );
        // Used 30 -> remaining 70.
        assert!((windows[0].remaining_for_test() - 70.0).abs() < 0.01);
        assert_eq!(
            windows[0].resets_at_for_test(),
            Some("2026-11-13T08:00:00.000Z")
        );
    }

    #[test]
    fn five_hour_and_weekly_carry_contract_durations_monthly_learns() {
        let windows = decode_limits_response(LIVE_SHAPE, now()).unwrap();
        assert_eq!(windows[0].window_minutes_for_test(), Some(5 * 60));
        assert_eq!(windows[1].window_minutes_for_test(), Some(7 * 24 * 60));
        assert_eq!(windows[2].window_minutes_for_test(), None);
    }

    #[test]
    fn an_idle_window_with_a_null_end_is_kept_without_a_reset() {
        let windows = decode_limits_response(LIVE_SHAPE, now()).unwrap();
        let core_five_hour = &windows[3];
        assert_eq!(core_five_hour.label_for_test(), "Core 5h");
        assert_eq!(core_five_hour.resets_at_for_test(), None);
        assert!((core_five_hour.remaining_for_test() - 100.0).abs() < 0.01);
    }

    #[test]
    fn invalid_or_expired_windows_drop_without_poisoning_siblings() {
        let body = r#"{
            "hasActiveSubscription": true,
            "limits": {
                "standard": {
                    "fiveHour": {"usedPercent": 140, "windowEnd": "2026-11-13T07:00:00Z"},
                    "weekly":   {"usedPercent": "oops", "windowEnd": "2026-11-16T00:00:00Z"},
                    "monthly":  {"usedPercent": 30, "windowEnd": "2026-11-01T00:00:00Z"}
                },
                "core": {
                    "fiveHour": {"usedPercent": 10, "windowEnd": null},
                    "weekly":   {"usedPercent": 40, "windowEnd": {"unexpected": true}},
                    "monthly":  {"usedPercent": 1e400}
                }
            }
        }"#;
        let windows = decode_limits_response(body, now()).unwrap();
        let labels: Vec<_> = windows.iter().map(|w| w.label_for_test()).collect();
        assert_eq!(
            labels,
            ["Core 5h"],
            "out-of-range, wrong-typed, expired, non-finite and non-string-end drop; a null end is kept"
        );
        assert_eq!(windows[0].resets_at_for_test(), None);
    }

    #[test]
    fn a_window_end_that_is_not_a_datetime_drops_the_window() {
        let body = r#"{
            "limits": {
                "standard": {
                    "fiveHour": {"usedPercent": 10},
                    "weekly":   {"usedPercent": 20, "windowEnd": "next tuesday"},
                    "monthly":  {"usedPercent": 30, "windowEnd": 1794546000}
                }
            }
        }"#;
        let windows = decode_limits_response(body, now()).unwrap();
        let labels: Vec<_> = windows.iter().map(|w| w.label_for_test()).collect();
        assert_eq!(labels, ["Standard 5h"], "an absent end is kept, an unparseable one drops");
        assert_eq!(windows[0].resets_at_for_test(), None);
    }

    #[test]
    fn array_shaped_tiers_and_windows_drop() {
        let body = r#"{
            "limits": {
                "standard": [{"usedPercent": 30, "windowEnd": "2026-11-15T00:00:00.000Z"}, null, null],
                "core": {
                    "weekly":  [20, "2026-11-15T00:00:00.000Z"],
                    "monthly": {"usedPercent": 45, "windowEnd": "2026-11-15T00:00:00.000Z"}
                }
            }
        }"#;
        let windows = decode_limits_response(body, now()).unwrap();
        let labels: Vec<_> = windows.iter().map(|w| w.label_for_test()).collect();
        assert_eq!(labels, ["Core Monthly"]);
    }

    #[test]
    fn a_wrong_typed_subscription_flag_does_not_fail_usable_tiers() {
        let body = r#"{
            "hasActiveSubscription": "yes",
            "limits": {"core": {"weekly": {"usedPercent": 45, "windowEnd": "2026-11-15T00:00:00.000Z"}}}
        }"#;
        let windows = decode_limits_response(body, now()).unwrap();
        let labels: Vec<_> = windows.iter().map(|w| w.label_for_test()).collect();
        assert_eq!(labels, ["Core Weekly"]);
    }

    #[test]
    fn a_malformed_tier_does_not_drop_the_other_tier() {
        let body = r#"{
            "limits": {
                "standard": "not an object",
                "core": {"weekly": {"usedPercent": 45, "windowEnd": "2026-11-15T00:00:00.000Z"}}
            }
        }"#;
        let windows = decode_limits_response(body, now()).unwrap();
        let labels: Vec<_> = windows.iter().map(|w| w.label_for_test()).collect();
        assert_eq!(labels, ["Core Weekly"]);
    }

    #[test]
    fn no_usable_window_is_terminal() {
        for body in [
            r#"{}"#,
            r#"{"limits": {}}"#,
            r#"{"hasActiveSubscription": false}"#,
            r#"{"limits": {"standard": {"weekly": {"usedPercent": null}}}}"#,
            r#"not json"#,
        ] {
            assert!(
                matches!(
                    decode_limits_response(body, now()),
                    Err(ProviderFetchFailure::Terminal { .. })
                ),
                "{body}"
            );
        }
    }

    // ── the stored key ──

    use crate::agent_antigravity::SecretBytes;
    use std::cell::RefCell;

    const KEY: &str = "fk-fixture-0123456789_ABCdef";

    /// An in-memory Credential Manager that answers for one target only and
    /// records the calls. `fail` makes the named operation fail.
    #[derive(Default)]
    struct FakeVault {
        item: RefCell<Option<Vec<u8>>>,
        calls: RefCell<Vec<&'static str>>,
        fail: Option<&'static str>,
        /// A write that reports success and stores nothing.
        lose_writes: bool,
    }

    impl FakeVault {
        fn call(&self, call: CredCall) -> CredOutcome {
            let (name, target, cred_type) = match &call {
                CredCall::Read { target, cred_type } => ("read", target, *cred_type),
                CredCall::Write {
                    target, cred_type, ..
                } => ("write", target, *cred_type),
                CredCall::Delete { target, cred_type } => ("delete", target, *cred_type),
            };
            assert_eq!(target, "com.nyanako.tokenbar.factory-api-key");
            assert_eq!(cred_type, 1, "CRED_TYPE_GENERIC");
            self.calls.borrow_mut().push(name);
            if self.fail == Some(name) {
                return CredOutcome::Failed;
            }
            let done = CredOutcome::Ok(SecretBytes(Vec::new()));
            match call {
                CredCall::Read { .. } => match &*self.item.borrow() {
                    Some(blob) => CredOutcome::Ok(SecretBytes(blob.clone())),
                    None => CredOutcome::NotFound,
                },
                CredCall::Write { persist, blob, .. } => {
                    assert_eq!(persist, 2, "CRED_PERSIST_LOCAL_MACHINE: must not roam");
                    if !self.lose_writes {
                        *self.item.borrow_mut() = Some(blob);
                    }
                    done
                }
                CredCall::Delete { .. } => match self.item.borrow_mut().take() {
                    Some(_) => done,
                    None => CredOutcome::NotFound,
                },
            }
        }
    }

    #[test]
    fn a_stored_key_is_trimmed_replaced_and_removed() {
        let vault = FakeVault::default();
        let call = |c: CredCall| vault.call(c);
        assert_eq!(key_status(&call), KeyStatus::Absent);
        assert_eq!(store_key(&call, &format!("  {KEY}\r\n")), Ok(()));
        assert_eq!(vault.item.borrow().as_deref(), Some(KEY.as_bytes()));
        assert_eq!(key_status(&call), KeyStatus::Present);
        let second = "fk-second-0123456789_ABCdef";
        assert_eq!(store_key(&call, second), Ok(()));
        assert_eq!(vault.item.borrow().as_deref(), Some(second.as_bytes()));
        assert_eq!(remove_key(&call), Ok(()));
        assert_eq!(key_status(&call), KeyStatus::Absent);
        assert_eq!(remove_key(&call), Ok(()), "already gone counts as removed");
    }

    #[test]
    fn a_malformed_key_never_reaches_credential_manager() {
        let vault = FakeVault::default();
        let call = |c: CredCall| vault.call(c);
        let a = |n: usize| "a".repeat(n);
        for bad in [
            String::new(),
            "fk-short".to_string(),
            a(19),
            a(257),
            format!("fk-{}\" -w x", a(30)),
            format!("fk-{} tail", a(30)),
            format!("fk-{}\r\nX-Other: 1", a(30)),
            format!("fk-{}\u{e9}", a(30)),
        ] {
            assert_eq!(store_key(&call, &bad), Err("invalid_key"), "{bad:?}");
        }
        assert!(vault.calls.borrow().is_empty());
        // Controls: both length bounds are accepted.
        assert_eq!(store_key(&call, &a(20)), Ok(()));
        assert_eq!(store_key(&call, &a(256)), Ok(()));
    }

    /// A save whose caller gave up while it was still waiting for a thread is
    /// not written later. Control: with a free thread the action runs.
    #[test]
    fn an_action_not_started_in_time_never_runs() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let (release, released) = std::sync::mpsc::channel::<()>();
        runtime.spawn_blocking(move || released.recv());
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let late = bounded_on(&runtime, Duration::from_millis(50), move || {
            flag.store(true, Ordering::SeqCst)
        });
        assert_eq!(late, None);
        release.send(()).unwrap();
        // Queued behind the abandoned action on the only thread, so that one
        // has had its turn once this returns.
        assert_eq!(bounded_on(&runtime, Duration::from_secs(10), || 7), Some(7));
        assert!(!ran.load(Ordering::SeqCst), "the abandoned action ran");
    }

    /// A save that was given up on but still runs would land on top of a later
    /// one, so the later one is refused until it has ended.
    #[test]
    fn a_change_is_refused_while_an_abandoned_one_still_runs() {
        static CHANGING: AtomicBool = AtomicBool::new(false);
        let long = Duration::from_secs(10);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        // The flag falls just after the action has returned.
        let free = || {
            (0..500).any(|_| {
                std::thread::sleep(Duration::from_millis(10));
                !CHANGING.load(Ordering::SeqCst)
            })
        };
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (start, started) = std::sync::mpsc::channel::<()>();
        let first = change_on(&runtime, &CHANGING, Duration::from_millis(500), move || {
            start.send(()).unwrap();
            released.recv().unwrap();
        });
        assert_eq!(first, None);
        started.try_recv().expect("control: the first change had started");
        assert_eq!(change_on(&runtime, &CHANGING, long, || 7), None);
        release.send(()).unwrap();
        assert!(free());
        assert_eq!(change_on(&runtime, &CHANGING, long, || 7), Some(7));

        // One that never ran does not block the next either.
        let (release, released) = std::sync::mpsc::channel::<()>();
        runtime.spawn_blocking(move || released.recv());
        assert_eq!(
            change_on(&runtime, &CHANGING, Duration::from_millis(50), || 7),
            None
        );
        release.send(()).unwrap();
        assert!(free());
        assert_eq!(change_on(&runtime, &CHANGING, long, || 7), Some(7));
    }

    #[test]
    fn a_save_or_removal_that_did_not_happen_is_reported() {
        for (fail, lose_writes) in [(Some("write"), false), (None, true), (Some("read"), false)] {
            let vault = FakeVault {
                fail,
                lose_writes,
                ..Default::default()
            };
            assert_eq!(
                store_key(&|c| vault.call(c), KEY),
                Err("credential_write_failed"),
                "{fail:?} {lose_writes}"
            );
        }
        // A key that was there before does not make a refused write a success.
        let vault = FakeVault {
            fail: Some("write"),
            item: RefCell::new(Some(b"older".to_vec())),
            ..Default::default()
        };
        assert_eq!(
            store_key(&|c| vault.call(c), KEY),
            Err("credential_write_failed")
        );
        for fail in ["delete", "read"] {
            let vault = FakeVault {
                fail: Some(fail),
                item: RefCell::new(Some(KEY.as_bytes().to_vec())),
                ..Default::default()
            };
            assert_eq!(
                remove_key(&|c| vault.call(c)),
                Err("credential_delete_failed"),
                "{fail}"
            );
        }
        let vault = FakeVault {
            fail: Some("read"),
            ..Default::default()
        };
        assert_eq!(key_status(&|c| vault.call(c)), KeyStatus::Unreadable);
    }

    #[tokio::test]
    async fn the_read_maps_to_absent_terminal_and_present() {
        async fn load(outcome: CredOutcome) -> FactoryCredentialLoad {
            credential_from_vault(
                move |call| {
                    assert!(call == read_call(), "one read of the Syrtis target");
                    outcome
                },
                Duration::from_secs(10),
            )
            .await
        }
        let ok = |bytes: &[u8]| CredOutcome::Ok(SecretBytes(bytes.to_vec()));
        assert!(matches!(
            load(CredOutcome::NotFound).await,
            FactoryCredentialLoad::Absent
        ));
        assert!(matches!(load(ok(b" ")).await, FactoryCredentialLoad::Absent));
        assert!(matches!(
            load(ok(KEY.as_bytes())).await,
            FactoryCredentialLoad::Present(FactoryCredential { ref request_token })
                if request_token == KEY
        ));
        // What Credential Manager's own editor stores for the same text.
        let utf16: Vec<u8> = KEY.encode_utf16().flat_map(u16::to_le_bytes).collect();
        for unreadable in [
            CredOutcome::Failed,
            ok(&utf16),
            ok(&[0xff; 24]),
            ok(b"fk-short"),
        ] {
            assert!(matches!(
                load(unreadable).await,
                FactoryCredentialLoad::Terminal(message) if message == KEY_UNREADABLE
            ));
        }
    }

    #[tokio::test]
    async fn a_read_that_does_not_finish_is_terminal() {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let load = credential_from_vault(
            move |_| {
                let _ = wait.recv();
                CredOutcome::NotFound
            },
            Duration::from_millis(100),
        )
        .await;
        drop(release);
        assert!(matches!(
            load,
            FactoryCredentialLoad::Terminal(message) if message == KEY_UNREADABLE
        ));
    }

    /// The export refuses bad input with a fixed code that does not echo it.
    /// Only refused input is used, so no test writes a real credential.
    #[test]
    fn the_store_export_refuses_bad_input_without_echo() {
        let take = |ptr: *mut c_char| {
            let text = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_string();
            unsafe { crate::tb_free(ptr) };
            text
        };
        let refused = r#"{"err":"invalid_key","ok":false}"#;
        assert_eq!(
            take(unsafe { tb_factory_key_store(std::ptr::null()) }),
            refused
        );
        for bad in [&b"SENTINEL short"[..], &[0xff; 24]] {
            let bad = std::ffi::CString::new(bad).unwrap();
            assert_eq!(take(unsafe { tb_factory_key_store(bad.as_ptr()) }), refused);
        }
    }
}
