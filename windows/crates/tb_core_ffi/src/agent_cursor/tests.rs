//! Hermetic: temp SQLite fixtures, an in-process HTTP server on 127.0.0.1,
//! injected switch, gates, account key and scopes. No real Cursor data, no
//! real `Local State`, no DPAPI (the sealed tests feed the fixture key through
//! the loader seam, Windows only), no installation key (under `cfg(test)`
//! `installation_digest` uses a fixed key), no network.
//!
//! Ported from macOS #602 `agent_cursor.rs` tests; the macOS Keychain /
//! held-key tests are replaced by the Windows D2 gate tests (`sealed`).

use super::*;
use chrono::TimeZone;
use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;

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
    // usage-status cents give a different ratio (1000/4615 = 21.67%), so
    // a mapper preferring cents over the period percent fails here.
    let status = r#"{
        "availability": "available",
        "weeklyIncludedUsage": {
            "usedCents": 1000,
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
    // ...and the out-of-range reading is invalid for pace, not a 100% sample.
    let wire = serde_json::to_value(w).unwrap();
    assert_eq!(wire["paceStatus"]["state"], "unavailable");
    assert_eq!(wire["paceStatus"]["reason"], "invalidEvidence");
}

/// No reset in any response keeps the card, with pace `missingReset`
/// (contract `recurringQuotaMissingReset`). The expired-reset tests are
/// the control: a reset that is present but past is still refused.
#[test]
fn missing_reset_keeps_the_card_as_missing_reset() {
    let now = Utc.with_ymd_and_hms(2026, 11, 29, 10, 0, 0).unwrap();
    let weekly = plan_info_for_test("Premium", true, true, None, None);
    let period = r#"{"planUsage":{"totalPercentUsed":40.0}}"#;
    let cycle = plan_info_for_test("Free", false, false, None, None);
    let summary = r#"{"individualUsage":{"plan":{"totalPercentUsed":40.0}}}"#;
    for mapped in [
        map_weekly(&weekly, period, "{}", now).unwrap(),
        map_cycle(&cycle, summary, now).unwrap(),
    ] {
        let w = &mapped.windows[0];
        assert!((w.remaining_for_test() - 60.0).abs() < 1e-9);
        assert_eq!(w.resets_at_for_test(), None);
        let wire = serde_json::to_value(w).unwrap();
        assert_eq!(wire["paceStatus"]["state"], "unavailable");
        assert_eq!(wire["paceStatus"]["reason"], "missingReset");
    }
}

#[test]
fn cycle_rejects_ended_billing_cycle() {
    let now = Utc.with_ymd_and_hms(2026, 12, 10, 0, 0, 0).unwrap();
    let plan = plan_info_for_test("Free", false, false, None, None);
    let summary = r#"{"billingCycleEnd":"2026-12-01T00:00:00Z","individualUsage":{"plan":{"totalPercentUsed":10.0}}}"#;
    assert!(map_cycle(&plan, summary, now).is_err());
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

// --- fixtures ----------------------------------------------------------------

const USER_A: &str = "user_CANARYuser0123456789AB";
const USER_B: &str = "user_OTHERuser01234567890CD";
const USER_C: &str = "user_THIRDuser01234567890EF";
/// In every token's signature segment and in its `email` claim, so a test
/// can look for them in every published string.
const TOKEN_CANARY: &str = "QUOTATOKENCANARY";
const EMAIL_CANARY: &str = "quota.canary@example.invalid";

/// A temp directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tb-cq-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn jwt(user: &str, exp: f64) -> String {
    use base64::Engine as _;
    let claims = serde_json::json!({
        "sub": format!("auth0|{user}"),
        "type": "session",
        "exp": exp,
        "email": EMAIL_CANARY,
    });
    let encode = |v: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v);
    format!(
        "{}.{}.{TOKEN_CANARY}",
        encode(r#"{"alg":"HS256"}"#),
        encode(&claims.to_string())
    )
}

fn live(user: &str) -> String {
    jwt(user, 4102444800.0)
}

/// A `state.vscdb` holding `token` (JSON-quoted, as Cursor stores it) for
/// `user`, as a default-profile login.
fn login_db(dir: &Path, token: &str, user: &str) -> LoginDb {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("state.vscdb");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT)")
        .unwrap();
    for (key, value) in [
        ("cursorAuth/accessToken", format!("\"{token}\"")),
        ("glass.lastSignedInAuthId", format!("glass-{user}")),
    ] {
        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
            rusqlite::params![key, value],
        )
        .unwrap();
    }
    LoginDb {
        id: dir.file_name().unwrap().to_string_lossy().into_owned(),
        path,
        root: None,
    }
}

/// The test account key: a keyed digest with a fixed key (never the
/// installation's), in the production domain.
fn key_of(id: &str) -> String {
    agent_account_scope::keyed_digest_hex(&[9u8; 32], ACCOUNT_KEY_DOMAIN, id.as_bytes()).unwrap()
}

/// What the loopback server saw.
struct Server {
    base: String,
    hits: Arc<AtomicUsize>,
    heads: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn paths(&self) -> Vec<String> {
        self.heads
            .lock()
            .unwrap()
            .iter()
            .map(|head| head.split_whitespace().nth(1).unwrap_or("").to_string())
            .collect()
    }
}

/// The request head; the body (by `Content-Length`) is read and dropped, so
/// closing the socket never resets a reply the client has not read.
fn read_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break buf.len(),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let length = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    while buf.len() < head_end + length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    head
}

