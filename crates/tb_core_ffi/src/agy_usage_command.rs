//! Which command asks `agy` for the quota.
//!
//! `agy usage --json` is the one Google documents for scripts, from 1.5.22 on.
//! An older agy gets `agy --print /usage`, which answers the same: measured with
//! agy 1.6.4, both print the same JSON structure. The version is asked first,
//! because what an older agy does with a subcommand it does not know was not
//! measured, and it could open its interactive screen.
//!
//! One file for both apps: the Windows crate includes it by path.

use crate::agy_run_log::LOG_FILE_OPTION;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

pub(crate) const VERSION_ARGUMENT: &str = "--version";
/// `agy --version` took 0.1 to 0.3 s on a Mac and a Windows PC. When it takes
/// longer than this the version counts as unknown.
pub(crate) const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// The first version with `agy usage`.
const USAGE_SINCE: (u32, u32, u32) = (1, 5, 22);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UsageCommand {
    /// `agy usage --json`
    Usage,
    /// `agy --print /usage --output-format json`
    Print,
}

/// The answer for one agy file. An update replaces the file, so its size or time
/// changes and the version is asked again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Known {
    executable: PathBuf,
    modified: SystemTime,
    size: u64,
    command: UsageCommand,
}

static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

impl UsageCommand {
    /// The command for the agy at `executable`. `ask_version` runs
    /// `agy --version` and returns what it printed; it is not called again while
    /// the file stays the same.
    pub(crate) async fn of<Ask, AskFuture>(executable: &Path, ask_version: Ask) -> Self
    where
        Ask: FnOnce() -> AskFuture,
        AskFuture: std::future::Future<Output = Option<Vec<u8>>>,
    {
        Self::of_in(&KNOWN, executable, ask_version).await
    }

    async fn of_in<Ask, AskFuture>(
        known: &Mutex<Option<Known>>,
        executable: &Path,
        ask_version: Ask,
    ) -> Self
    where
        Ask: FnOnce() -> AskFuture,
        AskFuture: std::future::Future<Output = Option<Vec<u8>>>,
    {
        let file = std::fs::metadata(executable)
            .and_then(|metadata| Ok((metadata.modified()?, metadata.len())))
            .ok();
        if let Some((modified, size)) = file {
            let known = known
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(known) = known.as_ref().filter(|known| {
                known.executable == executable && known.modified == modified && known.size == size
            }) {
                return known.command;
            }
        }
        let Some(version) = ask_version().await.as_deref().and_then(version_in) else {
            // Not kept: the next poll asks again.
            return Self::Print;
        };
        let command = if version >= USAGE_SINCE {
            Self::Usage
        } else {
            Self::Print
        };
        if let Some((modified, size)) = file {
            *known
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Known {
                executable: executable.to_path_buf(),
                modified,
                size,
                command,
            });
        }
        command
    }

    pub(crate) fn arguments(self, log: Option<&Path>) -> Vec<OsString> {
        let log = log.map(|log| [OsString::from(LOG_FILE_OPTION), log.into()]);
        let log = log.into_iter().flatten();
        match self {
            // The option belongs to agy, not to the subcommand: after `usage` it
            // is refused.
            Self::Usage => log.chain(["usage", "--json"].map(OsString::from)).collect(),
            Self::Print => [
                "--print",
                "/usage",
                "--output-format",
                "json",
                "--print-timeout",
                "30s",
            ]
            .map(OsString::from)
            .into_iter()
            .chain(log)
            .collect(),
        }
    }
}

