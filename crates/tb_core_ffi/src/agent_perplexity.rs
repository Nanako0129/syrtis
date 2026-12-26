//! Perplexity subscription quota, read through Perplexity's own CLI.
//!
//! `perplexity computer usage --json` is the documented command for the
//! account's credit balance. Its JSON is not documented; this shape was measured
//! with 2026.12.26 on a Pro account:
//!
//! ```json
//! {"balance": {"kind": "credits", "credits": 4000.0, "pool_depleted": false},
//!  "included": {"kind": "weekly", "percent_used": 0, "percent_left": 100,
//!               "resets_at": null},
//!  "usage_url": "…"}
//! ```
//!
//! The balance has no total, so it is a number and never a bar. Only `included`
//! is a quota window. `resets_at` has only been seen as `null` (nothing used
//! yet), so a time in it is accepted as text or as a Unix time.
//!
//! Syrtis runs the CLI and reads what it prints. It does not read the CLI's
//! sign-in file, a browser cookie or the Keychain. With `--json` the CLI never
//! prompts and never opens a browser; signed out it answered with exit status 3
//! in 0.03 s.
//!
//! Only the CLI's own install folder is looked at, never `PATH`: other tools
//! install a `perplexity` command too, and one that takes its arguments as a
//! question would send ours to a paid API on every poll.
//!
//! One file for both apps: the Windows crate includes it by path.

use crate::agent_account_scope::{
    self, AccountScope, AccountScopeError, AuthoritativeIdKind, HistoryScope,
};
use crate::agent_quota_duration::DurationEvidence;
use crate::agent_usage::{
    clean_plan, parse_datetime, AgentIdentity, ProviderCacheBinding, ProviderFetchFailure,
    ProviderFetchOutcome, SafeTransportDiagnostic, TransportCategory, UsageWindow,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const PROVIDER: &str = "perplexity";
const WEEK: i64 = 7 * 86_400;

/// Card id and history key of the weekly allowance.
pub(crate) const WEEKLY_WINDOW_KEY: &str = "included.weekly.v1";
/// The same for an allowance whose `kind` this file does not know.
const OTHER_WINDOW_KEY: &str = "included.other.v1";

/// The CLI is installed and nobody is signed in to it. The card is a setup
/// prompt, not an error (`agent_usage` matches this exact text).
pub(crate) const SIGNED_OUT: &str =
    "Perplexity CLI is not signed in. Run `perplexity login` to see your quota.";
const NOT_ENABLED: &str =
    "This Perplexity account cannot use the Perplexity CLI. It needs a Pro, Max or Enterprise plan.";
const UPDATE_REQUIRED: &str = "Perplexity CLI is too old. Run `perplexity update`.";
const UNREADABLE: &str = "Perplexity CLI usage could not be read.";
const RETRYING: &str = "Perplexity usage request failed. Retrying automatically.";

/// Both commands took 0.8 to 1 s on a Mac. This bounds a stuck network, because
/// the quota poll waits for every provider.
const RUN_TIMEOUT: Duration = Duration::from_secs(20);

const USAGE: [&str; 3] = ["computer", "usage", "--json"];
const ACCOUNT: [&str; 3] = ["account", "status", "--json"];

/// What each run sets, so a poll leaves nothing behind:
/// - `PERPLEXITY_CLI_LOG`: the CLI writes one log file per run and keeps the
///   newest ten, so polling would push out the user's own logs. With `off` it
///   writes none (measured).
/// - `DO_NOT_TRACK` and `telemetry`: a poll is not the user using the CLI.
/// - `update-check`: updating the CLI is the user's business.
const RUN_ENVIRONMENT: [(&str, &str); 3] = [
    ("PERPLEXITY_CLI_LOG", "off"),
    ("DO_NOT_TRACK", "1"),
    ("PERPLEXITY_CLI_DISABLE", "telemetry,update-check,browser"),
];

pub(crate) enum PerplexityLoad {
    /// The CLI is not installed.
    Absent,
    Failed(ProviderFetchFailure),
    Ready(PerplexityData),
}

pub(crate) struct PerplexityData {
    pub identity: Option<AgentIdentity>,
    pub account_scope: Result<AccountScope, AccountScopeError>,
    pub history_scope: Result<HistoryScope, AccountScopeError>,
    pub cache_binding: Option<ProviderCacheBinding>,
    pub windows: Vec<UsageWindow>,
    pub credits: Option<f64>,
}

pub(crate) async fn load() -> PerplexityLoad {
    let Some(executable) = installed_cli() else {
        return PerplexityLoad::Absent;
    };
    // Together, so both read the same sign-in: a new one takes a browser visit.
    let (usage, account) = tokio::join!(run(&executable, USAGE), run(&executable, ACCOUNT));
    let account = Account::of(
        account.as_ref().ok(),
        agent_account_scope::resolve_authoritative,
        agent_account_scope::resolve_history_scope,
    );
    // The clock is read after the answer: a reset is compared with it.
    match read_usage(usage, account.cache_binding.clone(), Utc::now()) {
        Ok(usage) => PerplexityLoad::Ready(PerplexityData {
            identity: account.identity,
            account_scope: account.account_scope,
            history_scope: account.history_scope,
            cache_binding: account.cache_binding,
            windows: usage.windows,
            credits: usage.credits,
        }),
        Err(failure) => PerplexityLoad::Failed(failure),
    }
}

/// The `source` of a card: `unconfigured` makes a signed-out CLI a setup prompt
/// instead of an error, and gives it no tab.
pub(crate) fn failure_source(outcome: &ProviderFetchOutcome) -> &'static str {
    match outcome {
        ProviderFetchOutcome::Failure(ProviderFetchFailure::Terminal { display })
            if display == SIGNED_OUT =>
        {
            "unconfigured"
        }
        _ => "cli",
    }
}

