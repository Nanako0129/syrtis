//! C-ABI bridge over tokscale-core for the Swift app.
//!
//! Contract: every entry point returns a heap-allocated, NUL-terminated JSON
//! string; the caller must release it with `tb_free`. Entry points are
//! synchronous — Swift calls them from a background thread.
//!
//! Envelope: every entry point (except the legacy `tb_probe`, whose shape is
//! `{"ok":true,"messages":N,"opencodeDb":{...}}`, documented at `tb_probe`) wraps its
//! payload as `{"ok":true,"data":<payload>}` on success and
//! `{"ok":false,"err":"..."}` on failure. The `data` shapes mirror the Tauri
//! frontend contract (`src/lib/types.ts` / `src/lib/agentUsage.ts` in the
//! TokenBar-tokcat repo) exactly.
//!
//! The report modules are ports of the Tauri backend modules of the same
//! names (TokenBar-tokcat/src-tauri/src/*.rs) with the Tauri command plumbing
//! stripped; keep them diffable against the originals.

mod agent_account_scope;
mod agent_antigravity;
mod agent_copilot;
mod agent_cursor;
mod agent_factory;
mod agent_grok;
mod agent_grokbot;
mod agent_kiro;
mod agent_opencode_go;
mod agent_quota_duration;
mod agent_quota_history;
mod agent_usage;
mod agents_report;
mod claude_config_dirs;
mod cursor_billing_v2;
mod cursor_desktop;
mod cursor_sync;
mod extra_scan_paths;
mod filter_parity_probe;
mod hourly_report;
mod keychain_consent;
mod kiro_integrations;
#[cfg(target_os = "macos")]
mod macos_safe_storage;
mod window_usage;
mod model_report;
#[cfg(test)]
mod opencode_db_acceptance;
#[cfg(unix)]
mod remote_agent;
#[cfg(unix)]
mod remote_pages;
mod opencode_integrations;
mod usage_graph;
mod usage_tail;
mod user_scanner_settings;

use std::collections::{BTreeMap, HashMap};
use std::ffi::{c_char, CStr, CString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, RwLock};
use std::time::{Duration, Instant};

use usage_tail::UsageTailer;

fn select_user_home(home: Option<PathBuf>, platform_home: Option<PathBuf>) -> Option<PathBuf> {
    home.filter(|path| !path.as_os_str().is_empty())
        .or(platform_home)
}

/// Resolve the user's home without requiring `HOME`, which is normally absent
/// for Windows GUI and Task Scheduler launches.
pub(crate) fn user_home_dir() -> Option<PathBuf> {
    select_user_home(
        std::env::var_os("HOME").map(PathBuf::from),
        dirs::home_dir(),
    )
}

/// The engine's source-message cache follows the process config dir, not the
/// fixture home, so a test that scans would read and rewrite the developer's
/// real `~/.config/tokscale` cache: 185s with the real HOME against 8.7s with
/// a clean one. One temp dir per test process keeps the cold write once
/// instead of per test.
///
/// TOKSCALE_CONFIG_DIR because it is the only switch `get_config_dir` honours
/// on macOS (XDG_CONFIG_HOME is ignored there), and it also turns off the
/// legacy-cache reads. It runs from the platform initializer list below,
/// before `main` and so before the test harness starts any thread, so this
/// one write cannot race a `getenv` (tests that set variables themselves,
/// like the cursor-sync `EngineEnv`, are outside that claim; `EngineEnv`
/// restores this dir, not unset).
///
/// Each dir is named after its lock file, created exclusively under a random
/// name (a predictable path in a shared temp dir could be a planted symlink)
/// and locked for the life of its process; dirs whose lock is free belong to
/// finished runs and are swept here. A dir whose lock file is gone is left in
/// place. Any failure skips isolation rather than aborting the binary before
/// `main`; the test below then reports it.
#[cfg(test)]
extern "C" fn isolate_test_config() {
    use fs2::FileExt;
    // Also pins the global rayon pool before any test thread can create a
    // default one through a bare `par_iter`; `caller_priority_picks_the_pool`
    // reads it back. Done first: the early returns below skip the rest.
    LazyLock::force(&RAYON_INIT);
    // An explicit override (the tail benchmark) wins.
    if std::env::var_os("TOKSCALE_CONFIG_DIR").is_some() {
        let _ = TEST_CONFIG_LOCK.set(None);
        return;
    }
    let tmp = std::env::temp_dir();
    let prefix = "tb_core_ffi-test-config-";
    for entry in std::fs::read_dir(&tmp).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(prefix) || name.ends_with(".lock") {
            continue;
        }
        let lock_path = tmp.join(format!("{name}.lock"));
        let Ok(lock) = std::fs::File::open(&lock_path) else {
            continue;
        };
        if lock.try_lock_exclusive().is_ok() {
            let _ = std::fs::remove_dir_all(entry.path());
            let _ = std::fs::remove_file(&lock_path);
        }
    }
    // Lock before the dir exists, so a concurrent sweep never sees the dir unlocked.
    let Ok((lock, lock_path)) = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".lock")
        .tempfile_in(&tmp)
        .map_err(drop)
        .and_then(|file| file.keep().map_err(drop))
    else {
        return;
    };
    let dir = lock_path.with_extension("");
    if lock.lock_exclusive().is_err() || std::fs::create_dir(&dir).is_err() {
        return;
    }
    // SAFETY: called once from the initializer list, single-threaded, before `main`.
    unsafe { std::env::set_var("TOKSCALE_CONFIG_DIR", &dir) };
    let _ = TEST_CONFIG_LOCK.set(Some(lock));
}

/// Set by `isolate_test_config`; `None` when an explicit override was kept.
#[cfg(test)]
static TEST_CONFIG_LOCK: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();

// The libtest harness has no pre-thread hook, so register with the loader's
// initializer list, which is what the `ctor` crate does, rather than add a
// dependency for one test-only hook.
#[cfg(test)]
#[used]
#[cfg_attr(target_vendor = "apple", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(
    any(target_os = "linux", target_os = "android", target_os = "freebsd"),
    link_section = ".init_array"
)]
#[cfg_attr(windows, link_section = ".CRT$XCU")]
static ISOLATE_TEST_CONFIG: extern "C" fn() = isolate_test_config;

/// Snapshot the local source roots used by every FFI report and parse path.
/// Environment roots are process-startup configuration: changing them requires
/// restarting the FFI process. Cache keys intentionally do not fingerprint roots.
#[derive(Debug, Clone)]
pub(crate) struct LocalSourceContext {
    home_dir: Option<PathBuf>,
    /// Whether per-client root variables (CODEX_HOME and the like) may
    /// override paths under `home_dir`. Always true for the app; the tail
    /// benchmark pins a corpus home and must not let the environment widen it.
    use_env_roots: bool,
}

impl LocalSourceContext {
    pub(crate) fn current() -> Self {
        Self {
            home_dir: user_home_dir(),
            use_env_roots: true,
        }
    }

    /// Point the local-source scan at a fixture home so report tests never
    /// read the developer's real session files.
    #[cfg(test)]
    pub(crate) fn for_home(home_dir: PathBuf) -> Self {
        Self {
            home_dir: Some(home_dir),
            use_env_roots: true,
        }
    }

    /// A captured benchmark corpus: sources under `home_dir`, without the
    /// per-client root variables of the process running the benchmark. The
    /// extra-scan-path registry still applies (empty in a test process).
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn for_corpus(home_dir: PathBuf) -> Self {
        Self {
            home_dir: Some(home_dir),
            use_env_roots: false,
        }
    }

    /// The registry's extra roots, the user's OpenCode DB locations
    /// (`OPENCODE_DB`, settings.json; see `user_scanner_settings`) plus the
    /// Cursor sync takeover (`cursor_sync::apply_takeover`), which adds one
    /// synced file per Cursor account (never a directory) and excludes the
    /// CLI's Cursor root only under the takeover conditions. Every scan entry
    /// point builds its options through here. A pinned-corpus context
    /// (`use_env_roots` false) ignores the user's DBs like it ignores the
    /// per-client root variables.
    fn scanner_settings(&self) -> tokscale_core::scanner::ScannerSettings {
        let mut settings = tokscale_core::scanner::ScannerSettings {
            extra_scan_paths: extra_scan_paths::snapshot(),
            opencode_db_paths: if self.use_env_roots {
                user_scanner_settings::opencode_db_paths(self.home_dir.as_deref())
            } else {
                Vec::new()
            },
            ..Default::default()
        };
        cursor_sync::apply_takeover(
            &mut settings,
            &cursor_sync::config(),
            self.home_dir.as_deref(),
        );
        settings
    }

    pub(crate) fn report_options(
        &self,
        year: Option<String>,
        clients: Option<Vec<String>>,
    ) -> tokscale_core::ReportOptions {
        tokscale_core::ReportOptions {
            home_dir: self
                .home_dir
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            use_env_roots: self.use_env_roots,
            year,
            clients,
            scanner_settings: self.scanner_settings(),
            ..Default::default()
        }
    }

    pub(crate) fn parse_options(
        &self,
        year: Option<String>,
        clients: Option<Vec<String>>,
    ) -> tokscale_core::LocalParseOptions {
        tokscale_core::LocalParseOptions {
            home_dir: self
                .home_dir
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            use_env_roots: self.use_env_roots,
            year,
            clients,
            scanner_settings: self.scanner_settings(),
            ..Default::default()
        }
    }
}

/// Serve `tb_graph` from cache when the last computation is at most this old;
/// `tb_refresh_graph` always recomputes. Mirrors the Tauri app's oneshot cache.
const ONESHOT_MAX_AGE_SECS: u64 = 30;
/// Re-parse cadence for the live tail. In the Tauri app a background loop
/// ticks every 10s; the staticlib spawns no threads, so the tail ticks lazily:
/// `tb_usage_trace` / `tb_tokens_per_min` re-parse at most once per interval
/// and serve cached state in between.
const TAIL_TICK_SECS: u64 = 10;

/// Multi-thread runtime for the async/network entry points (`tb_agent_usage`)
/// and local engine report computes. Lazily initialized on first use; lives
/// for the process lifetime.
static RUNTIME: LazyLock<tokio::runtime::Runtime> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build tokio runtime for tb_core_ffi")
});

/// Drive an async engine future on the shared `RUNTIME` without building a
/// per-call Tokio runtime and reactor. If called from inside an active Tokio
/// runtime context, hops onto a scoped thread so nested `block_on` never panics.
pub(crate) fn block_on_shared_runtime<F>(future: F) -> Result<F::Output, String>
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|scope| {
            scope
                .spawn(move || RUNTIME.block_on(future))
                .join()
                .map_err(|_| "shared runtime worker panicked".to_string())
        })
    } else {
        Ok(RUNTIME.block_on(future))
    }
}

#[derive(Default)]
struct PublicationGate {
    generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PublicationGenerationExhausted;

static AGENT_USAGE_PUBLICATION_GATE: LazyLock<Mutex<PublicationGate>> =
    LazyLock::new(|| Mutex::new(PublicationGate::default()));

/// Binding lookup key. The middle element is the account, `None` for the
/// primary — which is every account that exists today.
///
/// Without it two accounts of one client publishing the same window collide on
/// `(provider, window)`, and the survivor is whichever was inserted last.
/// `tb_quota_curve` would then answer with the other account's curve under a
/// generation that validates, so nothing on either side of the FFI can tell
/// the answer is the wrong account's.
type QuotaCurveBindingKey = (String, Option<String>, String);

#[derive(Debug, Clone, Default)]
struct QuotaCurveBindingState {
    generation: u64,
    series: BTreeMap<QuotaCurveBindingKey, agent_quota_history::SeriesKey>,
}

static QUOTA_CURVE_BINDINGS: LazyLock<RwLock<QuotaCurveBindingState>> =
    LazyLock::new(|| RwLock::new(QuotaCurveBindingState::default()));

#[cfg(test)]
static TEST_QUOTA_CURVE_HISTORY_PATH: LazyLock<Mutex<Option<PathBuf>>> =
    LazyLock::new(|| Mutex::new(None));

/// Serialize the complete publication path and assign its order at gate entry;
/// this gate is the sole generation source, not a timestamp or caller ordering.
/// Exhaustion fails closed instead of publishing a duplicate generation.
fn with_publication_gate<T>(
    gate: &Mutex<PublicationGate>,
    body: impl FnOnce(u64) -> T,
) -> Result<T, PublicationGenerationExhausted> {
    let mut state = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let generation = state
        .generation
        .checked_add(1)
        .ok_or(PublicationGenerationExhausted)?;
    state.generation = generation;
    Ok(body(generation))
}

fn with_agent_usage_publication_gate<T>(
    body: impl FnOnce(u64) -> T,
) -> Result<T, PublicationGenerationExhausted> {
    with_publication_gate(&AGENT_USAGE_PUBLICATION_GATE, body)
}

/// `series` pairs each key with the account it belongs to — `None` for the
/// primary, an extra Claude account's config directory for its own keys.
fn replace_quota_curve_bindings(
    generation: u64,
    series: impl IntoIterator<Item = (Option<String>, agent_quota_history::SeriesKey)>,
) {
    let series = series
        .into_iter()
        .map(|(account, key)| {
            (
                (
                    key.provider_id.clone(),
                    crate::agent_usage::account_key_component(account.as_deref())
                        .map(str::to_string),
                    key.window_key.clone(),
                ),
                key,
            )
        })
        .collect();
    let mut state = QUOTA_CURVE_BINDINGS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *state = QuotaCurveBindingState { generation, series };
}

fn serialize_agent_usage_with_bindings<F>(
    generation: u64,
    bindings: Vec<(Option<String>, agent_quota_history::SeriesKey)>,
    serialize: F,
) -> Result<serde_json::Value, String>
where
    F: FnOnce() -> Result<serde_json::Value, String>,
{
    let value = serialize()?;
    // The account each key was published under travels with it, so two Claude
    // accounts serving the same window keys keep separate bindings.
    replace_quota_curve_bindings(generation, bindings);
    Ok(value)
}

fn serialize_agent_usage_payload(
    generation: u64,
    payload: &agent_usage::AgentUsagePayload,
) -> Result<serde_json::Value, String> {
    let bindings = payload.quota_curve_series();
    serialize_agent_usage_with_bindings(generation, bindings, || {
        serde_json::to_value(payload).map_err(|error| format!("serialize agent usage: {error}"))
    })
}

/// Workers in rayon's global pool. It serves user-initiated calls (popover
/// load, manual Refresh) and every utility-priority call that is not in
/// `BACKGROUND_SCAN_ENTRIES` (the tail tick, agent usage, cursor sync, usage
/// trace, the setters), and listed entries too if `BACKGROUND_POOL` fails to
/// build. tokscale-core uses rayon for parallel log parsing (55+
/// par_iter sites); the default pool size is num_cpus, which is fine for a
/// one-shot CLI but ruinous for a resident menu-bar daemon: each idle worker
/// busy-waits before parking, and every poll wakes the whole pool. Two keep
/// I/O parallelism for the popover's concurrent scans: with one worker the
/// popover's first graph took 15.6-16.9 s against 9.3-13.6 s with two (four
/// alternating `--launch-timeline` runs each, warm cache, real data).
const RAYON_THREADS: usize = 2;

static RAYON_INIT: LazyLock<()> = LazyLock::new(|| {
    rayon::ThreadPoolBuilder::new()
        .num_threads(RAYON_THREADS)
        .build_global()
        .ok();
});

/// This process scans the same history all day, so the engine keeps what has
/// not changed since the last scan in memory. See `hold_unchanged_sources`.
static HOLD_SOURCES: LazyLock<()> =
    LazyLock::new(|| tokscale_core::hold_unchanged_sources(true));

/// One worker for the CPU-bound scan entries in `BACKGROUND_SCAN_ENTRIES`, when
/// their caller runs at utility or background QoS (the tray title graph, the
/// popover's 30 s poll of the graph and reports). Those calls serialize on this
/// one worker: a second one waits in `run_on_caller_pool`, on its own thread,
/// until the first finishes. Everything else
/// keeps the caller's thread and the global pool, including `tb_agent_usage` and
/// `tb_cursor_sync` (network, up to its round budget: 45 min for Sync Now, 20 min
/// in the background, at most) and the live-rate tail tick
/// (about 1 s of CPU per 30 s, which must not wait behind a graph).
///
/// Measured: a warm compute uses about 1.05 cores however many workers it is
/// given (graph 6.0 s CPU in 5.7 s wall at two workers), so the second worker
/// mostly spins. With every utility call on one worker, in 10-minute runs on a
/// copy of a real config, the first-launch re-read took 76.5 s of CPU at two
/// workers against 50.8 s at one (59.4 s and 57.4 s wall), and the title graph's
/// 10 s window peaked at 82% of a core against 39%. A build failure falls back
/// to the global pool.
///
/// The worker's QoS is set to utility when it starts, so its class does not
/// depend on which thread happened to build the pool.
static BACKGROUND_POOL: LazyLock<Option<rayon::ThreadPool>> = LazyLock::new(|| {
    let builder = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .thread_name(|i| format!("tb-background-{i}"));
    #[cfg(target_os = "macos")]
    let builder = builder.start_handler(|_| {
        extern "C" {
            fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
        }
        // QOS_CLASS_UTILITY from <sys/qos.h>.
        unsafe { pthread_set_qos_class_self_np(0x11, 0) };
    });
    builder.build().ok()
});

/// Whether the calling thread runs at utility or background QoS. Swift's
/// `Task.detached(priority:)` already carries the caller's intent, and
/// `UsageDataSource` passes `.utility` for every periodic call and
/// `.userInitiated` for the popover's, so the FFI reads it from the thread
/// instead of growing a parameter on every entry point. Other platforms have no
/// such signal and keep the global pool.
#[cfg(target_os = "macos")]
fn caller_is_background() -> bool {
    use std::ffi::c_void;
    // qos_class_t values from <sys/qos.h>.
    const QOS_CLASS_UTILITY: u32 = 0x11;
    const QOS_CLASS_BACKGROUND: u32 = 0x09;
    extern "C" {
        fn pthread_self() -> *mut c_void;
        fn pthread_get_qos_class_np(
            thread: *mut c_void,
            qos_class: *mut u32,
            relative_priority: *mut i32,
        ) -> i32;
    }
    let (mut class, mut relative) = (0u32, 0i32);
    let rc = unsafe { pthread_get_qos_class_np(pthread_self(), &mut class, &mut relative) };
    rc == 0 && (class == QOS_CLASS_UTILITY || class == QOS_CLASS_BACKGROUND)
}

#[cfg(not(target_os = "macos"))]
fn caller_is_background() -> bool {
    false
}

/// Entries that walk and parse session sources and take their caller's priority
/// from `UsageDataSource`. `tb_probe` is a diagnostic and stays off the list.
const BACKGROUND_SCAN_ENTRIES: &[&str] = &[
    "tb_graph",
    "tb_refresh_graph",
    "tb_model_report",
    "tb_hourly_report",
    "tb_agents_report",
];

/// Run an FFI body on the pool that matches its entry and its caller's priority:
/// the one-worker pool for a listed scan entry called at utility or background
/// QoS, the caller's thread and the global pool otherwise.
fn run_on_caller_pool(name: &str, body: impl FnOnce() -> *mut c_char) -> *mut c_char {
    if BACKGROUND_SCAN_ENTRIES.contains(&name) && caller_is_background() {
        if let Some(pool) = BACKGROUND_POOL.as_ref() {
            // `ThreadPool::install` needs a `Send` closure and result; an FFI
            // body captures raw C pointers and returns one. The closure runs
            // once, on the pool's worker, while this thread blocks in
            // `install`, and nothing else touches what it captured.
            struct AssertSend<T>(T);
            unsafe impl<T> Send for AssertSend<T> {}
            impl<R, F: FnOnce() -> R> AssertSend<F> {
                fn run(self) -> AssertSend<R> {
                    AssertSend((self.0)())
                }
            }
            let job = AssertSend(body);
            // One job in the pool at a time, queued here on the caller's
            // thread instead of in the pool. A rayon worker that waits on
            // another pool (the scan does, on the scanner's own pool) runs
            // whatever else is queued on its own pool meanwhile, nested on
            // the same stack. A second `tb_graph` run that way joined the
            // flight the frames below it were leading and waited for it for
            // ever; every later utility call then queued behind a worker
            // that never came back (seen in a running app, 2026-11-21).
            // With nothing queued in the pool there is nothing to run nested.
            static GATE: Mutex<()> = Mutex::new(());
            let _one_at_a_time = GATE.lock().unwrap_or_else(|p| p.into_inner());
            return pool.install(move || job.run()).0;
        }
    }
    body()
}

/// year → (stamp, pre-serialized `{"data":...,"ok":true}`
/// envelope JSON). Storing a pre-serialized `Arc<String>` avoids keeping a
/// `serde_json::Value` DOM tree resident and eliminates deep-cloning /
/// re-serializing on every cache hit.
type GraphCacheEntry = (GraphStamp, Arc<String>);

#[derive(Clone, Copy)]
pub(crate) struct GraphStamp {
    /// When its compute started: which of two graphs is the newer one.
    started: Instant,
    /// When its compute ended, or when its source token was last found
    /// unchanged: what its age is counted from. A compute can take longer
    /// than `ONESHOT_MAX_AGE_SECS`, so counting from the start would store a
    /// graph that has already expired.
    good_at: Instant,
}

impl GraphStamp {
    #[cfg(test)]
    fn now() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            good_at: now,
        }
    }

    fn is_newer_than(&self, other: &Self) -> bool {
        (self.started, self.good_at) > (other.started, other.good_at)
    }
}

/// The source token of a graph that must not outlive its age: one computed
/// while the sources could not be probed, or while one of them could not be
/// read. Reading it again can work without anything the token covers changing.
const NO_TOKEN: u64 = 0;
static GRAPH_CACHE: LazyLock<Mutex<HashMap<String, GraphCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// The graph computes in progress, by year. See `shared_compute`.
static GRAPH_FLIGHTS: LazyLock<Mutex<HashMap<String, Arc<Flight>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
pub(crate) static WINDOW_USAGE_CACHE: LazyLock<
    Mutex<HashMap<window_usage::CacheKey, window_usage::CacheEntry>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Bumped every time the extra-scan-paths registry is replaced. A scan reads
/// the root set when it builds its options — `report_options`/`parse_options`
/// call `extra_scan_paths::snapshot()` — and publishes minutes of work later,
/// so clearing the caches is not enough on its own: the in-flight scan would
/// insert its old-root result *after* the clear and the next reader would
/// serve it. Every publisher records the generation it started under and
/// drops its result if the registry moved underneath it.
///
/// Where that snapshot is taken is load-bearing and this comment used to state
/// it wrongly, saying the roots were captured with `LocalSourceContext::current()`
/// at the top of the call. They are not: `LocalSourceContext` carries only
/// `home_dir`, which no registry replace touches. A reviewer reading the old
/// wording concluded that a caller queued behind `window_usage::COMPUTE` would
/// scan with a stale root set while reading a fresh generation. It cannot: the
/// generation is read after the lock and the roots after that, so a replace
/// while queued is seen by both, and a replace between them moves the
/// generation and `publish` refuses. The guard is fail-closed BECAUSE the
/// snapshot is late, which is the opposite of what the old sentence implied.
///
/// Checked inside the lock that guards the thing being published, and bumped
/// before either clear, so "check the generation" and "publish" cannot be
/// split by a replace landing between them.
static ROOT_GENERATION: AtomicU64 = AtomicU64::new(0);

static TAILER: LazyLock<UsageTailer> = LazyLock::new(UsageTailer::new);
/// Live-tail tick bookkeeping. `last` is the completion time of the most recent
/// successful re-parse; `in_flight` is set while a re-parse is running so a
/// concurrent poller serves the cached window instead of launching a duplicate.
struct TickState {
    last: Option<Instant>,
    in_flight: bool,
}
static TAIL_TICK: Mutex<TickState> = Mutex::new(TickState {
    last: None,
    in_flight: false,
});