/// The loopback server answering each request with `route(head, path)`. A
/// 3xx answer carries `Location: /api/followed`.
fn serve_with(route: impl Fn(&str, &str) -> (&'static str, String) + Send + 'static) -> Server {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let heads = Arc::new(Mutex::new(Vec::new()));
    let (count, log) = (hits.clone(), heads.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            count.fetch_add(1, Ordering::SeqCst);
            let head = read_request(&mut stream);
            let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
            log.lock().unwrap().push(head.clone());
            let (status, body) = route(&head, &path);
            let location = if status.starts_with('3') {
                "Location: /api/followed\r\n"
            } else {
                ""
            };
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status}\r\n{location}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    Server { base, hits, heads }
}

/// Stand-in for cursor.com: a monthly plan for every account, 401 to any
/// request whose cookie names `refuse`.
fn serve(refuse: Option<&'static str>) -> Server {
    serve_with(move |head, path| {
        if refuse.is_some_and(|user| head.contains(user)) {
            ("401 Unauthorized", "{}".to_string())
        } else if path.starts_with(PLAN_INFO_PATH) {
            ("200 OK", r#"{"planInfo":{"planName":"Pro","includedUsagePeriod":"INCLUDED_USAGE_PERIOD_MONTHLY"}}"#.to_string())
        } else if path.starts_with(USAGE_SUMMARY_PATH) {
            ("200 OK", r#"{"billingCycleStart":"2099-01-01T00:00:00Z","billingCycleEnd":"2099-02-01T00:00:00Z","individualUsage":{"plan":{"totalPercentUsed":12.5}}}"#.to_string())
        } else {
            ("404 Not Found", "{}".to_string())
        }
    })
}

struct Counts {
    reads: Arc<AtomicUsize>,
}

/// A hermetic seam: the given switch and databases (read with the default
/// reader, counted), the test account key, fixed scopes. No sealed token is
/// expected (`open_sealed` panics); `sealed::seam` replaces it.
fn seam(enabled: bool, base: &str, dbs: Vec<LoginDb>) -> (Seam, Counts) {
    let reads = Arc::new(AtomicUsize::new(0));
    let r = reads.clone();
    let seam = Seam {
        enabled: Arc::new(move || enabled),
        base_url: base.to_string(),
        https_only: false,
        login_dbs: Arc::new(move || dbs.clone()),
        read_login: Arc::new(move |db: &LoginDb| {
            r.fetch_add(1, Ordering::SeqCst);
            cursor_desktop::read_login_default(&db.path)
        }),
        open_sealed: Arc::new(|_: &LoginDb, _: &[u8]| -> Result<String, QuotaSealError> {
            panic!("no sealed token in this fixture")
        }),
        sealed_allowed: Arc::new(|_: &LoginDb| -> bool { panic!("no sealed session in this fixture") }),
        account_key: Arc::new(|id: &str| Some(key_of(id))),
        // Hermetic: never the installation's scope store.
        scopes: Arc::new(|session: &Session| -> Result<Scopes, ProviderFetchFailure> {
            Ok((
                AccountScope::for_test(&session.account),
                Ok(HistoryScope::for_test(history_owner(session))),
            ))
        }),
    };
    (seam, Counts { reads })
}

fn run(seam: Seam) -> Vec<CursorAccount> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(fetch_all_with(seam))
}

fn keys(rows: &[CursorAccount]) -> Vec<Option<&str>> {
    rows.iter().map(|(key, _)| key.as_deref()).collect()
}

fn display(result: &Result<CursorAccountData, ProviderFetchFailure>) -> Option<&str> {
    match result {
        Ok(_) => None,
        Err(ProviderFetchFailure::Terminal { display })
        | Err(ProviderFetchFailure::Transient { display, .. }) => Some(display.as_str()),
    }
}

// --- the switch (B6', switch contract) ---------------------------------------

/// B6' (a): switch off → no login read and no request. Control: the same
/// fixture with the switch on reads and reaches the server. (The sealed
/// variant, with the `Local State` count, is `sealed::switch_off_...`.)
/// Mutation: drop the first `enabled` check in `fetch_all_with`.
#[test]
fn switch_off_reads_nothing_and_sends_nothing() {
    let tmp = TempDir::new("off");
    let db = login_db(&tmp.path().join("default"), &live(USER_A), USER_A);

    let server = serve(None);
    let (off, counts) = seam(false, &server.base, vec![db.clone()]);
    assert!(run(off).is_empty());
    assert_eq!(counts.reads.load(Ordering::SeqCst), 0, "login DB read while off");
    assert_eq!(server.hits(), 0, "request sent while off");

    let server = serve(None);
    let (on, counts) = seam(true, &server.base, vec![db]);
    let rows = run(on);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].1.is_ok(), "{:?}", rows[0].1.as_ref().err());
    assert!(counts.reads.load(Ordering::SeqCst) > 0);
    assert!(server.hits() > 0, "control sent nothing");
}

/// Switched off after the first request of a two-account poll: nothing
/// more is sent and the poll publishes no rows (not error rows). Control:
/// left on, the same poll sends every request and returns both rows.
/// Mutation: drop `still_on()` before auth/me, or the per-account check.
#[test]
fn switch_off_mid_poll_stops_the_remaining_requests() {
    let tmp = TempDir::new("mid");
    let a = login_db(&tmp.path().join("a"), &live(USER_A), USER_A);
    let b = login_db(&tmp.path().join("b"), &live(USER_B), USER_B);

    let server = serve(None);
    let rows = run(seam(true, &server.base, vec![a.clone(), b.clone()]).0);
    assert_eq!(keys(&rows), [Some(key_of(USER_A).as_str()), Some(key_of(USER_B).as_str())]);
    // Monthly plan: plan-info, auth/me, usage-summary per account.
    assert_eq!(server.hits(), 6);

    let server = serve(None);
    let (mut flips, _) = seam(true, &server.base, vec![a, b]);
    let seen = server.hits.clone();
    // On until the server has received the first request.
    flips.enabled = Arc::new(move || seen.load(Ordering::SeqCst) == 0);
    let rows = run(flips);
    assert!(rows.is_empty(), "{:?}", keys(&rows));
    assert_eq!(server.hits(), 1, "requests sent after switch-off");
}

