//! Live tokens/min + per-(client, agent, model) trace for the popover and the
//! menu-bar cat animation.
//!
//! Each `tick()` re-parses only files whose mtime falls inside the event
//! window plus a small margin (`modified_after`), so steady-state cost is a
//! stat sweep plus parsing the handful of currently-active session files.
//! The event window is replaced wholesale each tick — snapshot-replace rather
//! than incremental append means tokscale's own dedup handles duplicates and
//! cross-tick state never accumulates.

use chrono::{Duration, Local, TimeZone};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
#[cfg(all(test, target_os = "macos"))]
use std::sync::atomic::{AtomicUsize, Ordering};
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
    /// Ticks that attempted the parse (whether it succeeded or failed) rather
    /// than taking the unchanged-token skip; lets the benchmark tell a paid
    /// parse from a skip without a second token probe. Test builds only.
    #[cfg(all(test, target_os = "macos"))]
    parses: AtomicUsize,
}

impl UsageTailer {
    pub fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            last_source_token: Mutex::new(None),
            #[cfg(all(test, target_os = "macos"))]
            parses: AtomicUsize::new(0),
        }
    }

    #[cfg(all(test, target_os = "macos"))]
    pub fn parse_count(&self) -> usize {
        self.parses.load(Ordering::Relaxed)
    }

    /// Re-parse recent local sessions via tokscale-core and replace the event
    /// window. Returns the number of events now in the window (cheap to compute
    /// and only used as a "did anything happen" hint by callers).
    pub fn tick(&self) -> usize {
        self.tick_with(&crate::LocalSourceContext::current(), now_ms)
    }

    /// `tick` with its sources and wall clock injected, so a benchmark can pin
    /// a captured corpus and a fixed time and see the same window on every
    /// run. Production passes the current context and `now_ms`, read for `since`,
    /// `modified_after`, and (only when events are updated) the event cutoff.
    pub fn tick_with(&self, context: &crate::LocalSourceContext, clock: impl Fn() -> i64) -> usize {
        self.tick_with_drivers(
            context,
            clock,
            tokscale_core::parse_local_clients_if_changed,
            tokscale_core::parse_local_clients,
        )
    }

    fn tick_with_drivers(
        &self,
        context: &crate::LocalSourceContext,
        clock: impl Fn() -> i64,
        incremental: impl FnOnce(
            tokscale_core::LocalParseOptions,
            Option<u64>,
        ) -> Result<tokscale_core::LocalTailScanOutcome, String>,
        full: impl FnOnce(tokscale_core::LocalParseOptions) -> Result<tokscale_core::ParsedMessages, String>,
    ) -> usize {
        // `since` is date-granular; reach back one day so a sub-hour window that
        // straddles midnight still sees yesterday's tail.
        let now_local = Local
            .timestamp_millis_opt(clock())
            .single()
            .unwrap_or_else(Local::now);
        let since = (now_local - Duration::days(1))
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

        // Snapshot the prior token before entering I/O or allocator relief so
        // neither mutex is ever held across scanning, parsing, or relief, and
        // the two mutexes are never locked simultaneously.
        let previous_token = *self.last_source_token.lock();

        enum TickOutcome {
            Unchanged {
                source_token: u64,
            },
            Updated {
                source_token: Option<u64>,
                events: Vec<UsageEvent>,
            },
            Failed,
        }

        // Convert `ParsedMessages` -> `Vec<UsageEvent>` and drop `ParsedMessages`
        // inside `run_with_allocator_relief` so `malloc_zone_pressure_relief`
        // runs after temporary parse buffers have been freed.
        let outcome = crate::run_with_allocator_relief(|| {
            match incremental(options.clone(), previous_token) {
                Ok(tokscale_core::LocalTailScanOutcome::Unchanged { source_token }) => {
                    TickOutcome::Unchanged { source_token }
                }
                Ok(tokscale_core::LocalTailScanOutcome::Updated {
                    source_token,
                    parsed,
                }) => {
                    #[cfg(all(test, target_os = "macos"))]
                    self.parses.fetch_add(1, Ordering::Relaxed);
                    let cutoff = clock().saturating_sub(EVENT_WINDOW_SECS * 1000);
                    let events = parsed_to_events(parsed, cutoff);
                    TickOutcome::Updated {
                        source_token: Some(source_token),
                        events,
                    }
                }
                Err(_) => {
                    // Single-pass probe/scan failed: fall back to the full
                    // materialized local parse. Clear `last_source_token` only
                    // when fallback succeeds; double failure preserves both
                    // `events` and `last_source_token`.
                    #[cfg(all(test, target_os = "macos"))]
                    self.parses.fetch_add(1, Ordering::Relaxed);
                    match full(options) {
                        Ok(parsed) => {
                            let cutoff = clock().saturating_sub(EVENT_WINDOW_SECS * 1000);
                            let events = parsed_to_events(parsed, cutoff);
                            TickOutcome::Updated {
                                source_token: None,
                                events,
                            }
                        }
                        Err(_) => TickOutcome::Failed,
                    }
                }
            }
        });

        match outcome {
            TickOutcome::Unchanged { source_token } => {
                *self.last_source_token.lock() = Some(source_token);
                self.events.lock().len()
            }
            TickOutcome::Updated {
                source_token,
                events,
            } => {
                *self.last_source_token.lock() = source_token;
                let len = events.len();
                *self.events.lock() = events;
                len
            }
            TickOutcome::Failed => self.events.lock().len(),
        }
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

fn parsed_to_events(parsed: tokscale_core::ParsedMessages, cutoff: i64) -> Vec<UsageEvent> {
    let mut next: Vec<UsageEvent> = parsed
        .messages
        .into_iter()
        // ParsedMessage.timestamp is unix milliseconds (see
        // tokscale-core sessions::mod::timestamp_to_date, which feeds it to
        // chrono's timestamp_millis_opt).
        .filter(|m| m.timestamp >= cutoff)
        .map(|m| {
            let agent = m.agent.unwrap_or_else(|| m.client.clone());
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
    next
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// Tail measurement harness for the CPU work. The two benches are `#[ignore]`;
// its small unit tests (digest, record appending, source-line selection, the
// corpus guard, count parsing) run in the normal suite. macOS only: it reads
// CPU through a hand-declared getrusage with Darwin's layout.
#[cfg(all(test, target_os = "macos"))]
#[path = "usage_tail_bench.rs"]
mod bench;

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

    /// Serializes `TOKSCALE_CONFIG_DIR` overrides for `tick_with` tests so no
    /// test ever reads or writes the real `~/.config/tokscale` cache.
    struct IsolatedTailEnv {
        _tail_guard: std::sync::MutexGuard<'static, ()>,
        _scan_guard: std::sync::MutexGuard<'static, ()>,
        _cursor_guard: std::sync::MutexGuard<'static, ()>,
        _extra_guard: std::sync::MutexGuard<'static, ()>,
        saved_config_dir: Option<std::ffi::OsString>,
        _config_dir: tempfile::TempDir,
        home_dir: tempfile::TempDir,
    }

    impl IsolatedTailEnv {
        fn new() -> Self {
            let tail_guard = TAIL_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let scan_guard = crate::SCAN_CACHE_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let cursor_guard = crate::cursor_sync::TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let extra_guard = crate::extra_scan_paths::TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let config_dir = tempfile::tempdir().expect("isolated config tempdir");
            let home_dir = tempfile::tempdir().expect("isolated home tempdir");
            let saved_config_dir = std::env::var_os("TOKSCALE_CONFIG_DIR");
            // SAFETY: serialized under `TAIL_ENV_LOCK` + crate scan/cursor/extra locks.
            unsafe {
                std::env::set_var("TOKSCALE_CONFIG_DIR", config_dir.path());
            }
            Self {
                _tail_guard: tail_guard,
                _scan_guard: scan_guard,
                _cursor_guard: cursor_guard,
                _extra_guard: extra_guard,
                saved_config_dir,
                _config_dir: config_dir,
                home_dir,
            }
        }

        fn context(&self) -> crate::LocalSourceContext {
            #[cfg(target_os = "macos")]
            {
                crate::LocalSourceContext::for_corpus(self.home_dir.path().to_path_buf())
            }
            #[cfg(not(target_os = "macos"))]
            {
                crate::LocalSourceContext::for_home(self.home_dir.path().to_path_buf())
            }
        }
    }

    impl Drop for IsolatedTailEnv {
        fn drop(&mut self) {
            // SAFETY: still holding `TAIL_ENV_LOCK` and sibling test locks until
            // struct fields drop in declaration order after `Drop::drop`.
            unsafe {
                match &self.saved_config_dir {
                    Some(prev) => std::env::set_var("TOKSCALE_CONFIG_DIR", prev),
                    None => std::env::remove_var("TOKSCALE_CONFIG_DIR"),
                }
            }
        }
    }

    fn claude_assistant_line(id: &str, req_id: &str, ts_ms: i64, input: i64, output: i64) -> String {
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
        let env = IsolatedTailEnv::new();
        let ctx = env.context();
        let now = now_ms();
        let projects_dir = env.home_dir.path().join(".claude/projects/tail-test");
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

        // First tick: Updated (token was None) -> 1 event, parses == 1, 3 clock calls.
        let count1 = tailer.tick_with(&ctx, clock);
        assert_eq!(count1, 1);
        let token1 = *tailer.last_source_token.lock();
        assert!(token1.is_some());
        assert_eq!(clock_calls.load(std::sync::atomic::Ordering::Relaxed), 3);
        #[cfg(target_os = "macos")]
        assert_eq!(tailer.parse_count(), 1);

        // Second tick with no file changes: Unchanged -> 1 event, parses stays 1,
        // clock only called twice (since + modified_after, not cutoff).
        clock_calls.store(0, std::sync::atomic::Ordering::Relaxed);
        let count2 = tailer.tick_with(&ctx, clock);
        assert_eq!(count2, 1);
        assert_eq!(*tailer.last_source_token.lock(), token1);
        assert_eq!(clock_calls.load(std::sync::atomic::Ordering::Relaxed), 2);
        #[cfg(target_os = "macos")]
        assert_eq!(tailer.parse_count(), 1);

        // Append a second event and re-tick: Updated -> 2 sorted events, token moves, parses == 2.
        let line2 = claude_assistant_line("msg_tail_2", "req_tail_2", now - 30_000, 200, 50);
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&transcript)
                .expect("open transcript for append");
            writeln!(f, "{line2}").expect("append line2");
        }
        clock_calls.store(0, std::sync::atomic::Ordering::Relaxed);
        let count3 = tailer.tick_with(&ctx, clock);
        assert_eq!(count3, 2);
        let token2 = *tailer.last_source_token.lock();
        assert!(token2.is_some());
        assert_ne!(token2, token1);
        assert_eq!(clock_calls.load(std::sync::atomic::Ordering::Relaxed), 3);
        #[cfg(target_os = "macos")]
        assert_eq!(tailer.parse_count(), 2);
        {
            let events = tailer.events.lock();
            assert_eq!(events.len(), 2);
            assert!(events[0].ts_ms <= events[1].ts_ms);
            assert_eq!(events[0].input, 100);
            assert_eq!(events[1].input, 200);
        }

        // Fourth tick with no further changes: Unchanged again.
        let count4 = tailer.tick_with(&ctx, clock);
        assert_eq!(count4, 2);
        assert_eq!(*tailer.last_source_token.lock(), token2);
        #[cfg(target_os = "macos")]
        assert_eq!(tailer.parse_count(), 2);
    }

    #[test]
    fn tick_with_clock_zero_clamps_modified_after_and_cutoff_without_underflow() {
        let env = IsolatedTailEnv::new();
        let ctx = env.context();
        let tailer = UsageTailer::new();

        // Real engine call with clock = 0 on an empty isolated home must not panic
        // or wrap `modified_after` to a huge u64.
        assert_eq!(tailer.tick_with(&ctx, || 0), 0);

        // Verify the exact options passed to the driver for both clock = 0 and clock = i64::MIN.
        for low_clock in [0i64, i64::MIN] {
            let mut seen_modified_after = None;
            let n = tailer.tick_with_drivers(
                &ctx,
                || low_clock,
                |opts, _| {
                    seen_modified_after = opts.modified_after;
                    Ok(tokscale_core::LocalTailScanOutcome::Updated {
                        source_token: 99,
                        parsed: tokscale_core::ParsedMessages {
                            messages: vec![tokscale_core::ParsedMessage {
                                client: "claude".into(),
                                model_id: "claude-sonnet-4".into(),
                                provider_id: "anthropic".into(),
                                session_id: "s".into(),
                                workspace_key: None,
                                workspace_label: None,
                                timestamp: low_clock,
                                date: "1970-01-01".into(),
                                input: 10,
                                output: 5,
                                cache_read: 0,
                                cache_write: 0,
                                reasoning: 0,
                                duration_ms: None,
                                message_count: 1,
                                agent: None,
                            }],
                            counts: tokscale_core::ClientCounts::new(),
                            processing_time_ms: 0,
                        },
                    })
                },
                |_| panic!("fallback should not run on Updated"),
            );
            assert_eq!(seen_modified_after, Some(0));
            assert_eq!(n, 1);
            assert_eq!(tailer.events.lock()[0].ts_ms, low_clock);
        }
    }

    #[test]
    fn tick_with_incremental_error_falls_back_and_preserves_state_on_double_failure() {
        let env = IsolatedTailEnv::new();
        let ctx = env.context();
        let now = now_ms();
        let tailer = UsageTailer::new();

        // Seed existing events and token.
        *tailer.events.lock() = vec![UsageEvent {
            ts_ms: now - 10_000,
            client: "claude".into(),
            agent: "claude".into(),
            model: "seed-model".into(),
            input: 7,
            output: 3,
            reasoning: 0,
            cache_read: 0,
            cache_write: 0,
            message_count: 1,
        }];
        *tailer.last_source_token.lock() = Some(42);

        // Double failure: both incremental and fallback fail -> parses +1,
        // existing events and last_source_token stay completely intact.
        let count_double_err = tailer.tick_with_drivers(
            &ctx,
            || now,
            |_, prev| {
                assert_eq!(prev, Some(42));
                Err("incremental probe error".into())
            },
            |_| Err("fallback parse error".into()),
        );
        assert_eq!(count_double_err, 1);
        assert_eq!(*tailer.last_source_token.lock(), Some(42));
        assert_eq!(tailer.events.lock()[0].model, "seed-model");
        #[cfg(target_os = "macos")]
        assert_eq!(tailer.parse_count(), 1);

        // Single failure (incremental Err, fallback Ok): parses +1, events replaced
        // with cutoff-filtered sorted events, and last_source_token cleared to None.
        let count_fallback_ok = tailer.tick_with_drivers(
            &ctx,
            || now,
            |_, prev| {
                assert_eq!(prev, Some(42));
                Err("incremental probe error".into())
            },
            |_| {
                Ok(tokscale_core::ParsedMessages {
                    messages: vec![
                        // Older than EVENT_WINDOW_SECS: must be filtered out by cutoff.
                        tokscale_core::ParsedMessage {
                            client: "codex".into(),
                            model_id: "stale-model".into(),
                            provider_id: "openai".into(),
                            session_id: "old".into(),
                            workspace_key: None,
                            workspace_label: None,
                            timestamp: now - (EVENT_WINDOW_SECS + 60) * 1000,
                            date: "2026-12-13".into(),
                            input: 99,
                            output: 1,
                            cache_read: 0,
                            cache_write: 0,
                            reasoning: 0,
                            duration_ms: None,
                            message_count: 1,
                            agent: None,
                        },
                        tokscale_core::ParsedMessage {
                            client: "codex".into(),
                            model_id: "fresh-model".into(),
                            provider_id: "openai".into(),
                            session_id: "new".into(),
                            workspace_key: None,
                            workspace_label: None,
                            timestamp: now - 5_000,
                            date: "2026-12-13".into(),
                            input: 50,
                            output: 10,
                            cache_read: 0,
                            cache_write: 0,
                            reasoning: 0,
                            duration_ms: None,
                            message_count: 1,
                            agent: Some("codex-sub".into()),
                        },
                    ],
                    counts: tokscale_core::ClientCounts::new(),
                    processing_time_ms: 1,
                })
            },
        );
        assert_eq!(count_fallback_ok, 1);
        assert_eq!(*tailer.last_source_token.lock(), None);
        {
            let events = tailer.events.lock();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].model, "fresh-model");
            assert_eq!(events[0].agent, "codex-sub");
            assert_eq!(events[0].input, 50);
        }
        #[cfg(target_os = "macos")]
        assert_eq!(tailer.parse_count(), 2);
    }
}