// ── Where the CLI is ─────────────────────────────────────────────────────────

/// The official installer keeps the active version behind `current` in its data
/// folder, on every platform. On macOS that folder follows `XDG_DATA_HOME`,
/// which an app started from the Finder does not see, so the command the
/// installer links is a second way in, accepted only when it leads into such a
/// folder.
#[cfg(not(windows))]
fn installed_cli() -> Option<PathBuf> {
    let home = crate::user_home_dir()?;
    unix_cli(&home, std::env::var_os("XDG_DATA_HOME").as_deref())
}

#[cfg_attr(windows, allow(dead_code))]
fn unix_cli(home: &Path, data_home: Option<&OsStr>) -> Option<PathBuf> {
    let data = data_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    let current = data.join("perplexity/cli/current/perplexity");
    if current.is_file() {
        return Some(current);
    }
    let linked = home.join(".local/bin/perplexity");
    let target = std::fs::canonicalize(&linked).ok()?;
    (target.is_file() && is_official_layout(&target)).then_some(linked)
}

/// `…/perplexity/cli/versions/<version>/perplexity`
#[cfg_attr(windows, allow(dead_code))]
fn is_official_layout(target: &Path) -> bool {
    let names: Vec<&OsStr> = target
        .components()
        .rev()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .take(5)
        .collect();
    matches!(names.as_slice(), [file, _version, versions, cli, product]
        if *file == "perplexity" && *versions == "versions" && *cli == "cli" && *product == "perplexity")
}

