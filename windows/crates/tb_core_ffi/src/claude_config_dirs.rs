//! Process-wide registry of the extra Claude config directories the user has
//! configured (`CLAUDE_CONFIG_DIR`-isolated accounts). Written by
//! `tb_set_claude_config_dirs`, read once per run by the Claude quota fetch.
//!
//! Each directory is one Claude card: its credential is read from, and once
//! expired renewed in, `<dir>\.credentials.json` only, its `accountKey` is the directory exactly as
//! registered, and its durable history is keyed on that exact string.
//!
//! A `RwLock` static rather than an env var: the process is resident and a
//! Settings edit must take effect without a restart.

use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, RwLock};

/// More directories than any realistic setup; each one costs a Claude request
/// per poll.
const MAX_CLAUDE_CONFIG_DIRS: usize = 8;

/// `(directories, generation)`. The generation moves on every successful
/// replace, so a Claude run can tell whether the registry changed while it was
/// in flight.
static CLAUDE_CONFIG_DIRS: LazyLock<RwLock<(Vec<String>, u64)>> =
    LazyLock::new(|| RwLock::new((Vec::new(), 0)));

/// Configured directories, in the order the user listed them, and the
/// registry generation they belong to. Empty by default: a process that never
/// calls the setter fetches only the primary (and, when signed in, Claude
/// Desktop).
pub(crate) fn snapshot() -> (Vec<String>, u64) {
    CLAUDE_CONFIG_DIRS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Accept only an absolute drive path (`C:\...` or `C:/...`). Verbatim
/// (`\\?\`), UNC, device (`\\.\`), drive-relative (`C:x`) and rooted (`\x`)
/// paths are refused; a mapped network drive is still a drive letter and is
/// accepted here, so its usage is scanned, but the credential read refuses
/// any directory not on a fixed drive (`agent_usage`,
/// `open_claude_config_dir_credentials`). Trailing separators are stripped; nothing
/// else is edited — no trimming, no case folding — so the registered string is
/// the identity.
///
/// A component is refused rather than repaired when Windows would resolve it
/// to something other than the directory the identity names, or cannot name
/// it at all: empty, `.` or `..`; ending in a space or a dot; containing
/// `: < > | ? * "` or a control character; or a reserved device name (`CON`,
/// `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`, any case, with or without
/// an extension).
///
/// Returns a fixed reason code on refusal; never the input.
///
/// Shared with the scan-root registry (`extra_scan_paths`), so both registries
/// apply one path rule.
pub(crate) fn normalize(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() {
        return Err("empty");
    }
    let bytes = raw.as_bytes();
    let is_separator = |c: char| c == '\\' || c == '/';
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !is_separator(bytes[2] as char)
    {
        return Err("unsupportedPath");
    }
    let body = raw[3..].trim_end_matches(is_separator);
    if body.is_empty() {
        return Err("rootDirectory");
    }
    if !body.split(is_separator).all(valid_component) {
        return Err("invalidComponent");
    }
    Ok(format!("{}{}", &raw[..3], body))
}

fn valid_component(component: &str) -> bool {
    const RESERVED: [&str; 4] = ["con", "prn", "aux", "nul"];
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let reserved = RESERVED.contains(&stem.as_str())
        || ((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() == 4
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    !component.is_empty()
        && component != "."
        && component != ".."
        && !component.ends_with(' ')
        && !component.ends_with('.')
        && !component
            .chars()
            .any(|c| c.is_control() || ":<>|?*\"".contains(c))
        && !reserved
}

/// Two spellings of one directory would be two cards writing two series for
/// one account. Windows paths are case-insensitive and accept either
/// separator, so duplicates are detected on a folded form; the stored string
/// stays exactly as given.
pub(crate) fn duplicate_key(dir: &str) -> String {
    dir.to_lowercase().replace('/', "\\")
}

/// The primary account's own config directory, `<home>\.claude`, folded like
/// [`duplicate_key`]. Its `.credentials.json` IS the primary's credential and
/// its transcripts are the primary's usage, so registering it as an extra
/// account would show the primary twice and, once its roots are excluded from
/// the primary window, hide the primary's own usage (security review R2).
fn default_config_dir_key(home: &std::path::Path) -> String {
    format!("{}\\.claude", home_key(home))
}

/// The home folder folded like [`duplicate_key`], without a trailing
/// separator, so `HOME=C:\Users\me\` matches as `C:\Users\me` does.
fn home_key(home: &std::path::Path) -> String {
    duplicate_key(&home.to_string_lossy())
        .trim_end_matches('\\')
        .to_string()
}

/// Whether `dir` (already normalized) is the primary's `<home>\.claude` or an
/// ancestor of it (the home directory, a drive folder above it). An ancestor
/// is refused too: the primary window excludes registered directories by
/// component prefix, so registering `C:\Users\x` would hide the primary's own
/// `C:\Users\x\.claude` usage, which is the harm R2 exists to prevent. Alias
/// forms a junction could create are not detected; literal and folded matches
/// are.
pub(crate) fn is_default_config_dir(dir: &str, home: Option<&std::path::Path>) -> bool {
    let Some(home) = home else {
        return false;
    };
    let base = default_config_dir_key(home);
    let key = duplicate_key(dir);
    key == base || base.starts_with(&format!("{key}\\"))
}

/// Whether `dir` is the primary's `<home>\.claude`, anything under it, or an
/// ancestor of it — the scan-root rule: the scan registry is handed
/// `<dir>\projects` and `<dir>\transcripts`, never the config directory
/// itself, and an ancestor root would both walk the whole profile and, once
/// excluded from the primary window, hide the primary's usage.
pub(crate) fn is_at_or_under_default_config_dir(dir: &str, home: Option<&std::path::Path>) -> bool {
    let Some(home) = home else {
        return false;
    };
    let base = default_config_dir_key(home);
    let key = duplicate_key(dir);
    is_default_config_dir(dir, Some(home)) || key.starts_with(&format!("{base}\\"))
}

/// `<config dir>\projects` of every `<home>\.cc-mirror` variant the engine
/// scans for the primary account, folded like [`duplicate_key`]: their usage is
/// the primary's, so an extra account there would take it out of the primary
/// window and show it on no card. Port of macOS `cc_mirror_roots`, a copy of
/// the engine's private `cc_mirror::discover_claude_project_roots`: a variant
/// counts when its `variant.json` parses (a wrong type in any field fails, as
/// in the engine) and that folder exists. Only roots under `<home>\.cc-mirror`
/// are taken; a `configDir` elsewhere is an ordinary config directory and may
/// be an account.
///
/// Reads the disk: `<home>\.cc-mirror` and each variant's `variant.json`, plus
/// one stat per root already known to lie under it, so a `configDir` naming a
/// network or WSL path is never touched. Once per list, not per entry.
fn cc_mirror_roots(home: &Path) -> Vec<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)]
    struct VariantFile {
        name: Option<String>,
        provider: Option<String>,
        provider_id: Option<String>,
        config_dir: Option<String>,
    }
    let mirror = home.join(".cc-mirror");
    let under = format!("{}\\", home_key(&mirror));
    let Ok(variants) = std::fs::read_dir(&mirror) else {
        return Vec::new();
    };
    variants
        .flatten()
        .filter_map(|entry| {
            let variant = entry.path();
            let raw = std::fs::read_to_string(variant.join("variant.json")).ok()?;
            let file: VariantFile = serde_json::from_str(&raw).ok()?;
            let config = match file.config_dir.as_deref().map(str::trim) {
                None | Some("") => variant.join("config"),
                Some(raw) => match raw.strip_prefix("~/") {
                    Some(rest) => home.join(rest),
                    // An absolute path replaces the variant folder.
                    None => variant.join(raw),
                },
            };
            let projects = lexical(&config.join("projects"));
            let key = duplicate_key(&projects.to_string_lossy());
            (key.starts_with(&under) && projects.is_dir()).then_some(key)
        })
        .collect()
}

