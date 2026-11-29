//! Local diagnostic: read Cursor logins the way Syrtis does, then probe
//! dashboard quota endpoints. Prints redacted JSON only — never a token,
//! cookie, or Safe Storage key.
//!
//! Built only with `--features cursor-quota-probe` (see `cursor_quota_probe`
//! bin). Not linked into the shipping dylib/staticlib.

use crate::cursor_desktop::{self, CursorLogin, StoredToken};
use crate::macos_safe_storage::{self, cursor_keychain_fetch};
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

const ORIGIN: &str = "https://cursor.com";
const BUNDLE_CANDIDATES: &[&str] = &["com.nyanako.tokenbar", "com.nyanako.syrtis"];

const CURSOR_GETS: &[(&str, &str)] = &[
    ("auth_me", "https://cursor.com/api/auth/me"),
    ("usage_summary", "https://cursor.com/api/usage-summary"),
    (
        "usage_status_v2",
        "https://cursor.com/api/dashboard/v2/usage-status?scope=user",
    ),
];

/// Built at runtime with today's UTC day window (billing / daily-usage).
fn billing_day_urls() -> Vec<(String, String, &'static str)> {
    let day = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let start = format!("{day}T00:00:00.000Z");
    let end_day = (chrono::Utc::now().date_naive() + chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let end = format!("{end_day}T00:00:00.000Z");
    let q = format!("scope=user&startTime={start}&endTime={end}&pageSize=20");
    vec![
        (
            "cursor_billing_items_today".into(),
            format!("https://cursor.com/api/dashboard/v2/query-billing-items?{q}"),
            "https://cursor.com",
        ),
        (
            "grok_billing_items_today".into(),
            format!(
                "https://grok.com/dashboard/api/dashboard/v2/query-billing-items?{q}"
            ),
            "https://grok.com",
        ),
    ]
}

const CURSOR_POSTS: &[(&str, &str)] = &[
    (
        "get_plan_info",
        "https://cursor.com/api/dashboard/get-plan-info",
    ),
    (
        "get_current_period_usage",
        "https://cursor.com/api/dashboard/get-current-period-usage",
    ),
    (
        "get_hard_limit",
        "https://cursor.com/api/dashboard/get-hard-limit",
    ),
    (
        "get_user_prepaid_billing",
        "https://cursor.com/api/dashboard/get-user-prepaid-billing",
    ),
    (
        "get_sand_usage_status",
        "https://cursor.com/api/dashboard/get-sand-usage-status",
    ),
];

const GROK_GETS: &[(&str, &str)] = &[(
    "grok_usage_status_v2",
    "https://grok.com/dashboard/api/dashboard/v2/usage-status?scope=user",
)];

const GROK_POSTS: &[(&str, &str)] = &[
    (
        "grok_get_plan_info",
        "https://grok.com/dashboard/api/dashboard/get-plan-info",
    ),
    (
        "grok_get_user_prepaid_billing",
        "https://grok.com/dashboard/api/dashboard/get-user-prepaid-billing",
    ),
];

pub fn run(args: &[String]) -> i32 {
    let extra_dbs: Vec<PathBuf> = args
        .iter()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .map(PathBuf::from)
        .collect();

    let profiles = discover_profiles(&extra_dbs);
    let mut key_cache: Option<cursor_desktop::Key> = None;
    let mut accounts = Vec::new();

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("cursor_quota_probe: tokio runtime failed: {e}");
            return 1;
        }
    };

    for profile in &profiles {
        accounts.push(rt.block_on(probe_profile(profile, &mut key_cache)));
    }

    let report = json!({
        "tool": "cursor_quota_probe",
        "note": "Tokens, cookies, and Keychain secrets are never printed. Pass extra state.vscdb paths as args.",
        "profileCount": profiles.len(),
        "accounts": accounts,
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into())
    );
    0
}

struct ProfileSlot {
    id: String,
    db_path: PathBuf,
    source: String,
}

fn discover_profiles(extra: &[PathBuf]) -> Vec<ProfileSlot> {
    let mut out = Vec::new();

    let default_db = cursor_desktop::state_db_path();
    out.push(ProfileSlot {
        id: "default".into(),
        db_path: default_db,
        source: "cursor_desktop::state_db_path".into(),
    });

    for (i, path) in extra.iter().enumerate() {
        out.push(ProfileSlot {
            id: format!("arg-{i}"),
            db_path: path.clone(),
            source: "cli-arg".into(),
        });
    }

    for root in syrtis_profile_roots() {
        let db = root.join("User/globalStorage/state.vscdb");
        let id = root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("added")
            .to_string();
        if out.iter().any(|p| p.db_path == db) {
            continue;
        }
        out.push(ProfileSlot {
            id: format!("syrtis-{id}"),
            db_path: db,
            source: format!("UserDefaults profiles root={}", root.display()),
        });
    }

    out
}

