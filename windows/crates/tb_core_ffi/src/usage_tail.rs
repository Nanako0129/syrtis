//! Live tokens/min + per-(client, agent, model) trace for the popover and the
//! menu-bar cat animation.
//!
//! Each `tick()` re-parses only files whose mtime falls inside the event
//! window plus a small margin (`modified_after`), so steady-state cost is a
//! stat sweep plus parsing the handful of currently-active session files.
//! The event window is replaced wholesale each tick — snapshot-replace rather
//! than incremental append means tokscale's own dedup handles duplicates and
//! cross-tick state never accumulates.

use chrono::{Duration, Local};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// Retain a generous window so any `rate_in_window` / `trace` query (max 10m in
/// practice) is satisfiable, and so the window stays correct across midnight.
const EVENT_WINDOW_SECS: i64 = 3600;

#[derive(Debug, Clone, Serialize)]
pub struct UsageEvent {
    pub ts_ms: i64,
    pub client: String,
    pub agent: String,
    pub model: String,
    pub input: i64,
    pub output: i64,
    pub reasoning: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub message_count: i32,
}

impl UsageEvent {
    fn total(&self) -> i64 {
        // saturating_add so #766's i64::MAX-clamped buckets (corrupt
        // Antigravity DB) can't overflow this always-on live-rate total in
        // debug/release (see agents_report.rs's map_report for the same
        // pattern).
        self.input
            .saturating_add(self.output)
            .saturating_add(self.reasoning)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TraceBucket {
    pub client: String,
    pub agent: String,
    pub model: String,
    pub tokens: i64,
    pub messages: u32,
    pub tokens_per_min: f32,
}

pub struct UsageTailer {
    events: Mutex<Vec<UsageEvent>>,
    /// Topology-sensitive source token from the last parse; when it hasn't
    /// changed, the event window is still correct (rate queries re-filter by
    /// timestamp on read) and the tick skips the parse entirely.
    last_source_token: Mutex<Option<u64>>,
}

impl UsageTailer {
    pub fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            last_source_token: Mutex::new(None),
        }
    }

    /// Re-parse recent local sessions via tokscale-core and replace the event
    /// window. Returns the number of events now in the window (cheap to compute
    /// and only used as a "did anything happen" hint by callers).
    pub fn tick(&self, context: &crate::LocalSourceContext) -> usize {
        self.tick_with(
            context,
            now_ms,
            |ctx, options, prev_token| {
                tokscale_core::parse_local_clients_if_changed_with_source_context(
                    ctx.resolved(),
                    options,
                    prev_token,
                )
            },
            |ctx, options| {
                tokscale_core::parse_local_clients_with_source_context(ctx.resolved(), options)
            },
        )
    }

