//! Which account one `agy` run was signed in to, read from the log of that run.
//!
//! `agy --print /usage` answers with the quota and says nothing about whose it
//! is, so its readings could not be recorded for anyone and the card had no pace
//! (#667). agy does name the account in its own log, once it has authenticated:
//!
//! ```text
//! I1226 20:45:14.403658 53 server_oauth.go:408] OAuth: authenticated successfully as user@example.com
//! ```
//!
//! `--log-file` puts the log of one run where Syrtis asks for it, so the line
//! belongs to the run whose quota is shown, and not to another agy session.
//! Measured with agy 1.6.4 on macOS: the line is there once per run, also in the
//! 30 newest logs of other sessions (1.6.3 and 1.6.4), and the log of a quota run
//! holds no token. Syrtis reads that one line and deletes the log.
//!
//! The wording is not an interface agy promises to keep. When the line is
//! missing, twice with different accounts, or not an address, the run has no
//! account and the card has no pace, as before: never a wrong one.
//!
//! One file for both apps: the Windows crate includes it by path.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

/// The option. Not known to every agy: see `run_with_log`.
pub(crate) const LOG_FILE_OPTION: &str = "--log-file";

const ACCOUNT_LINE: &str = "] OAuth: authenticated successfully as ";
const FOLDER_PREFIX: &str = "syrtis-agy-";
const LOG_NAME: &str = "run.log";
/// A quota run writes about 16 KB, with the line in the first few.
const READ_CAP: u64 = 1 << 20;
/// Longest address RFC 5321 allows in a path.
const ADDRESS_CAP: usize = 254;
/// A folder this old is a leftover: a run ends after 35 s at the latest.
const LEFTOVER_AGE: Duration = Duration::from_secs(60 * 60);

/// Set for the rest of the process once an agy ended without writing the log it
/// was asked for: a version that does not know the option.
static OPTION_REFUSED: AtomicBool = AtomicBool::new(false);
static COUNTER: AtomicU32 = AtomicU32::new(0);

/// A folder of one run, for this user only, holding agy's log. Deleted on drop.
pub(crate) struct RunLog {
    folder: PathBuf,
    refused: &'static AtomicBool,
}

/// Runs agy with a log and returns its output with the account of that run.
///
/// An agy that does not know the option stops at once, before it writes any log.
/// It is then run again without the option, and when that works the option stays
/// out for the rest of the process. `ended` says whether a failure is a run that
/// ended by itself: one that never started, was killed or ran out of time says
/// nothing about the option.
pub(crate) async fn run_with_log<T, E, Run, RunFuture>(
    log: Option<RunLog>,
    run: Run,
    ended: impl FnOnce(&E) -> bool,
) -> Result<(T, Option<String>), E>
where
    Run: Fn(Option<PathBuf>) -> RunFuture,
    RunFuture: std::future::Future<Output = Result<T, E>>,
{
    let Some(log) = log else {
        return run(None).await.map(|output| (output, None));
    };
    match run(Some(log.path())).await {
        Ok(output) => Ok((output, log.account())),
        Err(failure) if ended(&failure) && !log.path().exists() => {
            let output = run(None).await?;
            log.refused.store(true, Ordering::Relaxed);
            Ok((output, None))
        }
        Err(failure) => Err(failure),
    }
}

impl RunLog {
    /// `None` when agy refused the option before, or when no folder could be
    /// made: the run then goes without a log, and without an account.
    pub(crate) fn for_next_run() -> Option<Self> {
        Self::create_in(&std::env::temp_dir(), &OPTION_REFUSED)
    }

    fn create_in(parent: &Path, refused: &'static AtomicBool) -> Option<Self> {
        if refused.load(Ordering::Relaxed) {
            return None;
        }
        remove_leftovers(parent);
        // `create` fails when the name exists, so a folder or link that someone
        // else put there is never used; the next name is tried instead.
        (0..8).find_map(|_| {
            let number = COUNTER.fetch_add(1, Ordering::Relaxed);
            let folder = parent.join(format!("{FOLDER_PREFIX}{}-{number}", std::process::id()));
            // Not `then_some`: that would make a `RunLog` of a folder that is not
            // ours, and dropping it deletes the folder.
            private_folder(&folder).then(|| Self { folder, refused })
        })
    }