/// `path` with `.` and `..` resolved without the disk, so
/// `<home>\.cc-mirror\v\..\..\work` does not count as under `.cc-mirror`.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            // `pop` keeps the root, so a `..` there stays there.
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Replace the whole registry from a JSON array of directory strings and
/// return the directories now registered. Full-replace, not merge: `[]`
/// clears every configured account. Malformed JSON leaves the registry
/// untouched.
///
/// The report names refused entries by index and fixed reason code only; the
/// input is never echoed back across the FFI.
pub(crate) fn set_from_json(raw: &str) -> Result<(serde_json::Value, Vec<String>), &'static str> {
    let input: Vec<String> = serde_json::from_str(raw).map_err(|_| "invalidJson")?;
    let (registered, refused) = register(&input, crate::user_home_dir().as_deref());
    let rejected: Vec<serde_json::Value> = refused
        .iter()
        .map(|(index, reason)| serde_json::json!({ "index": index, "reason": reason }))
        .collect();

    {
        let mut state = CLAUDE_CONFIG_DIRS
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.0 = registered.clone();
        state.1 = state.1.wrapping_add(1);
    }

    Ok((
        serde_json::json!({
            "registeredCount": registered.len(),
            "rejected": rejected,
        }),
        registered,
    ))
}

/// The registry's per-entry rule, in list order: which directories a replace
/// with `input` registers, and the index and fixed reason of each one it
/// refuses. Shared by [`set_from_json`] and [`validate`], so the pre-save
/// check gives the setter's answer for the config registry. Besides the path
/// rule: the home folder itself (`homeDirectory`) and the primary's `.claude`
/// or any folder above it (`defaultConfigDir`, security review R2); a folder
/// at, under or above a `.cc-mirror` root the primary scans
/// (`primaryScanRoot`, [`cc_mirror_roots`]); a folded duplicate; more than
/// eight. A directory nested in another is allowed (the
/// window_usage direct-children rule and macOS support it). This function
/// does not compare the `projects`/`transcripts` roots: [`validate`] refuses
/// roots that overlap another account's (`overlappingRoot`) before a save,
/// and the scan registry refuses them again when the pusher registers them.
/// Known gap, not handled here: an account's window is captured with the
/// account directory as home, and the engine also scans
/// `<home>\.claude\projects`, so an inner account at `<outer>\.claude` is
/// counted in both windows (read from the code, not measured; pre-existing;
/// deferred).
fn register(
    input: &[String],
    home: Option<&std::path::Path>,
) -> (Vec<String>, Vec<(usize, &'static str)>) {
    // Read the disk only when there is something to judge.
    let mirror_roots = home
        .filter(|_| !input.is_empty())
        .map(cc_mirror_roots)
        .unwrap_or_default();
    register_with(input, home, &mirror_roots)
}

/// [`register`] with the primary's `.cc-mirror` roots given.
fn register_with(
    input: &[String],
    home: Option<&std::path::Path>,
    mirror_roots: &[String],
) -> (Vec<String>, Vec<(usize, &'static str)>) {
    let mut registered: Vec<String> = Vec::new();
    let mut rejected: Vec<(usize, &'static str)> = Vec::new();
    for (index, raw_dir) in input.iter().enumerate() {
        let reason = match normalize(raw_dir) {
            Ok(dir) if is_home(&dir, home) => "homeDirectory",
            Ok(dir) if is_default_config_dir(&dir, home) => "defaultConfigDir",
            Ok(dir)
                if mirror_roots.iter().any(|root| {
                    let key = duplicate_key(&dir);
                    key == *root || crate::extra_scan_paths::overlaps(&key, root)
                }) =>
            {
                "primaryScanRoot"
            }
            Ok(dir)
                if registered
                    .iter()
                    .any(|existing| duplicate_key(existing) == duplicate_key(&dir)) =>
            {
                "duplicate"
            }
            Ok(_) if registered.len() >= MAX_CLAUDE_CONFIG_DIRS => "limitExceeded",
            Ok(dir) => {
                registered.push(dir);
                continue;
            }
            Err(reason) => reason,
        };
        rejected.push((index, reason));
    }
    (registered, rejected)
}

/// The home folder itself ([`home_key`]).
fn is_home(dir: &str, home: Option<&std::path::Path>) -> bool {
    home.is_some_and(|home| duplicate_key(dir) == home_key(home))
}

/// An account's two scan roots, as the pusher registers them.
fn scan_roots(dir: &str) -> [String; 2] {
    ["projects", "transcripts"].map(|root| format!("{dir}\\{root}"))
}

/// Why appending `candidate` to the saved list `existing` would not give a
/// working extra account, or `None` if it would: the config registry's own
/// answer for that position ([`register`]), then the scan registry's rules
/// for the account's two roots, `<dir>\projects` and `<dir>\transcripts`:
/// [`crate::extra_scan_paths::path_rule`], and `overlappingRoot` when one of
/// them is at, under or above a root of an account the saved list registers
/// ([`crate::extra_scan_paths::overlaps`]). So a directory the pusher would
/// drop from both registries is refused before it is saved. Reads only
/// `<home>\.cc-mirror` ([`cc_mirror_roots`]), never the candidate (no stat, so
/// a `\\wsl.localhost` path cannot wake WSL), and changes no registry. Returns a fixed reason code, never the input.
pub(crate) fn validate(
    candidate: &str,
    existing: &[String],
    home: Option<&std::path::Path>,
) -> Option<&'static str> {
    let mut all = existing.to_vec();
    all.push(candidate.to_string());
    let (registered, rejected) = register(&all, home);
    if let Some((_, reason)) = rejected.iter().find(|(index, _)| *index == existing.len()) {
        return Some(reason);
    }
    // Accepted, so the candidate is the last registered directory.
    let (dir, others) = registered.split_last()?;
    let roots = scan_roots(dir);
    if let Some(reason) = roots
        .iter()
        .find_map(|root| crate::extra_scan_paths::path_rule(root, home).err())
    {
        return Some(reason);
    }
    let taken: Vec<String> = others
        .iter()
        .flat_map(|other| scan_roots(other))
        .map(|root| duplicate_key(&root))
        .collect();
    roots
        .iter()
        .any(|root| {
            let key = duplicate_key(root);
            taken.iter().any(|other| crate::extra_scan_paths::overlaps(other, &key))
        })
        .then_some("overlappingRoot")
}

/// One process-wide mutex for every test that writes the static, so parallel
/// `cargo test` threads do not observe each other's registry.
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Commit `dirs` as given (no `normalize`), moving the registry generation as
/// a real replace does; returns what was registered. Only for
/// `apply_config_dirs_for_test`.
#[cfg(test)]
pub(crate) fn commit_for_test(dirs: Vec<String>) -> Vec<String> {
    let mut state = CLAUDE_CONFIG_DIRS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.0 = dirs.clone();
    state.1 = state.1.wrapping_add(1);
    dirs
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    CLAUDE_CONFIG_DIRS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .0 = Vec::new();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The setter refuses the home folder itself and the primary's .claude
    /// even when HOME ends in a separator, and keeps a nested account
    /// (window_usage and macOS support it).
    #[test]
    fn register_refuses_home_and_keeps_nested_accounts() {
        let home = std::path::Path::new(r"C:\Users\Me\");
        let input = [
            r"D:\claude",
            r"D:\claude\alt",
            r"c:/users/me",
            r"C:\Users\Me\.claude",
            r"D:\",
        ]
        .map(String::from)
        .to_vec();
        let (registered, rejected) = register(&input, Some(home));
        assert_eq!(registered, [r"D:\claude", r"D:\claude\alt"]);
        assert_eq!(
            rejected,
            [(2, "homeDirectory"), (3, "defaultConfigDir"), (4, "rootDirectory")]
        );
    }

    /// A folder at, under or above a `.cc-mirror` root the primary scans is
    /// refused, in any case or separator; a sibling and a variant the primary
    /// does not scan are not.
    #[test]
    fn register_refuses_the_cc_mirror_roots_the_primary_scans() {
        let home = std::path::Path::new(r"C:\Users\Me");
        let roots = [duplicate_key(r"C:\Users\Me\.cc-mirror\v1\config\projects")];
        let input = [
            r"C:\Users\Me\.cc-mirror",
            r"c:/users/me/.CC-MIRROR/v1/config",
            r"C:\Users\Me\.cc-mirror\v1\config\projects",
            r"C:\Users\Me\.cc-mirror\v1\config\projects\p",
            r"C:\Users\Me\.cc-mirror\v10\config",
            r"C:\Users\Me\.cc-mirror-work",
        ]
        .map(String::from);
        let (registered, rejected) = register_with(&input, Some(home), &roots);
        assert_eq!(registered, input[4..]);
        assert_eq!(rejected, [0, 1, 2, 3].map(|index| (index, "primaryScanRoot")));
    }

    /// `cc_mirror_roots` is a copy of the engine's private decision, so it is
    /// pinned against the engine's public `built_in_extra_scan_paths_for` on
    /// one fixture of every variant shape (port of the macOS test).
    #[test]
    fn cc_mirror_roots_match_the_engines_discovery() {
        let home = std::env::temp_dir().join(format!("tb-cc-mirror-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let mirror = home.join(".cc-mirror");
        let variant = |name: &str, json: Option<serde_json::Value>, projects: &str| {
            let dir = mirror.join(name);
            std::fs::create_dir_all(dir.join(projects)).unwrap();
            if let Some(json) = json {
                std::fs::write(dir.join("variant.json"), json.to_string()).unwrap();
            }
        };
        let with = |config: &str| Some(serde_json::json!({ "configDir": config }));
        for dir in [home.join("outside"), home.join("work"), mirror.join("shared")] {
            std::fs::create_dir_all(dir.join("projects")).unwrap();
        }
        let default = "config/projects";
        variant("default", Some(serde_json::json!({})), default);
        variant("empty", with("  "), default);
        variant("relative", with("rel"), "rel/projects");
        variant("tilde", with("~/outside"), default);
        variant("outside", with(&home.join("outside").to_string_lossy()), default);
        variant("inside", with(&mirror.join("shared").to_string_lossy()), default);
        variant("dotdot", with("../../work"), default);
        variant("no-json", None, default);
        variant("bad-json", Some(serde_json::json!("not an object")), default);
        variant("wrong-type", Some(serde_json::json!({ "name": 5 })), default);
        variant("no-projects", Some(serde_json::json!({})), "config");
        variant("projects-file", Some(serde_json::json!({})), "config");
        std::fs::write(mirror.join("projects-file/config/projects"), "x").unwrap();

        let fold = |path: PathBuf| duplicate_key(&lexical(&path).to_string_lossy());
        let under = format!("{}\\", fold(mirror.clone()));
        let enabled = std::collections::HashSet::from([tokscale_core::ClientId::Claude]);
        let mut engine: Vec<String> =
            tokscale_core::scanner::built_in_extra_scan_paths_for(&home.to_string_lossy(), &enabled)
                .into_iter()
                .map(|(_, path)| fold(path))
                .filter(|key| key.starts_with(&under))
                .collect();
        let mut ours = cc_mirror_roots(&home);
        let _ = std::fs::remove_dir_all(&home);
        let mut expected = [
            "default/config/projects",
            "empty/config/projects",
            "relative/rel/projects",
            "shared/projects",
        ]
        .map(|tail| fold(mirror.join(tail)))
        .to_vec();
        engine.sort();
        ours.sort();
        expected.sort();
        assert_eq!(engine, expected, "the engine's own answer");
        assert_eq!(ours, expected);
    }

    /// The pre-save check gives the setter's answer for the appended entry,
    /// plus the scan registry's at-or-under rule, without touching the
    /// registry.
    #[test]
    fn validate_answers_as_the_setter_would_for_the_appended_entry() {
        let home = std::path::Path::new(r"C:\Users\Me");
        let some = |raw: &[&str]| raw.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let empty: Vec<String> = Vec::new();
        for (candidate, existing, expected) in [
            (r"D:\work\.claude", empty.clone(), None),
            ("", empty.clone(), Some("empty")),
            ("C:work", empty.clone(), Some("unsupportedPath")),
            (r"\Users\x", empty.clone(), Some("unsupportedPath")),
            (
                r"\\wsl.localhost\Ubuntu\home\me\.claude",
                empty.clone(),
                Some("unsupportedPath"),
            ),
            (r"E:\", empty.clone(), Some("rootDirectory")),
            (r"D:\a\con", empty.clone(), Some("invalidComponent")),
            (r"D:\a\b ", empty.clone(), Some("invalidComponent")),
            (
                r"c:/users/ME/.CLAUDE",
                empty.clone(),
                Some("defaultConfigDir"),
            ),
            (r"C:\Users", empty.clone(), Some("defaultConfigDir")),
            (r"C:\Users\Me", empty.clone(), Some("homeDirectory")),
            (r"c:/users/me/", empty.clone(), Some("homeDirectory")),
            // Accepted by the config registry, refused by the scan registry.
            (
                r"C:\Users\Me\.claude\work",
                empty.clone(),
                Some("defaultConfigDir"),
            ),
            // A nested account's registered roots are disjoint; one inside the other's
            // roots (or holding them) would scan files twice.
            (r"D:\claude\alt", some(&[r"D:\claude"]), None),
            (r"D:\a\projects", some(&[r"D:\a"]), Some("overlappingRoot")),
            (r"D:\x", some(&[r"D:\x\transcripts"]), Some("overlappingRoot")),
            (r"D:\ab", some(&[r"D:\a"]), None),
            (r"D:\", some(&[r"D:\a"]), Some("rootDirectory")),
            (
                r"d:/WORK/.claude/",
                some(&[r"D:\work\.claude"]),
                Some("duplicate"),
            ),
            // A refused saved entry does not take a slot or cause a duplicate.
            (r"D:\b", some(&[r"\\server\share", "D:/b/../b"]), None),
            (
                r"D:\z",
                some(&[
                    r"D:\a", r"D:\b", r"D:\c", r"D:\d", r"D:\e", r"D:\f", r"D:\g", r"D:\h",
                ]),
                Some("limitExceeded"),
            ),
            (
                r"D:\z",
                some(&[
                    r"D:\a", r"D:\b", r"D:\c", r"D:\d", r"D:\e", r"D:\f", r"D:\g", r"E:\",
                ]),
                None,
            ),
        ] {
            assert_eq!(
                validate(candidate, &existing, Some(home)),
                expected,
                "{candidate:?} after {existing:?}"
            );
        }
    }

    #[test]
    fn normalize_accepts_only_absolute_drive_paths() {
        for (raw, expected) in [
            (r"C:\Users\x\.claude-work", r"C:\Users\x\.claude-work"),
            (r"C:\Users\x\.claude-work\\", r"C:\Users\x\.claude-work"),
            ("D:/claude/work/", "D:/claude/work"),
            (r"C:\Users\x\my dir", r"C:\Users\x\my dir"),
            (r"C:\Users\x\console", r"C:\Users\x\console"),
            (r"C:\Users\x\com10", r"C:\Users\x\com10"),
            (r"C:\Users\x\Ünïcode", r"C:\Users\x\Ünïcode"),
        ] {
            assert_eq!(normalize(raw).as_deref(), Ok(expected), "{raw}");
        }
        for (raw, reason) in [
            ("", "empty"),
            ("   ", "unsupportedPath"),
            ("relative\\dir", "unsupportedPath"),
            (r"C:dir", "unsupportedPath"),
            (r"\Users\x", "unsupportedPath"),
            (r"\\server\share\claude", "unsupportedPath"),
            (r"\\?\C:\claude", "unsupportedPath"),
            (r"\\?\UNC\server\share\claude", "unsupportedPath"),
            (r"\\.\C:\claude", "unsupportedPath"),
            ("/Users/x/.claude", "unsupportedPath"),
            (r"C:\", "rootDirectory"),
            (r"C:\\\", "rootDirectory"),
        ] {
            assert_eq!(normalize(raw), Err(reason), "{raw:?}");
        }
    }

    #[test]
    fn normalize_refuses_components_windows_would_misresolve() {
        for raw in [
            r"C:\Users\..\x",
            r"C:\Users\.\x",
            r"C:\Users\\x",
            r"C:\Users\x\dir ",
            r"C:\Users\x\dir.",
            r"C:\Users\x \dir",
            r"C:\Users\x\a:b",
            r"C:\Users\x\a<b",
            r"C:\Users\x\a>b",
            r"C:\Users\x\a|b",
            r"C:\Users\x\a?b",
            r"C:\Users\x\a*b",
            "C:\\Users\\x\\a\"b",
            "C:\\Users\\x\\a\u{1}b",
            "C:\\Users\\x\\a\tb",
        ] {
            assert_eq!(normalize(raw), Err("invalidComponent"), "{raw:?}");
        }
    }

    #[test]
    fn normalize_refuses_reserved_device_names() {
        for name in [
            "CON",
            "con",
            "Prn",
            "AUX",
            "nul",
            "COM1",
            "com9",
            "LPT1",
            "lpt9",
            "NUL.txt",
            "con.claude",
            "Com3.log",
        ] {
            assert_eq!(
                normalize(&format!(r"C:\Users\x\{name}")),
                Err("invalidComponent"),
                "{name}"
            );
            assert_eq!(
                normalize(&format!(r"C:\{name}\x")),
                Err("invalidComponent"),
                "{name} as a middle component"
            );
        }
    }

    #[test]
    fn the_primary_config_dir_and_its_ancestors_are_refused() {
        let home = std::path::Path::new(r"C:\Users\x");
        for dir in [r"C:\Users\x\.claude", "c:/users/X/.CLAUDE", r"C:\Users\x", r"C:\Users"] {
            assert!(is_default_config_dir(dir, Some(home)), "{dir}");
            assert!(is_at_or_under_default_config_dir(dir, Some(home)), "{dir}");
        }
        assert!(is_at_or_under_default_config_dir(r"C:\Users\x\.claude\projects", Some(home)));
        assert!(!is_default_config_dir(r"C:\Users\x\.claude\projects", Some(home)));
        for dir in [r"C:\Users\x\.claude-work", r"C:\Users\xy", r"D:\Users\x"] {
            assert!(!is_default_config_dir(dir, Some(home)), "{dir}");
            assert!(!is_at_or_under_default_config_dir(dir, Some(home)), "{dir}");
        }
    }

    #[test]
    fn claude_desktop_sentinel_can_never_be_registered() {
        assert!(normalize("claude-desktop").is_err());
    }

    #[test]
    fn registers_in_order_and_reports_refusals_without_echoing_input() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_for_test();

        let (_, generation_before) = snapshot();
        let (result, registered) = set_from_json(
            r#"["C:\\Users\\x\\.claude-work\\", "relative\\secret-name", "c:/users/X/.claude-work", "D:\\b", "", "C:\\ÄÖ", "c:/äö"]"#,
        )
        .unwrap();
        assert_eq!(
            registered,
            vec![
                r"C:\Users\x\.claude-work".to_string(),
                r"D:\b".to_string(),
                r"C:\ÄÖ".to_string()
            ]
        );
        let (dirs, generation) = snapshot();
        assert_eq!(dirs, registered);
        assert_ne!(
            generation, generation_before,
            "a replace moves the generation"
        );
        assert_eq!(result["registeredCount"], 3);
        assert_eq!(
            result["rejected"],
            serde_json::json!([
                {"index": 1, "reason": "unsupportedPath"},
                {"index": 2, "reason": "duplicate"},
                {"index": 4, "reason": "empty"},
                {"index": 6, "reason": "duplicate"},
            ]),
            "duplicates fold case (including non-ASCII) and separators"
        );
        assert!(!result.to_string().contains("secret-name"));

        set_from_json("[]").unwrap();
        let (dirs, generation_after) = snapshot();
        assert!(dirs.is_empty());
        assert_ne!(generation_after, generation);
        reset_for_test();
    }

    #[test]
    fn caps_the_registry_at_eight_directories() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_for_test();
        let dirs: Vec<String> = (0..10).map(|index| format!(r"C:\claude\{index}")).collect();
        let (result, registered) = set_from_json(&serde_json::to_string(&dirs).unwrap()).unwrap();
        assert_eq!(registered, dirs[..8].to_vec());
        assert_eq!(
            result["rejected"],
            serde_json::json!([
                {"index": 8, "reason": "limitExceeded"},
                {"index": 9, "reason": "limitExceeded"},
            ])
        );
        reset_for_test();
    }

    #[test]
    fn malformed_json_leaves_the_registry_untouched() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        reset_for_test();
        set_from_json(r#"["C:\\claude\\work"]"#).unwrap();
        let before = snapshot();
        assert_eq!(set_from_json("{not json"), Err("invalidJson"));
        assert_eq!(set_from_json(r#"{"a":1}"#), Err("invalidJson"));
        assert_eq!(
            snapshot(),
            before,
            "neither the list nor the generation moved"
        );
        assert_eq!(before.0, vec![r"C:\claude\work".to_string()]);
        reset_for_test();
    }
}
