//! Grok Build 2.x plan quota, read through Grok's own CLI.
//!
//! Grok Build 2.x signs in with a Cursor account and keeps it in `auth.json`
//! under `cursor::session`. The billing endpoint that `agent_grok` asks belongs
//! to the older `https://auth.x.ai::…` sign-in, which 2.x leaves in the file and
//! no longer renews. So when the new entry is there, Syrtis runs
//! `grok usage --json` and reads what it prints. The command is described in
//! Grok's own user guide (1.0.122, "Your plan's usage as JSON"):
//!
//! ```json
//! {"status": "ok", "plan": "Pro", "period": "weekly", "usedPercent": 42.5,
//!  "resetsAt": "2026-06-08T00:00:00Z", "payAsYouGo": {"mode": "disabled"},
//!  "partialFailure": null}
//! ```
//!
//! Any other `status` carries no numbers. `plan`, `period`, `usedPercent` and
//! `resetsAt` are `null` when Grok does not know them, so a number that is there
//! counts even beside a `partialFailure`.
//!
//! From the new entry Syrtis takes the user id and the address, which tell one
//! account's history from another's. It never takes, renews or sends its tokens.
//!
//! Only the official install folder is looked at, never `PATH`: other tools
//! install a `grok` command too, and one that takes its arguments as a question
//! would send ours to a paid API on every poll.
//!
//! One file for both apps: the Windows crate includes it by path.