fn syrtis_profile_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for bundle in BUNDLE_CANDIDATES {
        let Ok(output) = Command::new("defaults")
            .args(["read", bundle, "tokenbar.cursorSync.profiles"])
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        // `defaults read` dumps an ObjC property list. Only take `root = "…"`.
        for line in text.lines() {
            let trimmed = line.trim().trim_matches(|c| c == '"' || c == ';' || c == ',');
            let Some(path) = trimmed.strip_prefix("root = ") else {
                continue;
            };
            let path = path.trim().trim_matches('"');
            if !path.starts_with('/') {
                continue;
            }
            let root = PathBuf::from(path);
            if root.join("User/globalStorage/state.vscdb").is_file()
                && !roots.iter().any(|r| r == &root)
            {
                roots.push(root);
            }
        }
    }
    roots
}

async fn probe_profile(
    profile: &ProfileSlot,
    key_cache: &mut Option<cursor_desktop::Key>,
) -> Value {
    let mut row = Map::new();
    row.insert("profileId".into(), json!(profile.id));
    row.insert("source".into(), json!(profile.source));
    row.insert(
        "dbPath".into(),
        json!(profile.db_path.display().to_string()),
    );
    row.insert("dbExists".into(), json!(profile.db_path.is_file()));

    let login = match cursor_desktop::read_login_resolved(&profile.db_path) {
        Ok(Some(login)) => login,
        Ok(None) => {
            row.insert("login".into(), json!("absent"));
            return Value::Object(row);
        }
        Err(reason) => {
            row.insert("login".into(), json!(format!("error:{reason}")));
            return Value::Object(row);
        }
    };

    let plaintext = match resolve_token(&login, key_cache) {
        Ok(token) => token,
        Err(reason) => {
            row.insert("login".into(), json!(format!("token:{reason}")));
            row.insert(
                "storedUserIdHint".into(),
                json!(redact_user(login.stored_user_id())),
            );
            return Value::Object(row);
        }
    };

    let (jwt_user, exp) = match jwt_user_exp(&plaintext) {
        Ok(v) => v,
        Err(reason) => {
            row.insert("login".into(), json!(format!("jwt:{reason}")));
            return Value::Object(row);
        }
    };

    row.insert("login".into(), json!("ok"));
    row.insert(
        "tokenForm".into(),
        json!(token_form_label(&login.access_token)),
    );
    row.insert("jwtUserHint".into(), json!(redact_user(Some(&jwt_user))));
    row.insert(
        "storedUserIdHint".into(),
        json!(redact_user(login.stored_user_id())),
    );
    row.insert("tokenExpiresAt".into(), json!(exp));
    row.insert("tokenExpired".into(), json!(exp <= now_secs() + 60.0));

    let cookie = format!("WorkosCursorSessionToken={jwt_user}%3A%3A{plaintext}");
    drop(plaintext);
    drop(login);

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            row.insert("http".into(), json!(format!("client_build_failed:{e}")));
            return Value::Object(row);
        }
    };

    let mut endpoints = Map::new();
    for (name, url) in CURSOR_GETS {
        endpoints.insert(
            (*name).into(),
            get_json(&client, url, &cookie, ORIGIN).await,
        );
    }
    for (name, url) in CURSOR_POSTS {
        endpoints.insert(
            (*name).into(),
            post_json(&client, url, &cookie, ORIGIN).await,
        );
    }

    if let Some(user_param) = usage_user_param(endpoints.get("auth_me")) {
        let url = format!("https://cursor.com/api/usage?user={user_param}");
        endpoints.insert(
            "usage_legacy".into(),
            get_json(&client, &url, &cookie, ORIGIN).await,
        );
    }

    for (name, url) in GROK_GETS {
        endpoints.insert(
            (*name).into(),
            get_json(&client, url, &cookie, "https://grok.com").await,
        );
    }
    for (name, url) in GROK_POSTS {
        endpoints.insert(
            (*name).into(),
            post_json(&client, url, &cookie, "https://grok.com").await,
        );
    }
    for (name, url, origin) in billing_day_urls() {
        endpoints.insert(name, billing_summary(&client, &url, &cookie, origin).await);
    }
    // Daily totals (chart): POST body matches the dashboard.
    let day = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let start = format!("{day}T00:00:00.000Z");
    let end_day = (chrono::Utc::now().date_naive() + chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let end = format!("{end_day}T00:00:00.000Z");
    let daily_body = format!(
        r#"{{"startTime":"{start}","endTime":"{end}","groupBy":["product"]}}"#
    );
    endpoints.insert(
        "cursor_daily_usage_today".into(),
        post_json_body(
            &client,
            "https://cursor.com/api/dashboard/v2/query-daily-usage",
            &cookie,
            "https://cursor.com",
            &daily_body,
        )
        .await,
    );
    endpoints.insert(
        "grok_daily_usage_today".into(),
        post_json_body(
            &client,
            "https://grok.com/dashboard/api/dashboard/v2/query-daily-usage",
            &cookie,
            "https://grok.com",
            &daily_body,
        )
        .await,
    );

    row.insert("endpoints".into(), Value::Object(endpoints));
    row.insert("classification".into(), classify(&row));
    Value::Object(row)
}