/// Advise macOS libmalloc to unmap empty magazines across every zone after a
/// heavy local scan drops millions of temporary parse/cache allocations (#614).
/// Without this, DefaultMallocZone retains hundreds of megabytes of empty
/// `Malloc Large (empty)` / `Malloc Small (empty)` pages between periodic scans.
#[cfg(target_os = "macos")]
fn release_allocator_pressure() {
    extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    unsafe {
        let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

#[cfg(not(target_os = "macos"))]
fn release_allocator_pressure() {}

/// Run `f` and trigger allocator pressure relief once `f` and all of its local
/// temporary buffers have dropped, including on error or unwind.
pub(crate) fn run_with_allocator_relief<T>(f: impl FnOnce() -> T) -> T {
    run_with_relief_hook(f, release_allocator_pressure)
}

fn run_with_relief_hook<T, R: FnOnce()>(f: impl FnOnce() -> T, relief: R) -> T {
    struct ReliefGuard<F: FnOnce()>(Option<F>);
    impl<F: FnOnce()> Drop for ReliefGuard<F> {
        fn drop(&mut self) {
            if let Some(relief) = self.0.take() {
                relief();
            }
        }
    }
    let _guard = ReliefGuard(Some(relief));
    f()
}

#[derive(serde::Serialize)]
struct OkEnvelope<T: serde::Serialize> {
    data: T,
    ok: bool,
}

#[derive(serde::Serialize)]
struct ErrEnvelope<'a> {
    err: &'a str,
    ok: bool,
}

pub(crate) fn serialize_ok_envelope<T: serde::Serialize>(data: &T) -> Result<String, String> {
    serde_json::to_string(&OkEnvelope { data, ok: true })
        .map_err(|e| format!("serialize envelope: {}", e))
}

fn serialize_err_envelope(err: &str) -> String {
    serde_json::to_string(&ErrEnvelope { err, ok: false })
        .unwrap_or_else(|_| r#"{"err":"serialize error","ok":false}"#.to_string())
}

fn into_raw_json(json: String) -> *mut c_char {
    // A JSON payload should never contain interior NULs; fall back to an
    // error object instead of returning a dangling/null pointer.
    CString::new(json)
        .unwrap_or_else(|_| CString::new(r#"{"err":"interior NUL","ok":false}"#).unwrap())
        .into_raw()
}

fn into_raw_json_bytes(json: &[u8]) -> *mut c_char {
    CString::new(json)
        .unwrap_or_else(|_| CString::new(r#"{"err":"interior NUL","ok":false}"#).unwrap())
        .into_raw()
}

fn envelope_typed<T: serde::Serialize>(result: Result<T, String>) -> *mut c_char {
    match result.and_then(|data| serialize_ok_envelope(&data)) {
        Ok(json) => into_raw_json(json),
        Err(err) => into_raw_json(serialize_err_envelope(&err)),
    }
}

fn envelope(result: Result<serde_json::Value, String>) -> *mut c_char {
    envelope_typed(result)
}

fn envelope_preserialized(result: Result<Arc<String>, String>) -> *mut c_char {
    match result {
        Ok(json) => into_raw_json_bytes(json.as_bytes()),
        Err(err) => into_raw_json(serialize_err_envelope(&err)),
    }
}

fn parse_envelope_data(envelope_json: &str) -> Result<serde_json::Value, String> {
    let mut parsed: serde_json::Value = serde_json::from_str(envelope_json)
        .map_err(|e| format!("parse cached envelope: {}", e))?;
    parsed
        .get_mut("data")
        .map(serde_json::Value::take)
        .ok_or_else(|| "cached envelope missing data".to_string())
}

/// Run an FFI entry-point body, converting any panic into an error envelope
/// instead of letting it unwind across the C ABI. The release profile unwinds
/// (see the `[profile.release]` note in Cargo.toml): a panic inside one report —
/// a serde error, a bad slice index in a ported module, an `.expect()` — is
/// caught here and degrades that single call to `{"ok":false,...}`, leaving the
/// rest of the menu-bar app running rather than aborting the whole process. The
/// default panic hook still prints the panic location to stderr before we catch.
///
/// `AssertUnwindSafe` is sound here. Process-wide std::sync Mutex state is
/// updated only while locked, and each lock helper recovers poison on the next
/// call via `into_inner()`. The live tail's parking_lot Mutexes never poison and
/// release cleanly on unwind.
/// A caught panic can leave a cache entry stale or a tail tick un-run, never
/// torn: the next call re-derives the graph, and `tail_tick_if_stale` clears its
/// in-flight flag without stamping on a tick panic so the tail re-parses next.
fn guarded(name: &str, body: impl FnOnce() -> *mut c_char) -> *mut c_char {
    LazyLock::force(&RAYON_INIT);
    LazyLock::force(&HOLD_SOURCES);
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_on_caller_pool(name, body))) {
        Ok(ptr) => ptr,
        Err(payload) => {
            let detail = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("panic");
            envelope(Err(format!("{} panicked: {}", name, detail)))
        }
    }
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct QuotaCurvePoint {
    sampled_at: i64,
    used_percent: f64,
    reset_at: i64,
    duration_seconds: i64,
    duration_source: agent_quota_duration::DurationSource,
    origin: agent_quota_history::SampleOrigin,
    /// Whether this point belongs to the cycle still running.
    ///
    /// Answered here rather than left to the consumer. `active_reset_at` below
    /// is the RAW provider value and every sample's `reset_at` is normalized,
    /// so comparing the two exactly — which is what the Swift fold did — fails
    /// to exclude the running cycle whenever the provider's reset is not
    /// already on the quantum. That cycle was then drawn under "past windows"
    /// and counted toward the equivalence threshold while still filling.
    is_active_group: bool,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct QuotaCurveCoverage {
    oldest_sampled_at: i64,
    newest_sampled_at: i64,
    sample_count: usize,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct QuotaCurvePayload {
    points: Vec<QuotaCurvePoint>,
    coverage: QuotaCurveCoverage,
    active_reset_at: Option<i64>,
    generation: u64,
}

fn quota_curve_payload(
    mut series: agent_quota_history::SeriesState,
    generation: u64,
) -> Result<serde_json::Value, String> {
    let active_reset_at = series.active_reset_at;
    series.samples.sort_by(|left, right| {
        left.sampled_at
            .cmp(&right.sampled_at)
            .then(left.reset_at.cmp(&right.reset_at))
            .then(left.duration_seconds.cmp(&right.duration_seconds))
            .then(left.used_percent.total_cmp(&right.used_percent))
    });
    let oldest_sampled_at = series
        .samples
        .first()
        .map(|sample| sample.sampled_at)
        .ok_or_else(|| "quota pace history is absent".to_string())?;
    let newest_sampled_at = series
        .samples
        .last()
        .map(|sample| sample.sampled_at)
        .ok_or_else(|| "quota pace history is absent".to_string())?;
    let points = series
        .samples
        .into_iter()
        .map(|sample| QuotaCurvePoint {
            sampled_at: sample.sampled_at,
            used_percent: sample.used_percent,
            reset_at: sample.reset_at,
            duration_seconds: sample.duration_seconds,
            duration_source: sample.duration_source,
            origin: sample.origin,
            // The store's own predicate, not a re-derivation: it normalizes
            // both sides with the sample's own duration, which is the only
            // comparison that identifies the group correctly.
            is_active_group: active_reset_at
                .is_some_and(|active| agent_quota_history::is_active_group_sample(active, &sample)),
        })
        .collect::<Vec<_>>();
    serde_json::to_value(QuotaCurvePayload {
        coverage: QuotaCurveCoverage {
            oldest_sampled_at,
            newest_sampled_at,
            sample_count: points.len(),
        },
        points,
        active_reset_at,
        generation,
    })
    .map_err(|error| format!("serialize quota curve: {error}"))
}

fn history_error_message(error: agent_quota_history::HistoryError) -> String {
    error.to_string()
}

/// `before_serialize` runs while the binding guard is held. Without a hook
/// inside that window the guard's scope is invisible to a test: the property
/// worth asserting is that a publication attempting to land during
/// serialization blocks, and only something running in there can observe it.
fn quota_curve_result_with_reader<R, H, S>(
    client_id: &str,
    account_key: Option<&str>,
    window_key: &str,
    generation: u64,
    before_history: H,
    before_serialize: S,
    read_history: R,
) -> Result<serde_json::Value, String>
where
    H: FnOnce(),
    S: FnOnce(),
    R: FnOnce(
        &agent_quota_history::SeriesKey,
    ) -> Result<
        Option<agent_quota_history::SeriesState>,
        agent_quota_history::HistoryError,
    >,
{
    if client_id.trim().is_empty() {
        return Err("client_id is invalid".to_string());
    }
    if window_key.trim().is_empty() {
        return Err("window_key is invalid".to_string());
    }

    let lookup = || -> Result<agent_quota_history::SeriesKey, String> {
        let state = QUOTA_CURVE_BINDINGS
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.generation != 0 && state.generation != generation {
            return Err("quota curve generation is expired".to_string());
        }
        state
            .series
            .get(&(
                client_id.to_string(),
                crate::agent_usage::account_key_component(account_key).map(str::to_string),
                window_key.to_string(),
            ))
            .cloned()
            .ok_or_else(|| "quota curve binding is unavailable".to_string())
    };

    let key = lookup()?;

    before_history();
    let series = read_history(&key).map_err(history_error_message)?;

    // The binding lock is deliberately not held across the history read, so a
    // publication can replace the tuple while this call is in the file system.
    // Re-resolving afterwards is what keeps the fail-closed generation contract
    // honest: without it an account switch mid-read returns the previous
    // account's curve stamped with a generation that has already expired.
    //
    // The re-resolution and the value it authorises happen under one guard.
    // Checking and then releasing leaves a window in which a publication lands
    // between the two, and the resulting payload would be built on a key that
    // no longer resolves — harm bounded, since the samples still answer the
    // generation the caller asked for, but the property is impossible to state
    // and impossible to test. Holding the read guard across construction costs
    // nothing worth measuring: serialization is CPU-only, this is a read lock
    // so concurrent readers are unaffected, and only a publication waits.
    let state = QUOTA_CURVE_BINDINGS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.generation != 0 && state.generation != generation {
        return Err("quota curve generation is expired".to_string());
    }
    if state.series.get(&(
        client_id.to_string(),
        crate::agent_usage::account_key_component(account_key).map(str::to_string),
        window_key.to_string(),
    )) != Some(&key)
    {
        return Err("quota curve generation is expired".to_string());
    }

    before_serialize();

    let Some(series) = series else {
        return Ok(serde_json::Value::Null);
    };
    if series.samples.is_empty() {
        return Ok(serde_json::Value::Null);
    }
    quota_curve_payload(series, generation)
}

fn quota_curve_result(
    client_id: &str,
    account_key: Option<&str>,
    window_key: &str,
    generation: u64,
) -> Result<serde_json::Value, String> {
    #[cfg(test)]
    if let Some(path) = TEST_QUOTA_CURVE_HISTORY_PATH
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
    {
        return quota_curve_result_with_reader(
            client_id,
            account_key,
            window_key,
            generation,
            || {},
            || {},
            move |key| {
                agent_quota_history::read_series_at_path(key, &path, chrono::Utc::now().timestamp())
            },
        );
    }

    quota_curve_result_with_reader(
        client_id,
        account_key,
        window_key,
        generation,
        || {},
        || {},
        |key| agent_quota_history::read_series(key, chrono::Utc::now().timestamp()),
    )
}

/// NULL is a legitimate value meaning "not supplied", unlike
/// `required_string_from` where NULL is a caller error.
unsafe fn optional_string_from(value: *const c_char) -> Result<Option<String>, String> {
    if value.is_null() {
        return Ok(None);
    }
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .map(|value| Some(value.to_string()))
        .map_err(|_| "account_key is not valid UTF-8".to_string())
}

unsafe fn required_string_from(value: *const c_char, name: &str) -> Result<String, String> {
    if value.is_null() {
        return Err(format!("{name} is required"));
    }
    unsafe { CStr::from_ptr(value) }
        .to_str()
        .map(str::to_string)
        .map_err(|_| format!("{name} is not valid UTF-8"))
}

/// Read an optional year filter from the C side. NULL or empty/whitespace
/// means "all time" (the report modules' empty-string behavior).
///
/// # Safety
/// `year` must be NULL or a valid NUL-terminated string.
unsafe fn year_from(year: *const c_char) -> Result<String, String> {
    if year.is_null() {
        return Ok(String::new());
    }
    unsafe { CStr::from_ptr(year) }
        .to_str()
        .map(str::to_string)
        .map_err(|_| "year filter is not valid UTF-8".to_string())
}

/// Read an optional client filter from the C side: a comma-joined list of
/// canonical client ids. NULL or empty/whitespace means "all clients" (`None`),
/// exactly the pre-filter behavior. Blank entries between commas are dropped.
///
/// # Safety
/// `clients` must be NULL or a valid NUL-terminated string.
unsafe fn clients_from(clients: *const c_char) -> Result<Option<Vec<String>>, String> {
    if clients.is_null() {
        return Ok(None);
    }
    let raw = unsafe { CStr::from_ptr(clients) }
        .to_str()
        .map_err(|_| "client filter is not valid UTF-8".to_string())?;
    let list: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    Ok(if list.is_empty() { None } else { Some(list) })
}

/// The payload for `year` if it is at most `max_age` old. An older one may
/// still be right: `raw_graph` checks that, once, on the way to a compute.
/// Checking here as well took a second pass over every source file whenever
/// something had changed (0.5 s for 16,500 files).
fn graph_cached_envelope(year: &str, max_age: Duration) -> Option<Arc<String>> {
    let cache = GRAPH_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let (stamp, data) = cache.get(year)?;
    (stamp.good_at.elapsed() <= max_age).then(|| Arc::clone(data))
}

/// Decoded `Value` view of [`graph_cached_envelope`] for `remote_pages` (which
/// injects device metadata onto a `Value` object).
fn graph_cached(year: &str, max_age: Duration) -> Option<serde_json::Value> {
    let cached = graph_cached_envelope(year, max_age)?;
    parse_envelope_data(&cached).ok()
}

/// One engine graph, before mapping, with the facts its freshness is judged by.
#[derive(Clone)]
pub(crate) struct RawGraph {
    pub stamp: GraphStamp,
    pub token: u64,
    pub generation: u64,
    pub graph: Arc<tokscale_core::GraphResult>,
}

/// What a caller of [`raw_graph`] accepts in place of a new compute.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RawGraphReuse {
    /// A graph checked within `ONESHOT_MAX_AGE_SECS`, or an older one whose
    /// source token is unchanged. For the device pages.
    Fresh,
    /// Only a graph whose source token is unchanged now, whatever its age.
    /// For `tb_graph` after `graph_cached` declined its payload: that may be
    /// because the sources changed, and a graph inside its age window would
    /// otherwise be mapped and served as the answer to that change.
    Unchanged,
    /// Nothing: compute. For `tb_refresh_graph`'s promise of a read that
    /// starts after the call.
    Never,
}

/// (home, env roots allowed, year) → the last engine graph computed for it.
type RawGraphKey = (Option<PathBuf>, bool, String);
static RAW_GRAPHS: LazyLock<Mutex<HashMap<RawGraphKey, RawGraph>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The engine's graph for `year`, computed at most once for every caller that
/// asks while it is fresh: `tb_graph` and `tb_refresh_graph` (which map it) and
/// the device pages (which fold remote records into a copy). Before this the
/// device page computed its own on every call. On a machine with a 530 MB
/// Claude message cache that was about 4.5 s of CPU per call, twice per popover
/// open, beside the graph `tb_graph` was computing from the same files
/// (sampled 2026-11-21).
///
/// A kept graph must have been computed under the current root generation.
/// Beyond that, `reuse` says what the caller accepts; see [`RawGraphReuse`].
/// One compute runs at a time: a caller that arrives during one waits for the
/// lock and then finds its result. User-initiated callers have a lock of their
/// own, for the reason `shared_compute` gives.
pub(crate) fn raw_graph(
    context: &LocalSourceContext,
    year: &str,
    reuse: RawGraphReuse,
) -> Result<RawGraph, String> {
    static ONE_COMPUTE: Mutex<()> = Mutex::new(());
    static ONE_BACKGROUND_COMPUTE: Mutex<()> = Mutex::new(());
    let key: RawGraphKey = (
        context.home_dir.clone(),
        context.use_env_roots,
        year.trim().to_string(),
    );
    let one = if caller_is_background() {
        &ONE_BACKGROUND_COMPUTE
    } else {
        &ONE_COMPUTE
    };
    let _one = one.lock().unwrap_or_else(|p| p.into_inner());
    let generation = ROOT_GENERATION.load(Ordering::SeqCst);
    // Probed before the parse, as `graph_compute` always did: a write that
    // lands mid-compute changes the token, so the next aged-out read recomputes.
    let mut token = None;
    if reuse != RawGraphReuse::Never {
        let hit = RAW_GRAPHS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&key)
            .filter(|hit| hit.generation == generation)
            .cloned();
        if let Some(mut hit) = hit {
            if reuse == RawGraphReuse::Fresh
                && hit.stamp.good_at.elapsed() <= Duration::from_secs(ONESHOT_MAX_AGE_SECS)
            {
                return Ok(hit);
            }
            let probed_at = Instant::now();
            token =
                tokscale_core::local_source_change_token(&context.parse_options(None, None)).ok();
            if token == Some(hit.token) {
                hit.stamp.good_at = probed_at;
                publish_raw_graph(key, hit.clone());
                return Ok(hit);
            }
        }
    }
    let started = Instant::now();
    let token = token.unwrap_or_else(|| {
        tokscale_core::local_source_change_token(&context.parse_options(None, None))
            .unwrap_or(NO_TOKEN)
    });
    let (graph, health) = usage_graph::compute(context, year)?;
    let fresh = RawGraph {
        graph: Arc::new(graph),
        stamp: GraphStamp {
            started,
            good_at: Instant::now(),
        },
        token: if health.is_complete() { token } else { NO_TOKEN },
        generation,
    };
    // The caller still gets this graph when the roots moved meanwhile; it
    // answers a request made before the move and is not kept.
    publish_raw_graph(key, fresh.clone());
    Ok(fresh)
}

/// Keep `entry` unless the root registry moved since it was computed, or a
/// compute that started later has already been kept (a background compute can
/// finish after the user-initiated one that overtook it). The generation is
/// read inside the lock `invalidate_scan_caches` clears under, for the reason
/// `publish_graph` gives.
fn publish_raw_graph(key: RawGraphKey, entry: RawGraph) -> bool {
    let mut graphs = RAW_GRAPHS.lock().unwrap_or_else(|p| p.into_inner());
    if ROOT_GENERATION.load(Ordering::SeqCst) != entry.generation {
        return false;
    }
    if graphs
        .get(&key)
        .is_some_and(|kept| kept.generation == entry.generation && kept.stamp.is_newer_than(&entry.stamp))
    {
        return false;
    }
    graphs.insert(key, entry);
    true
}

fn graph_compute(year: &str, force: bool) -> Result<Arc<String>, String> {
    let reuse = if force {
        RawGraphReuse::Never
    } else {
        RawGraphReuse::Unchanged
    };
    let raw = raw_graph(&LocalSourceContext::current(), year, reuse)?;
    let data = Arc::new(usage_graph::to_envelope_json(&raw.graph)?);
    // The caller still gets this payload even when `publish_graph` refuses it.
    // It answers a request made before the roots changed, and the next call
    // recomputes rather than serving it again. Stamped with the time the graph
    // was computed, not now: a graph a device page computed 20 s ago must not
    // be served as the payload for another 30 s.
    publish_graph(year, raw.generation, (raw.stamp, Arc::clone(&data)));
    Ok(data)
}

/// One graph compute per year at a time.
///
/// The cache above answers calls that arrive after a compute has finished;
/// calls that arrive while one is running all missed it and each computed the
/// same payload. On launch that is three full computes of the all-time graph
/// at once — the tray's forced title refresh, the popover model's `load()` and
/// the attributed series. On real data the graph took 5.3–9.2s with the
/// popover's tasks running, against 2.2s alone, and about 3.1s with only the
/// attributed series beside it (`--launch-timeline`, release build).
///
/// A user-initiated `tb_graph` never joins a background compute. That one runs
/// on a single utility-priority worker, and on a busy machine it does not get
/// far: a popover opened half a second into one waited 189 s for it (12 cores
/// at load 45, 2026-12-22). A background call joins either kind.
///
/// Otherwise `tb_graph` joins a compute already running for the same year and
/// the same root generation; `tb_refresh_graph` always runs its own, because it
/// promises a read that starts after the call. A compute started before the
/// root registry moved is never joined, so a call after the move still reads
/// the new roots, as it did before this existed.
fn graph_shared_envelope(year: &str, join: bool) -> Result<Arc<String>, String> {
    shared_compute(
        &GRAPH_FLIGHTS,
        year,
        join,
        caller_is_background(),
        ROOT_GENERATION.load(Ordering::SeqCst),
        || graph_compute(year, !join),
    )
}

/// Decoded `Value` view of [`graph_shared_envelope`] for `remote_pages`.
fn graph_shared(year: &str, join: bool) -> Result<serde_json::Value, String> {
    let json = graph_shared_envelope(year, join)?;
    parse_envelope_data(&json)
}

/// A compute in progress: its result, once there is one, for every caller
/// waiting on it.
struct Flight {
    background: bool,
    generation: u64,
    result: Mutex<Option<Result<Arc<String>, String>>>,
    done: Condvar,
}

impl Flight {
    fn new(background: bool, generation: u64) -> Self {
        Self {
            background,
            generation,
            result: Mutex::new(None),
            done: Condvar::new(),
        }
    }

    fn wait(&self) -> Result<Arc<String>, String> {
        let mut slot = self.result.lock().unwrap_or_else(|p| p.into_inner());
        while slot.is_none() {
            slot = self.done.wait(slot).unwrap_or_else(|p| p.into_inner());
        }
        slot.clone().expect("checked above")
    }

    fn complete(&self, result: Result<Arc<String>, String>) {
        let mut slot = self.result.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_none() {
            *slot = Some(result);
        }
        self.done.notify_all();
    }
}

/// Run `compute` for `key`, or wait for the run already in progress.
///
/// The leader always answers its waiters, even when `compute` panics: the
/// guard below completes the flight with an error on unwind, because a
/// waiter left on the condition variable would block its FFI call forever.
/// The panic itself still reaches the leader's own `guarded`.
fn shared_compute(
    flights: &Mutex<HashMap<String, Arc<Flight>>>,
    key: &str,
    join: bool,
    background: bool,
    generation: u64,
    compute: impl FnOnce() -> Result<Arc<String>, String>,
) -> Result<Arc<String>, String> {
    let flight = {
        let mut map = flights.lock().unwrap_or_else(|p| p.into_inner());
        if join {
            if let Some(running) = map
                .get(key)
                .filter(|f| f.generation == generation && (background || !f.background))
            {
                let running = Arc::clone(running);
                drop(map);
                return running.wait();
            }
        }
        let flight = Arc::new(Flight::new(background, generation));
        map.insert(key.to_string(), Arc::clone(&flight));
        flight
    };

    struct Leader<'a> {
        flights: &'a Mutex<HashMap<String, Arc<Flight>>>,
        key: &'a str,
        flight: Arc<Flight>,
    }
    impl Drop for Leader<'_> {
        fn drop(&mut self) {
            // A no-op when the result was already delivered.
            self.flight
                .complete(Err("graph compute panicked".to_string()));
            let mut map = self.flights.lock().unwrap_or_else(|p| p.into_inner());
            // Only this flight: a refresh that started while it ran has
            // replaced the entry, and later calls should join that one.
            if map
                .get(self.key)
                .is_some_and(|f| Arc::ptr_eq(f, &self.flight))
            {
                map.remove(self.key);
            }
        }
    }
    let leader = Leader {
        flights,
        key,
        flight,
    };
    let result = compute();
    leader.flight.complete(result.clone());
    drop(leader);
    result
}

/// Cache a freshly computed graph unless the root registry moved while it was
/// being computed, or a newer one is there (see `publish_raw_graph`).
///
/// The generation is re-read inside the lock `invalidate_scan_caches` clears
/// under. Reading it outside would let a replace land between the check and
/// the insert — the exact interleaving this guard exists for, and one that
/// leaves the stale entry in place until it ages out.
///
/// Returns whether the entry was published, which is what the tests assert on.
fn publish_graph(year: &str, generation: u64, entry: GraphCacheEntry) -> bool {
    let mut cache = GRAPH_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if ROOT_GENERATION.load(Ordering::SeqCst) != generation {
        return false;
    }
    if cache
        .get(year)
        .is_some_and(|kept| kept.0.is_newer_than(&entry.0)) {
        return false;
    }
    cache.insert(year.to_string(), entry);
    true
}

/// Stamp the live tail as freshly ticked unless the root registry moved during
/// the tick. Leaving it unstamped makes the next call tick again, which is what
/// re-reads the new roots; stamping would hide them for `TAIL_TICK_SECS`.
///
/// Same lock discipline as `publish_graph`, for the same reason.
fn stamp_tick_if_current(generation: u64) -> bool {
    let mut st = lock_tick();
    if ROOT_GENERATION.load(Ordering::SeqCst) != generation {
        return false;
    }
    st.last = Some(Instant::now());
    true
}

fn lock_tick() -> std::sync::MutexGuard<'static, TickState> {
    TAIL_TICK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Clears the in-flight flag when dropped, on both the success and the panic
/// path (a `TAILER.tick()` that unwinds, caught at the FFI boundary). On panic
/// `last` is left unstamped, so the next poll re-ticks immediately instead of
/// suppressing re-parse for the interval.
struct TickGuard;
impl Drop for TickGuard {
    fn drop(&mut self) {
        lock_tick().in_flight = false;
    }
}

/// Re-parse the live tail if the last *completed* tick is older than
/// `TAIL_TICK_SECS`, unless a re-parse is already running. Single-flight: a
/// second concurrent poller sees `in_flight` (or a fresh `last`) and serves the
/// cached window immediately — it neither blocks on the lock nor launches a
/// duplicate parse that could overwrite a newer one (last-writer-wins). The
/// heavy `TAILER.tick()` runs with no lock held; the stamp is taken only after
/// it completes, so a slow (> `TAIL_TICK_SECS`) parse can't be seen as stale
/// mid-flight, and a tick panic leaves `last` unstamped to retry next call.
fn tail_tick_if_stale() {
    let claimed = {
        let mut st = lock_tick();
        if st.in_flight {
            false
        } else {
            let stale = st
                .last
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(TAIL_TICK_SECS));
            if stale {
                st.in_flight = true;
            }
            stale
        }
    };
    if claimed {
        let generation = ROOT_GENERATION.load(Ordering::SeqCst);
        let _guard = TickGuard; // clears in_flight on drop (success or panic)
        TAILER.tick();
        stamp_tick_if_current(generation); // success only — panic skips this
    }
}

/// Smoke probe: parse all local clients and report the message count.
/// Proves the staticlib links and tokscale-core can read this machine.
/// Legacy Phase 0 shape, no `data` wrapper:
/// `{"ok":true,"messages":N,"opencodeDb":{...}}` or `{"ok":false,"err":...}`.
/// `opencodeDb` = `{"settingsFile":"absent"|"ok"|"tooLarge"|"unreadable"|
/// "invalidJson","handedToEngine":N,"issues":[{"source":"env"|"file",
/// "index":i,"reason":"notAbsolute"|"badFileName"|"missing"|"emptyEnv"}]}`: what the last
/// read of the user's OpenCode DB settings found (see `user_scanner_settings`);
/// `index` is the zero-based position in that source's list, `notAbsolute`
/// and `emptyEnv` are withheld from the engine, the other reasons are paths it will
/// probably skip. No path crosses the ABI.
#[no_mangle]
pub extern "C" fn tb_probe() -> *mut c_char {
    guarded("tb_probe", || {
        let context = LocalSourceContext::current();
        let json = match tokscale_core::parse_local_clients(context.parse_options(None, None)) {
            Ok(pm) => serde_json::json!({
                "ok": true,
                "messages": pm.messages.len(),
                "opencodeDb": user_scanner_settings::diagnostics(),
            })
            .to_string(),
            Err(e) => serde_json::json!({"ok": false, "err": e}).to_string(),
        };
        into_raw_json(json)
    })
}

/// Contribution-graph payload (`UsagePayload` in types.ts) for `year`
/// (NULL/empty = all time). Serves a cached payload when one was computed
/// within the last `ONESHOT_MAX_AGE_SECS`, and otherwise joins a compute for
/// the same year already in progress (`graph_shared`) before starting one.
///
/// # Safety
/// `year` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_graph(year: *const c_char) -> *mut c_char {
    guarded("tb_graph", || {
        envelope_preserialized(unsafe { year_from(year) }.and_then(|year| {
            if let Some(data) =
                graph_cached_envelope(&year, Duration::from_secs(ONESHOT_MAX_AGE_SECS))
            {
                return Ok(data);
            }
            graph_shared_envelope(&year, true)
        }))
    })
}

/// Write to disk what live-tail ticks left in memory (they save at most every
/// few minutes), then what `HOLD_SOURCES` holds, for the first refresh of the
/// next launch. Call before the process exits.
#[no_mangle]
pub extern "C" fn tb_flush_caches() {
    let _ = std::panic::catch_unwind(|| {
        tokscale_core::flush_pending_cache_writes();
        tokscale_core::save_held_sources();
    });
}

/// Force-recompute the contribution graph for `year`, bypassing the cache. It
/// never joins a compute already in progress; calls to `tb_graph` made while
/// it runs join it.
///
/// # Safety
/// `year` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_refresh_graph(year: *const c_char) -> *mut c_char {
    guarded("tb_refresh_graph", || {
        envelope_preserialized(
            unsafe { year_from(year) }.and_then(|year| graph_shared_envelope(&year, false)),
        )
    })
}