    fn path(&self) -> PathBuf {
        self.folder.join(LOG_NAME)
    }

    /// The account agy authenticated as in this run.
    fn account(&self) -> Option<String> {
        let mut bytes = Vec::new();
        fs::File::open(self.path())
            .ok()?
            .take(READ_CAP)
            .read_to_end(&mut bytes)
            .ok()?;
        account_in(&String::from_utf8_lossy(&bytes))
    }
}

impl Drop for RunLog {
    fn drop(&mut self) {
        // Windows refuses while a killed agy still holds the file; the next
        // run's `remove_leftovers` gets that one.
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn private_folder(folder: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new().mode(0o700).create(folder).is_ok()
    }
    // The temp folder is inside the user's profile there.
    #[cfg(not(unix))]
    {
        fs::create_dir(folder).is_ok()
    }
}

/// Folders of runs that a crash or a locked file left behind. The name alone does
/// not make a folder ours: one that holds anything but a log stays as it is.
fn remove_leftovers(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(FOLDER_PREFIX));
        // `DirEntry::metadata` does not follow a link.
        let old = ours
            && entry.metadata().is_ok_and(|metadata| {
                metadata.is_dir()
                    && metadata
                        .modified()
                        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > LEFTOVER_AGE))
            });
        if old {
            let only_a_log = fs::read_dir(entry.path()).is_ok_and(|mut held| {
                held.all(|file| file.is_ok_and(|file| file.file_name() == LOG_NAME))
            });
            if only_a_log {
                let _ = fs::remove_file(entry.path().join(LOG_NAME));
                let _ = fs::remove_dir(entry.path());
            }
        }
    }
}

fn account_in(log: &str) -> Option<String> {
    let mut found: Option<&str> = None;
    for line in log.lines() {
        let Some((_, address)) = line.split_once(ACCOUNT_LINE) else {
            continue;
        };
        let address = address.trim();
        if !is_address(address) || found.is_some_and(|known| !known.eq_ignore_ascii_case(address)) {
            return None;
        }
        found = Some(address);
    }
    found.map(str::to_string)
}