fn token_form_label(stored: &str) -> &'static str {
    match cursor_desktop::stored_token(stored) {
        StoredToken::Plain => "plain",
        StoredToken::Sealed(_) => "sealed_v1",
        StoredToken::Refused(reason) => reason,
    }
}

fn resolve_token(
    login: &CursorLogin,
    key_cache: &mut Option<cursor_desktop::Key>,
) -> Result<String, &'static str> {
    match cursor_desktop::stored_token(&login.access_token) {
        StoredToken::Plain => Ok(login.access_token.clone()),
        StoredToken::Sealed(blob) => {
            if key_cache.is_none() {
                let key = macos_safe_storage::read_cursor_key(&cursor_keychain_fetch).map_err(
                    |e| match e {
                        macos_safe_storage::KeychainError::Denied => "keychain_denied",
                        macos_safe_storage::KeychainError::NotFound => "keychain_missing",
                        macos_safe_storage::KeychainError::Other => "keychain_unavailable",
                    },
                )?;
                *key_cache = Some(key);
            }
            let key = key_cache.as_ref().ok_or("keychain_unavailable")?;
            cursor_desktop::unseal(&blob, key)
        }
        StoredToken::Refused(reason) => Err(reason),
    }
}

fn jwt_user_exp(token: &str) -> Result<(String, f64), &'static str> {
    let claims = cursor_desktop::jwt_claims(token).ok_or("token_unreadable")?;
    let sub = claims
        .get("sub")
        .and_then(|v| v.as_str())
        .ok_or("token_unreadable")?;
    let user = sub
        .rsplit('|')
        .next()
        .filter(|s| !s.is_empty())
        .ok_or("token_unreadable")?
        .to_string();
    let exp = claims.get("exp").and_then(|v| v.as_f64()).unwrap_or(0.0);
    Ok((user, exp))
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn redact_user(id: Option<&str>) -> Value {
    match id {
        Some(id) if id.len() > 8 => json!(format!("{}…{}", &id[..6], &id[id.len() - 4..])),
        Some(_) => json!("***"),
        None => Value::Null,
    }
}

async fn get_json(client: &reqwest::Client, url: &str, cookie: &str, origin: &str) -> Value {
    let result = client
        .get(url)
        .header(reqwest::header::COOKIE, cookie)
        .header(reqwest::header::ORIGIN, origin)
        .header(reqwest::header::REFERER, format!("{origin}/dashboard"))
        .send()
        .await;
    finish(result).await
}

async fn post_json(client: &reqwest::Client, url: &str, cookie: &str, origin: &str) -> Value {
    post_json_body(client, url, cookie, origin, "{}").await
}

async fn post_json_body(
    client: &reqwest::Client,
    url: &str,
    cookie: &str,
    origin: &str,
    body: &str,
) -> Value {
    let result = client
        .post(url)
        .header(reqwest::header::COOKIE, cookie)
        .header(reqwest::header::ORIGIN, origin)
        .header(reqwest::header::REFERER, format!("{origin}/dashboard"))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await;
    finish(result).await
}

/// Billing-items / daily-usage: keep counts and newest event day only.
async fn billing_summary(
    client: &reqwest::Client,
    url: &str,
    cookie: &str,
    origin: &str,
) -> Value {
    let result = client
        .get(url)
        .header(reqwest::header::COOKIE, cookie)
        .header(reqwest::header::ORIGIN, origin)
        .header(reqwest::header::REFERER, format!("{origin}/dashboard"))
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, "TokenBar")
        .send()
        .await;
    match result {
        Err(e) => json!({"ok": false, "error": format!("transport:{e}")}),
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let data_len = parsed
                .get("data")
                .and_then(|d| d.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let has_more = parsed
                .pointer("/pagination/hasMore")
                .and_then(|v| v.as_bool());
            let newest = parsed
                .get("data")
                .and_then(|d| d.as_array())
                .and_then(|a| a.first())
                .and_then(|row| row.get("eventTime"))
                .and_then(|v| v.as_str())
                .map(|s| s.chars().take(10).collect::<String>());
            let models: Vec<String> = parsed
                .get("data")
                .and_then(|d| d.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|row| {
                            row.pointer("/displayExtras/model")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut model_counts = Map::new();
            for m in models {
                let n = model_counts.get(&m).and_then(|v| v.as_u64()).unwrap_or(0);
                model_counts.insert(m, json!(n + 1));
            }
            json!({
                "ok": (200..300).contains(&status),
                "status": status,
                "dataLen": data_len,
                "hasMore": has_more,
                "newestEventDay": newest,
                "modelCounts": model_counts,
                "availability": parsed.get("availability").cloned().unwrap_or(Value::Null),
            })
        }
    }
}

async fn finish(result: Result<reqwest::Response, reqwest::Error>) -> Value {
    match result {
        Err(e) => json!({"ok": false, "error": format!("transport:{e}")}),
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            let body = parse_body(&text);
            json!({
                "ok": (200..300).contains(&status),
                "status": status,
                "body": redact_body(body),
            })
        }
    }
}