/// Per-model report (`ModelReport` in types.ts) for `year` (NULL/empty = all time).
///
/// # Safety
/// `year` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_model_report(year: *const c_char) -> *mut c_char {
    guarded("tb_model_report", || {
        let context = LocalSourceContext::current();
        envelope_typed(
            unsafe { year_from(year) }.and_then(|year| model_report::run_data(&context, &year)),
        )
    })
}

/// Per-hour report (`HourlyReport` in types.ts) for `year` (NULL/empty = all
/// time), restricted to `clients` (NULL/empty = all clients; comma-joined
/// canonical ids otherwise). The filter is applied in the streaming scan so
/// shared-hour buckets carry only the selected clients' totals.
///
/// # Safety
/// `year` and `clients` must each be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_hourly_report(
    year: *const c_char,
    clients: *const c_char,
) -> *mut c_char {
    guarded("tb_hourly_report", || {
        let context = LocalSourceContext::current();
        envelope_typed(unsafe { year_from(year) }.and_then(|year| {
            let clients = unsafe { clients_from(clients) }?;
            hourly_report::run_data(&context, &year, clients)
        }))
    })
}

/// Per-(sub-)agent report (`AgentsReport` in types.ts) for `year`
/// (NULL/empty = all time), restricted to `clients` (NULL/empty = all clients;
/// comma-joined canonical ids otherwise). The filter is applied in the
/// streaming scan so agent buckets shared across clients carry only the
/// selected clients' totals.
///
/// # Safety
/// `year` and `clients` must each be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_agents_report(
    year: *const c_char,
    clients: *const c_char,
) -> *mut c_char {
    guarded("tb_agents_report", || {
        let context = LocalSourceContext::current();
        envelope_typed(unsafe { year_from(year) }.and_then(|year| {
            let clients = unsafe { clients_from(clients) }?;
            agents_report::run_data(&context, &year, clients)
        }))
    })
}

/// Source-generation-aware filter parity diagnostic. The graph is always
/// freshly computed to derive the present-client list; the hourly and Agents
/// reports are then bracketed by one opaque local-source token sequence. The
/// payload intentionally exposes only bounded aggregates and classifications,
/// never source paths or raw local data.
#[no_mangle]
pub extern "C" fn tb_filter_parity_probe() -> *mut c_char {
    // Keep this boundary panic-safe without forwarding panic text that could
    // contain a private source path, model, or provider value.
    LazyLock::force(&RAYON_INIT);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let context = LocalSourceContext::current();
        filter_parity_probe::run(&context)
    }));
    match result {
        Ok(Ok(payload)) => envelope(
            serde_json::to_value(payload)
                .map_err(|_| "filter parity probe serialization failed".to_string()),
        ),
        Ok(Err(_)) | Err(_) => envelope(Err("filter parity probe failed".to_string())),
    }
}

/// Live per-(client, agent, model) trace buckets over the trailing
/// `window_secs`. Field names are snake_case (`tokens_per_min`), matching the
/// Tauri `TraceBucket` serialization the frontend consumes.
#[no_mangle]
pub extern "C" fn tb_usage_trace(window_secs: i64) -> *mut c_char {
    guarded("tb_usage_trace", || {
        tail_tick_if_stale();
        envelope(
            serde_json::to_value(TAILER.trace(window_secs))
                .map_err(|e| format!("serialize usage trace: {}", e)),
        )
    })
}

/// Live tokens/min estimate: `{"tokensPerMin": <f32>}`. Same 10-minute-window
/// rate the Tauri `get_tokens_per_min` command reports.
#[no_mangle]
pub extern "C" fn tb_tokens_per_min() -> *mut c_char {
    guarded("tb_tokens_per_min", || {
        tail_tick_if_stale();
        envelope(Ok(
            serde_json::json!({"tokensPerMin": TAILER.rate_in_window(600)}),
        ))
    })
}

/// The quota provider ids, in card order: `{"ids": ["codex", ...]}`. Read
/// straight from `agent_usage::QUOTA_PROVIDERS`, so Swift derives anything that
/// must know the provider set from here rather than keeping its own list (#324).
/// Offline and reads no user data; like every `tb_*` entry it goes through
/// `guarded`, which initializes the rayon pool on first use.
#[no_mangle]
pub extern "C" fn tb_quota_provider_ids() -> *mut c_char {
    guarded("tb_quota_provider_ids", || {
        let ids: Vec<&str> = agent_usage::QUOTA_PROVIDERS
            .iter()
            .map(|provider| provider.id.as_str())
            .collect();
        envelope(Ok(serde_json::json!({ "ids": ids })))
    })
}

/// Every local client id the engine can attribute usage to:
/// `{"ids": ["claude", ...]}`, read from `ClientId::ALL`. Swift drops usage
/// whose client id is not in `ClientRegistry.allIds`, so SelfTest checks this
/// list against the registry; an engine client added without a Swift entry
/// fails there instead of vanishing from the UI. Offline, reads no user data.
#[no_mangle]
pub extern "C" fn tb_client_ids() -> *mut c_char {
    guarded("tb_client_ids", || {
        let ids: Vec<&str> = tokscale_core::ClientId::ALL
            .iter()
            .map(|client| client.as_str())
            .collect();
        envelope(Ok(serde_json::json!({ "ids": ids })))
    })
}

/// OAuth quota cards (`AgentUsagePayload` in agentUsage.ts) for every provider
/// in `agent_usage::QUOTA_PROVIDERS`, fetched concurrently. Network-bound —
/// call from a background thread. Per-provider failures land in each
/// snapshot's `error` field; the call itself only fails on serialization.
/// The publication gate assigns `publicationGeneration` and serializes the
/// provider run, JSON/envelope construction, and pointer creation. The gate is
/// released before this extern function returns, so Swift still needs its own
/// generation guard for caller return/apply order.
#[no_mangle]
pub extern "C" fn tb_agent_usage() -> *mut c_char {
    with_agent_usage_publication_gate(|generation| {
        guarded("tb_agent_usage", || {
            // No outer timeout on purpose: each provider carries its own 30s
            // per-request reqwest timeout (which covers connect, so nothing hangs
            // unbounded), and `run` fetches them concurrently. A single outer
            // ceiling would instead collapse the whole payload to one error — losing
            // the providers that already succeeded — and could cut off the legitimate
            // expired-token path (sequential refresh + fetch, up to ~60s).
            let payload = RUNTIME.block_on(agent_usage::run(generation));
            envelope(serialize_agent_usage_payload(generation, &payload))
        })
    })
    .unwrap_or_else(|_| {
        envelope(Err(
            "agent usage publication generation exhausted".to_string()
        ))
    })
}

/// Read-only quota curve snapshot for one bound series. This path performs no
/// network request and never opens a save transaction; the history loader keeps
/// its existing quarantine-on-corrupt-file behavior.
#[no_mangle]
pub unsafe extern "C" fn tb_quota_curve(
    client_id: *const c_char,
    account_key: *const c_char,
    window_key: *const c_char,
    generation: u64,
) -> *mut c_char {
    guarded("tb_quota_curve", || {
        // NULL and empty both mean the primary account. Swift passes NULL for
        // every account that exists today; an extra Claude account passes its
        // config directory, which is what its binding was published under.
        let account = match unsafe { optional_string_from(account_key) } {
            Ok(account) => account,
            Err(message) => return envelope(Err::<serde_json::Value, String>(message)),
        };
        let result = unsafe { required_string_from(client_id, "client_id") }.and_then(|client| {
            unsafe { required_string_from(window_key, "window_key") }.and_then(|window| {
                quota_curve_result(&client, account.as_deref(), &window, generation)
            })
        });
        envelope(result)
    })
}

/// Replace the process-wide extra-scan-paths registry (see the
/// `extra_scan_paths` module doc). `json` is an object of
/// `{"<public-client-id>": ["<absolute-dir-path>", ...]}`, e.g.
/// `{"claude":["/Users/x/.claude-work/projects","/Users/x/.claude-work/transcripts"]}`.
/// The allowlisted clients are `claude`, `pi` and `dsh`. Full-replace: passing `{}`
/// (or every client's list empty) clears the registry — a payload for one
/// client therefore clears every other client's roots, so callers must always
/// send the complete set. Every subsequent report/parse call picks up the new
/// roots immediately — no restart required. `data` on success is
/// `{"registeredCount":N,"unreadable":[{"client","path","reason"}],"rejected":[{"client","path","reason"}]}`.
/// A path whose client id is supported is registered even when it can't be
/// read right now (unmounted volume, not-yet-created config dir) — such a path
/// is listed in `unreadable` and is retried automatically by the next scan,
/// with no need to call this setter again. A path is left out of the registry
/// (`rejected`) when its client id is not one this consumer wires extra-root
/// support for, or when it can never be a scan root (empty, relative, or an
/// existing non-directory). Malformed JSON returns `{"ok":false,...}` and
/// leaves the registry untouched.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_extra_scan_paths(json: *const c_char) -> *mut c_char {
    guarded("tb_set_extra_scan_paths", || {
        envelope(unsafe { set_extra_scan_paths_from_c(json) })
    })
}

/// Replace the process-wide registry of extra Claude config directories (see
/// the `claude_config_dirs` module doc). `json` is an array of absolute
/// directory paths, e.g. `["/Users/x/.claude-work"]`; full-replace semantics
/// (`[]` clears it). Each one is fetched as its own Claude quota card, using
/// the Keychain item that directory selects. Success data is
/// `{"registeredCount":N,"rejected":[{"index":i,"reason":"<code>"}]}`, the
/// rule and codes of `tb_claude_config_dir_refusals`; the path is never echoed.
/// Existence of the configured directories is not probed — whether one is
/// readable right now says nothing about which account its credential belongs
/// to. The call still reads the disk: judging the entries reads `~/.cc-mirror`
/// and each variant's `variant.json` once (the same rule as
/// `tb_claude_config_dir_refusals`), so call it off the main thread. Invalidates the scan
/// caches (the primary window's exclusions come from this list) and drops the
/// last-good card of every account the replace removed.
///
/// This is NOT `tb_set_extra_scan_paths`. That one takes the expanded
/// `<dir>/projects` and `<dir>/transcripts` sub-roots and decides what the
/// scanner walks; this one takes the config directories and decides whose
/// credential a quota card is fetched with.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_claude_config_dirs(json: *const c_char) -> *mut c_char {
    guarded("tb_set_claude_config_dirs", || {
        envelope(unsafe { set_claude_config_dirs_from_c(json) })
    })
}

/// Which entries of a JSON array of Claude config directories
/// `tb_set_claude_config_dirs` would refuse, without registering anything.
/// Success data is `{"rejected":[{"index":i,"reason":"<code>"}]}`. The codes:
/// `empty_path`, `not_absolute`, `filesystem_root`, `home_unknown`,
/// `home_directory`, `primary_scan_root` (`~/.claude` or an ancestor of it, or
/// equals, contains or sits inside `~/.claude/projects`, `~/.claude/transcripts`,
/// Claude Desktop's
/// `~/Library/Application Support/Claude/local-agent-mode-sessions`, or a
/// default-layout `~/.cc-mirror/<variant>/config/projects` the engine scans:
/// a variant with no readable `variant.json` is not scanned, and one whose
/// `configDir` names a folder elsewhere is scanned there and that folder is
/// allowed; a folder in `~/.claude` outside those is allowed; compared without
/// case),
/// `duplicate`, `overlap` (contains or sits inside an earlier
/// accepted entry) and `limit_reached` (more than 8). Earlier entries win.
/// Swift runs this before building either registry's payload, so a refused
/// directory reaches neither. It reads the disk (`~/.cc-mirror`, each
/// `variant.json`, the Cowork tree): call it off the main thread. Malformed
/// input is the error `invalid_config_dirs_json`.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn tb_claude_config_dir_refusals(json: *const c_char) -> *mut c_char {
    guarded("tb_claude_config_dir_refusals", || {
        envelope(unsafe { claude_config_dir_refusals_from_c(json) })
    })
}

/// Replace the process-wide registry of captured Antigravity accounts. `json`
/// is `[{"key":"<64 lowercase hex>","label":"<display label>"}]`, full-replace
/// semantics (`[]` clears it). Each entry is fetched as its own Antigravity
/// card after the primary, with `accountKey` = `key`. Success data is
/// `{"registeredCount":N,"rejected":[{"index":i,"reason":"..."}]}`; an entry is
/// rejected when it is not an object with string `key` and `label`, when its
/// key is not `^[0-9a-f]{64}$`, or when it repeats a key. Malformed JSON is the
/// error `invalid_accounts_json` and leaves the registry unchanged. The
/// registry holds no secret; the credentials live in the login keychain.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_antigravity_accounts(json: *const c_char) -> *mut c_char {
    guarded("tb_set_antigravity_accounts", || {
        envelope(unsafe { set_antigravity_accounts_from_c(json) })
    })
}

/// Bind agy's current account for the next agent-usage fetches (plan E).
/// `json` is `{"key":"<64 lowercase hex>","marker":"<agy login marker>"}` to
/// set, or NULL / `{"key":null}` to clear. `marker` is exactly the `mdat`
/// value `tb_antigravity_login_marker` returns for a present login
/// (`0x<hex>  "<YYYYMMDDhhmmss>Z\000"`); `"present"`, `"absent"` and anything
/// else are refused. Success data is `{"bound":true|false}`. Any other input
/// clears the binding first, then fails with one fixed code
/// (`invalid_binding_json`, `invalid_key`, `invalid_marker`); the input is
/// never echoed. While the key is a registered captured account and agy's
/// live marker equals the bound one before and after the fetch, the primary
/// Antigravity card takes that account's OAuth result (source `oauth`, with
/// `agyLoginMarker` and `boundAccountKey`) instead of running agy. Holds no
/// secret.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_antigravity_binding(json: *const c_char) -> *mut c_char {
    guarded("tb_set_antigravity_binding", || {
        let raw = (!json.is_null()).then(|| unsafe { CStr::from_ptr(json) }.to_bytes());
        envelope(agent_antigravity::set_antigravity_binding(raw))
    })
}

/// Allow or forbid the primary Antigravity card's OAuth internal API routes
/// (Tier 2). `json` is `{"allowed":true|false}`; NULL turns them off. Off is
/// the default of every process: the primary card uses only the compliant
/// `agy` CLI `-p` route (and Local IDE RPC when separately enabled).
/// Success data is `{"allowed":true|false}`. Any other input turns the routes
/// off first, then fails with `invalid_remote_fallback_json`; the input is
/// never echoed.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_antigravity_remote_fallback(json: *const c_char) -> *mut c_char {
    guarded("tb_set_antigravity_remote_fallback", || {
        let raw = (!json.is_null()).then(|| unsafe { CStr::from_ptr(json) }.to_bytes());
        envelope(agent_antigravity::set_remote_fallback(raw))
    })
}

/// Allow or forbid the primary Antigravity card's Local IDE loopback RPC route
/// (Tier 1). `json` is `{"allowed":true|false}`; NULL turns it off (process
/// default). Success data is `{"allowed":true|false}`; malformed input turns it
/// off first and returns `invalid_local_ide_rpc_json`.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_antigravity_local_ide_rpc(json: *const c_char) -> *mut c_char {
    guarded("tb_set_antigravity_local_ide_rpc", || {
        let raw = (!json.is_null()).then(|| unsafe { CStr::from_ptr(json) }.to_bytes());
        envelope(agent_antigravity::set_local_ide_rpc(raw))
    })
}

/// Allow or forbid Antigravity multi-account capture, auto-capture, bound
/// substitution, and captured-account polling (Tier 3). `json` is
/// `{"allowed":true|false}`; NULL turns it off (process default). Success data
/// is `{"allowed":true|false}`; malformed input turns it off first and returns
/// `invalid_captured_accounts_enabled_json`.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_antigravity_captured_accounts_enabled(
    json: *const c_char,
) -> *mut c_char {
    guarded("tb_set_antigravity_captured_accounts_enabled", || {
        let raw = (!json.is_null()).then(|| unsafe { CStr::from_ptr(json) }.to_bytes());
        envelope(agent_antigravity::set_captured_accounts_enabled(raw))
    })
}

/// Copy agy's current Google login into a Syrtis-owned login-keychain item
/// (service `com.nyanako.tokenbar.antigravity-account`, account = key). Reads
/// agy's item once through `/usr/bin/security` and never writes it; proves the
/// token with a refresh at Google, using the client named by its stored
/// `id_token`'s `aud`, or, for agy 1.4.x's item (no `id_token`, only
/// `id_token_email`), trying each client found in agy's files. It writes only
/// when that response carries an `id_token` whose `aud` is the client used
/// and that names agy's account: agy's stored `sub`, or, for agy 1.4.x, an
/// `email` equal to `id_token_email` ignoring ASCII case
/// (`account_mismatch` otherwise, `invalid_credential_format` when there is
/// no usable `id_token`). The key is derived from Google's `sub`.
/// Success data is `{"key":"<64 hex>","label":"<email or fallback>"}`, the
/// label being Google's email, else agy's local one. The
/// error text is exactly one fixed code: `agy_not_signed_in`,
/// `agy_login_unreadable`, `agy_login_missing_identity`,
/// `oauth_client_not_found`, `oauth_client_rejected`, `refresh_rejected`,
/// `refresh_unreachable`, `account_mismatch`, `invalid_credential_format`,
/// `keychain_write_failed`. Blocking (keychain + network): call off the main
/// thread. Does not register the account; the caller adds `{key,label}` to its
/// list and calls `tb_set_antigravity_accounts`.
#[no_mangle]
pub extern "C" fn tb_antigravity_capture() -> *mut c_char {
    guarded("tb_antigravity_capture", || {
        envelope(
            RUNTIME
                .block_on(agent_antigravity::capture())
                .map(|account| serde_json::json!({ "key": account.key, "label": account.label }))
                .map_err(|error| error.code().to_string()),
        )
    })
}

