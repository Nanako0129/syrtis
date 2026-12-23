//! Process-wide registry of extra scan roots, per public client id: the
//! transcript directories of the extra Claude accounts (`<dir>\projects`,
//! `<dir>\transcripts`) and the additional Pi and DeepSeek Harness (`dsh`)
//! session folders. Written by
//! `tb_set_extra_scan_paths`; read when the process source context is
//! (re)captured and by the per-account window usage.
//!
//! Port of macOS `extra_scan_paths.rs`, with this crate's path rule
//! (`claude_config_dirs::normalize`: absolute drive paths only) and its
//! reporting rule (index + fixed reason code; the input is never echoed back
//! across the FFI, since a path names a user directory).
//!
//! Parsing and committing are separate: the setter in `lib.rs` captures a
//! source context from the candidate first and commits only when that capture
//! succeeds, so a failed capture leaves the registry exactly as it was.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, RwLock};

use crate::claude_config_dirs::{duplicate_key, is_at_or_under_default_config_dir, normalize};

/// Client ids this consumer wires an extra scan root for. Upstream silently
/// drops an unknown id deep inside the scan, long after the setter reported
/// success, so an unsupported id is refused here instead.
/// `claude` roots are two accounts' folders and get every rule below. A `pi` or
/// `dsh` root is a session folder walked as given: as on macOS, it may overlap
/// another and has no cap (the engine's cross-file dedup counts a session
/// once), and Settings, not this registry, refuses the home folder.
const SUPPORTED_CLIENTS: &[&str] = &["claude", "pi", "dsh"];

/// Two roots (`projects`, `transcripts`) for each of the eight config
/// directories `claude_config_dirs` allows.
const MAX_EXTRA_SCAN_PATHS: usize = 16;

static EXTRA_SCAN_PATHS: LazyLock<RwLock<BTreeMap<String, Vec<PathBuf>>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// The registered roots. Empty by default, which is `ScannerSettings::default()`:
/// a process that never calls the setter scans exactly as before.
pub(crate) fn snapshot() -> BTreeMap<String, Vec<PathBuf>> {
    EXTRA_SCAN_PATHS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// A parsed, validated replacement that has not been committed.
pub(crate) struct Candidate {
    pub(crate) registry: BTreeMap<String, Vec<PathBuf>>,
    pub(crate) report: serde_json::Value,
}

/// Replace the registry. Called by the setter only after a context capture
/// from `registry` succeeded.
pub(crate) fn commit(registry: BTreeMap<String, Vec<PathBuf>>) {
    *EXTRA_SCAN_PATHS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = registry;
}

/// What an accepted path is right now.
enum Shape {
    /// Registered. `true` when it cannot be read at this moment (missing, a
    /// stalled mount, no permission) but may become readable on its own; the
    /// scan already skips a root that is missing at scan time.
    Registrable(bool),
    /// Exists and is not a directory. The walker would yield a regular file as
    /// its own entry and count its contents, so it is refused (macOS rule).
    NotDirectory,
}

fn classify(path: &Path) -> Shape {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Shape::Registrable(std::fs::read_dir(path).is_err()),
        Ok(_) => Shape::NotDirectory,
        Err(_) => Shape::Registrable(true),
    }
}

/// Whether two folded roots ([`duplicate_key`]) are distinct but one is inside
/// the other, by whole components: scanning both would count the inner one's
/// files twice.
pub(crate) fn overlaps(a: &str, b: &str) -> bool {
    a.starts_with(&format!("{b}\\")) || b.starts_with(&format!("{a}\\"))
}

/// The scan registry's rule for one path on its own, before any list or
/// filesystem check: the drive-path rule (`claude_config_dirs::normalize`),
/// then nothing at or under the primary's `<home>\.claude` (security review
/// R2). Shared with the pre-save check (`claude_config_dirs::validate`), so
/// that check gives this registry's answer without touching the disk.
pub(crate) fn path_rule(raw: &str, home: Option<&Path>) -> Result<String, &'static str> {
    let path = normalize(raw)?;
    if is_at_or_under_default_config_dir(&path, home) {
        return Err("defaultConfigDir");
    }
    Ok(path)
}