/// `1.6.4`, and nothing else in the output. Any other text is an unknown version.
fn version_in(output: &[u8]) -> Option<(u32, u32, u32)> {
    let mut parts = std::str::from_utf8(output).ok()?.trim().split('.');
    let mut number = || {
        let part = parts.next()?;
        part.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    let version = (number()?, number()?, number()?);
    parts.next().is_none().then_some(version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Agy(PathBuf);
    impl Agy {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "agy-usage-command-test-{name}-{}",
                std::process::id()
            ));
            std::fs::write(&path, "agy").unwrap();
            Self(path)
        }
    }
    impl Drop for Agy {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    async fn command(
        known: &Mutex<Option<Known>>,
        agy: &Path,
        asked: &AtomicU32,
        answer: Option<&str>,
    ) -> UsageCommand {
        UsageCommand::of_in(known, agy, || async {
            asked.fetch_add(1, Ordering::Relaxed);
            answer.map(|answer| answer.as_bytes().to_vec())
        })
        .await
    }

    #[test]
    fn only_a_plain_version_is_read() {
        assert_eq!(version_in(b"1.6.4\n"), Some((1, 6, 4)));
        assert_eq!(version_in(b"1.5.25\r\n"), Some((1, 5, 25)));
        for other in [
            "",
            "1.6",
            "1.6.4.1",
            "1.6.x",
            "1.6.",
            "+1.6.4",
            "agy 1.6.4",
            "1.6.4-beta",
            "1.6.99999999999",
        ] {
            assert_eq!(version_in(other.as_bytes()), None, "{other:?}");
        }
    }

    #[tokio::test]
    async fn the_documented_command_is_for_the_versions_that_have_it() {
        for (answer, expected) in [
            (Some("1.5.21\n"), UsageCommand::Print),
            (Some("1.5.22\n"), UsageCommand::Usage),
            (Some("1.6.4\n"), UsageCommand::Usage),
            (Some("1.10.0\n"), UsageCommand::Usage),
            (Some("2.0.0\n"), UsageCommand::Usage),
            (Some("0.9.30\n"), UsageCommand::Print),
            (Some("no version here"), UsageCommand::Print),
            (None, UsageCommand::Print),
        ] {
            let agy = Agy::new("versions");
            let got = command(&Mutex::new(None), &agy.0, &AtomicU32::new(0), answer).await;
            assert_eq!(got, expected, "{answer:?}");
        }
    }

    #[tokio::test]
    async fn the_version_is_asked_once_per_agy_file() {
        let (agy, other) = (Agy::new("once"), Agy::new("once-other"));
        let (known, asked) = (Mutex::new(None), AtomicU32::new(0));
        let time = |hours: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(hours * 3600);
        // Each step differs from the one before in one thing only: nothing, the
        // size (an agy that updated itself), the time, the path.
        for (path, text, modified, answer, expected, times_asked) in [
            (&agy.0, "agy", time(1), "1.5.0", UsageCommand::Print, 1),
            (&agy.0, "agy", time(1), "1.6.4", UsageCommand::Print, 1),
            (
                &agy.0,
                "newer agy",
                time(1),
                "1.6.4",
                UsageCommand::Usage,
                2,
            ),
            (
                &agy.0,
                "newer agy",
                time(2),
                "1.5.0",
                UsageCommand::Print,
                3,
            ),
            (
                &other.0,
                "newer agy",
                time(2),
                "1.6.4",
                UsageCommand::Usage,
                4,
            ),
        ] {
            std::fs::write(path, text).unwrap();
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(modified).unwrap();
            drop(file);
            assert_eq!(command(&known, path, &asked, Some(answer)).await, expected);
            assert_eq!(asked.load(Ordering::Relaxed), times_asked);
        }
    }

    #[tokio::test]
    async fn an_unknown_version_is_asked_again() {
        let agy = Agy::new("unknown");
        let (known, asked) = (Mutex::new(None), AtomicU32::new(0));
        assert_eq!(
            command(&known, &agy.0, &asked, None).await,
            UsageCommand::Print
        );
        assert_eq!(
            command(&known, &agy.0, &asked, Some("1.6.4")).await,
            UsageCommand::Usage
        );
        assert_eq!(asked.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn the_log_option_comes_before_the_subcommand() {
        let log = Path::new("run.log");
        assert_eq!(UsageCommand::Usage.arguments(None), ["usage", "--json"]);
        assert_eq!(
            UsageCommand::Usage.arguments(Some(log)),
            ["--log-file", "run.log", "usage", "--json"]
        );
        let print = [
            "--print",
            "/usage",
            "--output-format",
            "json",
            "--print-timeout",
            "30s",
        ];
        assert_eq!(UsageCommand::Print.arguments(None), print);
        assert_eq!(
            UsageCommand::Print.arguments(Some(log)),
            [&print[..], &["--log-file", "run.log"]].concat()
        );
    }
}