/// agy's login marker for automatic capture, from the attributes-only query
/// `security find-generic-password -s gemini -a antigravity-unified`, then
/// `-a antigravity` only when the first is not found (no `-w`, no
/// `-g`: no secret is requested, and no Keychain dialog can appear). Success
/// data is `{"marker":"<mdat>"}`, `{"marker":"present"}` when the date cannot
/// be parsed, or `{"marker":"absent"}` when agy has no login. Any other
/// outcome (timeout, other exit) is the error `marker_unavailable`. Blocking:
/// call off the main thread.
#[no_mangle]
pub extern "C" fn tb_antigravity_login_marker() -> *mut c_char {
    guarded("tb_antigravity_login_marker", || {
        envelope(
            RUNTIME
                .block_on(agent_antigravity::login_marker())
                .map(|marker| serde_json::json!({ "marker": marker }))
                .ok_or_else(|| "marker_unavailable".to_string()),
        )
    })
}

/// One automatic capture of agy's current login, run by the app once per
/// login-marker change while automatic capture is on. `removed_keys_json` is
/// a JSON array of the keys the user removed (`["<64 hex>", ...]`); an account
/// whose key is listed is never written: with agy's stored `id_token` it is
/// skipped before any request, while agy 1.4.x's item (no `id_token`) names
/// its account only in Google's answer, so it is skipped after the refresh and
/// before the write. Success data is
/// `{"status":"captured"|"unchanged","key":"<64 hex>","label":"..."}` or
/// `{"status":"skipped_removed"}`. `unchanged` means a Syrtis item already
/// holds this refresh token (its own key's item, or, for agy 1.4.x, any
/// registered account's not in the removed keys): nothing was scanned, requested or written.
/// `captured` requires Google's refresh response to pass the checks of
/// `tb_antigravity_capture` (`account_mismatch` for another account or
/// client, `invalid_credential_format` when there is no usable `id_token`).
/// The error is one fixed code: the `tb_antigravity_capture`
/// codes (except `agy_not_signed_in`), plus `not_signed_in` (agy has no
/// login), `paused` (agy's item read ended any other way, e.g. a cancelled
/// Keychain dialog or a timeout) and `invalid_removed_keys`. Blocking
/// (keychain + network): call off the main thread. Does not register the
/// account.
///
/// # Safety
/// `removed_keys_json` must be NULL or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn tb_antigravity_auto_capture(
    removed_keys_json: *const c_char,
) -> *mut c_char {
    guarded("tb_antigravity_auto_capture", || {
        let removed: Option<Vec<String>> = (!removed_keys_json.is_null())
            .then(|| unsafe { CStr::from_ptr(removed_keys_json) }.to_str().ok())
            .flatten()
            .and_then(|raw| serde_json::from_str(raw).ok());
        let Some(removed) = removed else {
            return envelope(Err("invalid_removed_keys".to_string()));
        };
        envelope(
            RUNTIME
                .block_on(agent_antigravity::auto_capture(&removed))
                .map(|outcome| match outcome {
                    agent_antigravity::AutoCaptured::Captured(account) => serde_json::json!({
                        "status": "captured", "key": account.key, "label": account.label,
                    }),
                    agent_antigravity::AutoCaptured::Unchanged(account) => serde_json::json!({
                        "status": "unchanged", "key": account.key, "label": account.label,
                    }),
                    agent_antigravity::AutoCaptured::SkippedRemoved => {
                        serde_json::json!({ "status": "skipped_removed" })
                    }
                })
                .map_err(|error| error.code().to_string()),
        )
    })
}

/// Delete one captured account's keychain item and its in-memory access
/// token. `key` must be `^[0-9a-f]{64}$`, otherwise `invalid_key` and no
/// process is started. An item that is already gone counts as removed.
/// Never revokes the token at Google. Success data is `{"removed":true}`;
/// errors are `invalid_key` or `keychain_delete_failed`. Does not change the
/// registry.
///
/// # Safety
/// `key` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_antigravity_remove(key: *const c_char) -> *mut c_char {
    guarded("tb_antigravity_remove", || {
        let key = if key.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(key) }.to_str().ok()
        };
        envelope(match key {
            Some(key) => RUNTIME
                .block_on(agent_antigravity::remove(key))
                .map(|()| serde_json::json!({ "removed": true }))
                .map_err(|error| error.code().to_string()),
            None => Err(agent_antigravity::CaptureError::InvalidKey.code().to_string()),
        })
    })
}

/// Replace the process-wide registry of macOS Keychain consent (see the
/// `keychain_consent` module doc). `json` is an object of
/// `{"<public-client-id>": true|false}`, e.g. `{"grok-bot":true}`;
/// full-replace semantics (`{}` clears every grant). Success data is
/// `{"grantedCount":N,"rejected":[{"client","reason"}]}`; a client id this
/// consumer does not wire Keychain consent for is rejected and never stored,
/// while `false` is an ordinary answer and is not a rejection.
///
/// A WIRED client whose id is absent from the registry is never read from the
/// Keychain, so the OS authorization dialog cannot appear for it before the
/// app has asked the user. Two clients are wired: `grok-bot`, whose gate sits
/// in `agent_grokbot::decode_desktop_secret` immediately before the decrypt —
/// not at "a desktop login exists", so a plaintext-stored secret keeps working
/// ungated — and `cursor`, checked only for a sealed (`cursor-safe-storage:`)
/// access token, by the usage sync (`cursor_sync::SealedRound`) and by the
/// quota path, which uses only the key the sync holds
/// (`cursor_sync::open_with_held_key`). A
/// payload that does not grant `cursor` also drops the Cursor key the sync
/// keeps in memory. Full-replace: the caller sends both answers together.
///
/// This is not a process-wide no-Keychain guarantee: `agent_usage` reads the
/// Claude credentials through `/usr/bin/security` without consulting this
/// registry, so `tb_agent_usage` can still raise a dialog for a protected
/// Claude item. Wiring that client would be a UI change, not an ABI change.
///
/// The registry is in-memory and starts empty every launch: the caller owns
/// re-applying the user's stored answer, and a process that never calls this
/// reads neither the Grok Bot nor the Cursor Keychain item.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_keychain_consent(json: *const c_char) -> *mut c_char {
    guarded("tb_set_keychain_consent", || {
        envelope(unsafe { set_keychain_consent_from_c(json) })
    })
}

/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
unsafe fn set_keychain_consent_from_c(json: *const c_char) -> Result<serde_json::Value, String> {
    if json.is_null() {
        return Err("Keychain consent payload must not be NULL".to_string());
    }
    let raw = unsafe { CStr::from_ptr(json) }
        .to_str()
        .map_err(|_| "Keychain consent payload is not valid UTF-8".to_string())?;
    keychain_consent::set_from_json(raw)
}

/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
unsafe fn set_antigravity_accounts_from_c(
    json: *const c_char,
) -> Result<serde_json::Value, String> {
    if json.is_null() {
        return Err("invalid_accounts_json".to_string());
    }
    let raw = unsafe { CStr::from_ptr(json) }
        .to_str()
        .map_err(|_| "invalid_accounts_json".to_string())?;
    agent_antigravity::set_captured_accounts_from_json(raw)
}

/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
unsafe fn set_claude_config_dirs_from_c(json: *const c_char) -> Result<serde_json::Value, String> {
    if json.is_null() {
        return Err("Claude config dirs payload must not be NULL".to_string());
    }
    let raw = unsafe { CStr::from_ptr(json) }
        .to_str()
        .map_err(|_| "Claude config dirs payload is not valid UTF-8".to_string())?;
    apply_claude_config_dirs(raw)
}

/// Replace the account registry, then drop what was derived from the old one
/// (MA-35). The primary window's exclusions are built from this registry, so
/// the scan caches are invalidated (bumping `ROOT_GENERATION`, which a window
/// scan started under the old list checks before publishing), and each removed
/// account's last-good card is purged so a re-added folder starts clean.
/// Swift's `applyQueue` serialises calls, so the before/after diff is not raced.
fn apply_claude_config_dirs(raw: &str) -> Result<serde_json::Value, String> {
    let before = claude_config_dirs::snapshot();
    let result = claude_config_dirs::set_from_json(raw)?;
    let after = claude_config_dirs::snapshot();
    invalidate_scan_caches();
    let removed: Vec<String> = before
        .into_iter()
        .filter(|dir| !after.contains(dir))
        .collect();
    agent_usage::purge_claude_accounts(&removed);
    Ok(result)
}

/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
unsafe fn claude_config_dir_refusals_from_c(
    json: *const c_char,
) -> Result<serde_json::Value, String> {
    if json.is_null() {
        return Err("invalid_config_dirs_json".to_string());
    }
    let raw = unsafe { CStr::from_ptr(json) }
        .to_str()
        .map_err(|_| "invalid_config_dirs_json".to_string())?;
    claude_config_dirs::refusals_from_json(raw)
}

/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
unsafe fn set_extra_scan_paths_from_c(json: *const c_char) -> Result<serde_json::Value, String> {
    if json.is_null() {
        return Err("extra scan paths payload must not be NULL".to_string());
    }
    let raw = unsafe { CStr::from_ptr(json) }
        .to_str()
        .map_err(|_| "extra scan paths payload is not valid UTF-8".to_string())?;
    let result = extra_scan_paths::set_from_json(raw)?;
    invalidate_scan_caches();
    Ok(result)
}

/// Drop everything that could answer a scan question from before the root set
/// changed. Called only after a successful registry replace.
///
/// The setter's contract is that the next report picks up the new roots, and
/// three caches sit in front of that. `graph_cached` returns any entry younger
/// than `ONESHOT_MAX_AGE_SECS` outright, without probing the source token, so a graph computed seconds before a Settings edit
/// would keep reporting a removed account's usage, or keep omitting a
/// just-added one. `tail_tick_if_stale` holds its event window for
/// `TAIL_TICK_SECS` the same way. Both self-heal once their timer expires,
/// because a changed root set changes the source token; clearing here is what
/// makes "immediately" true rather than "within half a minute".
///
/// Clearing unconditionally is deliberate: the setter runs at launch (empty
/// cache, no-op) and on Settings edits (rare). Comparing old and new registries
/// to skip a no-op replace would cost more than the recompute it saves.
///
/// Clearing alone would still lose to a scan already running: it snapshots its
/// roots at the top and publishes after, so its old-root result would land
/// after the clear. `ROOT_GENERATION` is bumped first, before either clear,
/// and both publishers re-read it inside the same lock they publish under —
/// so a scan that started earlier either publishes before the clear (and gets
/// cleared) or sees the new generation and drops its result.
/// The root-registry generation, for publishers outside this module.
pub(crate) fn root_generation() -> u64 {
    ROOT_GENERATION.load(Ordering::SeqCst)
}

fn invalidate_scan_caches() {
    // Bump first. Both clears below release their locks, and a publisher that
    // acquires one afterwards has to observe the new generation for its check
    // to mean anything.
    ROOT_GENERATION.fetch_add(1, Ordering::SeqCst);
    GRAPH_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    // The engine graphs the payloads above are mapped from. Same clear, same
    // lock discipline (`publish_raw_graph`).
    RAW_GRAPHS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    // Third cache, same reason as the graph: `window_usage::cached` serves any
    // entry younger than `ONESHOT_MAX_AGE_SECS` without probing the token, so
    // the quota lens would keep folding a removed root's messages for up to
    // half a minute after the edit.
    WINDOW_USAGE_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    // Unstamping is enough to force the next tick; `in_flight` still guards
    // against a second parse starting while one is running.
    lock_tick().last = None;
}

/// Configure Cursor desktop sync (see the `cursor_sync` module doc). `json` is
/// `{"enabled":bool,"bundleId":"<reverse DNS>","profiles":[{"id":"<UUID>","root":"/abs"}],
/// "cliTakeoverConfirmed":bool}`. Rust derives `appDir` =
/// `<HOME>/Library/Application Support/<bundleId>` (refused unless absent
/// or, followed through a symlink, a directory owned by the current user;
/// refused when it resolves under `~/.config/tokscale`); the
/// implicit default profile syncs into `<appDir>/cursor-cache` and reads
/// Cursor's fixed `state.vscdb`, each added profile into
/// `<appDir>/cursor-profiles/<id>` and reads `<root>/User/globalStorage/state.vscdb`.
/// Full replace; in-memory, default off, so the caller re-applies it at
/// launch. Turning sync off deletes the Syrtis usage files from every profile
/// dir; while on, dirs of profiles no longer listed are cleaned and removed.
/// An off push (`"enabled":false`) is always accepted and turns the takeover
/// off, whatever else it carries; an appDir failing the checks above is
/// `null` and left untouched, and the appDir in use until then is re-checked
/// before it is cleaned. Success data is
/// `{"enabled","appDir":str|null,"profiles":[{"id","dir"}],
/// "cliTakeoverConfirmed","removedFiles":N,"cleanupFailed":bool,
/// "cleanupFailedProfiles":[id],"rejectedProfiles":[{"index","reason"}]}`, each
/// id one of `default` / `<UUID>` (that profile's files could not all be
/// deleted), `cursor-profiles` (the parent folder of the added profiles could
/// not be read), or `appDir` (a previous appDir that now fails the checks or
/// whose files could not all be deleted, so files may be left there; every
/// accepted push retries it until it is clean while Syrtis keeps running, after
/// a relaunch it is no longer known and is not retried; a refused appDir never
/// used before is not reported). A profile whose root is Cursor's own folder
/// (`cursor_default`) or repeats an earlier entry (`duplicate`; same path or
/// same directory, the first entry wins) is left out and listed by its index
/// in the pushed list; the default and the other profiles are registered and
/// sync. Other invalid input (bad JSON or bundle id, more than 32 profiles, an
/// invalid or repeated id, a root that is not an absolute path) is an error
/// and leaves the registry unchanged. Invalidates the scan caches, since the
/// takeover depends on every field.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_cursor_sync(json: *const c_char) -> *mut c_char {
    guarded("tb_set_cursor_sync", || {
        envelope(unsafe { set_cursor_sync_from_c(json) })
    })
}

/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
unsafe fn set_cursor_sync_from_c(json: *const c_char) -> Result<serde_json::Value, String> {
    if json.is_null() {
        return Err("cursor sync payload must not be NULL".to_string());
    }
    let raw = unsafe { CStr::from_ptr(json) }
        .to_str()
        .map_err(|_| "cursor sync payload is not valid UTF-8".to_string())?;
    let result = cursor_sync::set_from_json(raw, user_home_dir().as_deref())?;
    invalidate_scan_caches();
    Ok(result)
}

/// Turn the Cursor quota provider on or off: `{"enabled":bool}`. Success
/// data is `{"enabled":bool}`. In-memory and off at every launch, so the
/// caller re-applies the user's choice before the first `tb_agent_usage`.
/// Fail-closed: NULL, invalid UTF-8, bad JSON or a missing / non-bool
/// `enabled` turns it off and returns the error `cursor_quota_invalid`.
/// While off, the `cursor` provider (still listed by `tb_quota_provider_ids`)
/// reads no Cursor login database, uses no key and sends no request
/// (`agent_cursor::fetch_all_with`). Turned off during a poll, that poll
/// sends nothing more and returns no rows.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_cursor_quota(json: *const c_char) -> *mut c_char {
    guarded("tb_set_cursor_quota", || {
        let raw = if json.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(json) }.to_str().ok()
        };
        envelope(agent_cursor::set_quota_from_json(raw))
    })
}

/// Run one Cursor desktop sync now: every configured profile, one at a
/// time, within one time budget. Blocking (SQLite reads + network, up to
/// the round budget): never call on the main thread.
///
/// `user_initiated` is a mode (signature unchanged from main, where any
/// non-zero meant the user's "Sync now", that is Full):
/// - `0` — background (the 30-minute timer), planned as main's zero: full
///   old-API history, Billing V2's last three months plus never-read ones;
///   3 min × profiles capped at 20 min.
/// - `1` — Full Sync, planned as main's non-zero: every month in range;
///   15 min × profiles capped at 45 min.
/// - `2` — Quick Sync: a per-account delta of the last 3 days
///   (`cursor_sync` module doc, Rounds); the user-started budget and
///   Keychain rule of `1`. This is a change of meaning: on main `2` was
///   Full, like any non-zero value; a caller that passed `2` for Full now
///   gets Quick.
/// - any other value — Full, as on main.
///
/// Every mode, `0` and `1` included, changed in one way: the old endpoint's
/// page 1 now also counts as Billing V2 when it lists rows and every row
/// lacks token meters (stubs), not only when `usageEventsDisplay` is
/// missing, so such an account switches to Billing V2 in any mode.
///
/// A background round still gets the user-started budget while some profile
/// has no complete file, unless that profile's last round could write no
/// file (not signed in, expired, duplicate, or `Outcome::refused`). The
/// budget is shared by the round, so an earlier profile may use all of it.
/// Single-flight: a call made while one runs waits for it and returns its
/// status. Success data is
/// `{"state":"ok|partial|expired|notSignedIn|offline|error|disabled|cliPresent",
/// "events":N,"lastSuccessMs":ms|null,"reason"?:"<fixed code>",
/// "changed":bool,"profiles":[{"id","state","events","lastSuccessMs","reason"?,
/// "duplicateOf"?}],"cleanupFailedProfiles":[<profile id>]}`. `changed`: a usage
/// file's bytes changed this round (written with new content, or removed from
/// a duplicate profile); a walk whose bytes equal the file's rewrites nothing
/// and is not a change. The scan caches were then invalidated and views must
/// refresh, whatever the headline state. `cleanupFailedProfiles`: duplicate
/// profiles whose old account's file could not be deleted. `app_dir_rejected`: the appDir no longer
/// passes the checks above; nothing is read, written or registered from it.
/// The top-level `state` is `ok` when every profile is `ok` or `duplicate`
/// (the account was already covered this round by the profile `duplicateOf`:
/// synced, or failed in any way except one specific to its session or to
/// this machine — expired (local expiry, 401, redirect, 403 JSON), disabled
/// (removed mid-walk), client_unavailable, write_failed), else the
/// first other profile state (a `notSignedIn` profile is skipped while
/// another synced); `events` sums this call's writes, `lastSuccessMs` is the
/// newest complete file's mtime. `cliPresent` = a walk completed but CLI Cursor files
/// exist and the user has not confirmed the takeover; it carries no `reason`.
/// A sealed access token adds the `error` reasons `keychain_consent`,
/// `keychain_denied`, `keychain_unlock` (only a Full or Quick call or the
/// process's first call reads the Keychain, once, waiting on the macOS
/// dialog),
/// `keychain_missing`, `keychain_unavailable`, `token_sealed_unreadable`,
/// `token_sealed_unsupported` (`cursor_sync` module doc).
#[no_mangle]
pub extern "C" fn tb_cursor_sync(user_initiated: i32) -> *mut c_char {
    guarded("tb_cursor_sync", || {
        let (status, changed) = cursor_sync::sync_now(
            cursor_sync::SyncMode::from_i32(user_initiated),
            user_home_dir().as_deref(),
        );
        if changed {
            invalidate_scan_caches();
        }
        envelope(Ok(status))
    })
}

/// The four dashboard payloads with the usage of paired producers folded in
/// (`remote_pages`). Each takes, besides the existing arguments,
/// `devices_json` (`{"local": bool, "peers": ["<64 hex producer static>", …]}`,
/// at least one source, at most 16 peers, none twice), `timezone` (an IANA
/// identifier, which must be the zone the local rows are computed in, this
/// process's own: it is not checked, because the IANA name of that zone is
/// not known here; one the engine's bundled tzdb does not accept makes every
/// producer `incompatible` and nothing is sent) and `mode` (`cached`: the
/// local part and each producer's last good body, no connection; `refresh`:
/// each selected producer is pulled). Success data is the existing payload
/// plus `devices` (`[{id, label, state, lastSuccessAt}]`), `duplicateWarning`,
/// `saturated` and `remoteRangeLimited`. With only `local` selected the data
/// is the existing entry point's, byte for byte, plus those four keys.
/// Malformed `devices_json` or `mode`: `invalid`. A panic is `panic`.
#[cfg(unix)]
mod remote_pages_ffi {
    use super::{c_char, clients_from, year_from, CStr, LocalSourceContext};
    use crate::remote_agent::{ffi as run, AGENT};
    use crate::remote_pages::{self, parse_mode, parse_selection, Call};

    /// # Safety
    /// `ptr` must be NULL or a valid NUL-terminated string.
    unsafe fn text<'a>(ptr: *const c_char) -> Result<&'a str, String> {
        if ptr.is_null() {
            return Err("invalid".into());
        }
        unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .map_err(|_| "invalid".into())
    }

    /// # Safety
    /// Every pointer must be NULL or a valid NUL-terminated string.
    unsafe fn page(
        name: &str,
        year: *const c_char,
        clients: *const c_char,
        devices_json: *const c_char,
        timezone: *const c_char,
        mode: *const c_char,
        body: fn(&Call<'_>) -> Result<serde_json::Value, String>,
    ) -> *mut c_char {
        run(name, || {
            let year = unsafe { year_from(year) }?;
            let clients = unsafe { clients_from(clients) }?;
            let selection = parse_selection(unsafe { text(devices_json) }?)?;
            let timezone = unsafe { text(timezone) }?;
            let mode = parse_mode(unsafe { text(mode) }?)?;
            let context = LocalSourceContext::current();
            body(&Call {
                agent: &AGENT,
                context: &context,
                year: &year,
                clients,
                selection,
                timezone,
                mode,
                today: remote_pages::today(),
            })
        })
    }

    /// `tb_graph` with devices.
    ///
    /// # Safety
    /// Each argument must be NULL or a valid NUL-terminated string; only
    /// `year` may be NULL.
    #[no_mangle]
    pub unsafe extern "C" fn tb_graph_devices(
        year: *const c_char,
        devices_json: *const c_char,
        timezone: *const c_char,
        mode: *const c_char,
    ) -> *mut c_char {
        let none = std::ptr::null();
        unsafe { page("tb_graph_devices", year, none, devices_json, timezone, mode, remote_pages::graph) }
    }

    /// `tb_model_report` with devices.
    ///
    /// # Safety
    /// As [`tb_graph_devices`].
    #[no_mangle]
    pub unsafe extern "C" fn tb_model_report_devices(
        year: *const c_char,
        devices_json: *const c_char,
        timezone: *const c_char,
        mode: *const c_char,
    ) -> *mut c_char {
        let none = std::ptr::null();
        unsafe { page("tb_model_report_devices", year, none, devices_json, timezone, mode, remote_pages::models) }
    }

    /// `tb_hourly_report` with devices; `clients` also filters each producer
    /// (applied on the producer).
    ///
    /// # Safety
    /// As [`tb_graph_devices`]; `clients` may be NULL.
    #[no_mangle]
    pub unsafe extern "C" fn tb_hourly_report_devices(
        year: *const c_char,
        clients: *const c_char,
        devices_json: *const c_char,
        timezone: *const c_char,
        mode: *const c_char,
    ) -> *mut c_char {
        unsafe { page("tb_hourly_report_devices", year, clients, devices_json, timezone, mode, remote_pages::hourly) }
    }

    /// `tb_agents_report` with devices; `clients` also filters each producer.
    ///
    /// # Safety
    /// As [`tb_hourly_report_devices`].
    #[no_mangle]
    pub unsafe extern "C" fn tb_agents_report_devices(
        year: *const c_char,
        clients: *const c_char,
        devices_json: *const c_char,
        timezone: *const c_char,
        mode: *const c_char,
    ) -> *mut c_char {
        unsafe { page("tb_agents_report_devices", year, clients, devices_json, timezone, mode, remote_pages::agents) }
    }
}

/// The embedded remote-usage agent (`remote_agent.rs`). macOS and Linux only:
/// the agent's control socket and secure root have no Windows implementation
/// yet. Every entry returns the usual envelope; `err` is a fixed class string
/// (`notRunning`, `invalid`, `unauthorized`, `expired`, `busy`, `unsafeState`,
/// `internal`, `unsupported`, `control`, `pathTooLong`, `unsafeSocket`,
/// `homeRequired`, the pairing classes of `pair_claim`/`pair_poll`, or
/// `panic`), never a path, token, Pair URL or address. A panic returns `panic`
/// without its text.
#[cfg(unix)]
mod remote_ffi {
    use super::{c_char, CStr, PathBuf};
    use crate::remote_agent::{app_make_inputs, ffi as run, AGENT};