/// The same rule for the file as for `agy.exe`: on a fixed drive, a regular
/// file, owned by this user or by Windows.
#[cfg(windows)]
fn installed_cli() -> Option<PathBuf> {
    windows_cli(std::env::var_os("LOCALAPPDATA").as_deref())
        .filter(|path| crate::agent_antigravity::agy_candidate_trusted(path))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn windows_cli(local_app_data: Option<&OsStr>) -> Option<PathBuf> {
    let folder = PathBuf::from(local_app_data?);
    folder.is_absolute().then(|| {
        folder
            .join("perplexity")
            .join("cli")
            .join("current")
            .join("perplexity.exe")
    })
}

// ── Running it ───────────────────────────────────────────────────────────────

/// How one run ended: its exit status and what it printed.
#[derive(Debug)]
struct Answer {
    /// `None` when a signal ended it.
    status: Option<i32>,
    stdout: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoAnswer {
    NotStarted,
    TimedOut,
}

fn command(executable: &Path, arguments: [&str; 3]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(executable);
    command
        .args(arguments.map(OsString::from))
        .envs(RUN_ENVIRONMENT)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    // Its own folder, not whatever Syrtis was started in: the CLI looks at the
    // working folder.
    if let Some(folder) = executable.parent() {
        command.current_dir(folder);
    }
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    command
}

async fn run(executable: &Path, arguments: [&str; 3]) -> Result<Answer, NoAnswer> {
    run_within(command(executable, arguments), RUN_TIMEOUT).await
}

/// On expiry the child is dropped, which ends it (`kill_on_drop`).
async fn run_within(
    mut command: tokio::process::Command,
    limit: Duration,
) -> Result<Answer, NoAnswer> {
    let output = tokio::time::timeout(limit, command.output())
        .await
        .map_err(|_| NoAnswer::TimedOut)?
        .map_err(|_| NoAnswer::NotStarted)?;
    Ok(Answer {
        status: output.status.code(),
        stdout: output.stdout,
    })
}

// ── Whose account it is ──────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct AccountStatus {
    #[serde(default)]
    signed_in: Option<bool>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    capabilities: Option<Value>,
}

struct Account {
    identity: Option<AgentIdentity>,
    account_scope: Result<AccountScope, AccountScopeError>,
    history_scope: Result<HistoryScope, AccountScopeError>,
    cache_binding: Option<ProviderCacheBinding>,
}

impl Account {
    /// The address is the only account evidence the CLI prints for a personal
    /// account. Without it the card still shows its numbers, records no history
    /// and is not kept for later: two accounts must never share a history.
    fn of<Scope, History>(answer: Option<&Answer>, resolve: Scope, resolve_history: History) -> Self
    where
        Scope: FnOnce(&str, AuthoritativeIdKind, &str) -> Result<AccountScope, AccountScopeError>,
        History: FnOnce(
            &str,
            Option<(AuthoritativeIdKind, &str)>,
        ) -> Result<HistoryScope, AccountScopeError>,
    {
        let status = answer
            .filter(|answer| answer.status == Some(0))
            .and_then(|answer| serde_json::from_slice::<AccountStatus>(&answer.stdout).ok())
            .filter(|status| status.signed_in == Some(true));
        let plan = status
            .as_ref()
            .and_then(|status| status.capabilities.as_ref()?.pointer("/plan/tier")?.as_str())
            .map(clean_plan)
            .filter(|plan| !plan.is_empty());
        let email = status
            .and_then(|status| status.email)
            .map(|email| email.trim().to_string())
            .filter(|email| !email.is_empty());
        let (account_scope, history_scope) = match email.as_deref() {
            Some(email) => (
                resolve(PROVIDER, AuthoritativeIdKind::Email, email),
                resolve_history(PROVIDER, Some((AuthoritativeIdKind::Email, email))),
            ),
            None => (
                Err(AccountScopeError::NoTrustedEvidence),
                Err(AccountScopeError::NoTrustedEvidence),
            ),
        };
        Self {
            identity: (email.is_some() || plan.is_some()).then_some(AgentIdentity { email, plan }),
            cache_binding: account_scope
                .as_ref()
                .ok()
                .cloned()
                .map(ProviderCacheBinding::primary),
            account_scope,
            history_scope,
        }
    }
}

// ── What it says ─────────────────────────────────────────────────────────────

#[derive(Debug)]
struct Usage {
    windows: Vec<UsageWindow>,
    credits: Option<f64>,
}

/// Each part is kept as raw JSON so that one with a new shape drops alone.
#[derive(Debug, Deserialize)]
struct UsageResponse {
    #[serde(default)]
    balance: Option<Value>,
    #[serde(default)]
    included: Option<Value>,
}

/// The documented exit statuses. Everything that can pass by itself is
/// transient, which keeps the last good card on screen.
fn read_usage(
    answer: Result<Answer, NoAnswer>,
    binding: Option<ProviderCacheBinding>,
    now: DateTime<Utc>,
) -> Result<Usage, ProviderFetchFailure> {
    let transient = |category| {
        Err(ProviderFetchFailure::transient(
            RETRYING,
            binding,
            SafeTransportDiagnostic::of(category),
        ))
    };
    let answer = match answer {
        Ok(answer) => answer,
        Err(NoAnswer::TimedOut) => return transient(TransportCategory::Timeout),
        Err(NoAnswer::NotStarted) => return Err(ProviderFetchFailure::terminal(UNREADABLE)),
    };
    match answer.status {
        Some(0) => decode_usage(&answer.stdout, now),
        // Not signed in, or the saved sign-in was rejected.
        Some(3 | 4) => Err(ProviderFetchFailure::terminal(SIGNED_OUT)),
        Some(6) => Err(ProviderFetchFailure::terminal(NOT_ENABLED)),
        // 8: this version is no longer served. 2: it does not know the command.
        Some(2 | 8) => Err(ProviderFetchFailure::terminal(UPDATE_REQUIRED)),
        Some(7) => transient(match error_code(&answer.stdout).as_deref() {
            Some("rate_limited") => TransportCategory::RateLimited,
            Some("service_unavailable") => TransportCategory::ServerError,
            _ => TransportCategory::Connect,
        }),
        Some(_) | None => transient(TransportCategory::Request),
    }
}

/// With `--json` a failure is `{"error": "…", "code": "…"}`. The text is not
/// kept: only the code is documented as stable.
fn error_code(stdout: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(stdout).ok()?;
    Some(value.get("code")?.as_str()?.to_string())
}

fn decode_usage(stdout: &[u8], now: DateTime<Utc>) -> Result<Usage, ProviderFetchFailure> {
    let response: UsageResponse =
        serde_json::from_slice(stdout).map_err(|_| ProviderFetchFailure::terminal(UNREADABLE))?;
    let usage = Usage {
        windows: response
            .included
            .as_ref()
            .and_then(|included| included_window(included, now))
            .into_iter()
            .collect(),
        credits: response.balance.as_ref().and_then(credit_balance),
    };
    // An answer with neither is a new shape, not an empty account.
    if usage.windows.is_empty() && usage.credits.is_none() {
        return Err(ProviderFetchFailure::terminal(UNREADABLE));
    }
    Ok(usage)
}

fn credit_balance(balance: &Value) -> Option<f64> {
    if balance.get("kind")?.as_str()? != "credits" {
        return None;
    }
    balance
        .get("credits")?
        .as_f64()
        .filter(|credits| credits.is_finite() && *credits >= 0.0)
}

fn included_window(included: &Value, now: DateTime<Utc>) -> Option<UsageWindow> {
    let used = match included.get("percent_used").and_then(Value::as_f64) {
        Some(used) => used,
        None => 100.0 - included.get("percent_left")?.as_f64()?,
    };
    // `null` is an allowance nobody has used yet: kept, without a reset. A time
    // that cannot be read, or that has passed, is not evidence about now.
    let resets_at = match included.get("resets_at") {
        None | Some(Value::Null) => None,
        Some(value) => Some(reset_time(value).filter(|reset| *reset > now)?),
    };
    let weekly = included.get("kind").and_then(Value::as_str) == Some("weekly");
    let (label, key) = if weekly {
        ("Weekly", WEEKLY_WINDOW_KEY)
    } else {
        ("Included", OTHER_WINDOW_KEY)
    };
    // A declared length counts only while the allowance is in use and its week
    // has begun by this clock. Otherwise the start would lie in the future,
    // which the history rejects (the same rule as for agy's buckets).
    let contract = (weekly
        && used > 0.0
        && resets_at.is_some_and(|reset| reset.timestamp() - WEEK <= now.timestamp()))
    .then(|| DurationEvidence::contract(WEEK));
    UsageWindow::try_from_provider_used_percent(label.to_string(), used, resets_at, now)
        .map(|window| window.with_identity(key, Some(key.to_string()), None, contract))
}

/// RFC 3339 text, or a Unix time in seconds or milliseconds.
fn reset_time(value: &Value) -> Option<DateTime<Utc>> {
    if let Some(text) = value.as_str() {
        return parse_datetime(text);
    }
    let number = value.as_f64().filter(|number| number.is_finite())?;
    let seconds = if number >= 1e11 { number / 1000.0 } else { number };
    DateTime::from_timestamp(seconds as i64, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// What `perplexity computer usage --json` printed on 2026-12-27.
    const MEASURED: &str = r#"{
        "balance": {"kind": "credits", "credits": 4000.0, "pool_depleted": false},
        "included": {"kind": "weekly", "percent_used": 0, "percent_left": 100, "resets_at": null},
        "usage_url": "https://www.perplexity.ai/account/usage"
    }"#;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 27, 8, 0, 0).unwrap()
    }

    fn exit(status: i32, stdout: &str) -> Result<Answer, NoAnswer> {
        Ok(Answer {
            status: Some(status),
            stdout: stdout.as_bytes().to_vec(),
        })
    }

    fn usage(stdout: &str) -> Usage {
        read_usage(exit(0, stdout), None, now()).expect("usage")
    }

    fn weekly(used: &str, resets_at: &str) -> String {
        format!(
            r#"{{"included": {{"kind": "weekly", "percent_used": {used}, "resets_at": {resets_at}}},
                "balance": {{"kind": "credits", "credits": 12.5}}}}"#
        )
    }

    fn terminal(result: Result<Usage, ProviderFetchFailure>) -> String {
        match result {
            Err(ProviderFetchFailure::Terminal { display }) => display,
            other => panic!("expected a terminal failure, got {other:?}"),
        }
    }

    #[test]
    fn reads_the_measured_answer() {
        let usage = usage(MEASURED);
        assert_eq!(usage.credits, Some(4000.0));
        assert_eq!(usage.windows.len(), 1);
        let window = &usage.windows[0];
        assert_eq!(window.label_for_test(), "Weekly");
        assert_eq!(window.pace_window_key_for_test(), Some(WEEKLY_WINDOW_KEY));
        assert_eq!(window.remaining_for_test(), 100.0);
        assert_eq!(window.resets_at_for_test(), None);
        // Nothing used yet: no length, so no week is recorded that has not begun.
        assert_eq!(window.duration_seconds_for_test(), None);
    }

    #[test]
    fn a_week_in_use_has_its_length_and_its_reset() {
        for resets_at in [r#""2026-12-30T08:00:00Z""#, "1798617600", "1798617600000"] {
            let usage = usage(&weekly("37", resets_at));
            let window = &usage.windows[0];
            assert_eq!(window.remaining_for_test(), 63.0, "{resets_at}");
            assert_eq!(window.duration_seconds_for_test(), Some(WEEK), "{resets_at}");
            assert!(
                window
                    .resets_at_for_test()
                    .is_some_and(|reset| reset.starts_with("2026-12-30T08:00:00")),
                "{resets_at}"
            );
        }
    }

    #[test]
    fn a_week_that_has_not_begun_by_this_clock_gets_no_length() {
        // One minute more than a week away.
        let usage = usage(&weekly("1", r#""2027-01-03T08:01:00Z""#));
        assert_eq!(usage.windows[0].duration_seconds_for_test(), None);
        assert!(usage.windows[0].resets_at_for_test().is_some());
    }

    #[test]
    fn a_window_that_cannot_be_trusted_drops_and_the_balance_stays() {
        for (used, resets_at) in [
            ("37", r#""2026-12-27T07:59:59Z""#),
            ("37", r#""soon""#),
            ("37", "true"),
            ("101", "null"),
            ("-1", "null"),
            (r#""37""#, "null"),
        ] {
            let usage = usage(&weekly(used, resets_at));
            assert!(usage.windows.is_empty(), "{used} {resets_at}");
            assert_eq!(usage.credits, Some(12.5), "{used} {resets_at}");
        }
    }

    #[test]
    fn the_part_left_is_enough_and_an_unknown_allowance_has_its_own_key() {
        let usage = usage(r#"{"included": {"kind": "fortnightly", "percent_left": 80}}"#);
        let window = &usage.windows[0];
        assert_eq!(window.label_for_test(), "Included");
        assert_eq!(window.pace_window_key_for_test(), Some(OTHER_WINDOW_KEY));
        assert_eq!(window.remaining_for_test(), 80.0);
        assert_eq!(usage.credits, None);
    }

    #[test]
    fn only_a_credit_balance_is_shown_as_credits() {
        for balance in [
            r#"{"kind": "usd", "credits": 5}"#,
            r#"{"kind": "credits", "credits": -1}"#,
            r#"{"kind": "credits", "credits": null}"#,
            r#"{"credits": 5}"#,
            "7",
        ] {
            let body = format!(
                r#"{{"balance": {balance}, "included": {{"kind": "weekly", "percent_used": 5}}}}"#
            );
            assert_eq!(usage(&body).credits, None, "{balance}");
        }
        // An empty balance is a balance.
        let empty = usage(r#"{"balance": {"kind": "credits", "credits": 0}}"#);
        assert_eq!(empty.credits, Some(0.0));
        assert!(empty.windows.is_empty());
    }

    #[test]
    fn an_answer_with_nothing_usable_is_an_error_and_not_an_empty_card() {
        for body in ["", "null", "[]", "{}", r#"{"balance": null, "included": null}"#] {
            assert_eq!(
                terminal(read_usage(exit(0, body), None, now())),
                UNREADABLE,
                "{body:?}"
            );
        }
    }

    #[test]
    fn exit_statuses_that_need_the_user_are_terminal() {
        for (status, text) in [
            (3, SIGNED_OUT),
            (4, SIGNED_OUT),
            (6, NOT_ENABLED),
            (8, UPDATE_REQUIRED),
            (2, UPDATE_REQUIRED),
        ] {
            // The body of a success, so that only the status can decide.
            assert_eq!(
                terminal(read_usage(exit(status, MEASURED), None, now())),
                text,
                "{status}"
            );
        }
        assert_eq!(
            terminal(read_usage(Err(NoAnswer::NotStarted), None, now())),
            UNREADABLE
        );
    }

    #[test]
    fn failures_that_pass_by_themselves_keep_the_account_they_belong_to() {
        let binding = ProviderCacheBinding::primary(AccountScope::for_test("one"));
        let coded = |code: &str| format!(r#"{{"error": "x", "code": "{code}"}}"#);
        let killed = Ok(Answer {
            status: None,
            stdout: Vec::new(),
        });
        for (answer, category) in [
            (exit(7, &coded("auth_unavailable")), TransportCategory::Connect),
            (exit(7, &coded("rate_limited")), TransportCategory::RateLimited),
            (exit(7, &coded("service_unavailable")), TransportCategory::ServerError),
            (exit(7, "not json"), TransportCategory::Connect),
            (exit(1, &coded("status_unavailable")), TransportCategory::Request),
            (Err(NoAnswer::TimedOut), TransportCategory::Timeout),
            (killed, TransportCategory::Request),
        ] {
            match read_usage(answer, Some(binding.clone()), now()) {
                Err(ProviderFetchFailure::Transient {
                    display,
                    attempt_binding,
                    transport_diagnostic,
                }) => {
                    assert_eq!(display, RETRYING);
                    assert_eq!(attempt_binding, Some(binding.clone()));
                    assert_eq!(transport_diagnostic, SafeTransportDiagnostic::of(category));
                }
                other => panic!("expected {category:?}, got {other:?}"),
            }
        }
    }

    /// Both apps show these texts through their string tables, by the text itself.
    #[test]
    fn what_the_card_says_has_translations() {
        let texts = [SIGNED_OUT, NOT_ENABLED, UPDATE_REQUIRED, UNREADABLE, RETRYING, "Included"];
        for table in [
            include_str!("../../../Sources/Syrtis/Resources/Localizations/zh-Hant.lproj/Localizable.strings"),
            include_str!("../../../Sources/Syrtis/Resources/Localizations/zh-Hans.lproj/Localizable.strings"),
        ] {
            for text in texts {
                assert!(table.contains(&format!("\n\"{text}\" = \"")), "{text}");
            }
        }
        for table in [
            include_str!("../../../windows/src/TokenBar.App/Assets/strings-zh-Hant.json"),
            include_str!("../../../windows/src/TokenBar.App/Assets/strings-zh-Hans.json"),
        ] {
            for text in texts {
                assert!(table.contains(&format!("\n  \"{text}\": \"")), "{text}");
            }
        }
    }

    #[test]
    fn only_a_signed_out_cli_is_a_setup_prompt() {
        for (status, source) in [(3, "unconfigured"), (4, "unconfigured"), (6, "cli"), (7, "cli")] {
            let failure = read_usage(exit(status, ""), None, now()).unwrap_err();
            assert_eq!(
                failure_source(&ProviderFetchOutcome::Failure(failure)),
                source,
                "{status}"
            );
        }
        assert_eq!(failure_source(&ProviderFetchOutcome::Absent), "cli");
    }

    fn account(status: i32, stdout: &str) -> Account {
        let answer = exit(status, stdout).unwrap();
        Account::of(
            Some(&answer),
            |provider, _, email| Ok(AccountScope::for_test(&format!("{provider}:{email}"))),
            |provider, id| {
                let (_, email) = id.expect("an address");
                Ok(HistoryScope::for_test(&format!("{provider}:{email}")))
            },
        )
    }

    #[test]
    fn the_address_names_the_account_and_its_history() {
        let account = account(
            0,
            r#"{"signed_in": true, "email": " a@example.com ",
                "capabilities": {"plan": {"tier": "enterprise_pro"}}}"#,
        );
        let identity = account.identity.unwrap();
        assert_eq!(identity.email.as_deref(), Some("a@example.com"));
        assert_eq!(identity.plan.as_deref(), Some("Enterprise Pro"));
        let scope = AccountScope::for_test("perplexity:a@example.com");
        assert_eq!(account.account_scope, Ok(scope.clone()));
        assert_eq!(account.cache_binding, Some(ProviderCacheBinding::primary(scope)));
        assert_eq!(
            account.history_scope,
            Ok(HistoryScope::for_test("perplexity:a@example.com"))
        );
    }

    #[test]
    fn without_an_address_nothing_is_recorded_or_kept() {
        for (status, body) in [
            (0, r#"{"signed_in": true, "email": null}"#),
            (0, r#"{"signed_in": false, "email": "a@example.com"}"#),
            (1, r#"{"signed_in": true, "email": "a@example.com"}"#),
            (0, "not json"),
        ] {
            let account = account(status, body);
            assert!(account.identity.is_none(), "{body}");
            assert_eq!(account.account_scope, Err(AccountScopeError::NoTrustedEvidence));
            assert_eq!(account.history_scope, Err(AccountScopeError::NoTrustedEvidence));
            assert!(account.cache_binding.is_none(), "{body}");
        }
    }

    #[test]
    fn a_run_is_quiet_and_asks_only_for_the_two_answers() {
        let command = command(Path::new("/opt/perplexity"), USAGE);
        let command = command.as_std();
        assert_eq!(command.get_args().collect::<Vec<_>>(), USAGE);
        assert_eq!(command.get_current_dir(), Some(Path::new("/opt")));
        let environment: Vec<_> = command
            .get_envs()
            .map(|(name, value)| (name.to_str().unwrap(), value.unwrap().to_str().unwrap()))
            .collect();
        let mut expected = RUN_ENVIRONMENT.to_vec();
        expected.sort_unstable();
        assert_eq!(environment, expected);
        assert_eq!(ACCOUNT, ["account", "status", "--json"]);
    }

    #[test]
    fn windows_uses_only_the_install_folder() {
        assert_eq!(windows_cli(None), None);
        assert_eq!(windows_cli(Some(OsStr::new("relative"))), None);
        let root = std::env::temp_dir();
        assert_eq!(
            windows_cli(Some(root.as_os_str())),
            Some(root.join("perplexity").join("cli").join("current").join("perplexity.exe"))
        );
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use std::os::unix::fs::symlink;

        struct Home(PathBuf);

        impl Home {
            fn new(name: &str) -> Self {
                let path = std::env::temp_dir()
                    .join(format!("syrtis-perplexity-{name}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&path);
                std::fs::create_dir_all(&path).unwrap();
                Self(path.canonicalize().unwrap())
            }

            fn program(&self, path: &str) -> PathBuf {
                let file = self.0.join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, "").unwrap();
                file
            }

            fn link(&self, target: &Path, path: &str) -> PathBuf {
                let link = self.0.join(path);
                std::fs::create_dir_all(link.parent().unwrap()).unwrap();
                symlink(target, &link).unwrap();
                link
            }
        }

        impl Drop for Home {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn finds_the_active_version_of_the_official_install() {
            let home = Home::new("official");
            assert_eq!(unix_cli(&home.0, None), None);
            let version = home.program("data/perplexity/cli/versions/1/perplexity");
            home.link(version.parent().unwrap(), "data/perplexity/cli/current");
            let data = home.0.join("data");
            assert_eq!(
                unix_cli(&home.0, Some(data.as_os_str())),
                Some(data.join("perplexity/cli/current/perplexity"))
            );
            // An app that does not see XDG_DATA_HOME goes through the command.
            assert_eq!(unix_cli(&home.0, None), None);
            let linked = home.link(&version, ".local/bin/perplexity");
            assert_eq!(unix_cli(&home.0, None), Some(linked));
        }

        #[test]
        fn another_tool_with_the_same_name_is_not_run() {
            let home = Home::new("other");
            home.program(".local/bin/perplexity");
            assert_eq!(unix_cli(&home.0, None), None);
            std::fs::remove_file(home.0.join(".local/bin/perplexity")).unwrap();
            let other = home.program("pipx/venvs/perplexity/bin/perplexity");
            home.link(&other, ".local/bin/perplexity");
            assert_eq!(unix_cli(&home.0, None), None);
        }

        // System programs only: on Linux a program that was just written cannot
        // always be started while other tests start theirs ("text file busy").
        #[tokio::test]
        async fn a_run_reports_its_status_and_its_output() {
            let answer = run(Path::new("/bin/echo"), USAGE).await.unwrap();
            assert_eq!(answer.status, Some(0));
            assert_eq!(answer.stdout, b"computer usage --json\n");
            let mut failing = tokio::process::Command::new("/bin/sh");
            failing.args(["-c", "printf later; exit 7"]);
            let answer = run_within(failing, RUN_TIMEOUT).await.unwrap();
            assert_eq!(answer.status, Some(7));
            assert_eq!(answer.stdout, b"later");
            let missing = run(Path::new("/nonexistent/perplexity"), USAGE).await;
            assert_eq!(missing.unwrap_err(), NoAnswer::NotStarted);
        }

        #[tokio::test]
        async fn a_run_that_hangs_is_given_up() {
            let mut hanging = tokio::process::Command::new("/bin/sleep");
            hanging.arg("30").kill_on_drop(true);
            let started = std::time::Instant::now();
            let answer = run_within(hanging, Duration::from_millis(200)).await;
            assert_eq!(answer.unwrap_err(), NoAnswer::TimedOut);
            assert!(started.elapsed() < Duration::from_secs(10));
        }
    }
}