fn parse_body(text: &str) -> Value {
    if text.is_empty() {
        return Value::Null;
    }
    serde_json::from_str(text).unwrap_or_else(|_| json!({"_nonJson": truncate(text, 200)}))
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

fn redact_body(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                let key = k.to_ascii_lowercase();
                if key.contains("token")
                    || key.contains("cookie")
                    || key.contains("password")
                    || key.contains("secret")
                    || key.contains("authorization")
                {
                    out.insert(k, json!("[redacted]"));
                } else if key == "email" || key == "name" || key == "sub" || key == "picture" {
                    out.insert(k, json!("[redacted]"));
                } else if key == "id" {
                    // auth/me numeric id is account-identifying; keep only type.
                    out.insert(
                        k,
                        match &v {
                            Value::Number(_) => json!("[redacted-number]"),
                            _ => json!("[redacted]"),
                        },
                    );
                } else {
                    out.insert(k, redact_body(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(redact_body).collect()),
        other => other,
    }
}

fn usage_user_param(auth_me: Option<&Value>) -> Option<String> {
    let body = auth_me?.get("body")?;
    body.get("sub")
        .or_else(|| body.get("id"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| {
            let text = body.to_string();
            cursor_desktop::extract_user_id(&text)
        })
}

fn classify(row: &Map<String, Value>) -> Value {
    let endpoints = match row.get("endpoints").and_then(|v| v.as_object()) {
        Some(e) => e,
        None => return json!("no_http"),
    };

    let plan = endpoints
        .get("get_plan_info")
        .and_then(|v| v.get("body"))
        .and_then(|b| b.get("planInfo"));
    let summary = endpoints.get("usage_summary").and_then(|v| v.get("body"));
    let status = endpoints
        .get("usage_status_v2")
        .and_then(|v| v.get("body"));
    let grok_plan = endpoints
        .get("grok_get_plan_info")
        .and_then(|v| v.get("body"));

    let plan_name = plan
        .and_then(|p| p.get("planName"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            summary
                .and_then(|s| s.get("membershipType"))
                .and_then(|v| v.as_str())
        });

    let weekly = plan
        .and_then(|p| p.get("includedUsagePeriod"))
        .and_then(|v| match v {
            Value::String(s) => Some(s.to_ascii_uppercase().contains("WEEKLY")),
            Value::Number(n) => Some(n.as_u64() == Some(2)),
            _ => None,
        })
        .unwrap_or(false)
        || grok_plan
            .and_then(|b| b.get("planInfo"))
            .and_then(|p| p.get("includedUsagePeriod"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_uppercase().contains("WEEKLY"))
            .unwrap_or(false);

    let merged = endpoints
        .get("get_plan_info")
        .and_then(|v| v.get("body"))
        .and_then(|b| b.get("isMerged"))
        .and_then(|v| v.as_bool())
        .or_else(|| {
            grok_plan
                .and_then(|b| b.get("isMerged"))
                .and_then(|v| v.as_bool())
        })
        .unwrap_or(false);

    let limit = summary
        .and_then(|s| s.pointer("/individualUsage/plan/limit"))
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)));

    let weekly_budget = status
        .and_then(|s| s.pointer("/weeklyIncludedUsage/budgetCents"))
        .or_else(|| {
            endpoints
                .get("grok_usage_status_v2")
                .and_then(|v| v.get("body"))
                .and_then(|b| b.pointer("/weeklyIncludedUsage/budgetCents"))
        });

    let kind = if merged || weekly {
        "new_weekly_or_merged"
    } else if plan_name.map(|p| p.eq_ignore_ascii_case("free")).unwrap_or(false)
        || limit == Some(0)
    {
        "old_free_or_zero_limit"
    } else if summary.and_then(|s| s.get("membershipType")).is_some() {
        "old_monthly_summary"
    } else {
        "unknown"
    };

    json!({
        "kind": kind,
        "planName": plan_name,
        "weekly": weekly,
        "merged": merged,
        "summaryLimit": limit,
        "hasWeeklyBudgetCents": weekly_budget.is_some(),
    })
}