use crate::agent_account_scope::{
    self, AccountScope, AccountScopeError, AuthoritativeIdKind, HistoryScope,
};
use crate::agent_grok::GrokData;
use crate::agent_quota_duration::DurationEvidence;
use crate::agent_usage::{
    clean_plan, parse_datetime, AgentIdentity, ProviderCacheBinding, ProviderFetchFailure,
    SafeTransportDiagnostic, TransportCategory, UsageWindow,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PROVIDER: &str = "grok";
const WEEK: i64 = 7 * 86_400;

/// History keys of the 2.x allowance. They are not the ones of the 1.x meters:
/// a share of another plan must not continue the same line.
const WEEKLY_PACE_KEY: &str = "plan.weekly.v1";
const MONTHLY_PACE_KEY: &str = "plan.monthly.v1";
/// Card id and history key when Grok does not name the period.
const OTHER_WINDOW_KEY: &str = "plan.other.v1";

const RETRYING: &str = "Grok usage request failed. Retrying automatically.";
const SIGNED_OUT: &str = "Grok is not signed in. Run `grok login`.";
const NO_QUOTA: &str = "Grok reports no plan quota for this account.";
const UNREADABLE: &str = "Grok usage could not be read.";
pub(crate) const NOT_ANSWERED: &str =
    "This version of Grok Build cannot report its quota. Run `/usage` in Grok instead.";

/// A 2.x CLI starts its background service first: about 4 s in a public report.
/// This bounds a stuck network, because the quota poll waits for every provider.
const RUN_TIMEOUT: Duration = Duration::from_secs(20);

/// What Syrtis takes from the 2.x sign-in.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct SignIn {
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

pub(crate) enum CliLoad {
    Ready(GrokData),
    Failed(ProviderFetchFailure),
    /// No `grok` in its own folder.
    NotInstalled,
    /// This `grok` works the 1.x way and answers the question only on screen.
    NotAnswered,
}

/// The 2.x sign-in in `auth.json`, if there is one.
pub(crate) fn sign_in(auth_path: &Path) -> Option<SignIn> {
    #[derive(Deserialize)]
    struct AuthFile {
        #[serde(default, rename = "cursor::session")]
        session: Option<SignIn>,
    }
    serde_json::from_slice::<AuthFile>(&std::fs::read(auth_path).ok()?)
        .ok()?
        .session
}

pub(crate) async fn load(grok_home: &Path, sign_in: SignIn) -> CliLoad {
    let Some(executable) = installed_cli(grok_home) else {
        return CliLoad::NotInstalled;
    };
    let answer = run_within(command(&executable), RUN_TIMEOUT).await;
    let account = Account::of(
        sign_in,
        agent_account_scope::resolve_authoritative,
        agent_account_scope::resolve_history_scope,
    );
    // The clock is read after the answer: a reset is compared with it.
    read_answer(answer, account, Utc::now())
}

// ── Running it ───────────────────────────────────────────────────────────────

/// `grok update` and a switch to 2.x both re-point this name.
fn installed_cli(grok_home: &Path) -> Option<PathBuf> {
    let path = grok_home
        .join("bin")
        .join(if cfg!(windows) { "grok.exe" } else { "grok" });
    #[cfg(windows)]
    let trusted = crate::agent_antigravity::agy_candidate_trusted(&path);
    #[cfg(not(windows))]
    let trusted = path.is_file();
    trusted.then_some(path)
}

/// How one run ended: its exit status and what it printed.
#[derive(Debug)]
struct Answer {
    /// `None` when a signal ended it.
    status: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoAnswer {
    NotStarted,
    TimedOut,
}

/// No settings of our own in its environment: the background service it may
/// start can go on to serve the user's sessions.
fn command(executable: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(executable);
    command
        .args(["usage", "--json"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    // Its own folder, not whatever Syrtis was started in: the CLI reads the
    // settings of the project it is started in.
    if let Some(folder) = executable.parent() {
        command.current_dir(folder);
    }
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    command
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
        stderr: output.stderr,
    })
}

// ── Whose account it is ──────────────────────────────────────────────────────

struct Account {
    email: Option<String>,
    account_scope: Result<AccountScope, AccountScopeError>,
    history_scope: Result<HistoryScope, AccountScopeError>,
}

impl Account {
    /// Without a user id the card still shows its numbers, records no history
    /// and is not kept for later: two accounts must never share a history.
    fn of<Scope, History>(sign_in: SignIn, resolve: Scope, resolve_history: History) -> Self
    where
        Scope: FnOnce(&str, AuthoritativeIdKind, &str) -> Result<AccountScope, AccountScopeError>,
        History: FnOnce(
            &str,
            Option<(AuthoritativeIdKind, &str)>,
        ) -> Result<HistoryScope, AccountScopeError>,
    {
        let text = |value: Option<String>| {
            value
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        let (account_scope, history_scope) = match text(sign_in.user_id).as_deref() {
            Some(id) => (
                resolve(PROVIDER, AuthoritativeIdKind::OpaqueId, id),
                resolve_history(PROVIDER, Some((AuthoritativeIdKind::OpaqueId, id))),
            ),
            None => (
                Err(AccountScopeError::NoTrustedEvidence),
                Err(AccountScopeError::NoTrustedEvidence),
            ),
        };
        Self {
            email: text(sign_in.email),
            account_scope,
            history_scope,
        }
    }

    fn cache_binding(&self) -> Option<ProviderCacheBinding> {
        self.account_scope
            .as_ref()
            .ok()
            .cloned()
            .map(ProviderCacheBinding::primary)
    }
}

// ── What it says ─────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanUsage {
    status: String,
    #[serde(default)]
    plan: Option<String>,
    #[serde(default)]
    period: Option<String>,
    #[serde(default)]
    used_percent: Option<f64>,
    #[serde(default)]
    resets_at: Option<String>,
}

fn read_answer(answer: Result<Answer, NoAnswer>, account: Account, now: DateTime<Utc>) -> CliLoad {
    let terminal = |display| CliLoad::Failed(ProviderFetchFailure::terminal(display));
    let transient = |category| {
        CliLoad::Failed(ProviderFetchFailure::transient(
            RETRYING,
            account.cache_binding(),
            SafeTransportDiagnostic::of(category),
        ))
    };
    let answer = match answer {
        Ok(answer) => answer,
        Err(NoAnswer::TimedOut) => return transient(TransportCategory::Timeout),
        Err(NoAnswer::NotStarted) => return terminal(UNREADABLE),
    };
    if answer.status != Some(0) {
        // A failure is text on stderr with nothing on stdout. The guide gives
        // the first text in full and describes the second as "you are not
        // signed in"; anything else may pass by itself.
        let said = String::from_utf8_lossy(&answer.stderr);
        return if said.contains("can't show your plan's usage here") {
            CliLoad::NotAnswered
        } else if said.contains("signed in") || said.contains("grok login") {
            terminal(SIGNED_OUT)
        } else {
            transient(TransportCategory::Request)
        };
    }
    let Ok(usage) = serde_json::from_slice::<PlanUsage>(&answer.stdout) else {
        return terminal(UNREADABLE);
    };
    if usage.status != "ok" {
        return terminal(NO_QUOTA);
    }
    let Some(window) = plan_window(&usage, now) else {
        return terminal(UNREADABLE);
    };
    let plan = usage
        .plan
        .as_deref()
        .map(clean_plan)
        .filter(|plan| !plan.is_empty());
    CliLoad::Ready(GrokData {
        source: "cli",
        identity: (account.email.is_some() || plan.is_some()).then(|| AgentIdentity {
            email: account.email.clone(),
            plan,
        }),
        cache_binding: account.cache_binding(),
        account_scope: account.account_scope,
        history_scope: Some(account.history_scope),
        windows: vec![window],
    })
}

/// The card ids of the named periods are those of the 1.x meters, so a window
/// chosen for the menu bar stays chosen after the move to 2.x.
fn plan_window(usage: &PlanUsage, now: DateTime<Utc>) -> Option<UsageWindow> {
    let used = usage.used_percent?;
    // A time that cannot be read, or that has passed, is not evidence about now.
    let resets_at = match usage.resets_at.as_deref() {
        None => None,
        Some(text) => Some(parse_datetime(text).filter(|reset| *reset > now)?),
    };
    let (label, card, pace) = match usage.period.as_deref() {
        Some("weekly") => (
            "Weekly",
            crate::agent_grok::WEEKLY_WINDOW_KEY,
            WEEKLY_PACE_KEY,
        ),
        Some("monthly") => (
            "Monthly",
            crate::agent_grok::MONTHLY_WINDOW_KEY,
            MONTHLY_PACE_KEY,
        ),
        _ => ("Included", OTHER_WINDOW_KEY, OTHER_WINDOW_KEY),
    };
    // A week has a declared length, a month does not. The length counts only
    // while the allowance is in use and its week has begun by this clock (the
    // same rule as for Perplexity and agy).
    let contract = (pace == WEEKLY_PACE_KEY
        && used > 0.0
        && resets_at.is_some_and(|reset| reset.timestamp() - WEEK <= now.timestamp()))
    .then(|| DurationEvidence::contract(WEEK));
    UsageWindow::try_from_provider_used_percent(label.to_string(), used, resets_at, now)
        .map(|window| window.with_identity(card, Some(pace.to_string()), None, contract))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    /// What a 2.x CLI printed in a public report, with the guide's fields.
    const REPORTED: &str = r#"{"status":"ok","plan":"Super","period":"weekly",
        "usedPercent":68.31,"resetsAt":"2026-12-08T01:56:22Z",
        "payAsYouGo":{"mode":"unlimited","usedCents":0},"partialFailure":null}"#;
    /// What 1.0.122 printed on stderr, with exit status 1, while it worked the
    /// 1.x way.
    const ON_SCREEN_ONLY: &str = "Error: `grok usage` can't show your plan's usage here yet. \
        Run /usage inside grok instead.\n";

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 5, 8, 0, 0).unwrap()
    }

    fn account(user_id: Option<&str>) -> Account {
        Account::of(
            SignIn {
                user_id: user_id.map(str::to_string),
                email: Some(" a@example.com ".to_string()),
            },
            |provider, _, id| Ok(AccountScope::for_test(&format!("{provider}:{id}"))),
            |provider, id| {
                let (_, id) = id.expect("an owner");
                Ok(HistoryScope::for_test(&format!("{provider}:{id}")))
            },
        )
    }

    fn exit(status: i32, stdout: &str, stderr: &str) -> Result<Answer, NoAnswer> {
        Ok(Answer {
            status: Some(status),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        })
    }

    fn read(answer: Result<Answer, NoAnswer>) -> CliLoad {
        read_answer(answer, account(Some("one")), now())
    }

    fn ready(stdout: &str) -> GrokData {
        match read(exit(0, stdout, "")) {
            CliLoad::Ready(data) => data,
            _ => panic!("no numbers in {stdout}"),
        }
    }

    fn terminal(load: CliLoad) -> String {
        match load {
            CliLoad::Failed(ProviderFetchFailure::Terminal { display }) => display,
            _ => panic!("expected a terminal failure"),
        }
    }

    fn plan(period: &str, used: &str, resets_at: &str) -> String {
        format!(
            r#"{{"status":"ok","plan":null,"period":{period},"usedPercent":{used},"resetsAt":{resets_at}}}"#
        )
    }

    #[test]
    fn reads_the_reported_answer() {
        let data = ready(REPORTED);
        assert_eq!(data.source, "cli");
        let identity = data.identity.unwrap();
        assert_eq!(identity.plan.as_deref(), Some("Super"));
        assert_eq!(identity.email.as_deref(), Some("a@example.com"));
        assert_eq!(data.windows.len(), 1);
        let window = &data.windows[0];
        assert_eq!(window.label_for_test(), "Weekly");
        assert!((window.remaining_for_test() - 31.69).abs() < 1e-9);
        assert!(window
            .resets_at_for_test()
            .is_some_and(|reset| reset.starts_with("2026-12-08T01:56:22")));
        assert_eq!(window.duration_seconds_for_test(), Some(WEEK));
        assert_eq!(window.pace_window_key_for_test(), Some(WEEKLY_PACE_KEY));
    }

    #[test]
    fn each_period_has_its_own_card_and_history() {
        let reset = r#""2026-12-20T00:00:00Z""#;
        for (period, label, card, pace) in [
            (
                r#""weekly""#,
                "Weekly",
                "billing.weekly.v1",
                "plan.weekly.v1",
            ),
            (
                r#""monthly""#,
                "Monthly",
                "billing.monthly.v1",
                "plan.monthly.v1",
            ),
            ("null", "Included", "plan.other.v1", "plan.other.v1"),
        ] {
            let data = ready(&plan(period, "5", reset));
            let window = &data.windows[0];
            assert_eq!(window.label_for_test(), label);
            assert_eq!(window.card_id_for_test(), card);
            assert_eq!(window.pace_window_key_for_test(), Some(pace));
            // Fifteen days away: no week that ends there has begun.
            assert_eq!(window.duration_seconds_for_test(), None, "{period}");
        }
    }

    #[test]
    fn nothing_used_yet_is_a_full_allowance() {
        for used in ["0", "0.0"] {
            let data = ready(&plan(r#""weekly""#, used, "null"));
            assert_eq!(data.windows[0].remaining_for_test(), 100.0);
            assert_eq!(data.windows[0].resets_at_for_test(), None);
            assert_eq!(data.windows[0].duration_seconds_for_test(), None);
        }
        // With a reset already named: the week counts from its first use.
        let data = ready(&plan(r#""weekly""#, "0", r#""2026-12-08T01:56:22Z""#));
        assert!(data.windows[0].resets_at_for_test().is_some());
        assert_eq!(data.windows[0].duration_seconds_for_test(), None);
    }

    #[test]
    fn a_part_that_could_not_be_read_does_not_hide_the_number() {
        let data = ready(
            r#"{"status":"ok","period":"weekly","usedPercent":12.5,"partialFailure":"payAsYouGo"}"#,
        );
        assert_eq!(data.windows[0].remaining_for_test(), 87.5);
    }

    #[test]
    fn an_answer_without_a_usable_number_is_an_error() {
        let weekly = r#""weekly""#;
        for body in [
            plan(weekly, "null", "null"),
            plan(weekly, "101", "null"),
            plan(weekly, "-1", "null"),
            plan(weekly, r#""5""#, "null"),
            plan(weekly, "5", r#""2026-12-05T07:59:59Z""#),
            plan(weekly, "5", r#""soon""#),
            r#"{"usedPercent":5}"#.to_string(),
            "not json".to_string(),
            String::new(),
        ] {
            assert_eq!(terminal(read(exit(0, &body, ""))), UNREADABLE, "{body}");
        }
        assert_eq!(terminal(read(Err(NoAnswer::NotStarted))), UNREADABLE);
    }

    #[test]
    fn a_sign_in_without_a_plan_quota_says_so() {
        for status in [
            "managedByTeam",
            "apiKey",
            "modelEndpoint",
            "selfMetered",
            "noBillingData",
        ] {
            let body = format!(r#"{{"status":"{status}"}}"#);
            assert_eq!(terminal(read(exit(0, &body, ""))), NO_QUOTA, "{status}");
        }
    }

    #[test]
    fn a_cli_that_answers_only_on_screen_is_told_from_one_that_failed() {
        assert!(matches!(
            read(exit(1, "", ON_SCREEN_ONLY)),
            CliLoad::NotAnswered
        ));
        for said in [
            "Error: you are not signed in",
            "Run `grok login` to sign in again.",
        ] {
            assert_eq!(terminal(read(exit(1, "", said))), SIGNED_OUT, "{said}");
        }
    }

    #[test]
    fn a_failure_that_may_pass_keeps_the_account_it_belongs_to() {
        let killed = Ok(Answer {
            status: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
        });
        let service = "Grok's background service can't report usage yet";
        for (answer, category) in [
            (exit(1, "", service), TransportCategory::Request),
            // The status decides, not the text of a success.
            (exit(1, REPORTED, ""), TransportCategory::Request),
            (killed, TransportCategory::Request),
            (Err(NoAnswer::TimedOut), TransportCategory::Timeout),
        ] {
            match read(answer) {
                CliLoad::Failed(ProviderFetchFailure::Transient {
                    display,
                    attempt_binding,
                    transport_diagnostic,
                }) => {
                    assert_eq!(display, RETRYING);
                    let scope = AccountScope::for_test("grok:one");
                    assert_eq!(attempt_binding, Some(ProviderCacheBinding::primary(scope)));
                    assert_eq!(transport_diagnostic, SafeTransportDiagnostic::of(category));
                }
                _ => panic!("expected {category:?}"),
            }
        }
    }

    #[test]
    fn the_user_id_names_the_account_and_its_history() {
        let named = account(Some(" one "));
        assert_eq!(named.account_scope, Ok(AccountScope::for_test("grok:one")));
        assert_eq!(named.history_scope, Ok(HistoryScope::for_test("grok:one")));
        for missing in [None, Some(" ")] {
            let unnamed = account(missing);
            assert!(unnamed.cache_binding().is_none());
            assert_eq!(
                unnamed.history_scope,
                Err(AccountScopeError::NoTrustedEvidence)
            );
        }
    }

    #[test]
    fn a_run_asks_one_question_and_sets_nothing() {
        let command = command(Path::new("/opt/grok/bin/grok"));
        let command = command.as_std();
        assert_eq!(command.get_args().collect::<Vec<_>>(), ["usage", "--json"]);
        assert_eq!(command.get_current_dir(), Some(Path::new("/opt/grok/bin")));
        assert_eq!(command.get_envs().count(), 0);
    }

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("syrtis-grok-cli-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("bin")).unwrap();
            Self(path)
        }

        fn auth(&self, body: &str) -> Option<SignIn> {
            let path = self.0.join("auth.json");
            std::fs::write(&path, body).unwrap();
            sign_in(&path)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn only_the_new_entry_is_a_2x_sign_in() {
        let home = Home::new("auth");
        assert!(sign_in(&home.0.join("auth.json")).is_none());
        let older = r#""https://auth.x.ai::id": {"key": "a", "user_id": "old", "email": "b"}"#;
        let found = home
            .auth(&format!(
                r#"{{{older}, "cursor::session": {{"key": "k", "user_id": "new", "email": null}}}}"#
            ))
            .unwrap();
        assert_eq!(found.user_id.as_deref(), Some("new"));
        assert_eq!(found.email, None);
        for body in [
            format!("{{{older}}}"),
            r#"{"cursor::session": null}"#.to_string(),
            "[]".to_string(),
            "not json".to_string(),
        ] {
            assert!(home.auth(&body).is_none(), "{body}");
        }
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use std::os::unix::fs::{symlink, PermissionsExt};

        fn program(home: &Home, script: &str) {
            let file = home.0.join("grok-2.0.31");
            std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            symlink(&file, home.0.join("bin/grok")).unwrap();
        }

        #[tokio::test]
        async fn the_linked_program_is_run_and_its_answer_read() {
            let home = Home::new("run");
            assert!(installed_cli(&home.0).is_none());
            program(
                &home,
                "[ \"$1 $2 $#\" = 'usage --json 2' ] || exit 9\necho '{\"status\":\"apiKey\"}'",
            );
            let executable = installed_cli(&home.0).unwrap();
            let answer = run_within(command(&executable), RUN_TIMEOUT).await;
            assert_eq!(terminal(read(answer)), NO_QUOTA);
        }

        #[tokio::test]
        async fn a_program_that_does_not_end_is_given_up() {
            let home = Home::new("stuck");
            program(&home, "exec sleep 30");
            let executable = installed_cli(&home.0).unwrap();
            let answer = run_within(command(&executable), Duration::from_millis(200)).await;
            assert_eq!(answer.unwrap_err(), NoAnswer::TimedOut);
        }
    }

    /// Both apps show these texts through their string tables, by the text itself.
    #[test]
    fn what_the_card_says_has_translations() {
        let texts = [
            RETRYING,
            SIGNED_OUT,
            NO_QUOTA,
            UNREADABLE,
            NOT_ANSWERED,
            "Weekly",
            "Monthly",
            "Included",
        ];
        for table in [
            include_str!(
                "../../../Sources/Syrtis/Resources/Localizations/zh-Hant.lproj/Localizable.strings"
            ),
            include_str!(
                "../../../Sources/Syrtis/Resources/Localizations/zh-Hans.lproj/Localizable.strings"
            ),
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
}
