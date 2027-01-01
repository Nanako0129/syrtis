//! Usage per project folder on this computer (`tb_projects_report`), for the
//! optional Projects page. The Windows crate compiles this file too; the two
//! differ only in how they call the engine, which `compute` stands for.
//!
//! The report names folders, so it stays on this computer: it has no variant
//! with devices, and neither app writes it to a file.

use serde::Serialize;
use serde_json::Value;
use tokscale_core::{ProjectKind, ProjectReport, ReportOptions};

#[derive(Serialize)]
struct Model {
    model: String,
    provider: String,
    total: i64,
    cost: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    key: String,
    kind: ProjectKind,
    name: String,
    path: Option<String>,
    worktrees: u32,
    /// The project's name, where the row is one worktree of it.
    worktree_of: Option<String>,
    clients: Vec<String>,
    total: i64,
    cost: f64,
    messages: i32,
    models: Vec<Model>,
}

#[derive(Serialize)]
struct Report {
    entries: Vec<Entry>,
}

/// `year` and `since` are empty for no limit. `since` is the first day counted,
/// as `YYYY-MM-DD` in this computer's time zone.
pub(crate) fn run(
    context: &crate::LocalSourceContext,
    year: &str,
    since: &str,
    clients: Option<Vec<String>>,
    compute: impl FnOnce(ReportOptions) -> Result<ProjectReport, String>,
) -> Result<Value, String> {
    let year = digits(year, &[4]).ok_or_else(|| format!("invalid year filter: {year}"))?;
    let since = digits(since, &[4, 2, 2]).ok_or_else(|| format!("invalid first day: {since}"))?;
    let report = compute(ReportOptions {
        since,
        ..context.report_options(year, clients)
    })?;
    serde_json::to_value(map(report)).map_err(|error| format!("serialize projects report: {error}"))
}

/// `Some(None)` for an empty filter, `None` for one that is not numbers of
/// these lengths joined by `-`.
fn digits(filter: &str, lengths: &[usize]) -> Option<Option<String>> {
    let filter = filter.trim();
    if filter.is_empty() {
        return Some(None);
    }
    let parts: Vec<&str> = filter.split('-').collect();
    let fits = parts.len() == lengths.len()
        && parts.iter().zip(lengths).all(|(part, length)| {
            part.len() == *length && part.bytes().all(|byte| byte.is_ascii_digit())
        });
    fits.then(|| Some(filter.to_string()))
}

/// Keeps the engine's order: highest cost first.
fn map(report: ProjectReport) -> Report {
    let entry = |entry: tokscale_core::ProjectReportEntry| Entry {
        key: entry.key,
        kind: entry.kind,
        name: entry.name,
        path: entry.path,
        worktrees: entry.worktrees,
        worktree_of: entry.worktree_of,
        clients: entry.clients,
        total: entry.usage.total(),
        cost: entry.usage.cost,
        messages: entry.usage.messages,
        models: entry
            .models
            .into_iter()
            .map(|model| Model {
                model: model.model,
                provider: model.provider,
                total: model.usage.total(),
                cost: model.usage.cost,
            })
            .collect(),
    };
    Report {
        entries: report.entries.into_iter().map(entry).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokscale_core::{ProjectModelUsage, ProjectReportEntry, ProjectTokens};

    #[test]
    fn a_filter_is_checked_before_anything_is_read() {
        for (year, since, year_read, since_read) in [
            ("", " ", None, None),
            (" 2026 ", "2026-12-26", Some("2026"), Some("2026-12-26")),
        ] {
            assert_eq!(digits(year, &[4]), Some(year_read.map(str::to_string)));
            assert_eq!(
                digits(since, &[4, 2, 2]),
                Some(since_read.map(str::to_string))
            );
        }
        for wrong in ["26", "20x6", "2026-12-26"] {
            assert_eq!(digits(wrong, &[4]), None, "{wrong}");
        }
        for wrong in [
            "2026",
            "2026-1-1",
            "2026-12-26-01",
            "2026/12/26",
            "+026-12-26",
        ] {
            assert_eq!(digits(wrong, &[4, 2, 2]), None, "{wrong}");
        }
    }

    #[test]
    fn a_row_has_what_the_apps_decode() {
        let usage = ProjectTokens {
            input: i64::MAX,
            output: 1,
            cost: 2.5,
            messages: 3,
            ..Default::default()
        };
        let report = ProjectReport {
            entries: vec![ProjectReportEntry {
                key: "/code/app".to_string(),
                kind: ProjectKind::Project,
                name: "app".to_string(),
                path: Some("/code/app".to_string()),
                worktrees: 2,
                worktree_of: Some("main".to_string()),
                clients: vec!["claude".to_string()],
                usage: usage.clone(),
                models: vec![ProjectModelUsage {
                    model: "claude-opus-5-6".to_string(),
                    provider: "anthropic".to_string(),
                    usage,
                }],
            }],
            processing_time_ms: 7,
        };
        assert_eq!(
            serde_json::to_value(map(report)).unwrap(),
            serde_json::json!({"entries": [{
                "key": "/code/app", "kind": "project", "name": "app", "path": "/code/app",
                "worktrees": 2, "worktreeOf": "main", "clients": ["claude"], "total": i64::MAX, "cost": 2.5, "messages": 3,
                "models": [{"model": "claude-opus-5-6", "provider": "anthropic",
                    "total": i64::MAX, "cost": 2.5}]
            }]})
        );
        for (kind, name) in [
            (ProjectKind::Temporary, "temporary"),
            (ProjectKind::None, "none"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), name);
        }
    }
}