/// Enough to tell an address from other text. It is shown on the card and keys
/// the pace history, so anything unexpected counts as no account.
fn is_address(text: &str) -> bool {
    let Some((name, domain)) = text.split_once('@') else {
        return false;
    };
    !name.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && text.len() <= ADDRESS_CAP
        && text.matches('@').count() == 1
        && !text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "<>\"',;:()[]\\".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines of a real quota run (agy 1.6.4, 2026-12-26), with the address replaced.
    const RUN: &str = "\
W1226 20:45:14.106481 41 cache.go:303] Cache(userInfo): Singleflight refresh failed: error getting token source: You are not logged into Antigravity.
I1226 20:45:14.370440 1 printmode.go:430] Print mode: not authenticated, trying silent auth
I1226 20:45:14.403300 53 keyring.go:51] keyringAuth: loaded unified token (scopeSet=consumer), expiry=2026-12-26 21:36:36.546417 +0800 CST expired=false
I1226 20:45:14.403582 53 auth.go:187] ChainedAuth: authenticated via keyring (effective: keyring)
I1226 20:45:14.403619 53 server_oauth.go:390] applyAuthResult: email=user@example.com, authMethod=consumer, quotaProject=
I1226 20:45:14.403658 53 server_oauth.go:408] OAuth: authenticated successfully as user@example.com
";

    fn line(address: &str) -> String {
        format!("I1226 20:45:14.403658 53 server_oauth.go:408] OAuth: authenticated successfully as {address}\n")
    }

    struct Parent(PathBuf);
    impl Parent {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "agy-run-log-test-{name}-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
        fn entries(&self) -> usize {
            fs::read_dir(&self.0).unwrap().count()
        }
    }
    impl Drop for Parent {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_account_is_the_one_the_run_authenticated_as() {
        assert_eq!(account_in(RUN).as_deref(), Some("user@example.com"));
        // agy can authenticate again in the same run.
        let twice = format!("{RUN}{}", line("User@Example.com"));
        assert_eq!(account_in(&twice).as_deref(), Some("User@Example.com"));
        // Windows line ends.
        assert_eq!(
            account_in(&RUN.replace('\n', "\r\n")).as_deref(),
            Some("user@example.com")
        );
    }

    #[test]
    fn a_log_that_does_not_name_exactly_one_account_names_none() {
        for (case, log) in [
            ("empty", String::new()),
            (
                "never authenticated",
                RUN.lines().take(2).collect::<Vec<_>>().join("\n"),
            ),
            (
                "only the other line",
                RUN.replace("authenticated successfully", "done"),
            ),
            (
                "two accounts",
                format!("{RUN}{}", line("other@example.com")),
            ),
            ("no address", line("consumer")),
            ("nothing after it", line("")),
            ("more than an address", line("user@example.com, project=x")),
            ("markup", line("<user@example.com>")),
            ("no domain", line("user@localhost")),
            ("two at signs", line("a@b@example.com")),
            (
                "too long",
                line(&format!("{}@example.com", "a".repeat(ADDRESS_CAP))),
            ),
            // The words inside another message, such as a prompt in the log.
            (
                "not a log line",
                "OAuth: authenticated successfully as user@example.com".into(),
            ),
        ] {
            assert_eq!(account_in(&log), None, "{case}");
        }
    }

    /// A flag of its own per test: the process-wide one would turn the option
    /// off for the tests that run beside it.
    fn flag() -> &'static AtomicBool {
        Box::leak(Box::new(AtomicBool::new(false)))
    }

    #[derive(Debug, PartialEq)]
    enum Failure {
        Ended,
        TimedOut,
    }

    /// Runs with a fake agy, which gets the log path and answers with the
    /// number of runs so far. Returns the result, the runs with and without a
    /// log, and whether the option is off afterwards.
    async fn fake_agy(
        parent: &Parent,
        agy: impl Fn(Option<&Path>) -> Result<(), Failure>,
    ) -> (Result<(u32, Option<String>), Failure>, (u32, u32), bool) {
        let refused = flag();
        let (with, without) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let result = run_with_log(
            RunLog::create_in(&parent.0, refused),
            |log| {
                let count = if log.is_some() { &with } else { &without };
                count.set(count.get() + 1);
                let output = agy(log.as_deref()).map(|()| with.get() + without.get());
                async move { output }
            },
            |failure| *failure == Failure::Ended,
        )
        .await;
        assert_eq!(parent.entries(), 0, "no log is left behind");
        let off = RunLog::create_in(&parent.0, refused).is_none();
        (result, (with.get(), without.get()), off)
    }

    #[tokio::test]
    async fn the_account_comes_with_the_output_of_the_same_run() {
        let parent = Parent::new("run");
        let writes = |text: &'static str| {
            move |log: Option<&Path>| {
                fs::write(log.expect("a log is asked for"), text).unwrap();
                Ok(())
            }
        };
        assert_eq!(
            fake_agy(&parent, writes(RUN)).await,
            (Ok((1, Some("user@example.com".into()))), (1, 0), false)
        );
        // The quota still counts when the log says nothing.
        assert_eq!(
            fake_agy(&parent, writes("")).await,
            (Ok((1, None)), (1, 0), false)
        );
    }

    #[tokio::test]
    async fn an_agy_without_the_option_runs_again_without_it() {
        let parent = Parent::new("refused");
        let old_agy = |log: Option<&Path>| {
            if log.is_some() {
                Err(Failure::Ended)
            } else {
                Ok(())
            }
        };
        assert_eq!(
            fake_agy(&parent, old_agy).await,
            (Ok((2, None)), (1, 1), true)
        );
    }

    #[tokio::test]
    async fn the_option_stays_when_agy_fails_without_it_too() {
        let parent = Parent::new("both-fail");
        let broken = |_: Option<&Path>| Err(Failure::Ended);
        assert_eq!(
            fake_agy(&parent, broken).await,
            (Err(Failure::Ended), (1, 1), false)
        );
    }

    #[tokio::test]
    async fn a_failure_that_is_not_about_the_option_is_not_repeated() {
        let parent = Parent::new("failed");
        // It wrote its log, so it knows the option: a second run could open
        // another sign-in page.
        let signed_out = |log: Option<&Path>| {
            fs::write(log.expect("one run, with a log"), "not logged in").unwrap();
            Err(Failure::Ended)
        };
        assert_eq!(
            fake_agy(&parent, signed_out).await,
            (Err(Failure::Ended), (1, 0), false)
        );
        let slow = |_: Option<&Path>| Err(Failure::TimedOut);
        assert_eq!(
            fake_agy(&parent, slow).await,
            (Err(Failure::TimedOut), (1, 0), false)
        );
    }

    #[test]
    fn a_run_log_is_private_and_goes_away_with_the_run() {
        let parent = Parent::new("drop");
        let log = RunLog::create_in(&parent.0, flag()).unwrap();
        assert_eq!(log.account(), None, "no log yet");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&log.folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        fs::write(log.path(), RUN).unwrap();
        assert_eq!(log.account().as_deref(), Some("user@example.com"));
        let other = RunLog::create_in(&parent.0, flag()).unwrap();
        assert_ne!(other.path(), log.path());
        drop((log, other));
        assert_eq!(parent.entries(), 0);
    }

    #[test]
    fn a_folder_that_exists_is_neither_used_nor_deleted() {
        let parent = Parent::new("taken");
        let next = COUNTER.load(Ordering::Relaxed);
        // More than the tests that run beside this one can use up.
        let taken: Vec<PathBuf> = (next..next + 500)
            .map(|number| {
                let folder = format!("{FOLDER_PREFIX}{}-{number}", std::process::id());
                parent.0.join(folder)
            })
            .collect();
        for folder in &taken {
            fs::create_dir(folder).unwrap();
        }
        assert!(RunLog::create_in(&parent.0, flag()).is_none());
        assert!(taken.iter().all(|folder| folder.exists()));
    }

    #[test]
    fn only_old_folders_of_ours_are_cleared() {
        let parent = Parent::new("leftovers");
        let old = std::time::SystemTime::now() - LEFTOVER_AGE - Duration::from_secs(60);
        for name in [
            "syrtis-agy-1-1",
            "syrtis-agy-1-2",
            "syrtis-agy-notes",
            "someone-else",
        ] {
            fs::create_dir(parent.0.join(name)).unwrap();
            fs::write(parent.0.join(name).join(LOG_NAME), RUN).unwrap();
        }
        fs::write(parent.0.join("syrtis-agy-notes/notes.txt"), "mine").unwrap();
        for name in ["syrtis-agy-1-1", "syrtis-agy-notes", "someone-else"] {
            let folder = open_folder(&parent.0.join(name));
            folder.set_modified(old).unwrap();
        }
        remove_leftovers(&parent.0);
        let left = |name: &str| parent.0.join(name).exists();
        assert!(!left("syrtis-agy-1-1"), "old and ours");
        assert!(left("syrtis-agy-1-2"), "a run may still be using it");
        assert!(left("syrtis-agy-notes/notes.txt"), "not a run's folder");
        assert!(left("syrtis-agy-notes/run.log"));
        assert!(left("someone-else/run.log"));
    }

    /// A folder handle that may change its times.
    fn open_folder(path: &Path) -> fs::File {
        #[cfg(not(windows))]
        {
            fs::File::open(path).unwrap()
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            fs::OpenOptions::new()
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)
                .unwrap()
        }
    }
}