    fn tick_with<Clock, Incremental, Fallback>(
        &self,
        context: &crate::LocalSourceContext,
        clock: Clock,
        incremental: Incremental,
        fallback: Fallback,
    ) -> usize
    where
        Clock: Fn() -> i64,
        Incremental: FnOnce(
            &crate::LocalSourceContext,
            tokscale_core::LocalParseOptions,
            Option<u64>,
        ) -> Result<tokscale_core::LocalTailScanOutcome, String>,
        Fallback: FnOnce(
            &crate::LocalSourceContext,
            tokscale_core::LocalParseOptions,
        ) -> Result<tokscale_core::ParsedMessages, String>,
    {
        // `since` is date-granular; reach back one day so a sub-hour window that
        // straddles midnight still sees yesterday's tail.
        let since = (Local::now() - Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        // `modified_after` is what bounds the per-tick parse cost: a session
        // log whose mtime predates the event window can't contain in-window
        // events (logs are append-only, mtime >= last event's timestamp), so
        // only files active within the window — plus a small margin for write
        // latency and clock skew — are re-parsed each tick.
        let window_reach_ms = (EVENT_WINDOW_SECS + 300) * 1000;
        let mut options = context.parse_options(None, None);
        options.since = Some(since);
        options.modified_after = Some(clock().saturating_sub(window_reach_ms).max(0) as u64);

        // Copy the prior token before any filesystem I/O so no mutex is held
        // across scanning or parsing, and `last_source_token` and `events` are
        // never nested.
        let previous_token = *self.last_source_token.lock();
        let outcome = incremental(context, options.clone(), previous_token);

        let (next_token, parsed) = match outcome {
            Ok(tokscale_core::LocalTailScanOutcome::Unchanged { .. }) => {
                return self.events.lock().len();
            }
            Ok(tokscale_core::LocalTailScanOutcome::Updated {
                source_token,
                parsed,
            }) => (Some(source_token), parsed),
            Err(_) => {
                // Probe/incremental scan failed: fall back to a plain parse.
                // On double failure, preserve the existing events and token.
                match fallback(context, options) {
                    Ok(parsed) => (None, parsed),
                    Err(_) => return self.events.lock().len(),
                }
            }
        };

        let cutoff = clock().saturating_sub(EVENT_WINDOW_SECS * 1000);
        let mut next: Vec<UsageEvent> = parsed
            .messages
            .into_iter()
            // ParsedMessage.timestamp is unix milliseconds (see
            // tokscale-core sessions::mod::timestamp_to_date, which feeds it to
            // chrono's timestamp_millis_opt).
            .filter(|m| m.timestamp >= cutoff)
            .map(|m| {
                let agent = m.agent.clone().unwrap_or_else(|| m.client.clone());
                UsageEvent {
                    ts_ms: m.timestamp,
                    client: m.client,
                    agent,
                    model: m.model_id,
                    input: m.input,
                    output: m.output,
                    reasoning: m.reasoning,
                    cache_read: m.cache_read,
                    cache_write: m.cache_write,
                    message_count: m.message_count,
                }
            })
            .collect();
        next.sort_by_key(|e| e.ts_ms);

        let len = next.len();
        *self.last_source_token.lock() = next_token;
        *self.events.lock() = next;
        len
    }

    #[allow(dead_code)] // kept for API symmetry with rate_in_window
    pub fn rate_per_min(&self) -> f32 {
        self.window_total(60) as f32
    }

    pub fn rate_in_window(&self, window_secs: i64) -> f32 {
        if window_secs <= 0 {
            return 0.0;
        }
        let total = self.window_total(window_secs) as f32;
        let window_min = window_secs as f32 / 60.0;
        total / window_min
    }

    fn window_total(&self, secs: i64) -> i64 {
        // saturating so a pathological `secs` can't overflow the cutoff.
        let cutoff = now_ms().saturating_sub(secs.saturating_mul(1000));
        let events = self.events.lock();
        // saturating_add: each event's total() is already saturated, but the
        // cross-event fold over a window can still overflow the same way.
        events
            .iter()
            .filter(|e| e.ts_ms >= cutoff)
            .map(|e| e.total())
            .fold(0i64, |acc, t| acc.saturating_add(t))
    }

    /// Per-(client, agent, model) breakdown over `window_secs`. Frontend
    /// decides whether to collapse rows by client based on the user's
    /// "detailed trace" setting.
    pub fn trace(&self, window_secs: i64) -> Vec<TraceBucket> {
        // Mirror rate_in_window's contract: a non-positive window has no events.
        // saturating_* so a garbage window_secs from the C side can't overflow
        // the cutoff; window_secs itself is left intact for the window_min
        // divisor below, so the per-minute rate is never distorted by a clamp.
        if window_secs <= 0 {
            return Vec::new();
        }
        let cutoff = now_ms().saturating_sub(window_secs.saturating_mul(1000));
        let events = self.events.lock();
        let mut groups: HashMap<(String, String, String), (i64, u32)> = HashMap::new();
        for e in events.iter() {
            if e.ts_ms < cutoff {
                continue;
            }
            let key = (e.client.clone(), e.agent.clone(), e.model.clone());
            let slot = groups.entry(key).or_insert((0, 0));
            // saturating_add: same cross-event overflow class as window_total.
            slot.0 = slot.0.saturating_add(e.total());
            slot.1 = slot.1.saturating_add(e.message_count.max(0) as u32);
        }
        let window_min = (window_secs as f32 / 60.0).max(1.0 / 60.0);
        let mut out: Vec<TraceBucket> = groups
            .into_iter()
            .map(|((client, agent, model), (tokens, messages))| TraceBucket {
                client,
                agent,
                model,
                tokens,
                messages,
                tokens_per_min: tokens as f32 / window_min,
            })
            .collect();
        out.sort_by_key(|b| std::cmp::Reverse(b.tokens));
        out
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #766 clamps corrupt Antigravity varints to `i64::MAX` per bucket. Two
    /// such events in the same window must saturate `window_total` /
    /// `rate_in_window` and the per-bucket `trace` fold, not overflow them (a
    /// plain `+`/`.sum()`/`+=` panics in debug / wraps in release).
    fn overlarge_event(ts_ms: i64, client: &str) -> UsageEvent {
        UsageEvent {
            ts_ms,
            client: client.to_string(),
            agent: "Main".to_string(),
            model: "gemini-3-pro".to_string(),
            input: i64::MAX,
            output: 0,
            reasoning: 0,
            cache_read: i64::MAX,
            cache_write: 0,
            message_count: 1,
        }
    }

    #[test]
    fn usage_event_total_saturates_on_overlarge_buckets() {
        let e = overlarge_event(0, "antigravity-cli");
        assert_eq!(e.total(), i64::MAX);
    }

    #[test]
    fn window_total_saturates_across_overlarge_events() {
        let tailer = UsageTailer::new();
        let now = now_ms();
        *tailer.events.lock() = vec![
            overlarge_event(now, "antigravity-cli"),
            overlarge_event(now, "antigravity-cli"),
        ];

        let total = tailer.window_total(3600);
        assert_eq!(total, i64::MAX);

        let rate = tailer.rate_in_window(3600);
        assert!(rate.is_finite(), "rate_in_window must not produce NaN/inf");
    }

    #[test]
    fn trace_counts_messages_without_dropping_zero_message_loop_tokens() {
        let tailer = UsageTailer::new();
        let now = now_ms();
        *tailer.events.lock() = vec![
            UsageEvent {
                ts_ms: now,
                client: "grok".to_string(),
                agent: "grok".to_string(),
                model: "grok-build".to_string(),
                input: 10,
                output: 2,
                reasoning: 0,
                cache_read: 3,
                cache_write: 0,
                message_count: 1,
            },
            UsageEvent {
                ts_ms: now,
                client: "grok".to_string(),
                agent: "grok".to_string(),
                model: "grok-build".to_string(),
                input: 0,
                output: 0,
                reasoning: 30,
                cache_read: 0,
                cache_write: 0,
                message_count: 0,
            },
        ];

        let buckets = tailer.trace(3600);
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].tokens, 45);
        assert_eq!(buckets[0].messages, 1);
        assert_eq!(tailer.window_total(3600), 45);
    }