/// Parse a `{"<client-id>": ["<path>", ...]}` replacement. Full-replace: `{}`
/// clears every root. Each path is normalized by the config-dir rule and
/// de-duplicated on the folded form within its client. Malformed JSON is an
/// error and nothing is parsed.
///
/// Per path, in order: the path rule ([`path_rule`] for `claude`, which also
/// refuses anything at or under the primary's `<home>\.claude`, security
/// review R2; `normalize` for the others), then the list rules (duplicate; for
/// `claude` only, `overlappingRoot` for a root at, under or above one already
/// accepted, whose files would otherwise be scanned twice, and the cap), then
/// the filesystem shape.
pub(crate) fn parse(raw: &str, home: Option<&Path>) -> Result<Candidate, &'static str> {
    let input: BTreeMap<String, Vec<String>> =
        serde_json::from_str(raw).map_err(|_| "invalidJson")?;

    let mut registry: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let mut registered_count = 0usize;
    let mut rejected: Vec<serde_json::Value> = Vec::new();
    let mut unreadable: Vec<serde_json::Value> = Vec::new();

    for (client, paths) in input {
        let supported = SUPPORTED_CLIENTS.contains(&client.as_str());
        let claude = client == "claude";
        let mut seen: Vec<String> = Vec::new();
        let mut accepted: Vec<PathBuf> = Vec::new();
        for (index, raw_path) in paths.iter().enumerate() {
            let reason = if !supported {
                "unsupportedClient"
            } else {
                let ruled = if claude {
                    path_rule(raw_path, home)
                } else {
                    normalize(raw_path)
                };
                match ruled {
                    Err(reason) => reason,
                    Ok(path) if seen.contains(&duplicate_key(&path)) => "duplicate",
                    Ok(path)
                        if claude
                            && seen.iter().any(|other| overlaps(other, &duplicate_key(&path))) =>
                    {
                        "overlappingRoot"
                    }
                    Ok(_) if claude && seen.len() >= MAX_EXTRA_SCAN_PATHS => "limitExceeded",
                    Ok(path) => match classify(Path::new(&path)) {
                        Shape::NotDirectory => "notDirectory",
                        Shape::Registrable(not_readable_now) => {
                            if not_readable_now {
                                unreadable.push(serde_json::json!({
                                    "client": client, "index": index, "reason": "unreadable",
                                }));
                            }
                            seen.push(duplicate_key(&path));
                            accepted.push(PathBuf::from(path));
                            continue;
                        }
                    },
                }
            };
            rejected.push(serde_json::json!({
                "client": if supported { client.as_str() } else { "unsupported" },
                "index": index,
                "reason": reason,
            }));
        }
        registered_count += accepted.len();
        if !accepted.is_empty() {
            registry.insert(client, accepted);
        }
    }

    let report = serde_json::json!({
        "registeredCount": registered_count,
        "rejected": rejected,
        "unreadable": unreadable,
    });
    Ok(Candidate { registry, report })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_unsupported_clients_and_never_echoes_input() {
        let candidate = parse(r#"{"codex": ["C:\\secret-dir"]}"#, None).unwrap();
        assert!(candidate.registry.is_empty());
        assert_eq!(
            candidate.report["rejected"],
            serde_json::json!([{"client": "unsupported", "index": 0, "reason": "unsupportedClient"}])
        );
        let text = candidate.report.to_string();
        assert!(!text.contains("secret-dir") && !text.contains("codex"), "{text}");
    }

    #[test]
    fn applies_the_drive_path_rule_dedup_and_cap() {
        let mut paths: Vec<String> = vec![
            "relative\\dir".into(),
            r"C:\claude\a\projects".into(),
            "c:/CLAUDE/a/projects".into(),
        ];
        paths.extend((0..20).map(|i| format!(r"C:\claude\x{i}\projects")));
        let raw = serde_json::json!({ "claude": paths }).to_string();
        let candidate = parse(&raw, None).unwrap();
        let roots = &candidate.registry["claude"];
        assert_eq!(roots.len(), MAX_EXTRA_SCAN_PATHS);
        assert_eq!(roots[0], PathBuf::from(r"C:\claude\a\projects"));
        let reasons: Vec<&str> = candidate.report["rejected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["reason"].as_str().unwrap())
            .collect();
        assert_eq!(reasons[0], "unsupportedPath");
        assert_eq!(reasons[1], "duplicate");
        assert!(reasons[2..].iter().all(|reason| *reason == "limitExceeded"));
        // Missing directories are registered but reported, never dropped.
        assert_eq!(candidate.report["unreadable"].as_array().unwrap().len(), MAX_EXTRA_SCAN_PATHS);
    }

    /// A root at, under or above one already accepted is refused (its files
    /// would be scanned twice); a sibling with a shared prefix is not.
    #[test]
    fn refuses_overlapping_roots() {
        let raw = serde_json::json!({ "claude": [
            r"D:\a\projects",
            r"D:\a\projects\x\projects",
            "d:/A",
            r"D:\a\projects2",
        ]})
        .to_string();
        let candidate = parse(&raw, None).unwrap();
        let reasons: Vec<(u64, &str)> = candidate.report["rejected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| (entry["index"].as_u64().unwrap(), entry["reason"].as_str().unwrap()))
            .collect();
        assert_eq!(reasons, [(1, "overlappingRoot"), (2, "overlappingRoot")]);
        assert_eq!(
            candidate.registry["claude"],
            [PathBuf::from(r"D:\a\projects"), PathBuf::from(r"D:\a\projects2")]
        );
    }

    /// R2 for the scan registry: anything at or under the primary's
    /// `<home>\.claude`, in any case or separator, is refused.
    #[test]
    fn refuses_roots_at_or_under_the_primary_config_dir() {
        let home = Path::new(r"C:\Users\x");
        let raw = serde_json::json!({ "claude": [
            r"C:\Users\x\.claude",
            "c:/users/X/.CLAUDE/projects",
            r"C:\Users\x\.claude-work\projects",
        ]})
        .to_string();
        let candidate = parse(&raw, Some(home)).unwrap();
        let reasons: Vec<&str> = candidate.report["rejected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["reason"].as_str().unwrap())
            .collect();
        assert_eq!(reasons, ["defaultConfigDir", "defaultConfigDir"]);
        assert_eq!(
            candidate.registry["claude"],
            vec![PathBuf::from(r"C:\Users\x\.claude-work\projects")],
            "a sibling whose name only starts with .claude is not the primary's"
        );
    }

    /// `pi` and `dsh` follow macOS: the drive-path rule, duplicates within
    /// one client, and a non-directory refusal. Claude's overlap, cap and
    /// default-config-folder rules do not reach them.
    #[test]
    fn pi_and_dsh_roots_keep_their_own_rules() {
        let home = Path::new(r"C:\Users\x");
        let file = std::env::current_exe().unwrap();
        let mut pi: Vec<String> = vec![
            r"C:\Users\x\.claude\projects".into(),
            "c:/users/X/.CLAUDE/projects/".into(),
            r"C:\Users\x\.claude\projects\inner".into(),
            r"\\server\share".into(),
        ];
        pi.extend((0..20).map(|i| format!(r"D:\pi\{i}")));
        let dsh = [r"C:\Users\x\.claude\projects", r"D:\dsh"];
        let raw = serde_json::json!({ "pi": pi, "dsh": dsh }).to_string();
        let candidate = parse(&raw, Some(home)).unwrap();

        let rejected: Vec<(&str, u64, &str)> = candidate.report["rejected"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["client"].as_str().unwrap(),
                    entry["index"].as_u64().unwrap(),
                    entry["reason"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(rejected, [("pi", 1, "duplicate"), ("pi", 3, "unsupportedPath")]);
        assert_eq!(candidate.registry["pi"].len(), 22);
        assert_eq!(candidate.registry["dsh"].len(), 2);
        assert_eq!(candidate.report["registeredCount"], 24);

        // The test binary is a file; only Windows names it by a drive path.
        if cfg!(windows) {
            let raw = serde_json::json!({ "pi": [file] }).to_string();
            let candidate = parse(&raw, None).unwrap();
            assert_eq!(candidate.report["rejected"][0]["reason"], "notDirectory");
        }
    }

    #[test]
    fn malformed_json_parses_nothing() {
        assert_eq!(parse("[", None).err(), Some("invalidJson"));
    }
}