/// (d) The setter is fail-closed: anything but `{"enabled":bool}` turns
/// the switch off with the fixed error. R6: every call, on or off, clears
/// the Cursor last-good cards once (the clear on "on" removes a card a poll
/// wrote back after the previous "off").
/// Mutations: `enabled == Some(true)` → `!= Some(false)`; drop the clear.
#[test]
fn quota_setter_is_fail_closed_and_off_clears_last_good() {
    let switch = AtomicBool::new(false);
    let clears = AtomicUsize::new(0);
    for (raw, ok, on) in [
        (Some(r#"{"enabled":true}"#), true, true),
        (Some(r#"{"enabled":false}"#), true, false),
        (None, false, false),
        (Some(""), false, false),
        (Some("not json"), false, false),
        (Some("{}"), false, false),
        (Some(r#"{"enabled":"true"}"#), false, false),
        (Some(r#"{"enabled":1}"#), false, false),
        (Some(r#"{"enabled":null}"#), false, false),
        (Some("[true]"), false, false),
        (Some("true"), false, false),
    ] {
        switch.store(true, Ordering::SeqCst);
        clears.store(0, Ordering::SeqCst);
        let result = apply_quota(&switch, raw, &|| {
            clears.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(result.is_ok(), ok, "{raw:?}");
        if !ok {
            assert_eq!(result.unwrap_err(), QUOTA_PAYLOAD_INVALID, "{raw:?}");
        }
        assert_eq!(switch.load(Ordering::SeqCst), on, "{raw:?}");
        assert_eq!(clears.load(Ordering::SeqCst), 1, "{raw:?}");
    }
}

/// The process starts with the switch off. No test turns it on (they use
/// `apply_quota` on their own switch or a `Seam`), so this holds in any order.
#[test]
fn quota_switch_starts_off() {
    assert!(!quota_enabled());
}

// --- identity (R8) -----------------------------------------------------------

/// (c) A failed fetch keeps its account key, and one account failing (at
/// the server, or at resolve time) does not change another's key.
#[test]
fn identity_is_stable_when_one_account_fails() {
    let tmp = TempDir::new("ident");
    let a = login_db(&tmp.path().join("a"), &live(USER_A), USER_A);
    let b = login_db(&tmp.path().join("b"), &live(USER_B), USER_B);
    let (ka, kb) = (key_of(USER_A), key_of(USER_B));

    let server = serve(None);
    let rows = run(seam(true, &server.base, vec![a.clone(), b.clone()]).0);
    assert_eq!(keys(&rows), [Some(ka.as_str()), Some(kb.as_str())]);
    assert!(rows.iter().all(|(_, r)| r.is_ok()));

    let server = serve(Some(USER_B));
    let rows = run(seam(true, &server.base, vec![a.clone(), b]).0);
    assert_eq!(keys(&rows), [Some(ka.as_str()), Some(kb.as_str())]);
    assert!(rows[0].1.is_ok());
    assert!(rows[1].1.is_err());

    // B's token expired: no row for B, and A keeps its key.
    let expired = login_db(&tmp.path().join("c"), &jwt(USER_B, 1.0), USER_B);
    let server = serve(None);
    let rows = run(seam(true, &server.base, vec![a, expired]).0);
    assert_eq!(keys(&rows), [Some(ka.as_str())]);
}

/// R8: the account key that leaves (row key → FFI `accountKey` and the
/// last-good slot) and the history owner are the account digest, never the
/// raw `user_…` id. Mutations: key rows with `session.user_id`; return
/// `session.user_id` from `history_owner`.
#[test]
fn account_keys_and_history_owner_are_digests_not_user_ids() {
    let tmp = TempDir::new("digest");
    let a = login_db(&tmp.path().join("a"), &live(USER_A), USER_A);
    let c = login_db(&tmp.path().join("c"), &live(USER_C), USER_C);
    let server = serve(None);
    let owners = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let (mut s, _) = seam(true, &server.base, vec![a, c]);
    let log = owners.clone();
    s.scopes = Arc::new(move |session: &Session| -> Result<Scopes, ProviderFetchFailure> {
        log.lock()
            .unwrap()
            .push((session.user_id.clone(), history_owner(session).to_string()));
        Ok((
            AccountScope::for_test(&session.account),
            Ok(HistoryScope::for_test(history_owner(session))),
        ))
    });
    let rows = run(s);
    assert_eq!(rows.len(), 2);
    for ((key, _), user) in rows.iter().zip([USER_A, USER_C]) {
        let key = key.as_deref().unwrap();
        assert_eq!(key, key_of(user));
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert!(!key.contains("user_"), "{key}");
    }
    for (user, owner) in owners.lock().unwrap().iter() {
        assert_eq!(owner, &key_of(user));
        assert_ne!(owner, user);
    }
}

/// R8 at the production function, through the seam `Seam::production`
/// builds: the key is the keyed digest of the id in `ACCOUNT_KEY_DOMAIN`,
/// never the id itself. Hermetic: under `cfg(test)` `installation_digest` is
/// the fixed-key digest (`key_of`), so the per-user scope store is never
/// touched. Mutations: `account_key` returns `Some(id.to_string())`; another
/// domain; the production seam's `account_key` set to anything else.
#[test]
fn the_production_account_key_is_the_digest_never_the_id() {
    let key = (Seam::production().account_key)(USER_A).expect("fixed-key digest");
    assert_eq!(key, key_of(USER_A));
    assert_ne!(key, USER_A);
    assert_eq!(account_key(USER_A).as_deref(), Some(key.as_str()));
}

// --- R1: which logins, which reader ------------------------------------------

/// R1: the default profile always; added sync profiles only while sync is
/// on, at `<root>\User\globalStorage\state.vscdb`, with their root (so they
/// are read with `read_login_added`). Mutation: drop `if config.enabled`.
#[test]
fn added_profiles_are_listed_only_while_sync_is_on() {
    let root = std::env::temp_dir().join("tb-cq-profile-root");
    let config = |enabled: bool| cursor_sync::Config {
        enabled,
        profiles: vec![cursor_sync::Profile {
            id: "0F0E0D0C-0B0A-4908-8706-050403020100".to_string(),
            root: root.clone(),
        }],
        ..cursor_sync::Config::default()
    };
    let default = PathBuf::from("default-state.vscdb");

    let off = login_dbs_from(Some(default.clone()), &config(false));
    assert_eq!(off.len(), 1);
    assert_eq!((off[0].id.as_str(), off[0].root.is_none()), ("default", true));

    let on = login_dbs_from(Some(default.clone()), &config(true));
    assert_eq!(on.len(), 2);
    assert_eq!(on[0].path, default);
    assert_eq!(on[1].id, "0F0E0D0C-0B0A-4908-8706-050403020100");
    assert_eq!(on[1].root.as_deref(), Some(root.as_path()));
    assert_eq!(on[1].path, cursor_desktop::profile_db_path(&root));

    // No config dir: no default profile, the added ones still listed.
    assert_eq!(login_dbs_from(None, &config(true)).len(), 1);
}

/// R1: an added profile is read with `read_login_added` (its drive check
/// refuses a non-fixed drive before any I/O), the default with
/// `read_login_default`. Control: the same database read as the default
/// profile is a login. Mutation: read every profile with
/// `read_login_default` (the added one would then be read).
#[test]
fn added_profiles_use_the_added_reader() {
    const DRIVE_REMOVABLE: u32 = 2;
    let tmp = TempDir::new("reader");
    let root = tmp.path().join("profile");
    let gs = root.join("User").join("globalStorage");
    let default = login_db(&gs, &live(USER_A), USER_A);
    assert_eq!(default.path, cursor_desktop::profile_db_path(&root));
    assert!(matches!(read_login_with(&default, &|_| DRIVE_REMOVABLE), Ok(Some(_))));

    let added = LoginDb {
        id: "0F0E0D0C-0B0A-4908-8706-050403020100".to_string(),
        path: default.path.clone(),
        root: Some(root),
    };
    let refused = read_login_with(&added, &|_| DRIVE_REMOVABLE);
    assert!(refused.is_err(), "the added profile was read");
    #[cfg(windows)]
    assert_eq!(refused.err(), Some("db_not_fixed_drive"));
}

// --- R7: transport and secrets -----------------------------------------------

/// Egress (production): every request goes to https://cursor.com, https only.
/// Mutation: change `BASE_URL` or `https_only: true`.
#[test]
fn production_requests_go_only_to_cursor_com_over_https() {
    let seam = Seam::production();
    assert_eq!(seam.base_url, "https://cursor.com");
    assert!(seam.https_only);
    assert_eq!(ORIGIN, "https://cursor.com");
}

/// Egress (behaviour): every request the provider builds reaches the seam's
/// base, on one of the five dashboard paths. Weekly plan with an incomplete
/// period, so all four weekly requests are sent.
#[test]
fn every_request_goes_to_the_seam_base_on_a_dashboard_path() {
    let server = serve_with(|_, path| {
        if path.starts_with(PLAN_INFO_PATH) {
            ("200 OK", r#"{"planInfo":{"planName":"Pro","includedUsagePeriod":"INCLUDED_USAGE_PERIOD_WEEKLY"}}"#.to_string())
        } else if path.starts_with(PERIOD_USAGE_PATH) {
            ("200 OK", r#"{"planUsage":{}}"#.to_string())
        } else if path.starts_with("/api/dashboard/v2/usage-status") {
            ("200 OK", r#"{"weeklyIncludedUsage":{"usedCents":10,"budgetCents":100,"periodStart":"4099000000000","resetsAt":"4099600000000"}}"#.to_string())
        } else {
            ("404 Not Found", "{}".to_string())
        }
    });
    let tmp = TempDir::new("egress");
    let a = login_db(&tmp.path().join("a"), &live(USER_A), USER_A);
    let rows = run(seam(true, &server.base, vec![a]).0);
    assert!(rows[0].1.is_ok(), "{:?}", display(&rows[0].1));
    let paths = server.paths();
    assert_eq!(paths.len(), 4, "{paths:?}");
    for path in &paths {
        assert!(
            [PLAN_INFO_PATH, AUTH_ME_PATH, PERIOD_USAGE_PATH, USAGE_STATUS_PATH, USAGE_SUMMARY_PATH]
                .contains(&path.as_str()),
            "{path}"
        );
    }
}

/// R7: a redirect is not followed (one request, no `/api/followed`), and no
/// published string, for a redirect, 401, 403, 404 or 500, carries the
/// token, the user id or the e-mail. The cookie the server saw is the
/// sync's format. Mutation: `Policy::none()` → default policy.
#[test]
fn redirects_are_refused_and_errors_carry_no_secrets() {
    let tmp = TempDir::new("secrets");
    let a = login_db(&tmp.path().join("a"), &live(USER_A), USER_A);
    for status in [
        "302 Found",
        "401 Unauthorized",
        "403 Forbidden",
        "404 Not Found",
        "500 Internal Server Error",
    ] {
        let server = serve_with(move |_, _| (status, "{}".to_string()));
        let rows = run(seam(true, &server.base, vec![a.clone()]).0);
        assert_eq!(rows.len(), 1, "{status}");
        let text = display(&rows[0].1).expect(status);
        for secret in [TOKEN_CANARY, USER_A, EMAIL_CANARY, "Workos"] {
            assert!(!text.contains(secret), "{status}: {text}");
        }
        assert_eq!(server.hits(), 1, "{status}: followed or retried");
        assert!(!server.paths().iter().any(|p| p.contains("followed")), "{status}");
        let head = server.heads.lock().unwrap()[0].to_ascii_lowercase();
        let cookie = format!(
            "cookie: workoscursorsessiontoken={}%3a%3a",
            USER_A.to_ascii_lowercase()
        );
        assert!(head.contains(&cookie), "{status}: not the sync's cookie");
        // A refused session (redirect, 401, 403) reads as an expired login,
        // never as a bare status. Mutation: drop `300..=399` from the arm.
        let expired = text.starts_with("Cursor login expired.");
        let refused = matches!(&status[..3], "302" | "401" | "403");
        assert_eq!(expired, refused, "{status}: {text}");
    }
}

/// R7: a session's token String is wiped when the session drops.
/// Mutation: delete `Session`'s `Drop`.
#[test]
fn a_session_wipes_its_token_on_drop() {
    let token = format!("tok.en.{TOKEN_CANARY}");
    cursor_desktop::WIPED.with(|wiped| wiped.borrow_mut().clear());
    drop(Session {
        user_id: USER_A.to_string(),
        account: key_of(USER_A),
        access_token: token.clone(),
        db_path: PathBuf::from("state.vscdb"),
        sealed_from: None,
    });
    let wiped = cursor_desktop::WIPED.with(|wiped| wiped.borrow().clone());
    assert!(wiped.contains(&(token, true)), "{wiped:?}");
}

/// A weekly plan whose usage-status endpoint fails (500) still gets its
/// window when the period response has the percent and both dates.
/// Control: the same failure with no percent in the period fails the
/// account, so usage-status is still consulted as the fallback.
#[test]
fn usage_status_failure_does_not_hide_a_complete_period() {
    let weekly_server = |period: &'static str| {
        serve_with(move |_, path| {
            if path.starts_with(PLAN_INFO_PATH) {
                ("200 OK", r#"{"planInfo":{"planName":"Pro","includedUsagePeriod":"INCLUDED_USAGE_PERIOD_WEEKLY"}}"#.to_string())
            } else if path.starts_with(PERIOD_USAGE_PATH) {
                ("200 OK", period.to_string())
            } else if path.starts_with("/api/dashboard/v2/usage-status") {
                ("500 Internal Server Error", "{}".to_string())
            } else {
                ("404 Not Found", "{}".to_string())
            }
        })
    };
    let tmp = TempDir::new("status");
    let a = login_db(&tmp.path().join("a"), &live(USER_A), USER_A);

    let complete = weekly_server(
        r#"{"billingCycleStart":"4099000000000","billingCycleEnd":"4099600000000","planUsage":{"totalPercentUsed":30.0}}"#,
    );
    let rows = run(seam(true, &complete.base, vec![a.clone()]).0);
    let data = rows[0].1.as_ref().expect("complete period must not need usage-status");
    assert_eq!(data.windows[0].pace_window_key_for_test(), Some(WEEKLY_WINDOW_KEY));
    assert!((data.windows[0].remaining_for_test() - 70.0).abs() < 1e-9);

    let incomplete = weekly_server(
        r#"{"billingCycleStart":"4099000000000","billingCycleEnd":"4099600000000","planUsage":{}}"#,
    );
    let rows = run(seam(true, &incomplete.base, vec![a]).0);
    assert!(rows[0].1.is_err(), "control: missing percent needs usage-status");
    // The control makes exactly one more request than the complete case:
    // the usage-status fallback, which the complete case never sends.
    assert_eq!(
        incomplete.hits(),
        complete.hits() + 1,
        "usage-status is requested only when the period lacks data"
    );
}

/// R9 / D2, the production gate the per-request re-check reads: sync on,
/// the added profile still listed with the same id AND root, consent. Each
/// off is false; the id re-pointed to another root is false; the same root
/// spelt another way (case, `/`) is still the profile.
/// Mutations: drop any of the three terms of `quota_seal_allowed`; compare
/// the id only (the re-pointed row then passes).
#[test]
fn the_sealed_recheck_reads_sync_profile_and_consent() {
    let _sync = cursor_sync::TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let _consent = crate::keychain_consent::TEST_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    const ID: &str = "0F0E0D0C-0B0A-4908-8706-050403020100";
    let read_from = PathBuf::from("C:/TB-CQ/Recheck");
    let respelt = PathBuf::from(r"c:\tb-cq\recheck");
    let elsewhere = PathBuf::from(r"C:\tb-cq\elsewhere");
    let config = |enabled: bool, root: Option<&PathBuf>| cursor_sync::Config {
        enabled,
        profiles: root
            .map(|root| cursor_sync::Profile {
                id: ID.to_string(),
                root: root.clone(),
            })
            .into_iter()
            .collect(),
        ..cursor_sync::Config::default()
    };
    let cases = [
        // (sync on, configured root, consent, default allowed, added allowed)
        (true, Some(&read_from), true, true, true),
        (false, Some(&read_from), true, false, false),
        (true, None, true, true, false),
        (true, Some(&read_from), false, false, false),
        (true, Some(&elsewhere), true, true, false),
        (true, Some(&respelt), true, true, true),
    ];
    let added = QuotaLogin::Added {
        id: ID,
        root: read_from.as_path(),
    };
    for (enabled, root, consent, default_allowed, added_allowed) in cases {
        cursor_sync::set_config_for_test(config(enabled, root));
        crate::keychain_consent::set_from_json(&format!(r#"{{"cursor":{consent}}}"#)).unwrap();
        let case = format!("sync {enabled}, root {root:?}, consent {consent}");
        assert_eq!(cursor_sync::quota_seal_allowed(QuotaLogin::Default), default_allowed, "{case}");
        assert_eq!(cursor_sync::quota_seal_allowed(added), added_allowed, "{case}");
    }
    cursor_sync::set_config_for_test(cursor_sync::Config::default());
    crate::keychain_consent::reset_for_test();
}

/// Sealed sign-ins: the D2 gate through the real `cursor_sync` open, with the
/// fixture key fed through the loader seam (no DPAPI, no `Local State`).
/// Windows only: `stored_token` yields `Sealed` only there, and the real CNG
/// `AesGcm` decrypts.
#[cfg(windows)]
mod sealed {
    use super::*;
    use crate::cursor_desktop::seal_fixture::{sealed_token, SEALED_V10_B64, SEAL_JWT, SEAL_KEY};
    use crate::cursor_sync::SealKey;

    const PROFILE_ID: &str = "0F0E0D0C-0B0A-4908-8706-050403020100";

    /// The three D2 gates and the `Local State` loads, shared with the seam.
    /// `repointed`: the root the profile id is configured with instead of
    /// the login's own (the id re-pointed, or the root respelt).
    #[derive(Clone)]
    struct Gates {
        sync_on: Arc<AtomicBool>,
        listed: Arc<AtomicBool>,
        consent: Arc<AtomicBool>,
        loads: Arc<AtomicUsize>,
        repointed: Arc<Mutex<Option<PathBuf>>>,
        /// Every `Local State` path the loader was handed.
        loaded: Arc<Mutex<Vec<PathBuf>>>,
    }

    impl Gates {
        fn new(sync_on: bool, listed: bool, consent: bool) -> Self {
            Self {
                sync_on: Arc::new(AtomicBool::new(sync_on)),
                listed: Arc::new(AtomicBool::new(listed)),
                consent: Arc::new(AtomicBool::new(consent)),
                loads: Arc::new(AtomicUsize::new(0)),
                repointed: Arc::new(Mutex::new(None)),
                loaded: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn repoint(&self, root: &Path) {
            *self.repointed.lock().unwrap() = Some(root.to_path_buf());
        }

        fn all_on() -> Self {
            Self::new(true, true, true)
        }

        /// The sync config as the gates say; `root` is the added profile's
        /// login root, configured as is unless `repointed`.
        fn config(&self, root: &Path) -> cursor_sync::Config {
            let root = self
                .repointed
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| root.to_path_buf());
            cursor_sync::Config {
                enabled: self.sync_on.load(Ordering::SeqCst),
                dir: Some(PathBuf::from(r"C:\tb-cq-unused-sync-dir")),
                profiles_dir: Some(PathBuf::from(r"C:\tb-cq-unused-profiles-dir")),
                profiles: if self.listed.load(Ordering::SeqCst) {
                    vec![cursor_sync::Profile {
                        id: PROFILE_ID.to_string(),
                        root,
                    }]
                } else {
                    Vec::new()
                },
                cli_takeover_confirmed: false,
            }
        }

        fn loads(&self) -> usize {
            self.loads.load(Ordering::SeqCst)
        }

        /// Opens through `cursor_sync`'s gate and `open_sealed`, counting
        /// every `Local State` load.
        fn open(&self, db: &LoginDb, blob: &[u8]) -> Result<String, QuotaSealError> {
            let root = db.root.clone().unwrap_or_default();
            let config = || self.config(&root);
            let consent = || self.consent.load(Ordering::SeqCst);
            let loads = self.loads.clone();
            let loaded = self.loaded.clone();
            let loader = move |local_state: &Path| -> Result<Box<dyn SealKey>, ()> {
                loads.fetch_add(1, Ordering::SeqCst);
                loaded.lock().unwrap().push(local_state.to_path_buf());
                Ok(Box::new(
                    crate::win_safe_storage::test_support::key_from_raw(SEAL_KEY),
                ))
            };
            cursor_sync::open_sealed_for_quota_for_test(
                db.quota_login(),
                blob,
                &db.path,
                &config,
                &consent,
                &loader,
            )
        }
    }

    fn sealed_seam(enabled: bool, base: &str, dbs: Vec<LoginDb>, gates: &Gates) -> (Seam, Counts) {
        let (mut s, counts) = seam(enabled, base, dbs);
        let g = gates.clone();
        s.open_sealed = Arc::new(move |db: &LoginDb, blob: &[u8]| g.open(db, blob));
        // The R9 re-check through `cursor_sync`'s own check (id and root
        // included) on the gates' config and consent.
        let g = gates.clone();
        s.sealed_allowed = Arc::new(move |db: &LoginDb| {
            let root = db.root.clone().unwrap_or_default();
            cursor_sync::quota_seal_allowed_for_test(
                db.quota_login(),
                &g.config(&root),
                g.consent.load(Ordering::SeqCst),
            )
        });
        (s, counts)
    }

    /// A sealed login of USER_A as an added profile (its root is its dir).
    fn added_sealed(dir: &Path) -> LoginDb {
        let db = login_db(dir, &sealed_token(SEALED_V10_B64), USER_A);
        LoginDb {
            id: PROFILE_ID.to_string(),
            root: Some(dir.to_path_buf()),
            ..db
        }
    }

    fn is_needs_key(result: &Result<CursorAccountData, ProviderFetchFailure>) -> bool {
        matches!(result, Err(ProviderFetchFailure::Terminal { display }) if display == NEEDS_KEY_MESSAGE)
    }

    /// B6' (a): switch off with everything a request would need in place (a
    /// sealed token, every gate open) → no login read, no `Local State`, no
    /// request. Control: on, the key is loaded once and the server reached.
    #[test]
    fn switch_off_reads_nothing_opens_no_local_state_and_sends_nothing() {
        let tmp = TempDir::new("soff");
        let db = added_sealed(&tmp.path().join("p"));
        let gates = Gates::all_on();

        let server = serve(None);
        let (off, counts) = sealed_seam(false, &server.base, vec![db.clone()], &gates);
        assert!(run(off).is_empty());
        assert_eq!(counts.reads.load(Ordering::SeqCst), 0, "login DB read while off");
        assert_eq!(gates.loads(), 0, "Local State opened while off");
        assert_eq!(server.hits(), 0, "request sent while off");

        let server = serve(None);
        let (on, _) = sealed_seam(true, &server.base, vec![db], &gates);
        let rows = run(on);
        assert!(rows[0].1.is_ok(), "{:?}", display(&rows[0].1));
        assert_eq!(gates.loads(), 1, "control never loaded the key");
        assert!(server.hits() > 0, "control sent nothing");
        // The decrypted token is the one the cookie carries.
        let head = server.heads.lock().unwrap()[0].clone();
        assert!(head.contains(SEAL_JWT), "the unsealed token was not sent");
    }

    /// D2 / R2: each gate off alone (sync off, profile not configured, no
    /// consent) gives the needs-key row, opens no `Local State` and sends
    /// nothing. Control: every gate on opens it once.
    /// Mutations: ignore consent; ignore sync-enabled; ignore "configured".
    #[test]
    fn each_gate_off_is_needs_key_without_opening_local_state() {
        let tmp = TempDir::new("gates");
        let db = added_sealed(&tmp.path().join("p"));
        for (name, gates) in [
            ("sync off", Gates::new(false, true, true)),
            ("not configured", Gates::new(true, false, true)),
            ("no consent", Gates::new(true, true, false)),
        ] {
            let server = serve(None);
            let rows = run(sealed_seam(true, &server.base, vec![db.clone()], &gates).0);
            assert_eq!(keys(&rows), [None], "{name}");
            assert!(is_needs_key(&rows[0].1), "{name}: {:?}", display(&rows[0].1));
            assert_eq!(gates.loads(), 0, "{name}: Local State opened");
            assert_eq!(server.hits(), 0, "{name}: request sent");
        }
        let gates = Gates::all_on();
        let server = serve(None);
        let rows = run(sealed_seam(true, &server.base, vec![db], &gates).0);
        assert!(rows[0].1.is_ok(), "{:?}", display(&rows[0].1));
        assert_eq!(gates.loads(), 1);
    }

    /// The default profile has no "configured" gate, but sync and consent
    /// still apply.
    #[test]
    fn the_default_profile_needs_sync_and_consent() {
        let tmp = TempDir::new("dgates");
        let db = login_db(&tmp.path().join("d"), &sealed_token(SEALED_V10_B64), USER_A);
        for (gates, opens) in [
            (Gates::new(false, false, true), false),
            (Gates::new(true, false, false), false),
            (Gates::new(true, false, true), true),
        ] {
            let server = serve(None);
            let rows = run(sealed_seam(true, &server.base, vec![db.clone()], &gates).0);
            assert_eq!(rows[0].1.is_ok(), opens, "{:?}", display(&rows[0].1));
            assert_eq!(is_needs_key(&rows[0].1), !opens);
            assert_eq!(gates.loads(), usize::from(opens));
        }
    }

    /// R2: the gate is read again immediately before `Local State` (not only
    /// when the open starts): the profile removed in between is needs-key
    /// and the key is never loaded. And the blob's shape is judged first: a
    /// non-`v10` blob is refused before any gate is read.
    #[test]
    fn the_gate_is_read_just_before_local_state_after_the_shape_check() {
        use crate::cursor_desktop::seal_fixture::SEALED_V20_B64;
        use base64::Engine as _;
        let tmp = TempDir::new("order");
        let root = tmp.path().join("p");
        let db = LoginDb {
            id: PROFILE_ID.to_string(),
            path: cursor_desktop::profile_db_path(&root),
            root: Some(root.clone()),
        };
        let blob = |b64: &str| base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
        let gates = Gates::all_on();
        let reads = AtomicUsize::new(0);
        // Listed when the open starts, gone at every later read.
        let config = || {
            let first = reads.fetch_add(1, Ordering::SeqCst) == 0;
            gates.listed.store(first, Ordering::SeqCst);
            gates.config(&root)
        };
        let consent_reads = AtomicUsize::new(0);
        let consent = || {
            consent_reads.fetch_add(1, Ordering::SeqCst);
            true
        };
        let loads = AtomicUsize::new(0);
        let loader = |_: &Path| -> Result<Box<dyn SealKey>, ()> {
            loads.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(crate::win_safe_storage::test_support::key_from_raw(SEAL_KEY)))
        };
        let removed = cursor_sync::open_sealed_for_quota_for_test(
            db.quota_login(),
            &blob(SEALED_V10_B64),
            &db.path,
            &config,
            &consent,
            &loader,
        );
        assert_eq!(removed, Err(QuotaSealError::NeedsKey));
        assert!(reads.load(Ordering::SeqCst) >= 2, "the gate was not read again");
        assert_eq!(loads.load(Ordering::SeqCst), 0);

        reads.store(0, Ordering::SeqCst);
        consent_reads.store(0, Ordering::SeqCst);
        let unsupported = cursor_sync::open_sealed_for_quota_for_test(
            db.quota_login(),
            &blob(SEALED_V20_B64),
            &db.path,
            &config,
            &consent,
            &loader,
        );
        assert_eq!(unsupported, Err(QuotaSealError::Unopened));
        assert_eq!(consent_reads.load(Ordering::SeqCst), 0, "consent read before the shape check");
        assert_eq!(loads.load(Ordering::SeqCst), 0);
    }

    /// The production open reads the real sync config and consent. The
    /// profile is an added one under a temp root, so even a gate that wrongly
    /// passes finds no `Local State` there (Unopened): never the user's key.
    /// Mutations: pass `|| true` as the consent, or ignore `config().enabled`,
    /// in `open_sealed_for_quota`.
    #[test]
    fn the_production_open_reads_the_sync_config_and_consent() {
        use base64::Engine as _;
        let _sync = cursor_sync::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _consent = crate::keychain_consent::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = TempDir::new("prod");
        let root = tmp.path().join("p");
        let blob = base64::engine::general_purpose::STANDARD
            .decode(SEALED_V10_B64)
            .unwrap();
        for (enabled, consent, expected) in [
            (true, false, QuotaSealError::NeedsKey),
            (false, true, QuotaSealError::NeedsKey),
            (true, true, QuotaSealError::Unopened),
        ] {
            cursor_sync::set_config_for_test(cursor_sync::Config {
                enabled,
                profiles: vec![cursor_sync::Profile {
                    id: PROFILE_ID.to_string(),
                    root: root.clone(),
                }],
                ..cursor_sync::Config::default()
            });
            crate::keychain_consent::set_from_json(&format!(r#"{{"cursor":{consent}}}"#)).unwrap();
            assert_eq!(
                cursor_sync::open_sealed_for_quota(
                    QuotaLogin::Added {
                        id: PROFILE_ID,
                        root: root.as_path(),
                    },
                    &blob
                ),
                Err(expected),
                "sync {enabled}, consent {consent}"
            );
        }
        cursor_sync::set_config_for_test(cursor_sync::Config::default());
        crate::keychain_consent::reset_for_test();
    }

    /// (c) A sealed account the gate refuses keeps its own row beside an
    /// account whose session opened.
    #[test]
    fn needs_key_row_beside_a_working_account() {
        let tmp = TempDir::new("beside");
        let a = login_db(&tmp.path().join("a"), &live(USER_C), USER_C);
        let sealed_db = added_sealed(&tmp.path().join("s"));
        let gates = Gates::new(true, true, false);
        let server = serve(None);
        let rows = run(sealed_seam(true, &server.base, vec![a, sealed_db], &gates).0);
        assert_eq!(
            keys(&rows),
            [Some(key_of(USER_C).as_str()), Some(key_of(USER_A).as_str())]
        );
        assert!(rows[0].1.is_ok());
        assert!(is_needs_key(&rows[1].1));
    }

    /// R9: a session unsealed from `Local State` re-reads the gate before
    /// each request: consent withdrawn after the first request sends nothing
    /// more and that account becomes its needs-key row. Control: a plaintext
    /// session under the same withdrawal sends all its requests.
    /// Mutation: drop the `sealed_from` re-check in `still_on`.
    #[test]
    fn a_sealed_session_stops_when_its_gate_closes_mid_poll() {
        let tmp = TempDir::new("r9");
        let gates = Gates::all_on();
        let withdrawing = |gates: &Gates| {
            let consent = gates.consent.clone();
            serve_with(move |_, path| {
                consent.store(false, Ordering::SeqCst);
                if path.starts_with(PLAN_INFO_PATH) {
                    ("200 OK", r#"{"planInfo":{"planName":"Pro","includedUsagePeriod":"INCLUDED_USAGE_PERIOD_MONTHLY"}}"#.to_string())
                } else if path.starts_with(USAGE_SUMMARY_PATH) {
                    ("200 OK", r#"{"billingCycleStart":"2099-01-01T00:00:00Z","billingCycleEnd":"2099-02-01T00:00:00Z","individualUsage":{"plan":{"totalPercentUsed":12.5}}}"#.to_string())
                } else {
                    ("404 Not Found", "{}".to_string())
                }
            })
        };

        let sealed_db = added_sealed(&tmp.path().join("s"));
        let server = withdrawing(&gates);
        let rows = run(sealed_seam(true, &server.base, vec![sealed_db], &gates).0);
        assert_eq!(keys(&rows), [None]);
        assert!(is_needs_key(&rows[0].1), "{:?}", display(&rows[0].1));
        assert_eq!(server.hits(), 1, "requests sent after consent was withdrawn");

        let plain = Gates::all_on();
        let plain_db = login_db(&tmp.path().join("plain"), &live(USER_B), USER_B);
        let server = withdrawing(&plain);
        let rows = run(sealed_seam(true, &server.base, vec![plain_db], &plain).0);
        assert!(rows[0].1.is_ok(), "{:?}", display(&rows[0].1));
        assert_eq!(server.hits(), 3);
    }

    /// `root` spelt in upper case: the same folder by `same_root`.
    fn respelt(root: &Path) -> PathBuf {
        PathBuf::from(root.to_string_lossy().to_uppercase())
    }

    /// R2: the sealed open is bound to the profile by id AND root. The login
    /// was read from root A; the same id now configured with root B gives
    /// the needs-key row, `Local State` is not opened (neither B's nor A's)
    /// and nothing is sent. Control: the id configured with A spelt another
    /// way opens once, with `Local State` taken from the configured
    /// spelling. Mutations: find the profile by id only in
    /// `open_sealed_for_quota_with` (B's `Local State` is then loaded);
    /// build the slot's root from the login instead of the configuration.
    #[test]
    fn a_profile_re_pointed_to_another_root_is_needs_key_without_opening_local_state() {
        let tmp = TempDir::new("repoint");
        let db = added_sealed(&tmp.path().join("p"));

        let gates = Gates::all_on();
        gates.repoint(&tmp.path().join("q"));
        let server = serve(None);
        let rows = run(sealed_seam(true, &server.base, vec![db.clone()], &gates).0);
        assert_eq!(keys(&rows), [None]);
        assert!(is_needs_key(&rows[0].1), "{:?}", display(&rows[0].1));
        assert_eq!(gates.loads(), 0, "Local State opened for a re-pointed id");
        assert_eq!(server.hits(), 0, "request sent for a re-pointed id");

        let gates = Gates::all_on();
        let spelt = respelt(db.root.as_deref().unwrap());
        gates.repoint(&spelt);
        let server = serve(None);
        let rows = run(sealed_seam(true, &server.base, vec![db], &gates).0);
        assert!(rows[0].1.is_ok(), "{:?}", display(&rows[0].1));
        assert_eq!(gates.loads(), 1);
        assert_eq!(*gates.loaded.lock().unwrap(), [spelt.join("Local State")]);
    }

    /// R9: a session unsealed from root A whose profile id is
    /// re-pointed to root B after the first request sends nothing more and
    /// becomes the needs-key row. Control: re-pointed to A spelt another way,
    /// the session sends all three requests.
    /// Mutation: compare the id only in `QuotaLogin::listed_in` (the
    /// re-check `quota_seal_allowed` makes).
    #[test]
    fn a_sealed_session_stops_when_its_profile_is_re_pointed_mid_poll() {
        let tmp = TempDir::new("r9root");
        let db = added_sealed(&tmp.path().join("p"));
        let repointing = |gates: &Gates, to: PathBuf| {
            let g = gates.clone();
            serve_with(move |_, path| {
                g.repoint(&to);
                if path.starts_with(PLAN_INFO_PATH) {
                    ("200 OK", r#"{"planInfo":{"planName":"Pro","includedUsagePeriod":"INCLUDED_USAGE_PERIOD_MONTHLY"}}"#.to_string())
                } else if path.starts_with(USAGE_SUMMARY_PATH) {
                    ("200 OK", r#"{"billingCycleStart":"2099-01-01T00:00:00Z","billingCycleEnd":"2099-02-01T00:00:00Z","individualUsage":{"plan":{"totalPercentUsed":12.5}}}"#.to_string())
                } else {
                    ("404 Not Found", "{}".to_string())
                }
            })
        };

        let gates = Gates::all_on();
        let server = repointing(&gates, tmp.path().join("q"));
        let rows = run(sealed_seam(true, &server.base, vec![db.clone()], &gates).0);
        assert_eq!(keys(&rows), [None]);
        assert!(is_needs_key(&rows[0].1), "{:?}", display(&rows[0].1));
        assert_eq!(server.hits(), 1, "requests sent after the id was re-pointed");

        let gates = Gates::all_on();
        let server = repointing(&gates, respelt(db.root.as_deref().unwrap()));
        let rows = run(sealed_seam(true, &server.base, vec![db], &gates).0);
        assert!(rows[0].1.is_ok(), "{:?}", display(&rows[0].1));
        assert_eq!(server.hits(), 3);
    }
}