    #[test]
    fn trace_saturates_across_overlarge_events_in_same_bucket() {
        let tailer = UsageTailer::new();
        let now = now_ms();
        *tailer.events.lock() = vec![
            overlarge_event(now, "antigravity-cli"),
            overlarge_event(now, "antigravity-cli"),
        ];

        let buckets = tailer.trace(3600);
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].tokens, i64::MAX);
        assert_eq!(buckets[0].messages, 2);
    }

    static TAIL_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct IsolatedTailEnv {
        _guard: std::sync::MutexGuard<'static, ()>,
        saved_config_dir: Option<std::ffi::OsString>,
        _config_dir: std::path::PathBuf,
        home_dir: std::path::PathBuf,
    }

    impl IsolatedTailEnv {
        fn new(label: &str) -> Self {
            let guard = TAIL_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let stamp = format!(
                "tokenbar-usage-tail-{label}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            let root = std::env::temp_dir().join(stamp);
            let config_dir = root.join("config");
            let home_dir = root.join("home");
            std::fs::create_dir_all(&config_dir).expect("create isolated config dir");
            std::fs::create_dir_all(&home_dir).expect("create isolated home dir");
            let saved_config_dir = std::env::var_os("TOKSCALE_CONFIG_DIR");
            // SAFETY: serialized under `TAIL_ENV_LOCK`.
            unsafe {
                std::env::set_var("TOKSCALE_CONFIG_DIR", &config_dir);
            }
            Self {
                _guard: guard,
                saved_config_dir,
                _config_dir: config_dir,
                home_dir,
            }
        }

        fn context(&self) -> crate::LocalSourceContext {
            crate::LocalSourceContext::capture(
                Some(self.home_dir.clone()),
                false,
                tokscale_core::ScannerSettings::default(),
            )
            .expect("capture isolated tail context")
        }
    }

    impl Drop for IsolatedTailEnv {
        fn drop(&mut self) {
            unsafe {
                match &self.saved_config_dir {
                    Some(prev) => std::env::set_var("TOKSCALE_CONFIG_DIR", prev),
                    None => std::env::remove_var("TOKSCALE_CONFIG_DIR"),
                }
            }
            if let Some(root) = self.home_dir.parent() {
                let _ = std::fs::remove_dir_all(root);
            }
        }
    }

    fn claude_assistant_line(id: &str, req_id: &str, ts_ms: i64, input: i64, output: i64) -> String {
        use chrono::TimeZone as _;
        let ts = chrono::Utc
            .timestamp_millis_opt(ts_ms)
            .single()
            .expect("valid timestamp")
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        format!(
            r#"{{"type":"assistant","uuid":"uuid-{id}","requestId":"{req_id}","timestamp":"{ts}","message":{{"id":"{id}","model":"claude-sonnet-4-20250514","usage":{{"input_tokens":{input},"output_tokens":{output},"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}}}}"#
        )
    }

    #[test]
    fn tick_with_updated_then_unchanged_and_append_reuses_single_pass_incremental() {
        let env = IsolatedTailEnv::new("single-pass");
        let ctx = env.context();
        let now = now_ms();
        let projects_dir = env.home_dir.join(".claude").join("projects").join("tail-test");
        std::fs::create_dir_all(&projects_dir).expect("create claude projects dir");
        let transcript = projects_dir.join("session.jsonl");
        let line1 = claude_assistant_line("msg_tail_1", "req_tail_1", now - 60_000, 100, 25);
        std::fs::write(&transcript, format!("{line1}\n")).expect("write line1");

        let tailer = UsageTailer::new();
        let clock_calls = std::sync::atomic::AtomicUsize::new(0);
        let clock = || {
            clock_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            now
        };

        // Tick 1: cold Updated.
        let count1 = tailer.tick_with(
            &ctx,
            &clock,
            |c, o, prev| {
                assert!(prev.is_none());
                tokscale_core::parse_local_clients_if_changed_with_source_context(
                    c.resolved(),
                    o,
                    prev,
                )
            },
            |_, _| panic!("fallback must not run on Ok"),
        );
        assert_eq!(count1, 1);
        let token1 = *tailer.last_source_token.lock();
        assert!(token1.is_some());

        // Tick 2: Unchanged skips parse and only calls clock() once (for modified_after).
        clock_calls.store(0, std::sync::atomic::Ordering::Relaxed);
        let count2 = tailer.tick_with(
            &ctx,
            &clock,
            |c, o, prev| {
                assert_eq!(prev, token1);
                tokscale_core::parse_local_clients_if_changed_with_source_context(
                    c.resolved(),
                    o,
                    prev,
                )
            },
            |_, _| panic!("fallback must not run on Unchanged"),
        );
        assert_eq!(count2, 1);
        assert_eq!(clock_calls.load(std::sync::atomic::Ordering::Relaxed), 1);

        // Tick 3: append a second line -> Updated with 2 events and new token.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let line2 = claude_assistant_line("msg_tail_2", "req_tail_2", now - 30_000, 200, 50);
        std::fs::write(&transcript, format!("{line1}\n{line2}\n")).expect("write line2");
        let count3 = tailer.tick_with(
            &ctx,
            &clock,
            |c, o, prev| {
                tokscale_core::parse_local_clients_if_changed_with_source_context(
                    c.resolved(),
                    o,
                    prev,
                )
            },
            |_, _| panic!("fallback must not run on append"),
        );
        assert_eq!(count3, 2);
        assert_ne!(*tailer.last_source_token.lock(), token1);
    }

    #[test]
    fn tick_with_clock_zero_clamps_modified_after_and_cutoff_without_underflow() {
        let env = IsolatedTailEnv::new("clock-zero");
        let ctx = env.context();
        let tailer = UsageTailer::new();
        let mut observed_modified_after = None;
        let count = tailer.tick_with(
            &ctx,
            || 0,
            |c, o, prev| {
                observed_modified_after = o.modified_after;
                tokscale_core::parse_local_clients_if_changed_with_source_context(
                    c.resolved(),
                    o,
                    prev,
                )
            },
            |_, _| panic!("fallback must not run on empty isolated home"),
        );
        assert_eq!(observed_modified_after, Some(0));
        assert_eq!(count, 0);
    }

    #[test]
    fn tick_with_incremental_error_falls_back_and_preserves_state_on_double_failure() {
        let env = IsolatedTailEnv::new("fallback");
        let ctx = env.context();
        let now = now_ms();
        let tailer = UsageTailer::new();
        *tailer.last_source_token.lock() = Some(42);
        *tailer.events.lock() = vec![UsageEvent {
            ts_ms: now - 10_000,
            client: "claude".to_string(),
            agent: "claude".to_string(),
            model: "claude-sonnet-4".to_string(),
            input: 10,
            output: 5,
            reasoning: 0,
            cache_read: 0,
            cache_write: 0,
            message_count: 1,
        }];

        // Double failure: both incremental and fallback return Err -> existing
        // events and last_source_token stay untouched.
        let count_double_err = tailer.tick_with(
            &ctx,
            || now,
            |_, _, _| Err("probe failed".to_string()),
            |_, _| Err("fallback failed".to_string()),
        );
        assert_eq!(count_double_err, 1);
        assert_eq!(*tailer.last_source_token.lock(), Some(42));
        assert_eq!(tailer.events.lock().len(), 1);

        // Incremental Err + fallback Ok: clears last_source_token and replaces events.
        let count_fallback_ok = tailer.tick_with(
            &ctx,
            || now,
            |_, _, _| Err("probe failed".to_string()),
            |c, o| tokscale_core::parse_local_clients_with_source_context(c.resolved(), o),
        );
        assert_eq!(count_fallback_ok, 0);
        assert_eq!(*tailer.last_source_token.lock(), None);
        assert!(tailer.events.lock().is_empty());
    }
}