    /// # Safety
    /// `ptr` must be NULL or a valid NUL-terminated string.
    unsafe fn text<'a>(ptr: *const c_char) -> Result<&'a str, String> {
        if ptr.is_null() {
            return Err("invalid".into());
        }
        unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .map_err(|_| "invalid".into())
    }

    /// # Safety
    /// As [`text`]; NULL is `None`.
    unsafe fn optional_text<'a>(ptr: *const c_char) -> Result<Option<&'a str>, String> {
        if ptr.is_null() {
            Ok(None)
        } else {
            unsafe { text(ptr) }.map(Some)
        }
    }

    /// Start the agent (sharing stays as stored: off on a new root, no
    /// listener unless a `bindHost` is stored). `home_override` NULL: the
    /// directory-service home and the frozen root; otherwise that absolute
    /// directory (created `0700` if missing) with the short root `a`. Already
    /// running with the same inputs: returns the status. Changed scan inputs:
    /// restarts with them, and the new inputs need the owner's scope approval.
    /// The same re-check runs every 5 minutes on its own (a hand edit of the
    /// tokscale `settings.json` has no setter). Success data is the
    /// `tb_remote_status` object. An error caused by the inputs (they cannot
    /// be built, or the new agent cannot start) leaves no agent running; an
    /// error from reading the status leaves a running agent as it was.
    ///
    /// # Safety
    /// `home_override` must be NULL or a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_start(home_override: *const c_char) -> *mut c_char {
        run("tb_remote_start", || {
            let home = unsafe { optional_text(home_override) }?.map(PathBuf::from);
            AGENT.start(app_make_inputs(home))
        })
    }

    /// Read-only launch preflight deciding whether the embedded agent needs to
    /// start automatically. Creates no directories, writes no files and
    /// acquires no lock. Data `{"needsAutostart": true|false}`.
    ///
    /// # Safety
    /// `home_override` must be NULL or a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_needs_autostart(
        home_override: *const c_char,
    ) -> *mut c_char {
        run("tb_remote_needs_autostart", || {
            let home = unsafe { optional_text(home_override) }?.map(PathBuf::from);
            let needs = crate::remote_agent::needs_autostart(home.as_deref())?;
            Ok(serde_json::json!({"needsAutostart": needs}))
        })
    }

    /// Stop the agent. Data `{"running":false}`.
    #[no_mangle]
    pub extern "C" fn tb_remote_stop() -> *mut c_char {
        run("tb_remote_stop", || AGENT.stop())
    }

    /// `{"running":false}`, or control `status` (`activeGrantCount`,
    /// `activeOfferCount`, `pendingCount`, `bindHost`, `bindPort`, `nodeLabel`,
    /// `sharingEnabled`, `lastScanAt`, `scanStatus`, `sourceFamilies`) plus
    /// `running`, `scopeApproved`, `listening` and `identityFingerprint`.
    #[no_mangle]
    pub extern "C" fn tb_remote_status() -> *mut c_char {
        run("tb_remote_status", || AGENT.status())
    }

    /// Sharing on (non-zero) or off. Data `null`.
    #[no_mangle]
    pub extern "C" fn tb_remote_sharing_set(enabled: i32) -> *mut c_char {
        run("tb_remote_sharing_set", || AGENT.sharing_set(enabled != 0))
    }

    /// Listen address and node label (NULL: none). Data: the status.
    ///
    /// # Safety
    /// `host` must be a valid NUL-terminated UTF-8 string; `node_label` NULL
    /// or one.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_listen_configure(
        host: *const c_char,
        port: i32,
        node_label: *const c_char,
    ) -> *mut c_char {
        run("tb_remote_listen_configure", || {
            let host = unsafe { text(host) }?;
            let label = unsafe { optional_text(node_label) }?.map(str::to_owned);
            let port = u16::try_from(port).map_err(|_| "invalid")?;
            AGENT.listen_configure(host, port, label)
        })
    }

    /// The scanned inputs and their `ownerInputsSha256` (see
    /// `RemoteAgent::scope_disclosure`).
    #[no_mangle]
    pub extern "C" fn tb_remote_scope_disclosure() -> *mut c_char {
        run("tb_remote_scope_disclosure", || AGENT.scope_disclosure())
    }

    /// Approve the disclosed scope; `invalid` unless the digest is the running
    /// agent's. Data `null`.
    ///
    /// # Safety
    /// `owner_inputs_sha256` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_scope_approve(
        owner_inputs_sha256: *const c_char,
    ) -> *mut c_char {
        run("tb_remote_scope_approve", || {
            AGENT.scope_approve(unsafe { text(owner_inputs_sha256) }?)
        })
    }

    /// Data `{expiresAt, offerId, pairUrl}`. The Pair URL is a secret.
    #[no_mangle]
    pub extern "C" fn tb_remote_offer_create(ttl_seconds: i64) -> *mut c_char {
        run("tb_remote_offer_create", || AGENT.offer_create(ttl_seconds))
    }

    /// # Safety
    /// `offer_id` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_offer_cancel(offer_id: *const c_char) -> *mut c_char {
        run("tb_remote_offer_cancel", || {
            AGENT.offer_cancel(unsafe { text(offer_id) }?)
        })
    }

    /// Data `[{expiresAt, pendingId, sasCode}]`.
    #[no_mangle]
    pub extern "C" fn tb_remote_pending_list() -> *mut c_char {
        run("tb_remote_pending_list", || AGENT.pending_list())
    }

    /// # Safety
    /// `pending_id` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_approve(
        pending_id: *const c_char,
        sas_generation: i64,
    ) -> *mut c_char {
        run("tb_remote_approve", || {
            AGENT.decide(true, unsafe { text(pending_id) }?, sas_generation)
        })
    }

    /// # Safety
    /// `pending_id` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_reject(
        pending_id: *const c_char,
        sas_generation: i64,
    ) -> *mut c_char {
        run("tb_remote_reject", || {
            AGENT.decide(false, unsafe { text(pending_id) }?, sas_generation)
        })
    }

    /// Data `[{grantId, peerFingerprint, createdAt, expiresAt, state}]`.
    #[no_mangle]
    pub extern "C" fn tb_remote_grants() -> *mut c_char {
        run("tb_remote_grants", || AGENT.grants())
    }

    /// # Safety
    /// `grant_id` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_revoke(grant_id: *const c_char) -> *mut c_char {
        run("tb_remote_revoke", || {
            AGENT.revoke(unsafe { text(grant_id) }?)
        })
    }

    /// Data `{host, port}`: where `tb_remote_pair_claim` would connect for
    /// this Pair URL. Parses only; no connection, nothing kept or logged.
    ///
    /// # Safety
    /// `pair_url` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_pair_destination(pair_url: *const c_char) -> *mut c_char {
        run("tb_remote_pair_destination", || {
            AGENT.pair_destination(unsafe { text(pair_url) }?)
        })
    }

    /// Data `{pairUrl}`: this Pair URL with its host forced to `127.0.0.1`
    /// and its port set to `local_port` (1024..=65535, else `invalid`),
    /// re-encoded by the agent. Parses only; nothing kept or logged.
    ///
    /// # Safety
    /// `pair_url` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_pair_url_rehost(
        pair_url: *const c_char,
        local_port: i64,
    ) -> *mut c_char {
        run("tb_remote_pair_url_rehost", || {
            AGENT.pair_url_rehost(unsafe { text(pair_url) }?, local_port)
        })
    }

    /// Data `{handle, sas, expiresAt, producerFingerprint}`.
    ///
    /// # Safety
    /// `pair_url` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_pair_claim(pair_url: *const c_char) -> *mut c_char {
        run("tb_remote_pair_claim", || {
            AGENT.pair_claim(unsafe { text(pair_url) }?)
        })
    }

    /// Blocking (up to the frozen 960 s poll window): never on the main
    /// thread. Data `{producerStatic, fingerprint, expiresAt}`; `identityChanged`
    /// when the agent was restarted on another identity meanwhile (nothing is
    /// written).
    #[no_mangle]
    pub extern "C" fn tb_remote_pair_poll(handle: i64) -> *mut c_char {
        run("tb_remote_pair_poll", || {
            AGENT.pair_poll(u64::try_from(handle).map_err(|_| "invalid")?)
        })
    }

    /// Data `[{producerStatic, fingerprint, nodeLabel, host, port, createdAt,
    /// expiresAt, state}]`; `nodeLabel` is the name the producer last sent.
    #[no_mangle]
    pub extern "C" fn tb_remote_peers() -> *mut c_char {
        run("tb_remote_peers", || AGENT.peers())
    }

    /// # Safety
    /// `producer_static` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_peer_remove(producer_static: *const c_char) -> *mut c_char {
        run("tb_remote_peer_remove", || {
            AGENT.peer_remove(unsafe { text(producer_static) }?)
        })
    }
}

/// Release a string returned by any tb_* entry point.
///
/// # Safety
/// `p` must be a pointer previously returned by this library (or null).
#[no_mangle]
pub unsafe extern "C" fn tb_free(p: *mut c_char) {
    if !p.is_null() {
        unsafe {
            let _ = CString::from_raw(p);
        }
    }
}

#[cfg(test)]
pub(crate) static SCAN_CACHE_TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use usage_tail::UsageTailer;

    static QUOTA_CURVE_TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    #[test]
    fn allocator_relief_runs_after_body_locals_drop_on_ok_err_and_panic() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        struct TrackDrop(Arc<Mutex<Vec<&'static str>>>);
        impl Drop for TrackDrop {
            fn drop(&mut self) {
                self.0.lock().unwrap().push("body-drop");
            }
        }

        let e_ok = Arc::clone(&events);
        let e_ok_r = Arc::clone(&events);
        let out: Result<usize, &'static str> = run_with_relief_hook(
            move || {
                let _local = TrackDrop(e_ok);
                Ok(42)
            },
            move || e_ok_r.lock().unwrap().push("relief"),
        );
        assert_eq!(out, Ok(42));
        assert_eq!(*events.lock().unwrap(), vec!["body-drop", "relief"]);

        events.lock().unwrap().clear();
        let e_err = Arc::clone(&events);
        let e_err_r = Arc::clone(&events);
        let out: Result<usize, &'static str> = run_with_relief_hook(
            move || {
                let _local = TrackDrop(e_err);
                Err("boom")
            },
            move || e_err_r.lock().unwrap().push("relief"),
        );
        assert_eq!(out, Err("boom"));
        assert_eq!(*events.lock().unwrap(), vec!["body-drop", "relief"]);

        events.lock().unwrap().clear();
        let e_panic = Arc::clone(&events);
        let e_panic_r = Arc::clone(&events);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            run_with_relief_hook(
                move || {
                    let _local = TrackDrop(e_panic);
                    panic!("expected");
                },
                move || e_panic_r.lock().unwrap().push("relief"),
            )
        }));
        assert!(panicked.is_err());
        assert_eq!(*events.lock().unwrap(), vec!["body-drop", "relief"]);

        // Smoke the real platform call concurrently across threads.
        let done = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let done = Arc::clone(&done);
                std::thread::spawn(move || {
                    let n = run_with_allocator_relief(|| {
                        let buf = vec![1u8; 2 * 1024 * 1024];
                        buf.len()
                    });
                    assert_eq!(n, 2 * 1024 * 1024);
                    done.fetch_add(1, Ordering::SeqCst);
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(done.load(Ordering::SeqCst), 4);
    }

    /// Through the real `guarded`: a listed scan entry called at utility QoS
    /// runs on the one-worker background pool, an unlisted entry at the same QoS
    /// (the paths `tb_agent_usage`, `tb_cursor_sync` and the tail tick take) and
    /// a listed entry at user-initiated QoS stay on the global pool of
    /// `RAYON_THREADS`. The global pool is pinned in `isolate_test_config`, so a
    /// bare `par_iter` elsewhere cannot have created a default one.
    #[cfg(target_os = "macos")]
    #[test]
    fn caller_priority_picks_the_pool() {
        use rayon::prelude::*;
        extern "C" {
            fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
        }
        const QOS_CLASS_USER_INITIATED: u32 = 0x19;
        const QOS_CLASS_UTILITY: u32 = 0x11;
        // The width of the pool a body's parallel iterator runs on, as that
        // body sees it, for an entry called at the given QoS.
        let width_for = |entry: &'static str, qos: u32| {
            std::thread::spawn(move || {
                assert_eq!(unsafe { pthread_set_qos_class_self_np(qos, 0) }, 0);
                let seen = std::sync::atomic::AtomicUsize::new(0);
                guarded(entry, || {
                    let widths: Vec<usize> = (0..64)
                        .into_par_iter()
                        .map(|_| rayon::current_num_threads())
                        .collect();
                    assert!(widths.windows(2).all(|w| w[0] == w[1]));
                    seen.store(widths[0], std::sync::atomic::Ordering::SeqCst);
                    std::ptr::null_mut()
                });
                seen.load(std::sync::atomic::Ordering::SeqCst)
            })
            .join()
            .unwrap()
        };
        assert_eq!(RAYON_THREADS, 2);
        // The background worker reports utility QoS whichever thread built the
        // pool: build it from a user-initiated thread, then read the worker's
        // class from inside the pool.
        std::thread::spawn(|| {
            assert_eq!(unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED, 0) }, 0);
            LazyLock::force(&BACKGROUND_POOL);
        })
        .join()
        .unwrap();
        extern "C" {
            fn pthread_self() -> *mut std::ffi::c_void;
            fn pthread_get_qos_class_np(
                thread: *mut std::ffi::c_void,
                qos_class: *mut u32,
                relative_priority: *mut i32,
            ) -> i32;
        }
        let worker_class = BACKGROUND_POOL.as_ref().expect("background pool").install(|| {
            let (mut class, mut relative) = (0u32, 0i32);
            let rc = unsafe { pthread_get_qos_class_np(pthread_self(), &mut class, &mut relative) };
            assert_eq!(rc, 0);
            class
        });
        assert_eq!(worker_class, QOS_CLASS_UTILITY, "background worker QoS");
        for entry in BACKGROUND_SCAN_ENTRIES {
            assert_eq!(width_for(entry, QOS_CLASS_UTILITY), 1, "{entry} at utility");
            assert_eq!(
                width_for(entry, QOS_CLASS_USER_INITIATED),
                RAYON_THREADS,
                "{entry} at user-initiated"
            );
        }
        for entry in ["tb_agent_usage", "tb_cursor_sync", "tb_tokens_per_min", "tb_usage_trace"] {
            assert_eq!(width_for(entry, QOS_CLASS_UTILITY), RAYON_THREADS, "{entry} at utility");
        }
    }

    /// The engine graph is computed once for callers inside the freshness
    /// window, again on `force`, and again after the roots move.
    #[test]
    fn the_engine_graph_is_shared_until_forced_or_invalidated() {
        let _scan_guard = SCAN_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = tempfile::tempdir().unwrap();
        let context = LocalSourceContext::for_home(home.path().to_path_buf());
        let first = raw_graph(&context, "", RawGraphReuse::Fresh).unwrap();
        let second = raw_graph(&context, " ", RawGraphReuse::Fresh).unwrap();
        assert!(
            Arc::ptr_eq(&first.graph, &second.graph),
            "a fresh graph was recomputed"
        );
        // Control: another home is another graph, so the equality above is not
        // every call returning one object.
        let other_home = tempfile::tempdir().unwrap();
        let other = raw_graph(
            &LocalSourceContext::for_home(other_home.path().to_path_buf()),
            "",
            RawGraphReuse::Fresh,
        )
        .unwrap();
        assert!(!Arc::ptr_eq(&first.graph, &other.graph));
        // `Unchanged` reuses the kept graph while the sources are as they were
        // and computes once they are not, inside the age window `Fresh` still
        // accepts.
        let unchanged = raw_graph(&context, "", RawGraphReuse::Unchanged).unwrap();
        assert!(Arc::ptr_eq(&first.graph, &unchanged.graph), "unchanged sources were recomputed");
        let project = home.path().join(".claude/projects/p");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("s.jsonl"),
            r#"{"type":"assistant","timestamp":"2024-12-01T09:00:00.000Z","requestId":"req_a","message":{"id":"msg_a","model":"claude-3-5-sonnet","usage":{"input_tokens":1,"output_tokens":2}}}"#,
        )
        .unwrap();
        let still_fresh = raw_graph(&context, "", RawGraphReuse::Fresh).unwrap();
        assert!(Arc::ptr_eq(&first.graph, &still_fresh.graph));
        let changed = raw_graph(&context, "", RawGraphReuse::Unchanged).unwrap();
        assert!(
            !Arc::ptr_eq(&first.graph, &changed.graph),
            "changed sources were answered with the kept graph"
        );
        let first = changed;
        let forced = raw_graph(&context, "", RawGraphReuse::Never).unwrap();
        assert!(
            !Arc::ptr_eq(&first.graph, &forced.graph),
            "force served the kept graph"
        );
        let after_force = raw_graph(&context, "", RawGraphReuse::Fresh).unwrap();
        assert!(
            Arc::ptr_eq(&forced.graph, &after_force.graph),
            "the forced graph was not kept"
        );
        invalidate_scan_caches();
        let after_move = raw_graph(&context, "", RawGraphReuse::Fresh).unwrap();
        assert!(
            !Arc::ptr_eq(&forced.graph, &after_move.graph),
            "a root change kept the old graph"
        );
        assert!(
            raw_graph(&context, "26", RawGraphReuse::Fresh).is_err(),
            "an invalid year was accepted"
        );
    }

    /// A background entry that waits on another pool must not have a second
    /// background entry run nested inside that wait: the second one may wait
    /// for the first (a joined graph flight does), and then neither returns.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_background_entry_never_runs_inside_another() {
        use std::sync::atomic::{AtomicBool, Ordering};
        extern "C" {
            fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
        }
        const QOS_CLASS_UTILITY: u32 = 0x11;
        // Stands in for the scanner's pool.
        let other = Arc::new(rayon::ThreadPoolBuilder::new().num_threads(1).build().unwrap());
        let first_waiting = Arc::new((Mutex::new(false), Condvar::new()));
        let first_done = Arc::new(AtomicBool::new(false));
        let second_ran = Arc::new(AtomicBool::new(false));
        let second_ran_inside = Arc::new(AtomicBool::new(false));
        let second_submitting = Arc::new(AtomicBool::new(false));

        let first = {
            let (other, first_waiting, first_done, second_submitting) = (
                Arc::clone(&other),
                Arc::clone(&first_waiting),
                Arc::clone(&first_done),
                Arc::clone(&second_submitting),
            );
            std::thread::spawn(move || {
                assert_eq!(unsafe { pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0) }, 0);
                guarded("tb_graph", || {
                    assert_eq!(rayon::current_num_threads(), 1, "not on the background pool");
                    other.install(|| {
                        *first_waiting.0.lock().unwrap() = true;
                        first_waiting.1.notify_all();
                        // Stay here until the second entry is on its way in,
                        // then long enough for its submission to land while
                        // this worker still waits.
                        let deadline = Instant::now() + Duration::from_secs(10);
                        while !second_submitting.load(Ordering::SeqCst)
                            && Instant::now() < deadline
                        {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        std::thread::sleep(Duration::from_millis(300));
                    });
                    first_done.store(true, Ordering::SeqCst);
                    std::ptr::null_mut()
                });
            })
        };
        let second = {
            let (first_waiting, first_done, second_ran, second_ran_inside, second_submitting) = (
                Arc::clone(&first_waiting),
                Arc::clone(&first_done),
                Arc::clone(&second_ran),
                Arc::clone(&second_ran_inside),
                Arc::clone(&second_submitting),
            );
            std::thread::spawn(move || {
                assert_eq!(unsafe { pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0) }, 0);
                // Bounded: a first entry that never reached the other pool
                // (its own assertion failed) must fail this test, not hang it.
                let (waiting, timed_out) = first_waiting
                    .1
                    .wait_timeout_while(
                        first_waiting.0.lock().unwrap(),
                        Duration::from_secs(10),
                        |waiting| !*waiting,
                    )
                    .unwrap();
                assert!(!timed_out.timed_out(), "the first entry never reached the other pool");
                drop(waiting);
                second_submitting.store(true, Ordering::SeqCst);
                guarded("tb_graph", || {
                    second_ran.store(true, Ordering::SeqCst);
                    second_ran_inside.store(!first_done.load(Ordering::SeqCst), Ordering::SeqCst);
                    std::ptr::null_mut()
                });
            })
        };
        first.join().unwrap();
        second.join().unwrap();
        // Control: the second entry did run, so the assertion below is about
        // when, not whether.
        assert!(second_ran.load(Ordering::SeqCst));
        assert!(
            !second_ran_inside.load(Ordering::SeqCst),
            "the second entry ran while the first was still waiting on another pool"
        );
    }

    /// Nothing calls `isolate_test_config` but the loader, so a platform that
    /// skips the initializer list, or a temp dir it cannot create, would put
    /// scans back on the real cache silently.
    #[test]
    fn the_test_config_is_isolated() {
        assert!(
            TEST_CONFIG_LOCK.get().is_some(),
            "isolate_test_config did not run or could not create its dir"
        );
    }

    /// Drives the real `extern "C"` symbol rather than `set_from_json`, so the
    /// envelope encoding, the NUL check and the UTF-8 check are all exercised
    /// by the same path Swift and the Windows P/Invoke binding call.
    #[test]
    fn the_keychain_consent_setter_round_trips_through_the_c_abi() {
        let _g = keychain_consent::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        keychain_consent::reset_for_test();

        let payload = CString::new(r#"{"grok-bot":true}"#).expect("payload has no interior NUL");
        let raw = unsafe { tb_set_keychain_consent(payload.as_ptr()) };
        assert!(!raw.is_null(), "setter returned NULL");
        let reply = unsafe { CStr::from_ptr(raw) }
            .to_str()
            .expect("reply is UTF-8")
            .to_string();
        unsafe { tb_free(raw) };
        assert!(reply.contains("\"ok\":true"), "setter failed: {reply}");
        assert!(reply.contains("\"grantedCount\":1"), "{reply}");
        assert!(keychain_consent::allowed("grok-bot"));

        // NULL is a failed envelope, not a crash and not a silent grant.
        let raw = unsafe { tb_set_keychain_consent(std::ptr::null()) };
        let reply = unsafe { CStr::from_ptr(raw) }
            .to_str()
            .expect("reply is UTF-8")
            .to_string();
        unsafe { tb_free(raw) };
        assert!(reply.contains("\"ok\":false"), "{reply}");
        assert!(
            keychain_consent::allowed("grok-bot"),
            "a rejected payload must not disturb the answer already given"
        );

        // Non-UTF-8 bytes are refused the same way.
        let invalid = [0xffu8, 0xfe, 0x00];
        let raw = unsafe { tb_set_keychain_consent(invalid.as_ptr() as *const c_char) };
        let reply = unsafe { CStr::from_ptr(raw) }
            .to_str()
            .expect("reply is UTF-8")
            .to_string();
        unsafe { tb_free(raw) };
        assert!(reply.contains("\"ok\":false"), "{reply}");

        keychain_consent::reset_for_test();
    }

    /// MA-35: the account registry feeds the primary window's exclusions, so a
    /// replace must move the root generation (a window scanned under the old
    /// list then refuses to publish) and drop the removed account's last-good
    /// card. Driven through the real `extern "C"` setter.
    #[test]
    fn claude_config_dir_setter_bumps_the_generation_and_purges_removed_accounts() {
        let _g = claude_config_dirs::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        claude_config_dirs::reset_for_test();
        let set = |json: &str| {
            let payload = CString::new(json).unwrap();
            let raw = unsafe { tb_set_claude_config_dirs(payload.as_ptr()) };
            let reply = unsafe { CStr::from_ptr(raw) }.to_str().unwrap().to_string();
            unsafe { tb_free(raw) };
            assert!(reply.contains("\"ok\":true"), "{reply}");
        };
        set(r#"["/w/kept","/w/gone"]"#);
        agent_usage::seed_claude_last_good_for_test("/w/kept");
        agent_usage::seed_claude_last_good_for_test("/w/gone");
        let before = root_generation();

        set(r#"["/w/kept"]"#);

        assert!(
            root_generation() > before,
            "the config-dir replace did not move the generation"
        );
        assert!(
            !agent_usage::has_claude_last_good_for_test("/w/gone"),
            "the removed account's last-good card survived the replace"
        );
        assert!(
            agent_usage::has_claude_last_good_for_test("/w/kept"),
            "control: an account still listed keeps its last-good card"
        );
        agent_usage::purge_claude_accounts(&["/w/kept".to_string()]);
        claude_config_dirs::reset_for_test();
    }

    /// Clearing the caches loses to a scan that was already running: it
    /// snapshots its roots at the top and publishes after the clear, putting
    /// an old-root result back where the next reader finds it. Both publishers
    /// carry the generation they started under and drop their result when the
    /// registry moved.
    ///
    /// Moves the generation with the real `extern "C"` setter rather than
    /// bumping the counter directly, so the test fails if the setter ever
    /// stops bumping it.
    #[test]
    fn a_scan_that_started_before_a_root_change_does_not_publish_its_result() {
        let _g = extra_scan_paths::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());

        // What an in-flight scan captured before the user touched Settings.
        let generation_at_scan_start = ROOT_GENERATION.load(Ordering::SeqCst);
        let stale = (
            GraphStamp::now(),
            Arc::new(r#"{"data":{"from":"old roots"},"ok":true}"#.to_string()),
        );

        let payload = CString::new("{}").expect("payload has no interior NUL");
        let raw = unsafe { tb_set_extra_scan_paths(payload.as_ptr()) };
        assert!(!raw.is_null(), "setter returned NULL");
        unsafe { tb_free(raw) };

        assert!(
            !publish_graph("2026", generation_at_scan_start, stale),
            "a graph computed under the old roots was cached anyway"
        );
        assert!(
            GRAPH_CACHE
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get("2026")
                .is_none(),
            "the old-root graph landed in the cache after the replace"
        );
        assert!(
            !window_usage::publish(
                (None, 0, 60_000),
                generation_at_scan_start,
                (
                    Instant::now(),
                    1234,
                    Arc::new(r#"{"data":{"from":"old roots"},"ok":true}"#.to_string()),
                ),
            ),
            "a window scanned under the old roots was cached anyway"
        );
        assert!(
            WINDOW_USAGE_CACHE
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty(),
            "the old-root window landed in the cache after the replace"
        );
        assert!(
            !stamp_tick_if_current(generation_at_scan_start),
            "a tick that parsed the old roots stamped the tail as fresh"
        );
        assert!(
            lock_tick().last.is_none(),
            "the tail is stamped, so the next call would skip the reparse that \
             would pick up the new roots"
        );

        // Control: a scan starting after the replace publishes normally —
        // without this the guard could refuse everything and still pass above.
        let current = ROOT_GENERATION.load(Ordering::SeqCst);
        assert!(
            publish_graph(
                "2026",
                current,
                (
                    GraphStamp::now(),
                    Arc::new(r#"{"data":{"from":"new roots"},"ok":true}"#.to_string()),
                ),
            ),
            "a graph computed under the current roots was refused"
        );
        assert!(
            window_usage::publish(
                (None, 0, 60_000),
                current,
                (
                    Instant::now(),
                    5678,
                    Arc::new(r#"{"data":{"from":"new roots"},"ok":true}"#.to_string()),
                ),
            ),
            "a window scanned under the current roots was refused"
        );
        assert!(
            stamp_tick_if_current(current),
            "a tick under the current roots failed to stamp"
        );

        // Leave no state behind for the other tests sharing these statics.
        GRAPH_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        lock_tick().last = None;
    }

    /// The setter promises the next report sees the new roots. Two caches can
    /// answer a report without rescanning, so replacing the registry has to
    /// drop both — otherwise a Settings edit is invisible until they age out
    /// on their own (30s for the graph, 10s for the live tail).
    ///
    /// Drives the real `extern "C"` entry point rather than `set_from_json`,
    /// because the invalidation hangs off the FFI wrapper: calling the inner
    /// function would pass with the fix removed.
    #[test]
    fn setting_extra_scan_paths_drops_the_caches_that_could_answer_from_the_old_roots() {
        let _g = extra_scan_paths::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());

        GRAPH_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                "2026".to_string(),
                (
                    GraphStamp::now(),
                    Arc::new(r#"{"data":{"from":"old roots"},"ok":true}"#.to_string()),
                ),
            );
        lock_tick().last = Some(Instant::now());
        WINDOW_USAGE_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                (None, 0, 60_000),
                (
                    Instant::now(),
                    1234,
                    Arc::new(r#"{"data":{"from":"old roots"},"ok":true}"#.to_string()),
                ),
            );

        let payload = CString::new("{}").expect("payload has no interior NUL");
        let raw = unsafe { tb_set_extra_scan_paths(payload.as_ptr()) };
        assert!(!raw.is_null(), "setter returned NULL");
        let reply = unsafe { CStr::from_ptr(raw) }
            .to_str()
            .expect("reply is UTF-8")
            .to_string();
        unsafe { tb_free(raw) };
        assert!(reply.contains("\"ok\":true"), "setter failed: {reply}");

        assert!(
            GRAPH_CACHE
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty(),
            "graph cache still holds an entry computed under the old root set"
        );
        assert!(
            lock_tick().last.is_none(),
            "live tail is still stamped fresh, so the next tick would skip the reparse"
        );
        assert!(
            WINDOW_USAGE_CACHE
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty(),
            "window-usage cache still holds a scan of the old root set, and it is \
             served without a token probe for ONESHOT_MAX_AGE_SECS"
        );
    }

    #[test]
    fn select_user_home_prefers_non_empty_home() {
        let home = PathBuf::from("env-home");
        let platform_home = PathBuf::from("platform-home");
        assert_eq!(
            select_user_home(Some(home.clone()), Some(platform_home)),
            Some(home)
        );
    }

    #[test]
    fn select_user_home_uses_platform_fallback_for_missing_or_empty_home() {
        let platform_home = PathBuf::from("platform-home");
        assert_eq!(
            select_user_home(None, Some(platform_home.clone())),
            Some(platform_home.clone())
        );
        assert_eq!(
            select_user_home(Some(PathBuf::new()), Some(platform_home.clone())),
            Some(platform_home)
        );
    }

    #[test]
    fn select_user_home_returns_none_without_candidates() {
        assert_eq!(select_user_home(None, None), None);
    }

    #[test]
    fn local_source_context_builders_preserve_home_filters_and_env_roots() {
        let platform_home = PathBuf::from("platform-home");
        let context = LocalSourceContext {
            home_dir: select_user_home(None, Some(platform_home.clone())),
            use_env_roots: true,
        };
        let year = Some("2026".to_string());
        let clients = Some(vec!["claude".to_string(), "codex".to_string()]);

        let report = context.report_options(year.clone(), clients.clone());
        let parse = context.parse_options(year.clone(), clients.clone());
        let expected_home = Some(platform_home.to_string_lossy().into_owned());

        assert_eq!(report.home_dir, expected_home);
        assert_eq!(parse.home_dir, expected_home);
        assert!(report.use_env_roots);
        assert!(parse.use_env_roots);
        assert_eq!(report.year, year);
        assert_eq!(parse.year, year);
        assert_eq!(report.clients, clients);
        assert_eq!(parse.clients, clients);
    }

    /// Read a heap JSON pointer into an owned String and free it — the test-side
    /// equivalent of Swift's `decode`/`tb_free`.
    unsafe fn take(p: *mut c_char) -> String {
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { tb_free(p) };
        s
    }

    fn quota_curve_test_guard() -> std::sync::MutexGuard<'static, ()> {
        QUOTA_CURVE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn reset_quota_curve_bindings() {
        replace_quota_curve_bindings(0, Vec::new());
    }

    fn quota_curve_key(history_scope: &str) -> agent_quota_history::SeriesKey {
        agent_quota_history::SeriesKey::new(
            "codex",
            &agent_account_scope::HistoryScope::for_test(history_scope),
            "weekly.v1",
        )
    }

    /// G7. Two accounts of one client publishing the same window must not
    /// collide in the binding map.
    ///
    /// Keyed on `(provider, window)` alone the second insert replaces the
    /// first, and `tb_quota_curve` then answers with the surviving account's
    /// series under a generation that validates — the caller gets a curve, the
    /// generation check passes, and nothing on either side of the FFI can tell
    /// it belongs to the other account. That is why the account is a lookup
    /// parameter rather than something inferred here.
    #[test]
    fn g7_two_accounts_of_one_client_keep_separate_curve_bindings() {
        let _guard = QUOTA_CURVE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let primary = agent_quota_history::SeriesKey::new(
            "claude",
            &agent_account_scope::HistoryScope::for_test("scope-primary"),
            "session.v1",
        );
        let second = agent_quota_history::SeriesKey::new(
            "claude",
            &agent_account_scope::HistoryScope::for_test("scope-second"),
            "session.v1",
        );
        assert_ne!(primary, second, "the fixture's two series are the same key");

        let dir = "/Users/someone/.claude-work";
        replace_quota_curve_bindings(
            9,
            vec![(None, primary.clone()), (Some(dir.to_string()), second.clone())],
        );

        let state = QUOTA_CURVE_BINDINGS
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            state.series.len(),
            2,
            "the two accounts collapsed onto one binding, so one of them is unreachable"
        );
        assert_eq!(
            state
                .series
                .get(&("claude".to_string(), None, "session.v1".to_string())),
            Some(&primary),
            "the primary's binding was replaced by the second account's"
        );
        assert_eq!(
            state.series.get(&(
                "claude".to_string(),
                Some(dir.to_string()),
                "session.v1".to_string()
            )),
            Some(&second)
        );
        drop(state);

        // G7b. Two directories differing only in trailing whitespace are two
        // accounts, and the binding table is the sixth place that has to agree.
        //
        // Collapsed, the later publication overwrites the earlier one and both
        // ABI lookups answer with the surviving account's curve under a
        // generation that validates — the same undetectable failure the account
        // parameter exists to prevent, reached by normalizing the parameter
        // instead of by omitting it.
        let spaced = "/Users/someone/claude dir ";
        let trimmed = "/Users/someone/claude dir";
        replace_quota_curve_bindings(
            11,
            vec![
                (Some(spaced.to_string()), primary.clone()),
                (Some(trimmed.to_string()), second.clone()),
            ],
        );
        let state = QUOTA_CURVE_BINDINGS
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            state.series.len(),
            2,
            "the trailing space was normalized away, so one account's binding \
             overwrote the other's"
        );
        assert_eq!(
            state.series.get(&(
                "claude".to_string(),
                Some(spaced.to_string()),
                "session.v1".to_string()
            )),
            Some(&primary),
            "the exact path no longer addresses the binding it published"
        );
        drop(state);

        replace_quota_curve_bindings(0, Vec::new());
    }

    fn quota_curve_temp_path(label: &str) -> (PathBuf, PathBuf) {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "tokenbar-quota-curve-{}-{nonce}-{label}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).expect("create quota curve fixture directory");
        (
            directory.clone(),
            directory.join(agent_quota_history::HISTORY_FILE_NAME),
        )
    }

    fn record_quota_curve_sample(
        path: &std::path::Path,
        key: agent_quota_history::SeriesKey,
        reset_at: i64,
        used_percent: f64,
        now: i64,
        duration_seconds: i64,
    ) {
        agent_quota_history::record_observation_at_path(
            key,
            Some(reset_at),
            used_percent,
            now,
            Some(agent_quota_duration::DurationEvidence::provider(
                reset_at,
                duration_seconds,
            )),
            None,
            path,
        )
        .expect("record quota curve fixture sample");
    }

    fn quota_curve_value_at_path(
        path: &std::path::Path,
        client_id: &str,
        window_key: &str,
        generation: u64,
        now: i64,
    ) -> Result<serde_json::Value, String> {
        quota_curve_result_with_reader(
            client_id,
            None,
            window_key,
            generation,
            || {},
            || {},
            |key| agent_quota_history::read_series_at_path(key, path, now),
        )
    }

    fn set_test_quota_curve_history_path(path: Option<PathBuf>) {
        *TEST_QUOTA_CURVE_HISTORY_PATH
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = path;
    }

    /// The smoke gate probes an unbound series to prove the binding lookup is
    /// reachable across the ABI, and that only works if it passes the generation
    /// its own publication just bound under. This pins why: once a publication
    /// has happened, any other generation is rejected before the lookup runs, so
    /// a smoke check using a fixed 0 would exercise the expiry branch instead and
    /// stay green with a broken lookup.
    #[test]
    fn quota_curve_unbound_lookup_needs_the_published_generation() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        let (directory, path) = quota_curve_temp_path("unbound-generation");
        let now = 9_400_000;
        record_quota_curve_sample(&path, quota_curve_key("account-a"), now + 96, 10.0, now, 96);
        replace_quota_curve_bindings(4, vec![quota_curve_key("account-a")].into_iter().map(|k| (None, k)));

        assert_eq!(
            quota_curve_value_at_path(&path, "__smoke__", "__smoke__", 4, now).unwrap_err(),
            "quota curve binding is unavailable"
        );
        assert_eq!(
            quota_curve_value_at_path(&path, "__smoke__", "__smoke__", 0, now).unwrap_err(),
            "quota curve generation is expired"
        );
        // The bound tuple still resolves at that generation, so "unavailable"
        // above is about this series rather than a table that serves nothing.
        assert!(quota_curve_value_at_path(&path, "codex", "weekly.v1", 4, now).is_ok());
        fs::remove_dir_all(directory).expect("remove unbound-generation fixture");
    }

    /// `QuotaCurve.maxPoints` mirrors `MAX_SAMPLES`. Also records why only the
    /// exact-repeat half of `validate_series`' uniqueness rule is mirrored:
    /// the key is `(normalize_reset(...), phase_bucket(...))`, and `phase_bucket`
    /// is f64 arithmetic whose Swift re-implementation could disagree at a
    /// boundary and reject a valid curve. The bucket count is what caps a cycle,
    /// so the cap is not an independent rule either.
    #[test]
    fn quota_curve_sample_ceiling_matches_swift() {
        assert_eq!(
            agent_quota_history::MAX_SAMPLES,
            65_536,
            "update QuotaCurve.maxPoints in Sources/TokenBarCore/QuotaCurve.swift"
        );
        assert_eq!(
            agent_quota_history::MAX_SAMPLES_PER_CYCLE,
            agent_quota_history::PHASE_BUCKET_COUNT,
            "a cycle's cap is the bucket count; unique sample keys already enforce it"
        );
    }

    /// `QuotaCurve.validDurationSeconds` in Swift mirrors `valid_duration`'s
    /// bound so a drifted payload fails closed at the decoder. A mirrored
    /// constant is a drift hazard, so this pins the value it was mirrored from:
    /// if the cap moves, update `Sources/TokenBarCore/QuotaCurve.swift` in the
    /// same change.
    #[test]
    fn quota_curve_duration_bound_matches_swift() {
        assert_eq!(
            agent_quota_duration::MAX_DURATION_SECONDS,
            400 * 86_400,
            "update QuotaCurve.validDurationSeconds in Sources/TokenBarCore/QuotaCurve.swift"
        );
        assert!(agent_quota_duration::valid_duration(1));
        assert!(agent_quota_duration::valid_duration(400 * 86_400));
        assert!(!agent_quota_duration::valid_duration(0));
        assert!(!agent_quota_duration::valid_duration(400 * 86_400 + 1));
    }

    #[test]
    fn quota_curve_payload_keeps_raw_points_and_wire_whitelist() {
        let _test_guard = quota_curve_test_guard();
        let series = agent_quota_history::SeriesState {
            provider_id: "codex".to_string(),
            account_scope: "opaque-account".to_string(),
            window_key: "weekly.v1".to_string(),
            active_reset_at: Some(1_000_500),
            last_activity_at: 1_000_450,
            rollover: None,
            samples: vec![
                agent_quota_history::QuotaSample {
                    reset_at: 1_000_000,
                    duration_seconds: 96,
                    duration_source: agent_quota_duration::DurationSource::Provider,
                    used_percent: 12.5,
                    // Elapsed 3 into a 96s window, deliberately: elapsed 1 sat on
                    // a point that a 169-grid regrid maps back to itself, so the
                    // exact-equality assertions below could not see one.
                    sampled_at: 999_907,
                    origin: agent_quota_history::SampleOrigin::LiveV3,
                    plan: None,
                },
                agent_quota_history::QuotaSample {
                    reset_at: 1_000_000,
                    duration_seconds: 120,
                    duration_source: agent_quota_duration::DurationSource::Contract,
                    used_percent: 55.0,
                    sampled_at: 999_945,
                    origin: agent_quota_history::SampleOrigin::ImportedV2,
                    plan: None,
                },
                agent_quota_history::QuotaSample {
                    reset_at: 1_000_500,
                    duration_seconds: 96,
                    duration_source: agent_quota_duration::DurationSource::Observed,
                    used_percent: 3.0,
                    sampled_at: 1_000_405,
                    origin: agent_quota_history::SampleOrigin::LiveV3,
                    plan: None,
                },
            ],
        };

        let value = quota_curve_payload(series, 7).expect("serialize curve payload");
        let object = value.as_object().expect("curve payload object");
        // The running group is marked on the POINT. `active_reset_at` here is
        // 1_000_500 and the third sample's stored `reset_at` is exactly that, so
        // this case alone would also pass under the equality the consumer used
        // to do; the off-quantum case below is the one that separates them.
        assert_eq!(
            value["points"]
                .as_array()
                .expect("points array")
                .iter()
                .map(|point| point["isActiveGroup"].as_bool().expect("isActiveGroup"))
                .collect::<Vec<_>>(),
            vec![false, false, true]
        );
        assert_eq!(
            object
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
            ["activeResetAt", "coverage", "generation", "points"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
        // Serialization is camelCase, so a leaked field would read `accountScope`;
        // checking only the snake_case spelling would never see it. Check both.
        let serialized = value.to_string();
        assert!(!serialized.contains("account_scope"), "{serialized}");
        assert!(!serialized.contains("accountScope"), "{serialized}");
        // Exact-whitelist `coverage` too: without it, a leak nested one level
        // down satisfies every other assertion here.
        assert_eq!(
            value["coverage"]
                .as_object()
                .expect("coverage object")
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
            ["newestSampledAt", "oldestSampledAt", "sampleCount"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
        assert!(value.get("cycles").is_none());
        assert_eq!(value["generation"], 7);
        assert_eq!(value["activeResetAt"], 1_000_500);
        assert_eq!(value["coverage"]["oldestSampledAt"], 999_907);
        assert_eq!(value["coverage"]["newestSampledAt"], 1_000_405);
        assert_eq!(value["coverage"]["sampleCount"], 3);
        assert_eq!(value["points"][0]["sampledAt"], 999_907);
        assert_eq!(value["points"][0]["durationSeconds"], 96);
        assert_eq!(value["points"][0]["durationSource"], "provider");
        assert_eq!(value["points"][1]["sampledAt"], 999_945);
        assert_eq!(value["points"][1]["durationSeconds"], 120);
        assert_eq!(value["points"][1]["durationSource"], "contract");
        assert_eq!(value["points"][2]["sampledAt"], 1_000_405);
        assert_eq!(value["points"][2]["usedPercent"], 3.0);
        for point in value["points"].as_array().expect("points array") {
            assert_eq!(
                point
                    .as_object()
                    .expect("point object")
                    .keys()
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>(),
                [
                    "durationSeconds",
                    "durationSource",
                    "isActiveGroup",
                    "origin",
                    "resetAt",
                    "sampledAt",
                    "usedPercent"
                ]
                .into_iter()
                .map(str::to_string)
                .collect()
            );
        }
    }

    /// The case the consumer could not decide for itself.
    ///
    /// `active_reset_at` is the RAW provider value; every stored sample carries
    /// `normalize_sample_reset(...)`. When the provider's reset is not already
    /// on the quantum the two are DIFFERENT numbers for the same cycle, so an
    /// equality between them — which is what the Swift fold did — leaves the
    /// running cycle in the history: drawn under "past windows", standing
    /// beside completed spans, and counting toward the equivalence threshold
    /// while still filling.
    #[test]
    fn an_off_quantum_active_reset_still_marks_its_own_points() {
        let _test_guard = quota_curve_test_guard();
        // 604_800s window: quantum is clamp(6048, 60, 300) = 300. A reset 137s
        // past a multiple of 300 normalizes DOWN to that multiple, so the
        // stored `reset_at` and `active_reset_at` differ by 137.
        let raw_reset = 1_767_600_000 + 137;
        let normalized = 1_767_600_000;
        let series = agent_quota_history::SeriesState {
            provider_id: "codex".to_string(),
            account_scope: "opaque-account".to_string(),
            window_key: "weekly.v1".to_string(),
            active_reset_at: Some(raw_reset),
            last_activity_at: raw_reset - 1_000,
            rollover: None,
            samples: vec![agent_quota_history::QuotaSample {
                reset_at: normalized,
                duration_seconds: 604_800,
                duration_source: agent_quota_duration::DurationSource::Provider,
                used_percent: 40.0,
                sampled_at: normalized - 1_000,
                origin: agent_quota_history::SampleOrigin::LiveV3,
                plan: None,
            }],
        };

        // The premise, asserted rather than assumed: if these were equal the
        // case would prove nothing, and a later change to the quantum could
        // make them equal without failing anything else here.
        assert_ne!(
            series.samples[0].reset_at,
            series.active_reset_at.unwrap(),
            "the fixture must actually be off-quantum"
        );
        let value = quota_curve_payload(series, 7).expect("serialize curve payload");
        assert_eq!(value["points"][0]["isActiveGroup"], true);
    }

    #[test]
    fn quota_curve_binding_selects_each_account_without_store_scanning() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        let (directory, path) = quota_curve_temp_path("binding-authority");
        let now = 9_000_000;
        let reset_at = now + 96;
        record_quota_curve_sample(&path, quota_curve_key("account-a"), reset_at, 10.0, now, 96);
        record_quota_curve_sample(&path, quota_curve_key("account-b"), reset_at, 80.0, now, 96);

        replace_quota_curve_bindings(1, vec![quota_curve_key("account-a")].into_iter().map(|k| (None, k)));
        let account_a = quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now)
            .expect("account A curve");
        assert_eq!(account_a["points"][0]["usedPercent"], 10.0);

        replace_quota_curve_bindings(2, vec![quota_curve_key("account-b")].into_iter().map(|k| (None, k)));
        let account_b = quota_curve_value_at_path(&path, "codex", "weekly.v1", 2, now)
            .expect("account B curve");
        assert_eq!(account_b["points"][0]["usedPercent"], 80.0);
        assert_eq!(
            quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now).unwrap_err(),
            "quota curve generation is expired"
        );
        fs::remove_dir_all(directory).expect("remove binding fixture");
    }

    #[test]
    fn quota_curve_binding_lifecycle_and_serialization_failure_fail_closed() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        let (directory, path) = quota_curve_temp_path("binding-lifecycle");
        let now = 9_100_000;
        let reset_at = now + 96;
        let account_a = quota_curve_key("account-a");
        let account_b = quota_curve_key("account-b");
        record_quota_curve_sample(&path, account_a.clone(), reset_at, 10.0, now, 96);
        record_quota_curve_sample(&path, account_b, reset_at, 20.0, now, 96);
        replace_quota_curve_bindings(1, vec![account_a.clone()].into_iter().map(|k| (None, k)));
        let before = quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now)
            .expect("previous tuple remains available");

        let serialization =
            serialize_agent_usage_with_bindings(2, vec![(None, quota_curve_key("account-b"))], || {
                Err("injected serialization failure".to_string())
            });
        assert_eq!(
            serialization,
            Err("injected serialization failure".to_string())
        );
        assert_eq!(
            quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now)
                .expect("failed publication preserves previous tuple"),
            before
        );
        assert_eq!(
            quota_curve_value_at_path(&path, "codex", "weekly.v1", 2, now).unwrap_err(),
            "quota curve generation is expired"
        );

        // Whether a given snapshot becomes a candidate is decided by
        // `AgentUsagePayload::quota_curve_series` and is asserted there against
        // real snapshots; handing an empty vector here would prove nothing about
        // that filter. What this asserts is only the consequence: a generation
        // that bound nothing serves nothing, and it also invalidates its
        // predecessor.
        replace_quota_curve_bindings(2, Vec::new());
        assert_eq!(
            quota_curve_value_at_path(&path, "codex", "weekly.v1", 2, now).unwrap_err(),
            "quota curve binding is unavailable"
        );
        assert_eq!(
            quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now).unwrap_err(),
            "quota curve generation is expired"
        );

        // Process restart clears the non-persistent table even though history remains.
        reset_quota_curve_bindings();
        assert_eq!(
            quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now).unwrap_err(),
            "quota curve binding is unavailable"
        );
        fs::remove_dir_all(directory).expect("remove lifecycle fixture");
    }

    #[test]
    fn quota_curve_reader_drops_binding_lock_before_history_io() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        let (directory, path) = quota_curve_temp_path("lock-order");
        let now = 9_200_000;
        let reset_at = now + 96;
        let key = quota_curve_key("account-a");
        record_quota_curve_sample(&path, key.clone(), reset_at, 10.0, now, 96);
        replace_quota_curve_bindings(1, vec![key].into_iter().map(|k| (None, k)));
        let (paused_tx, paused_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (committed_tx, committed_rx) = mpsc::channel();
        let reader_path = path.clone();
        let reader = std::thread::spawn(move || {
            quota_curve_result_with_reader(
                "codex",
                None,
                "weekly.v1",
                1,
                || {
                    paused_tx.send(()).expect("pause reader");
                    release_rx.recv().expect("release reader");
                },
                || {},
                |key| agent_quota_history::read_series_at_path(key, &reader_path, now),
            )
        });
        paused_rx.recv().expect("reader reached history boundary");
        let writer = std::thread::spawn(move || {
            replace_quota_curve_bindings(2, vec![quota_curve_key("account-b")].into_iter().map(|k| (None, k)));
            committed_tx.send(()).expect("commit binding tuple");
        });
        committed_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("binding writer must not wait for history I/O");
        release_tx.send(()).expect("release history reader");
        writer.join().expect("binding writer join");
        // The tuple this read resolved against was replaced while it was in the
        // file system, so the samples it holds belong to an identity the caller's
        // generation no longer names. Serving them would be the fail-closed
        // generation contract broken by exactly the lock release above.
        assert_eq!(
            reader.join().expect("history reader join").unwrap_err(),
            "quota curve generation is expired"
        );
        fs::remove_dir_all(directory).expect("remove lock-order fixture");
    }

    /// The mirror of `quota_curve_reader_drops_binding_lock_before_history_io`.
    /// That one proves the guard is released for the file system; this one
    /// proves it is held for serialization, so a publication cannot land between
    /// the revalidation and the value it authorises. Both are needed: releasing
    /// everywhere costs the check its meaning, holding everywhere blocks
    /// publication on disk I/O.
    #[test]
    fn quota_curve_holds_the_binding_through_serialization() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        let (directory, path) = quota_curve_temp_path("serialize-guard");
        let now = 9_500_000;
        let key = quota_curve_key("account-a");
        record_quota_curve_sample(&path, key.clone(), now + 96, 10.0, now, 96);
        replace_quota_curve_bindings(1, vec![key].into_iter().map(|k| (None, k)));

        let (inside_tx, inside_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (committed_tx, committed_rx) = mpsc::channel();
        let reader_path = path.clone();
        let reader = std::thread::spawn(move || {
            quota_curve_result_with_reader(
                "codex",
                None,
                "weekly.v1",
                1,
                || {},
                || {
                    inside_tx.send(()).expect("reached the guarded window");
                    release_rx.recv().expect("hold the guarded window");
                },
                |key| agent_quota_history::read_series_at_path(key, &reader_path, now),
            )
        });
        inside_rx.recv().expect("reader entered the guarded window");

        let writer = std::thread::spawn(move || {
            replace_quota_curve_bindings(2, vec![quota_curve_key("account-b")].into_iter().map(|k| (None, k)));
            committed_tx.send(()).expect("commit binding tuple");
        });
        // The publication must NOT complete while the reader holds the guard.
        // A wait long enough to be meaningful, short enough not to stall the
        // suite; the definitive half is the successful receive after release.
        assert!(
            committed_rx
                .recv_timeout(Duration::from_millis(300))
                .is_err(),
            "a publication must wait for the guarded window to close"
        );
        release_tx.send(()).expect("release the guarded window");
        committed_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("publication proceeds once the guard drops");
        writer.join().expect("binding writer join");

        // And the value it authorised is still account A's, not a half-built
        // payload from a tuple that moved underneath it.
        let value = reader
            .join()
            .expect("history reader join")
            .expect("guarded read result");
        assert_eq!(value["points"][0]["usedPercent"], 10.0);
        fs::remove_dir_all(directory).expect("remove serialize-guard fixture");
    }

    /// A publication that keeps the generation but moves the account is the case
    /// a generation-only recheck cannot see, so the revalidation compares the
    /// resolved key itself.
    #[test]
    fn quota_curve_rejects_an_account_switch_during_history_io() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        let (directory, path) = quota_curve_temp_path("switch-during-io");
        let now = 9_300_000;
        let reset_at = now + 96;
        record_quota_curve_sample(&path, quota_curve_key("account-a"), reset_at, 10.0, now, 96);
        record_quota_curve_sample(&path, quota_curve_key("account-b"), reset_at, 80.0, now, 96);
        replace_quota_curve_bindings(1, vec![quota_curve_key("account-a")].into_iter().map(|k| (None, k)));

        let (paused_tx, paused_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let reader_path = path.clone();
        let reader = std::thread::spawn(move || {
            quota_curve_result_with_reader(
                "codex",
                None,
                "weekly.v1",
                1,
                || {
                    paused_tx.send(()).expect("pause reader");
                    release_rx.recv().expect("release reader");
                },
                || {},
                |key| agent_quota_history::read_series_at_path(key, &reader_path, now),
            )
        });
        paused_rx.recv().expect("reader reached history boundary");
        replace_quota_curve_bindings(1, vec![quota_curve_key("account-b")].into_iter().map(|k| (None, k)));
        release_tx.send(()).expect("release history reader");

        assert_eq!(
            reader.join().expect("history reader join").unwrap_err(),
            "quota curve generation is expired"
        );
        // The same call with a settled binding still serves that account, so the
        // revalidation rejects a moved identity rather than every read.
        assert_eq!(
            quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now)
                .expect("settled binding serves its account")["points"][0]["usedPercent"],
            80.0
        );
        fs::remove_dir_all(directory).expect("remove account-switch fixture");
    }

    #[test]
    fn quota_curve_binding_tuple_is_atomically_visible() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        replace_quota_curve_bindings(1, vec![quota_curve_key("account-a")].into_iter().map(|k| (None, k)));
        let (start_tx, start_rx) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            start_rx.recv().expect("start tuple replacement");
            replace_quota_curve_bindings(2, vec![quota_curve_key("account-b")].into_iter().map(|k| (None, k)));
        });
        // Without requiring generation 2 to actually be observed, every read can
        // land on generation 1 and the loop proves nothing about the interval
        // where a split update would be visible.
        let mut saw_new = false;
        for index in 0..10_000 {
            let state = QUOTA_CURVE_BINDINGS
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.generation == 2 {
                saw_new = true;
            }
            match state.generation {
                1 => assert_eq!(
                    state
                        .series
                        .get(&("codex".to_string(), None, "weekly.v1".to_string()))
                        .map(|key| key.account_scope.as_str()),
                    Some("account-a")
                ),
                2 => assert_eq!(
                    state
                        .series
                        .get(&("codex".to_string(), None, "weekly.v1".to_string()))
                        .map(|key| key.account_scope.as_str()),
                    Some("account-b")
                ),
                generation => panic!("partial or invalid tuple generation {generation}"),
            }
            if index == 10 {
                start_tx.send(()).expect("trigger tuple replacement");
            }
        }
        start_tx.send(()).ok();
        writer.join().expect("tuple writer join");
        // Drain past the handover so the assertion below cannot pass on timing.
        for _ in 0..1_000 {
            let state = QUOTA_CURVE_BINDINGS
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.generation == 2 {
                saw_new = true;
                assert_eq!(
                    state
                        .series
                        .get(&("codex".to_string(), None, "weekly.v1".to_string()))
                        .map(|key| key.account_scope.as_str()),
                    Some("account-b")
                );
            }
        }
        assert!(saw_new, "reader never observed the replacement tuple");
    }

    #[test]
    fn quota_curve_read_path_never_reaches_atomic_save() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        let (directory, path) = quota_curve_temp_path("read-only");
        let now = 9_300_000;
        let reset_at = now + 96;
        let key = quota_curve_key("account-a");
        record_quota_curve_sample(&path, key.clone(), reset_at, 10.0, now, 96);
        let before_bytes = fs::read(&path).expect("read fixture bytes");
        agent_quota_history::reset_save_call_count();
        replace_quota_curve_bindings(1, vec![key].into_iter().map(|k| (None, k)));
        quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now).expect("read quota curve");
        assert_eq!(agent_quota_history::save_call_count(), 0);
        assert_eq!(
            fs::read(&path).expect("read bytes after curve"),
            before_bytes
        );
        fs::remove_dir_all(directory).expect("remove read-only fixture");
    }

    #[test]
    fn quota_curve_distinguishes_absent_storage_and_corrupt_history() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        let (directory, path) = quota_curve_temp_path("errors");
        let now = 9_400_000;
        let key = quota_curve_key("account-a");
        replace_quota_curve_bindings(1, vec![key].into_iter().map(|k| (None, k)));
        assert_eq!(
            quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now)
                .expect("missing history is a successful empty result"),
            serde_json::Value::Null
        );

        let storage_marker = directory.join("not-a-directory");
        fs::write(&storage_marker, b"marker").expect("create storage marker");
        let storage_path = storage_marker.join(agent_quota_history::HISTORY_FILE_NAME);
        assert_eq!(
            quota_curve_value_at_path(&storage_path, "codex", "weekly.v1", 1, now).unwrap_err(),
            "quota pace storage is unavailable"
        );

        fs::write(&path, b"{not-json").expect("write corrupt history");
        assert_eq!(
            quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now).unwrap_err(),
            "quota pace history is corrupt and was quarantined"
        );
        assert!(directory
            .read_dir()
            .expect("read quarantine directory")
            .flatten()
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("quota-pace-history-v3.corrupt-")));
        fs::remove_dir_all(directory).expect("remove error fixture");
    }

    #[test]
    fn quota_curve_c_abi_handles_success_expiry_null_and_invalid_utf8() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        let (directory, path) = quota_curve_temp_path("c-abi");
        let now = 9_500_000;
        let reset_at = now + 96;
        record_quota_curve_sample(&path, quota_curve_key("account-a"), reset_at, 10.0, now, 96);
        replace_quota_curve_bindings(1, vec![quota_curve_key("account-a")].into_iter().map(|k| (None, k)));
        let (empty_directory, empty_path) = quota_curve_temp_path("c-abi-empty");
        set_test_quota_curve_history_path(Some(empty_path));
        let client = CString::new("codex").expect("client id");
        let window = CString::new("weekly.v1").expect("window key");
        let no_history = unsafe { take(tb_quota_curve(client.as_ptr(), std::ptr::null(), window.as_ptr(), 1)) };
        let no_history_json: serde_json::Value =
            serde_json::from_str(&no_history).expect("decode C ABI no-history result");
        assert_eq!(no_history_json["ok"], true);
        assert!(no_history_json["data"].is_null());

        set_test_quota_curve_history_path(Some(path.clone()));
        let success = unsafe { take(tb_quota_curve(client.as_ptr(), std::ptr::null(), window.as_ptr(), 1)) };
        let success_json: serde_json::Value =
            serde_json::from_str(&success).expect("decode C ABI success");
        assert_eq!(success_json["ok"], true);
        assert_eq!(success_json["data"]["points"][0]["usedPercent"], 10.0);

        let expired = unsafe { take(tb_quota_curve(client.as_ptr(), std::ptr::null(), window.as_ptr(), 0)) };
        assert!(expired.contains("quota curve generation is expired"));
        let null_client = unsafe { take(tb_quota_curve(std::ptr::null(), std::ptr::null(), window.as_ptr(), 1)) };
        assert!(null_client.contains("client_id is required"));
        let invalid_client = [0xff_u8, 0];
        let invalid_utf8 = unsafe {
            take(tb_quota_curve(
                invalid_client.as_ptr().cast(),
                std::ptr::null(),
                window.as_ptr(),
                1,
            ))
        };
        assert!(invalid_utf8.contains("client_id is not valid UTF-8"));
        set_test_quota_curve_history_path(None);
        fs::remove_dir_all(empty_directory).expect("remove C ABI empty fixture");
        fs::remove_dir_all(directory).expect("remove C ABI fixture");
    }

    /// Ignored by default: ~875s, which is the whole crate's test time times
    /// two hundred. The cost is inherent to what it proves — the fixture must
    /// go through the production writer, and every one of its 6,192 samples
    /// pays a full load, validate, merge, retention and atomic-save cycle
    /// against a file that keeps growing, so the run is quadratic in file I/O.
    /// Building it any other way would bypass the retention policy this test
    /// exists to exercise, and shrinking it would let a snapshot cap between
    /// the fixture size and the true maximum pass unnoticed.
    ///
    /// Run it explicitly when touching the snapshot or retention paths:
    ///   cargo test -p tb_core_ffi -- --ignored complete_production_retention
    #[test]
    #[ignore = "~875s; run explicitly when touching snapshot or retention paths"]
    fn quota_curve_returns_the_complete_production_retention_sequence() {
        let _test_guard = quota_curve_test_guard();
        reset_quota_curve_bindings();
        let (directory, path) = quota_curve_temp_path("retention-sequence");
        let duration_seconds = 96_i64;
        let base_reset_at = 30_000_000_i64;
        let now = base_reset_at + 128 * 120;
        let key = quota_curve_key("account-retained");

        for group in 0..=128_i64 {
            let reset_at = base_reset_at + (group - 128) * 120;
            for bucket in 0..48_i64 {
                let sampled_at = reset_at - duration_seconds + 2 * bucket + 1;
                record_quota_curve_sample(
                    &path,
                    key.clone(),
                    reset_at,
                    (bucket + 1) as f64,
                    sampled_at,
                    duration_seconds,
                );
            }
        }

        let store: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("read retained store"))
                .expect("decode retained store");
        let store_sample_count: usize = store["series"]
            .as_array()
            .expect("series array")
            .iter()
            .map(|series| series["samples"].as_array().expect("samples array").len())
            .sum();
        assert_eq!(store_sample_count, 6_192);

        replace_quota_curve_bindings(1, vec![key].into_iter().map(|k| (None, k)));
        let payload = quota_curve_value_at_path(&path, "codex", "weekly.v1", 1, now)
            .expect("read complete retained sequence");
        assert_eq!(
            payload["points"].as_array().unwrap().len(),
            store_sample_count
        );
        assert_eq!(payload["coverage"]["sampleCount"], store_sample_count);
        assert_eq!(
            payload["points"][0]["sampledAt"],
            base_reset_at - 128 * 120 - 95
        );
        assert_eq!(
            payload["points"][1]["sampledAt"],
            base_reset_at - 128 * 120 - 93
        );
        assert_eq!(
            payload["points"].as_array().unwrap().last().unwrap()["usedPercent"],
            48.0
        );
        fs::remove_dir_all(directory).expect("remove retention fixture");
    }

    // SHARED-GRAPH. `shared_compute` is exercised directly with its own map,
    // so these cases neither touch the process-wide `GRAPH_FLIGHTS` nor need a
    // real graph. Ordering is by handshake, not by sleeping: a leader's compute
    // reports that it has started and then blocks until released, so the
    // other callers provably arrive while it runs.
    //
    // Every case must FAIL rather than hang when the property breaks: a caller
    // that should compute on its own but joins instead would wait for a release
    // that only comes after it returns. So such callers run on their own thread
    // with a bounded wait, and `Release` frees the leader on every exit path,
    // an unwinding assertion included.
    struct Gate {
        started: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    struct Release(std::sync::mpsc::Sender<()>);
    impl Drop for Release {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    fn gate() -> (Gate, std::sync::mpsc::Receiver<()>, Release) {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        (
            Gate {
                started: started_tx,
                release: Mutex::new(release_rx),
            },
            started_rx,
            Release(release_tx),
        )
    }

    fn gated<'a>(
        calls: &'a std::sync::atomic::AtomicUsize,
        gate: Option<&'a Gate>,
        value: i64,
    ) -> impl FnOnce() -> Result<Arc<String>, String> + Send + 'a {
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = gate {
                gate.started.send(()).unwrap();
                gate.release.lock().unwrap().recv().unwrap();
            }
            Ok(Arc::new(format!(r#"{{"data":{{"v":{value}}},"ok":true}}"#)))
        }
    }

    /// Waits until `n` callers are parked on `key`'s flight: the map holds one
    /// reference, the leader one, and each waiter one. False on timeout.
    fn waiters_parked(flights: &Mutex<HashMap<String, Arc<Flight>>>, key: &str, n: usize) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if flights
                .lock()
                .unwrap()
                .get(key)
                .map_or(0, Arc::strong_count)
                >= 2 + n
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        false
    }

    /// Runs a second caller while the gated leader holds `key`, and returns what
    /// it got and whether it answered before the leader was released. A caller
    /// that joined cannot answer before the release.
    fn second_caller_while_leading(
        key_leader: &str,
        key: &str,
        join: bool,
        generation: u64,
        (leader_in_background, background): (bool, bool),
    ) -> (usize, Result<Arc<String>, String>, bool) {
        let flights = Mutex::new(HashMap::new());
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let (g, started, release) = gate();
        let (result, independent) = std::thread::scope(|scope| {
            let leader = scope.spawn(|| {
                shared_compute(
                    &flights,
                    key_leader,
                    true,
                    leader_in_background,
                    1,
                    gated(&calls, Some(&g), 1),
                )
            });
            started.recv().unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let (flights, calls) = (&flights, &calls);
            scope.spawn(move || {
                tx.send(shared_compute(
                    flights,
                    key,
                    join,
                    background,
                    generation,
                    gated(calls, None, 2),
                ))
                .unwrap();
            });
            let early = rx.recv_timeout(Duration::from_secs(2));
            drop(release);
            leader.join().unwrap().unwrap();
            match early {
                Ok(result) => (result, true),
                Err(_) => (rx.recv().unwrap(), false),
            }
        });
        (calls.load(Ordering::SeqCst), result, independent)
    }

    #[test]
    fn shared_compute_runs_once_for_concurrent_joiners() {
        let flights = Mutex::new(HashMap::new());
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let (g, started, release) = gate();
        let (parked, results) = std::thread::scope(|scope| {
            let leader =
                scope.spawn(|| shared_compute(&flights, "", true, false, 1, gated(&calls, Some(&g), 7)));
            started.recv().unwrap();
            let joiners: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| shared_compute(&flights, "", true, false, 1, gated(&calls, None, 99)))
                })
                .collect();
            let parked = waiters_parked(&flights, "", 4);
            drop(release);
            let results: Vec<_> = std::iter::once(leader)
                .chain(joiners)
                .map(|h| h.join().unwrap())
                .collect();
            (parked, results)
        });
        assert!(parked, "the four callers waited on the running compute");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "one compute for five callers"
        );
        let expected = Arc::new(r#"{"data":{"v":7},"ok":true}"#.to_string());
        assert!(results.iter().all(|r| r == &Ok(Arc::clone(&expected))));
        // All joiners receive the exact same Arc<String> allocation from the leader.
        let leader_arc = results[0].as_ref().unwrap();
        assert!(results
            .iter()
            .skip(1)
            .all(|r| Arc::ptr_eq(leader_arc, r.as_ref().unwrap())));
        assert!(
            flights.lock().unwrap().is_empty(),
            "the finished flight is removed"
        );
    }

    #[test]
    fn shared_compute_refresh_runs_its_own_compute() {
        let (calls, result, independent) = second_caller_while_leading("", "", false, 1, (false, false));
        assert!(independent, "a refresh never waits on a running compute");
        assert_eq!(calls, 2);
        assert_eq!(
            result,
            Ok(Arc::new(r#"{"data":{"v":2},"ok":true}"#.to_string()))
        );
    }

    #[test]
    fn shared_compute_user_initiated_call_does_not_wait_for_a_background_compute() {
        let two = Ok(Arc::new(r#"{"data":{"v":2},"ok":true}"#.to_string()));
        let (calls, result, independent) =
            second_caller_while_leading("", "", true, 1, (true, false));
        assert!(independent, "the popover waited for the background compute");
        assert_eq!((calls, result), (2, two));

        // Controls: a background call joins whatever is running.
        for leader_in_background in [true, false] {
            let (calls, _, independent) =
                second_caller_while_leading("", "", true, 1, (leader_in_background, true));
            assert_eq!((calls, independent), (1, false), "{leader_in_background}");
        }
    }

    /// The compute that started first can finish last. It must not replace the
    /// newer graph in either cache.
    #[test]
    fn an_overtaken_compute_does_not_replace_a_newer_graph() {
        // Publishing is refused when another test moves the root registry.
        let _scan_guard = SCAN_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _g = extra_scan_paths::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let year = "overtaken";
        let first = Instant::now();
        let at = |started: u64, good_at: u64| GraphStamp {
            started: first + Duration::from_millis(started),
            good_at: first + Duration::from_millis(good_at),
        };
        // The older one took longer, and was found unchanged after the newer
        // one had started.
        let (newer, older) = (at(1, 2), at(0, 3));
        let generation = ROOT_GENERATION.load(Ordering::SeqCst);
        let payload = |text: &str| Arc::new(text.to_string());
        assert!(publish_graph(year, generation, (newer, payload("new"))));
        assert!(!publish_graph(year, generation, (older, payload("old"))));
        let kept = GRAPH_CACHE.lock().unwrap().remove(year);
        assert_eq!(kept.unwrap().1.as_str(), "new");

        let context = LocalSourceContext {
            home_dir: Some(PathBuf::from("/nonexistent")),
            use_env_roots: false,
        };
        let key: RawGraphKey = (context.home_dir.clone(), false, year.to_string());
        let raw = |stamp, token| RawGraph {
            stamp,
            token,
            generation,
            graph: Arc::new(usage_graph::compute(&context, "").expect("an empty graph").0),
        };
        assert!(publish_raw_graph(key.clone(), raw(newer, 2)));
        assert!(!publish_raw_graph(key.clone(), raw(older, 1)));
        let kept = RAW_GRAPHS.lock().unwrap().remove(&key);
        assert_eq!(kept.map(|entry| entry.token), Some(2));
        // The other order: a refresh that started later replaces it.
        assert!(publish_raw_graph(key.clone(), raw(older, 1)));
        assert!(publish_raw_graph(key.clone(), raw(newer, 2)));
        RAW_GRAPHS.lock().unwrap().remove(&key);
    }

    /// syrtis #636: the low total of a scan that could not read a file was kept
    /// for as long as the file itself did not change.
    #[cfg(unix)]
    #[test]
    fn a_graph_of_an_unreadable_source_is_not_kept_past_its_age() {
        use std::os::unix::fs::PermissionsExt;
        // Its second scan needs the cache entry of the first, and other tests
        // point the process at another cache folder. In the order of
        // `usage_tail`'s `IsolatedTailEnv`.
        let _scan_guard = SCAN_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _cursor_guard = cursor_sync::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _extra_guard = extra_scan_paths::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = tempfile::TempDir::new().unwrap();
        let project = home.path().join(".claude/projects/p");
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join("s.jsonl");
        let turn = |n: u32| {
            format!(
                r#"{{"type":"assistant","timestamp":"2026-10-01T10:00:0{n}.000Z","requestId":"r{n}","message":{{"id":"m{n}","model":"claude-sonnet-4-5","usage":{{"input_tokens":10,"output_tokens":1}}}}}}"#
            ) + "\n"
        };
        let context = LocalSourceContext {
            home_dir: Some(home.path().to_path_buf()),
            use_env_roots: false,
        };
        let graph = |reuse| raw_graph(&context, "", reuse).unwrap();
        std::fs::write(&path, turn(1)).unwrap();
        let first = graph(RawGraphReuse::Never);
        let one = first.graph.summary.total_tokens;
        assert!(one > 0 && first.token != NO_TOKEN);

        std::fs::write(&path, turn(1) + &turn(2)).unwrap();
        let mode = |mode| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode));
        mode(0o000).unwrap();
        let unreadable = graph(RawGraphReuse::Never);
        mode(0o644).unwrap();
        assert_eq!(unreadable.graph.summary.total_tokens, one);
        assert_eq!(
            graph(RawGraphReuse::Unchanged).graph.summary.total_tokens,
            2 * one
        );
    }

    #[test]
    fn shared_compute_does_not_join_across_a_root_generation_change() {
        let (calls, result, independent) = second_caller_while_leading("", "", true, 2, (false, false));
        assert!(
            independent,
            "a call after the roots moved does not wait on the old compute"
        );
        assert_eq!(calls, 2);
        assert_eq!(
            result,
            Ok(Arc::new(r#"{"data":{"v":2},"ok":true}"#.to_string())),
            "the new roots are read, not the old compute's"
        );
    }

    #[test]
    fn shared_compute_different_years_do_not_join() {
        let (calls, result, independent) = second_caller_while_leading("2025", "2026", true, 1, (false, false));
        assert!(independent, "another year's compute is not joined");
        assert_eq!(calls, 2);
        assert_eq!(
            result,
            Ok(Arc::new(r#"{"data":{"v":2},"ok":true}"#.to_string()))
        );
    }

    #[test]
    fn shared_compute_waiters_get_the_error_when_the_leader_panics() {
        // Arc and detached threads: if the property breaks, the waiter stays on
        // the condition variable for good, and a scoped thread would hold the
        // test open with it.
        let flights: Arc<Mutex<HashMap<String, Arc<Flight>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let leader_flights = Arc::clone(&flights);
        std::thread::spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                shared_compute(&leader_flights, "", true, false, 1, || {
                    started_tx.send(()).unwrap();
                    let _ = release_rx.recv();
                    panic!("boom")
                })
            }));
        });
        started_rx.recv().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter_flights = Arc::clone(&flights);
        std::thread::spawn(move || {
            let _ = tx.send(shared_compute(&waiter_flights, "", true, false, 1, || {
                Ok(Arc::new(r#"{"data":0,"ok":true}"#.to_string()))
            }));
        });
        let parked = waiters_parked(&flights, "", 1);
        release_tx.send(()).unwrap();
        assert!(parked, "the waiter joined the running compute");
        let waited = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the waiter was released");
        assert!(
            waited.is_err(),
            "the waiter sees the leader's failure, got {waited:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !flights.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "a panicked flight is removed too"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn guarded_passes_success_through() {
        let p = guarded("tb_test", || envelope(Ok(serde_json::json!({"v": 1}))));
        let s = unsafe { take(p) };
        assert!(s.contains(r#""ok":true"#), "got: {s}");
        assert!(s.contains(r#""v":1"#), "got: {s}");
    }

    #[test]
    fn guarded_converts_panic_to_error_envelope() {
        // The whole point of the unwind + catch_unwind stance: a panic inside an
        // entry-point body must NOT unwind across the C ABI (which would abort the
        // process). It is caught and returned as {"ok":false,...} so one card
        // fails while the rest of the app keeps running.
        let p = guarded("tb_test", || panic!("boom"));
        let s = unsafe { take(p) };
        assert!(s.contains(r#""ok":false"#), "got: {s}");
        assert!(s.contains("tb_test panicked: boom"), "got: {s}");
    }

    #[test]
    fn antigravity_remote_fallback_round_trips_and_fails_closed() {
        let _guard = agent_antigravity::REMOTE_FALLBACK_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let on = CString::new(r#"{"allowed":true}"#).unwrap();
        let s = unsafe { take(tb_set_antigravity_remote_fallback(on.as_ptr())) };
        assert_eq!(s, r#"{"data":{"allowed":true},"ok":true}"#);
        assert!(agent_antigravity::remote_fallback_allowed());
        let bad = CString::new(r#"{"allowed":"CANARY"}"#).unwrap();
        let s = unsafe { take(tb_set_antigravity_remote_fallback(bad.as_ptr())) };
        assert_eq!(s, r#"{"err":"invalid_remote_fallback_json","ok":false}"#);
        assert!(!agent_antigravity::remote_fallback_allowed());
        unsafe { take(tb_set_antigravity_remote_fallback(on.as_ptr())) };
        let off = CString::new(r#"{"allowed":false}"#).unwrap();
        let s = unsafe { take(tb_set_antigravity_remote_fallback(off.as_ptr())) };
        assert_eq!(s, r#"{"data":{"allowed":false},"ok":true}"#);
        assert!(!agent_antigravity::remote_fallback_allowed());
        unsafe { take(tb_set_antigravity_remote_fallback(on.as_ptr())) };
        let s = unsafe { take(tb_set_antigravity_remote_fallback(std::ptr::null())) };
        assert_eq!(s, r#"{"data":{"allowed":false},"ok":true}"#);
        assert!(!agent_antigravity::remote_fallback_allowed());

        let s = unsafe { take(tb_set_antigravity_local_ide_rpc(on.as_ptr())) };
        assert_eq!(s, r#"{"data":{"allowed":true},"ok":true}"#);
        assert!(agent_antigravity::local_ide_rpc_allowed());
        let s = unsafe { take(tb_set_antigravity_local_ide_rpc(bad.as_ptr())) };
        assert_eq!(s, r#"{"err":"invalid_local_ide_rpc_json","ok":false}"#);
        assert!(!agent_antigravity::local_ide_rpc_allowed());

        let s = unsafe { take(tb_set_antigravity_captured_accounts_enabled(on.as_ptr())) };
        assert_eq!(s, r#"{"data":{"allowed":true},"ok":true}"#);
        assert!(agent_antigravity::captured_accounts_allowed());
        let s = unsafe { take(tb_set_antigravity_captured_accounts_enabled(bad.as_ptr())) };
        assert_eq!(
            s,
            r#"{"err":"invalid_captured_accounts_enabled_json","ok":false}"#
        );
        assert!(!agent_antigravity::captured_accounts_allowed());
    }

    #[test]
    fn antigravity_account_exports_return_fixed_codes_and_validate_before_any_process() {
        let _guard = agent_antigravity::CAPTURED_ACCOUNTS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = agent_antigravity::captured_key("sub-a");
        let json =
            CString::new(format!(r#"[{{"key":"{key}","label":"a@example.com"}}]"#)).unwrap();
        let s = unsafe { take(tb_set_antigravity_accounts(json.as_ptr())) };
        assert!(
            s.contains(r#""ok":true"#) && s.contains(r#""registeredCount":1"#),
            "got: {s}"
        );
        let s = unsafe { take(tb_set_antigravity_accounts(std::ptr::null())) };
        assert_eq!(s, r#"{"err":"invalid_accounts_json","ok":false}"#);
        let clear = CString::new("[]").unwrap();
        unsafe { take(tb_set_antigravity_accounts(clear.as_ptr())) };
        assert!(agent_antigravity::captured_accounts().is_empty());

        // Plan E binding: NULL and {"key":null} clear with ok; a bad input is
        // one fixed code with no echo of the input (S6; the module tests cover
        // every code and that each clears first).
        let s = unsafe { take(tb_set_antigravity_binding(std::ptr::null())) };
        assert_eq!(s, r#"{"data":{"bound":false},"ok":true}"#);
        let marker = r#"0x32303236303932333137343035365A00  \"20260923174056Z\\000\""#;
        let bound = CString::new(format!(r#"{{"key":"{key}","marker":"{marker}"}}"#)).unwrap();
        let s = unsafe { take(tb_set_antigravity_binding(bound.as_ptr())) };
        assert_eq!(s, r#"{"data":{"bound":true},"ok":true}"#);
        assert!(agent_antigravity::antigravity_binding().is_some());
        for (bad, code) in [
            (r#"{"key":"CANARY","marker":"present"}"#.to_string(), "invalid_key"),
            (format!(r#"{{"key":"{key}","marker":"CANARY"}}"#), "invalid_marker"),
            (r#"{"key":"CANARY" "marker"#.to_string(), "invalid_binding_json"),
        ] {
            unsafe { take(tb_set_antigravity_binding(bound.as_ptr())) };
            let bad = CString::new(bad).unwrap();
            let s = unsafe { take(tb_set_antigravity_binding(bad.as_ptr())) };
            assert_eq!(s, format!(r#"{{"err":"{code}","ok":false}}"#));
            assert!(!s.contains("CANARY"), "got: {s}");
            assert!(agent_antigravity::antigravity_binding().is_none());
        }
        let not_utf8 = CString::new(vec![b'{', 0xff, b'}']).unwrap();
        let s = unsafe { take(tb_set_antigravity_binding(not_utf8.as_ptr())) };
        assert_eq!(s, r#"{"err":"invalid_binding_json","ok":false}"#);
        unsafe { take(tb_set_antigravity_binding(bound.as_ptr())) };
        let clear = CString::new(r#"{"key":null}"#).unwrap();
        let s = unsafe { take(tb_set_antigravity_binding(clear.as_ptr())) };
        assert_eq!(s, r#"{"data":{"bound":false},"ok":true}"#);
        assert!(agent_antigravity::antigravity_binding().is_none());

        // A NULL or malformed key is refused before `security` could start.
        let s = unsafe { take(tb_antigravity_remove(std::ptr::null())) };
        assert_eq!(s, r#"{"err":"invalid_key","ok":false}"#);
        let bad = CString::new(format!("{} -w x", &key[..56])).unwrap();
        let s = unsafe { take(tb_antigravity_remove(bad.as_ptr())) };
        assert_eq!(s, r#"{"err":"invalid_key","ok":false}"#);

        // A NULL or non-array removed list is refused before agy's item is read.
        let s = unsafe { take(tb_antigravity_auto_capture(std::ptr::null())) };
        assert_eq!(s, r#"{"err":"invalid_removed_keys","ok":false}"#);
        let bad = CString::new(r#"{"k":1}"#).unwrap();
        let s = unsafe { take(tb_antigravity_auto_capture(bad.as_ptr())) };
        assert_eq!(s, r#"{"err":"invalid_removed_keys","ok":false}"#);
    }

    #[test]
    fn publication_gate_serializes_pointer_publication() {
        use std::sync::{mpsc, Arc, Barrier};
        use std::thread;

        let gate = Arc::new(Mutex::new(PublicationGate::default()));
        let (events_tx, events_rx) = mpsc::channel();
        let (release_a_tx, release_a_rx) = mpsc::channel();
        let (b_called_tx, b_called_rx) = mpsc::channel();
        let a_ready = Arc::new(Barrier::new(2));

        let a_gate = Arc::clone(&gate);
        let a_ready_thread = Arc::clone(&a_ready);
        let a_events = events_tx.clone();
        let a = thread::spawn(move || {
            with_publication_gate(a_gate.as_ref(), |_| {
                a_events.send("A run").unwrap();
                a_ready_thread.wait();
                release_a_rx.recv().unwrap();

                let pointer = CString::new("A").unwrap().into_raw();
                a_events.send("A publish").unwrap();
                unsafe { tb_free(pointer) };
            })
            .unwrap();
        });
        a_ready.wait();

        let b_gate = Arc::clone(&gate);
        let b_events = events_tx.clone();
        let b = thread::spawn(move || {
            b_called_tx.send(()).unwrap();
            with_publication_gate(b_gate.as_ref(), |_| {
                b_events.send("B run").unwrap();
                let pointer = CString::new("B").unwrap().into_raw();
                b_events.send("B publish").unwrap();
                unsafe { tb_free(pointer) };
            })
            .unwrap();
        });
        b_called_rx.recv().unwrap();
        release_a_tx.send(()).unwrap();

        a.join().unwrap();
        b.join().unwrap();
        drop(events_tx);

        let events: Vec<_> = events_rx.iter().collect();
        assert_eq!(events, vec!["A run", "A publish", "B run", "B publish"]);
    }

    #[test]
    fn publication_generation_handles_return_order_reversal() {
        use std::sync::{mpsc, Arc};
        use std::thread;

        let gate = Arc::new(Mutex::new(PublicationGate::default()));
        let (a_gate_returned_tx, a_gate_returned_rx) = mpsc::channel();
        let (release_a_tx, release_a_rx) = mpsc::channel();
        let (returns_tx, returns_rx) = mpsc::channel();

        let a_gate = Arc::clone(&gate);
        let a_returns = returns_tx.clone();
        let a = thread::spawn(move || {
            let (generation, pointer) = with_publication_gate(a_gate.as_ref(), |generation| {
                let pointer = CString::new(format!(
                    "{{\"run\":\"A\",\"generation\":{generation},\"result\":\"success\"}}"
                ))
                .unwrap()
                .into_raw();
                (generation, pointer)
            })
            .unwrap();
            // The gate is released here. Pause before the wrapper records the
            // return so B can publish and return first.
            a_gate_returned_tx.send(generation).unwrap();
            release_a_rx.recv().unwrap();
            let payload = unsafe { take(pointer) };
            a_returns.send(("A returned", generation, payload)).unwrap();
        });

        assert_eq!(a_gate_returned_rx.recv().unwrap(), 1);

        let b_gate = Arc::clone(&gate);
        let b_returns = returns_tx.clone();
        let b = thread::spawn(move || {
            let (generation, pointer) = with_publication_gate(b_gate.as_ref(), |generation| {
                let pointer = CString::new(format!(
                    "{{\"run\":\"B\",\"generation\":{generation},\"result\":\"terminal\"}}"
                ))
                .unwrap()
                .into_raw();
                (generation, pointer)
            })
            .unwrap();
            let payload = unsafe { take(pointer) };
            b_returns.send(("B returned", generation, payload)).unwrap();
        });

        let b_return = returns_rx.recv().unwrap();
        assert_eq!(b_return.0, "B returned");
        assert_eq!(b_return.1, 2);
        assert_eq!(
            b_return.2,
            r#"{"run":"B","generation":2,"result":"terminal"}"#
        );

        release_a_tx.send(()).unwrap();
        let a_return = returns_rx.recv().unwrap();
        assert_eq!(a_return.0, "A returned");
        assert_eq!(a_return.1, 1);
        assert_eq!(
            a_return.2,
            r#"{"run":"A","generation":1,"result":"success"}"#
        );

        a.join().unwrap();
        b.join().unwrap();
    }

    #[test]
    fn publication_generation_exhaustion_fails_closed() {
        let gate = Mutex::new(PublicationGate {
            generation: u64::MAX - 1,
        });
        assert_eq!(
            with_publication_gate(&gate, |generation| generation).unwrap(),
            u64::MAX
        );

        let mut body_called = false;
        let exhausted = with_publication_gate(&gate, |generation| {
            body_called = true;
            generation
        });
        assert_eq!(exhausted, Err(PublicationGenerationExhausted));
        assert!(
            !body_called,
            "exhaustion must not publish a duplicate generation"
        );
    }

    #[test]
    fn publication_gate_keeps_panic_envelope_before_next_run() {
        use std::sync::{mpsc, Arc, Barrier};
        use std::thread;

        let gate = Arc::new(Mutex::new(PublicationGate::default()));
        let (events_tx, events_rx) = mpsc::channel();
        let (release_a_tx, release_a_rx) = mpsc::channel();
        let (b_called_tx, b_called_rx) = mpsc::channel();
        let a_ready = Arc::new(Barrier::new(2));

        let a_gate = Arc::clone(&gate);
        let a_ready_thread = Arc::clone(&a_ready);
        let a_events = events_tx.clone();
        let a = thread::spawn(move || {
            with_publication_gate(a_gate.as_ref(), |_| {
                let pointer = guarded("tb_test", || {
                    a_events.send("A run").unwrap();
                    a_ready_thread.wait();
                    release_a_rx.recv().unwrap();
                    panic!("boom");
                });
                a_events.send("A panic publish").unwrap();
                unsafe { tb_free(pointer) };
            })
            .unwrap();
        });
        a_ready.wait();

        let b_gate = Arc::clone(&gate);
        let b_events = events_tx.clone();
        let b = thread::spawn(move || {
            b_called_tx.send(()).unwrap();
            with_publication_gate(b_gate.as_ref(), |_| {
                b_events.send("B run").unwrap();
                let pointer = CString::new("B").unwrap().into_raw();
                b_events.send("B publish").unwrap();
                unsafe { tb_free(pointer) };
            })
            .unwrap();
        });
        b_called_rx.recv().unwrap();
        release_a_tx.send(()).unwrap();

        a.join().unwrap();
        b.join().unwrap();
        drop(events_tx);

        let events: Vec<_> = events_rx.iter().collect();
        assert_eq!(
            events,
            vec!["A run", "A panic publish", "B run", "B publish"]
        );
    }

    #[test]
    fn tick_guard_clears_in_flight_without_stamping_on_panic() {
        // Simulates a panic during TAILER.tick(): the guard, dropped mid-unwind,
        // must clear in_flight (so a later poll can re-tick) and must NOT stamp
        // `last` (so the tick is retried rather than suppressed for the interval).
        {
            let mut st = lock_tick();
            st.in_flight = true;
            st.last = None;
        }
        drop(TickGuard);
        let st = lock_tick();
        assert!(!st.in_flight);
        assert!(st.last.is_none()); // unstamped → next poll re-ticks
    }

    #[test]
    fn trace_rejects_nonpositive_window() {
        // window_secs <= 0 yields no buckets instead of an overflowed cutoff.
        let tail = UsageTailer::new();
        assert!(tail.trace(0).is_empty());
        assert!(tail.trace(-5).is_empty());
        // A pathological window must saturate, not panic/overflow.
        assert!(tail.trace(i64::MAX).is_empty());
    }

    #[test]
    fn s2_graph_cache_reuses_arc_string_and_matches_to_payload_schema() {
        let _scan_guard = SCAN_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _extra_guard = extra_scan_paths::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _claude_guard = claude_config_dirs::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let context = LocalSourceContext::for_home(dir.path().to_path_buf());
        let (raw, _) = usage_graph::compute(&context, "").expect("empty graph compute");
        let envelope_str = Arc::new(usage_graph::to_envelope_json(&raw).expect("envelope json"));
        let expected_data = usage_graph::to_payload(raw).expect("value payload");
        let parsed: serde_json::Value =
            serde_json::from_str(&envelope_str).expect("valid envelope JSON");
        assert_eq!(parsed["ok"], serde_json::Value::Bool(true));
        assert_eq!(parsed["data"], expected_data);

        let key = "s2-arc-reuse-test";
        {
            let mut cache = GRAPH_CACHE.lock().unwrap_or_else(|p| p.into_inner());
            cache.insert(key.to_string(), (GraphStamp::now(), Arc::clone(&envelope_str)));
        }
        let hit_a =
            graph_cached_envelope(key, Duration::from_secs(ONESHOT_MAX_AGE_SECS)).expect("hit a");
        let hit_b =
            graph_cached_envelope(key, Duration::from_secs(ONESHOT_MAX_AGE_SECS)).expect("hit b");
        assert!(Arc::ptr_eq(&envelope_str, &hit_a));
        assert!(Arc::ptr_eq(&hit_a, &hit_b));
        GRAPH_CACHE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(key);
    }

    #[test]
    fn s2_shared_runtime_handles_concurrent_reports_and_nested_context_without_deadlock() {
        let _window_guard = window_usage::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let context = LocalSourceContext::for_home(dir.path().to_path_buf());
        std::thread::scope(|scope| {
            let t_graph = scope.spawn(|| usage_graph::compute(&context, ""));
            let t_model = scope.spawn(|| model_report::compute(&context, ""));
            let t_hourly = scope.spawn(|| hourly_report::compute(&context, "", None));
            let t_agents = scope.spawn(|| agents_report::compute(&context, "", None));
            let t_window = scope.spawn(|| window_usage::run(&context, &None, 0, 60_000));
            assert!(t_graph.join().unwrap().is_ok());
            assert!(t_model.join().unwrap().is_ok());
            assert!(t_hourly.join().unwrap().is_ok());
            assert!(t_agents.join().unwrap().is_ok());
            assert!(t_window.join().unwrap().is_ok());
        });

        // Calling `block_on_shared_runtime` from inside an active Tokio runtime
        // must hop cleanly rather than panicking or deadlocking.
        let nested = RUNTIME.block_on(async { block_on_shared_runtime(async { 42_u32 }) });
        assert_eq!(nested, Ok(42));
    }
}

/// Usage inside an absolute [from_ms, until_ms) window, for one account.
///
/// `until_ms` is quantised to the minute by `window_usage::cache_key`, so the
/// answer can be up to a minute short of the requested end when an earlier call
/// in the same minute already scanned. See the header for why that is the
/// deliberate trade.
///
/// `account_key` is NULL for the primary account and an extra Claude account's
/// `CLAUDE_CONFIG_DIR` otherwise — the same value `tb_quota_curve` takes, so
/// the usage and the quota it is divided against are scoped to one account by
/// one string. Passing NULL where an extra account was meant returns the
/// primary's usage, not everybody's; there is no "all accounts" argument,
/// because a window belongs to an account and a total across accounts has no
/// quota to divide by.
///
/// Claude accounts only. A captured Antigravity account's key is not a config
/// directory and has no local logs; the app does not pass it (see
/// `window_usage::Account`).
///
/// # Safety
/// `account_key` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_window_usage(
    account_key: *const c_char,
    from_ms: i64,
    until_ms: i64,
) -> *mut c_char {
    guarded("tb_window_usage", || {
        let account = match unsafe { optional_string_from(account_key) } {
            Ok(account) => account,
            Err(message) => return envelope(Err::<serde_json::Value, String>(message)),
        };
        let context = LocalSourceContext::current();
        envelope_preserialized(window_usage::cached(&context, &account, from_ms, until_ms))
    })
}
