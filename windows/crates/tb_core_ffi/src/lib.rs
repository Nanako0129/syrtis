//! C-ABI bridge over tokscale-core for the Swift app.
//!
//! Contract: every entry point returns a heap-allocated, NUL-terminated JSON
//! string; the caller must release it with `tb_free`. Entry points are
//! synchronous — Swift calls them from a background thread.
//!
//! Envelope: every entry point (except the legacy `tb_probe`) wraps its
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
#[cfg(target_os = "windows")]
mod agent_storage_windows;
mod agent_usage;
mod agents_report;
// The same files as in the macOS crate. Only the Windows build runs agy.
#[cfg_attr(not(windows), allow(dead_code))]
#[path = "../../../../crates/tb_core_ffi/src/agy_run_log.rs"]
mod agy_run_log;
#[cfg_attr(not(windows), allow(dead_code))]
#[path = "../../../../crates/tb_core_ffi/src/agy_usage_command.rs"]
mod agy_usage_command;
mod claude_config_dirs;
mod cursor_billing_v2;
mod cursor_desktop;
mod cursor_sync;
mod extra_scan_paths;
mod filter_parity_probe;
mod hourly_report;
mod keychain_consent;
mod kiro_integrations;
mod model_report;
mod opencode_integrations;
#[cfg(windows)]
mod remote_agent;
#[cfg(windows)]
mod remote_pages;
mod replace_file;
mod usage_graph;
mod usage_tail;
mod user_scanner_settings;
#[cfg(target_os = "windows")]
mod win_safe_storage;
mod window_usage;
#[cfg(test)]
mod opencode_db_acceptance;
#[cfg(test)]
mod roots_acceptance;

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, RwLock};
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

/// Immutable engine-owned source resolution shared by every production local
/// source entry point in this process.
#[derive(Debug, Clone)]
pub(crate) struct LocalSourceContext {
    resolved: Arc<tokscale_core::ResolvedLocalSourceContext>,
    /// The root generation this context was captured at. Travels with the
    /// context so a publisher can tell whether the roots it scanned are still
    /// the current ones; see [`ROOT_GENERATION`].
    generation: u64,
}

impl LocalSourceContext {
    #[cfg(test)]
    pub(crate) fn capture(
        home_dir: Option<PathBuf>,
        use_env_roots: bool,
        scanner_settings: tokscale_core::ScannerSettings,
    ) -> Result<Self, tokscale_core::SourceContextUnavailable> {
        tokscale_core::ResolvedLocalSourceContext::capture(
            home_dir,
            use_env_roots,
            scanner_settings,
        )
        .map(Arc::new)
        .map(|resolved| Self {
            resolved,
            generation: ROOT_GENERATION.load(Ordering::SeqCst),
        })
    }

    /// The process context. Captured lazily on first use from the current
    /// scan-root registry (empty unless `tb_set_extra_scan_paths` ran), and
    /// replaced by that setter. The cell lock is held only to read or fill the
    /// pair; the generation stored beside the context is the one it was
    /// captured at (W4b lock-order and lazy-fill rules).
    pub(crate) fn process() -> Result<Self, tokscale_core::SourceContextUnavailable> {
        {
            let cell = lock_context_cell();
            if let Some((generation, resolved)) = cell.as_ref() {
                return Ok(Self {
                    resolved: Arc::clone(resolved),
                    generation: *generation,
                });
            }
        }
        // The user's settings file is read with no lock held (V-2b); a racing
        // first caller that fills the cell meanwhile wins below.
        let opencode_db_paths = user_scanner_settings::opencode_db_paths();
        let mut cell = lock_context_cell();
        if let Some((generation, resolved)) = cell.as_ref() {
            return Ok(Self {
                resolved: Arc::clone(resolved),
                generation: *generation,
            });
        }
        // Lazy fill: the generation read under the cell lock is the one the
        // context is stored with, so a setter that ran before the first read
        // (W4's launch push) does not leave the cell permanently behind the
        // atomic, which would make every gated publisher drop its result.
        let generation = ROOT_GENERATION.load(Ordering::SeqCst);
        let resolved = Arc::new(capture_process_context(
            extra_scan_paths::snapshot(),
            &cursor_takeover(),
            opencode_db_paths,
        )?);
        *cell = Some((generation, Arc::clone(&resolved)));
        Ok(Self {
            resolved,
            generation,
        })
    }

    /// Whether the roots this context was captured with are still current.
    /// Publishers check this inside their own publish lock and drop the result
    /// otherwise (macOS `root_generation` gate).
    pub(crate) fn is_current(&self) -> bool {
        self.generation == ROOT_GENERATION.load(Ordering::SeqCst)
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// A context scoped from the process context (per-account window usage),
    /// carrying the process context's generation so the same gate applies.
    pub(crate) fn derived(resolved: tokscale_core::ResolvedLocalSourceContext, generation: u64) -> Self {
        Self {
            resolved: Arc::new(resolved),
            generation,
        }
    }

    #[cfg(test)]
    pub(crate) fn same_resolved(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.resolved, &other.resolved)
    }

    pub(crate) fn resolved(&self) -> &tokscale_core::ResolvedLocalSourceContext {
        &self.resolved
    }

    pub(crate) fn report_options(
        &self,
        year: Option<String>,
        clients: Option<Vec<String>>,
    ) -> tokscale_core::ReportOptions {
        tokscale_core::ReportOptions {
            year,
            clients,
            ..Default::default()
        }
    }

    pub(crate) fn parse_options(
        &self,
        year: Option<String>,
        clients: Option<Vec<String>>,
    ) -> tokscale_core::LocalParseOptions {
        tokscale_core::LocalParseOptions {
            year,
            clients,
            ..Default::default()
        }
    }
}

/// Moves on every successful root change (scan roots or Claude config dirs).
/// Written only by the setters, under the cell lock; read lock-free by
/// publishers, so no cache, memo, tail or `COMPUTE` lock ever waits on the
/// cell lock.
static ROOT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// `(generation, context)`, or `None` before the first `process()`.
/// Lock order: `ROOTS_SETTER` → (config-dir path: `CLAUDE_ACCOUNT_STATE_LOCK`;
/// Cursor recheck: the `cursor_sync` registry, read and released) → this cell
/// → the scan-root registry / `CURSOR_TAKEOVER`. Never taken while holding a cache,
/// memo, tail or `COMPUTE` lock, and never held while taking one.
static PROCESS_SOURCE_CONTEXT: Mutex<Option<(u64, Arc<tokscale_core::ResolvedLocalSourceContext>)>> =
    Mutex::new(None);

/// Serializes the root setters and the Cursor takeover recheck, so a capture
/// and its commit are one step.
static ROOTS_SETTER: Mutex<()> = Mutex::new(());

/// The Cursor takeover the process context was (or will lazily be) captured
/// with (Plan W5). Written only by `recheck_cursor_takeover`, under
/// `ROOTS_SETTER` and the cell lock, in the same commit as the context it
/// describes; read under either. A plain read, so capture does no takeover
/// file I/O under the cell lock (V-2b).
static CURSOR_TAKEOVER: RwLock<cursor_sync::Takeover> = RwLock::new(cursor_sync::Takeover::Off);

fn cursor_takeover() -> cursor_sync::Takeover {
    CURSOR_TAKEOVER
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn lock_context_cell(
) -> std::sync::MutexGuard<'static, Option<(u64, Arc<tokscale_core::ResolvedLocalSourceContext>)>> {
    PROCESS_SOURCE_CONTEXT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The process scan: the C#-owned scan-root registry plus, from Rust state
/// only, the Cursor takeover (W5, S-2: Cursor never goes through the
/// registry). Windows fixes scanner settings here, not in report options.
fn capture_process_context(
    extra_scan_paths: std::collections::BTreeMap<String, Vec<PathBuf>>,
    takeover: &cursor_sync::Takeover,
    opencode_db_paths: Vec<PathBuf>,
) -> Result<tokscale_core::ResolvedLocalSourceContext, tokscale_core::SourceContextUnavailable> {
    // The user's OpenCode DB locations (settings.json / `OPENCODE_DB`) enter
    // the scan here and nowhere else; the caller reads them via
    // `user_scanner_settings::opencode_db_paths()` outside the cell lock.
    let settings = scanner_settings(extra_scan_paths, takeover, opencode_db_paths);
    tokscale_core::ResolvedLocalSourceContext::capture(user_home_dir(), true, settings)
}

/// The scanner settings of the process scan: the scan-root registry, the
/// OpenCode DB list and the Cursor takeover. The local context
/// ([`capture_process_context`]) and the embedded agent
/// ([`process_scanner_settings`]) both build them here.
fn scanner_settings(
    extra_scan_paths: std::collections::BTreeMap<String, Vec<PathBuf>>,
    takeover: &cursor_sync::Takeover,
    opencode_db_paths: Vec<PathBuf>,
) -> tokscale_core::ScannerSettings {
    let mut settings = tokscale_core::ScannerSettings {
        extra_scan_paths,
        opencode_db_paths,
        ..Default::default()
    };
    cursor_sync::apply_takeover(&mut settings, takeover);
    settings
}

/// The process scan's settings read now from their three sources (the
/// registry, the Cursor takeover, the user's OpenCode settings), never from
/// the cached context cell: the embedded agent compares them every monitor
/// period. File I/O; the caller holds no context lock.
#[cfg(windows)]
pub(crate) fn process_scanner_settings() -> tokscale_core::ScannerSettings {
    let opencode_db_paths = user_scanner_settings::opencode_db_paths();
    scanner_settings(
        extra_scan_paths::snapshot(),
        &cursor_takeover(),
        opencode_db_paths,
    )
}

/// Serve `tb_graph` from cache when the last computation is at most this old;
/// `tb_refresh_graph` always recomputes. Mirrors the Tauri app's oneshot cache.
const ONESHOT_MAX_AGE_SECS: u64 = 30;
/// Re-parse cadence for the live tail. In the Tauri app a background loop
/// ticks every 10s; the staticlib spawns no threads, so the tail ticks lazily:
/// `tb_usage_trace` / `tb_tokens_per_min` re-parse at most once per interval
/// and serve cached state in between.
const TAIL_TICK_SECS: u64 = 10;

/// Multi-thread runtime for the async/network entry points (`tb_agent_usage`).
/// Lazily initialized on first use; lives for the process lifetime.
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

/// Cap rayon's global thread pool to 2 workers. tokscale-core uses rayon for
/// parallel log parsing (55+ par_iter sites); the default pool size is num_cpus
/// which is fine for a one-shot CLI but ruinous for a resident menu-bar daemon:
/// each idle worker busy-waits before parking, and every 10s poll wakes the
/// entire pool for trivial mtime-check work. 2 threads keep I/O parallelism
/// while cutting idle spinning overhead by ~80%.
static RAYON_INIT: LazyLock<()> = LazyLock::new(|| {
    rayon::ThreadPoolBuilder::new()
        .num_threads(2)
        .build_global()
        .ok();
});

/// This process scans the same history all day, so the engine keeps what has
/// not changed since the last scan. On Windows it holds no Claude or Codex
/// source (only macOS can tell that a file is unchanged without reading it);
/// there it lets `save_held_sources` keep the parsed Antigravity databases for
/// the first scan of the next launch. See `hold_unchanged_sources`.
static HOLD_SOURCES: LazyLock<()> = LazyLock::new(|| tokscale_core::hold_unchanged_sources(true));

/// Maximum cached year entries kept in `GRAPH_CACHE`. Bounds resident memory
/// when switching across historical years while keeping common views hot.
const MAX_GRAPH_CACHE_ENTRIES: usize = 8;

/// year → (stamp, source token, pre-serialized `{"data":...,"ok":true}`
/// envelope JSON). Storing a pre-serialized `Arc<String>` avoids keeping a
/// `serde_json::Value` DOM tree resident and eliminates deep-cloning /
/// re-serializing on every cache hit.
type GraphCacheEntry = (GraphStamp, u64, Arc<String>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GraphStamp {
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
    fn at(instant: Instant) -> Self {
        Self {
            started: instant,
            good_at: instant,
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

fn insert_graph_cache_entry(
    cache: &mut HashMap<String, GraphCacheEntry>,
    year: String,
    entry: GraphCacheEntry,
    cap: usize,
) {
    if cap == 0 {
        cache.clear();
        return;
    }
    // A compute can finish after one that started later (a device page beside
    // a refresh); the older graph must not replace the newer one.
    if cache
        .get(&year)
        .is_some_and(|kept| kept.0.is_newer_than(&entry.0))
    {
        return;
    }
    if !cache.contains_key(&year) && cache.len() >= cap {
        if let Some(oldest_key) = cache
            .iter()
            .min_by_key(|(_, (stamp, _, _))| stamp.good_at)
            .map(|(k, _)| k.clone())
        {
            cache.remove(&oldest_key);
        }
    }
    cache.insert(year, entry);
}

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

#[derive(serde::Serialize)]
struct OkEnvelope<'a, T: serde::Serialize> {
    data: &'a T,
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
        .unwrap_or_else(|_| CString::new(r#"{"ok":false,"err":"interior NUL"}"#).unwrap())
        .into_raw()
}

fn into_raw_json_bytes(json: &[u8]) -> *mut c_char {
    CString::new(json)
        .unwrap_or_else(|_| CString::new(r#"{"ok":false,"err":"interior NUL"}"#).unwrap())
        .into_raw()
}

fn envelope(result: Result<serde_json::Value, String>) -> *mut c_char {
    match result.and_then(|data| serialize_ok_envelope(&data)) {
        Ok(json) => into_raw_json(json),
        Err(err) => into_raw_json(serialize_err_envelope(&err)),
    }
}

fn envelope_preserialized(result: Result<Arc<String>, String>) -> *mut c_char {
    match result {
        Ok(json) => into_raw_json_bytes(json.as_bytes()),
        Err(err) => into_raw_json(serialize_err_envelope(&err)),
    }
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
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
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

fn graph_cached_envelope(
    context: &LocalSourceContext,
    year: &str,
    max_age: Duration,
) -> Option<Arc<String>> {
    // Read the entry and release the lock before any filesystem I/O — never hold
    // GRAPH_CACHE across the source-state probe below (mirrors graph_compute_envelope,
    // which probes outside the lock too), so concurrent tb_graph callers don't
    // queue behind one another's stat sweep.
    let (fresh_enough, token, data) = {
        let cache = GRAPH_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        let (stamp, token, data) = cache.get(year)?;
        (stamp.good_at.elapsed() <= max_age, *token, Arc::clone(data))
    };
    if fresh_enough {
        return Some(data);
    }
    // Aged out — but if no source state changed since the compute, the graph
    // cannot have changed either. Probe with the lock released, then re-acquire
    // briefly to re-stamp so the next calls inside the oneshot window skip the
    // probe entirely. A lost re-stamp (entry evicted/replaced meanwhile) just
    // degrades to the next call re-probing — benign.
    // The age is counted from before the probe: a write during it may be
    // missed.
    let probed_at = Instant::now();
    let fresh = tokscale_core::local_source_change_token_with_source_context(
        context.resolved(),
        &context.parse_options(None, None),
    )
    .ok()?;
    if fresh == token {
        let mut cache = GRAPH_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = cache
            .get_mut(year)
            .filter(|entry| Arc::ptr_eq(&entry.2, &data))
        {
            entry.0.good_at = probed_at;
        }
        return Some(data);
    }
    None
}

fn graph_compute_envelope(
    context: &LocalSourceContext,
    year: &str,
) -> Result<Arc<String>, String> {
    // Probe before parsing: a source write or topology change that lands
    // mid-compute changes the token, so the next aged-out read recomputes
    // rather than serving a graph that missed it. Keep the same context for
    // both paths so the probe and report scan observe identical source roots.
    let started = Instant::now();
    let token = tokscale_core::local_source_change_token_with_source_context(
        context.resolved(),
        &context.parse_options(None, None),
    )
    .unwrap_or(NO_TOKEN);
    let (data, health) = usage_graph::run_envelope(context, year, false)?;
    let data = Arc::new(data);
    let token = if health.is_complete() {
        token
    } else {
        NO_TOKEN
    };
    let mut cache = GRAPH_CACHE.lock().unwrap_or_else(|p| p.into_inner());
    // A root change since this context was taken means `data` describes the
    // old roots: answer this caller, but never let it answer the next one.
    // The read paths (`graph_cached_envelope`) are deliberately not gated: the
    // setter clears this cache right after it moves the generation.
    if context.is_current() {
        insert_graph_cache_entry(
            &mut cache,
            year.to_string(),
            (
                GraphStamp {
                    started,
                    good_at: Instant::now(),
                },
                token,
                Arc::clone(&data),
            ),
            MAX_GRAPH_CACHE_ENTRIES,
        );
    }
    Ok(data)
}

#[cfg(any(target_os = "windows", test))]
fn parse_envelope_data(envelope_json: &str) -> Result<serde_json::Value, String> {
    let mut parsed: serde_json::Value = serde_json::from_str(envelope_json)
        .map_err(|e| format!("parse cached envelope: {e}"))?;
    parsed
        .get_mut("data")
        .map(serde_json::Value::take)
        .ok_or_else(|| "cached envelope missing data".to_string())
}

/// Decoded `Value` view of [`graph_cached_envelope`] for `remote_pages` (which
/// injects device metadata onto a `Value` object).
#[cfg(any(target_os = "windows", test))]
fn graph_cached(
    context: &LocalSourceContext,
    year: &str,
    max_age: Duration,
) -> Option<serde_json::Value> {
    let cached = graph_cached_envelope(context, year, max_age)?;
    parse_envelope_data(&cached).ok()
}

/// Decoded `Value` view of [`graph_compute_envelope`] for `remote_pages`.
#[cfg(any(target_os = "windows", test))]
fn graph_compute(context: &LocalSourceContext, year: &str) -> Result<serde_json::Value, String> {
    let computed = graph_compute_envelope(context, year)?;
    parse_envelope_data(&computed)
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
fn tail_tick_if_stale(context: &LocalSourceContext) {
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
        let _guard = TickGuard; // clears in_flight on drop (success or panic)
        TAILER.tick(context);
        let mut st = lock_tick();
        // Success only — panic skips this. A tick that read the old roots does
        // not stamp, so the next poll re-ticks under the new ones instead of
        // waiting out `TAIL_TICK_SECS` (macOS `stamp_tick_if_current`).
        if context.is_current() {
            st.last = Some(Instant::now());
        }
    }
}

/// Smoke probe: parse all local clients and report the message count.
/// Proves the staticlib links and tokscale-core can read this machine.
/// Legacy Phase 0 shape, no `data` wrapper:
/// `{"ok":true,"messages":N,"opencodeDb":{...}}` or `{"ok":false,"err":...}`.
/// `opencodeDb` = `{"settingsFile":"absent"|"ok"|"tooLarge"|"unreadable"|
/// "invalidJson","handedToEngine":N,"issues":[{"source":"env"|"file",
/// "index":i,"reason":"notAbsolute"|"emptyEnv"|"badFileName"|"missing"}]}`:
/// what the last read of the user's OpenCode DB settings found (see
/// `user_scanner_settings`); `index` is the zero-based position in that
/// source's list, `notAbsolute` and `emptyEnv` paths are withheld from the
/// engine, the other reasons are paths it will probably skip. No path crosses
/// the ABI. Only Smoke and tests call this; the WinUI app does not, so the
/// diagnostics are not shown in the UI (deferred).
#[no_mangle]
pub extern "C" fn tb_probe() -> *mut c_char {
    guarded("tb_probe", || {
        let result = LocalSourceContext::process()
            .map_err(|error| error.to_string())
            .and_then(|context| {
                tokscale_core::parse_local_clients_with_source_context(
                    context.resolved(),
                    context.parse_options(None, None),
                )
            });
        let json = match result {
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
/// within the last `ONESHOT_MAX_AGE_SECS`.
///
/// # Safety
/// `year` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_graph(year: *const c_char) -> *mut c_char {
    guarded("tb_graph", || {
        envelope_preserialized(
            LocalSourceContext::process()
                .map_err(|error| error.to_string())
                .and_then(|context| {
                    unsafe { year_from(year) }.and_then(|year| {
                        if let Some(data) = graph_cached_envelope(
                            &context,
                            &year,
                            Duration::from_secs(ONESHOT_MAX_AGE_SECS),
                        ) {
                            return Ok(data);
                        }
                        graph_compute_envelope(&context, &year)
                    })
                }),
        )
    })
}

/// Contribution graph for `year` (NULL/empty = all time), computed from the
/// local scan without reading or writing the authoritative `GRAPH_CACHE`.
/// The engine's local-first entry also bypasses pricing resolution by
/// construction; provider-reported message costs remain authoritative.
///
/// # Safety
/// `year` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_graph_local_first(year: *const c_char) -> *mut c_char {
    guarded("tb_graph_local_first", || {
        envelope_preserialized(
            LocalSourceContext::process()
                .map_err(|error| error.to_string())
                .and_then(|context| {
                    unsafe { year_from(year) }
                        .and_then(|year| usage_graph::run_envelope(&context, &year, true))
                        .map(|(json, _)| Arc::new(json))
                }),
        )
    })
}

/// Force-recompute the contribution graph for `year`, bypassing the cache.
///
/// # Safety
/// `year` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_refresh_graph(year: *const c_char) -> *mut c_char {
    guarded("tb_refresh_graph", || {
        envelope_preserialized(
            LocalSourceContext::process()
                .map_err(|error| error.to_string())
                .and_then(|context| {
                    unsafe { year_from(year) }
                        .and_then(|year| graph_compute_envelope(&context, &year))
                }),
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
        envelope(
            LocalSourceContext::process()
                .map_err(|error| error.to_string())
                .and_then(|context| {
                    unsafe { year_from(year) }.and_then(|year| model_report::run(&context, &year))
                }),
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
        envelope(
            LocalSourceContext::process()
                .map_err(|error| error.to_string())
                .and_then(|context| {
                    unsafe { year_from(year) }.and_then(|year| {
                        let clients = unsafe { clients_from(clients) }?;
                        hourly_report::run(&context, &year, clients)
                    })
                }),
        )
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
        envelope(
            LocalSourceContext::process()
                .map_err(|error| error.to_string())
                .and_then(|context| {
                    unsafe { year_from(year) }.and_then(|year| {
                        let clients = unsafe { clients_from(clients) }?;
                        agents_report::run(&context, &year, clients)
                    })
                }),
        )
    })
}

fn source_context_id_envelope(
    identity: impl FnOnce() -> Result<String, tokscale_core::SourceContextUnavailable>,
) -> *mut c_char {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(identity)) {
        Ok(Ok(identity)) => envelope(Ok(serde_json::Value::String(identity))),
        Ok(Err(_)) | Err(_) => envelope(Err("sourceContextUnavailable".to_string())),
    }
}

/// Return the configuration-only source-context identity. Stable while the
/// scan roots are; `tb_set_extra_scan_paths` changes it.
/// Failures are fixed and redacted so paths and panic payloads never cross the
/// ABI. Identity capture and formatting stay wholly inside the unwind boundary.
#[no_mangle]
pub extern "C" fn tb_source_context_id() -> *mut c_char {
    source_context_id_envelope(|| {
        LocalSourceContext::process().map(|context| context.resolved().identity_string())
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
        LocalSourceContext::process()
            .map_err(|error| error.to_string())
            .and_then(|context| filter_parity_probe::run(&context))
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
        envelope(
            LocalSourceContext::process()
                .map_err(|error| error.to_string())
                .and_then(|context| {
                    tail_tick_if_stale(&context);
                    serde_json::to_value(TAILER.trace(window_secs))
                        .map_err(|error| format!("serialize usage trace: {error}"))
                }),
        )
    })
}

/// Live tokens/min estimate: `{"tokensPerMin": <f32>}`. Same 10-minute-window
/// rate the Tauri `get_tokens_per_min` command reports.
#[no_mangle]
pub extern "C" fn tb_tokens_per_min() -> *mut c_char {
    guarded("tb_tokens_per_min", || {
        envelope(
            LocalSourceContext::process()
                .map_err(|error| error.to_string())
                .map(|context| {
                    tail_tick_if_stale(&context);
                    serde_json::json!({"tokensPerMin": TAILER.rate_in_window(600)})
                }),
        )
    })
}

/// OAuth quota cards (`AgentUsagePayload` in agentUsage.ts) for
/// codex/claude/antigravity/copilot/grok, fetched concurrently. Network-bound —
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
            // unbounded), and they run concurrently via tokio::join!. A single outer
            // ceiling would instead collapse the whole payload to one error — losing
            // the providers that already succeeded — and could cut off the legitimate
            // expired-token path (sequential refresh + fetch, up to ~60s; expired
            // Claude accounts refresh one after another, up to 30s each).
            let payload = RUNTIME.block_on(agent_usage::run(generation));
            envelope(
                serde_json::to_value(payload).map_err(|e| format!("serialize agent usage: {}", e)),
            )
        })
    })
    .unwrap_or_else(|_| {
        envelope(Err(
            "agent usage publication generation exhausted".to_string()
        ))
    })
}

/// Persisted quota-pace history, one entry per stored series:
/// `[{providerId, accountScope, windowKey, samples: [...]}]`. Each sample is the
/// stored record plus a producer-computed `isActiveGroup`, which the consumer
/// cannot re-derive (see `is_active_group_sample`). Disk-bound and read-only:
/// the store is never quarantined, locked, or saved on this path.
#[no_mangle]
pub extern "C" fn tb_quota_history() -> *mut c_char {
    guarded("tb_quota_history", || {
        envelope(
            agent_quota_history::export_history()
                .map_err(|error| error.to_string())
                .and_then(|series| {
                    serde_json::to_value(series)
                        .map_err(|error| format!("serialize quota history: {error}"))
                }),
        )
    })
}

/// Per-message usage rows inside the absolute interval `[from_ms, until_ms)`,
/// one row per message with no bucketing (`WindowUsage` in the C# decoder).
/// Backs the quota lens's per-cycle folds (`WindowEquivalence`, ported in a
/// later slice), which need usage scoped to one quota cycle's observed span —
/// `HourlyReport`'s hour buckets and `tb_usage_trace`'s trailing live window
/// can't slice an arbitrary five-hour cycle.
///
/// Expensive and deliberately not throttled to the UI thread: an unbounded
/// window scans the whole local corpus (macOS's own probe: 14.93 days /
/// 109,278 messages / 67 seconds). Cached by `from_ms` alone — `until_ms` is
/// NOT quantised and is NOT part of the cache key (that is macOS's own
/// module's defect; this port deliberately abandons it, see the
/// `window_usage` module doc). A poll-every-60s caller gets a cache hit on
/// every call after the first through a source-change-token probe. See
/// `window_usage::cached` for the full cache shape.
///
/// `account_key` is NULL for the primary Claude account, or an extra account's
/// config directory exactly as registered (its card's `accountKey`). The
/// primary's window excludes every registered extra account's roots; an extra
/// account's window reads only its own registered roots.
///
/// # Safety
/// `account_key` must be NULL or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn tb_window_usage(
    account_key: *const c_char,
    from_ms: i64,
    until_ms: i64,
) -> *mut c_char {
    guarded("tb_window_usage", || {
        let account = if account_key.is_null() {
            None
        } else {
            match unsafe { CStr::from_ptr(account_key) }.to_str() {
                Ok(key) => Some(key.to_string()),
                Err(_) => return envelope(Err::<serde_json::Value, String>("invalidUtf8".to_string())),
            }
        };
        envelope_preserialized(
            LocalSourceContext::process()
                .map_err(|error| error.to_string())
                .and_then(|context| {
                    window_usage::cached_envelope(&context, &account, from_ms, until_ms)
                        .map(Arc::new)
                }),
        )
    })
}

/// Drop everything that could answer a scan question from before a root
/// change. Called by the setters after they moved `ROOT_GENERATION`, with the
/// cell lock released. A scan already running when this runs carries the old
/// generation and drops its own result at publish.
fn invalidate_scan_caches() {
    GRAPH_CACHE.lock().unwrap_or_else(|p| p.into_inner()).clear();
    window_usage::clear_all();
    lock_tick().last = None;
}

/// Replace the registry of extra scan roots with `{"<client-id>": ["<path>", ...]}`
/// (only `claude`; absolute drive paths, e.g. an extra account's
/// `<dir>\projects` and `<dir>\transcripts`). Full-replace: `{}` clears every
/// root. The next report scans the new roots.
///
/// Success data is `{"registeredCount":N,"rejected":[{"client","index","reason"}],
/// "unreadable":[{"client","index","reason":"unreadable"}]}`. Every error and
/// reason is a fixed code (`nullPayload`, `invalidUtf8`, `invalidJson`,
/// `sourceContextUnavailable`; `unsupportedClient`, `empty`, `unsupportedPath`,
/// `rootDirectory`, `invalidComponent`, `defaultConfigDir`, `duplicate`,
/// `overlappingRoot`, `limitExceeded`, `notDirectory`); the input is never
/// echoed. On an error
/// envelope nothing changed.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_extra_scan_paths(json: *const c_char) -> *mut c_char {
    guarded("tb_set_extra_scan_paths", || {
        envelope(unsafe { set_extra_scan_paths_from_c(json) })
    })
}

/// The setters' JSON argument, copied out of the caller's buffer, with their
/// fixed error codes (`nullPayload`, `invalidUtf8`); never the input.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
unsafe fn json_arg(json: *const c_char) -> Result<String, String> {
    if json.is_null() {
        return Err("nullPayload".to_string());
    }
    unsafe { CStr::from_ptr(json) }
        .to_str()
        .map(str::to_string)
        .map_err(|_| "invalidUtf8".to_string())
}

/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
unsafe fn set_extra_scan_paths_from_c(json: *const c_char) -> Result<serde_json::Value, String> {
    let raw = unsafe { json_arg(json) }?;
    set_extra_scan_paths(&raw)
}

/// The scan-root setter (security review R1). Validates into a candidate,
/// captures a context from it, and commits registry, context and generation
/// together only if the capture succeeded; a failure changes nothing.
fn set_extra_scan_paths(raw: &str) -> Result<serde_json::Value, String> {
    let _setter = ROOTS_SETTER.lock().unwrap_or_else(|p| p.into_inner());
    let candidate =
        extra_scan_paths::parse(raw, user_home_dir().as_deref()).map_err(str::to_string)?;
    apply_scan_roots(candidate.registry)?;
    Ok(candidate.report)
}

/// Capture a context from `registry`, then commit registry, context and the
/// next generation together, then clear every scan cache. Caller holds
/// `ROOTS_SETTER`. A capture failure commits nothing.
fn apply_scan_roots(
    registry: std::collections::BTreeMap<String, Vec<PathBuf>>,
) -> Result<(), String> {
    let resolved = capture_process_context(
        registry.clone(),
        &cursor_takeover(),
        user_scanner_settings::opencode_db_paths(),
    )
        .map_err(|_| "sourceContextUnavailable".to_string())?;
    commit_process_context(resolved, || extra_scan_paths::commit(registry));
    Ok(())
}

/// The one commit for a re-captured process context: under the cell lock,
/// `commit_inputs` stores what the context was captured from, the cell gets
/// the context and the next generation; then every scan cache is cleared,
/// because cached graph and window reads do not check the generation.
/// Caller holds `ROOTS_SETTER`.
fn commit_process_context(
    resolved: tokscale_core::ResolvedLocalSourceContext,
    commit_inputs: impl FnOnce(),
) {
    {
        let mut cell = lock_context_cell();
        commit_inputs();
        let next = ROOT_GENERATION.load(Ordering::SeqCst).wrapping_add(1);
        *cell = Some((next, Arc::new(resolved)));
        ROOT_GENERATION.store(next, Ordering::SeqCst);
    }
    invalidate_scan_caches();
}

/// W5 recheck: recompute the Cursor takeover from the sync registry and the
/// files, and when it differs from the one the process context carries,
/// re-capture and commit through `commit_process_context`. Returns the
/// takeover now in effect and whether it changed. Called at every
/// `tb_set_cursor_sync` (the caller re-applies its stored answer at launch,
/// so launch is a recheck point) and at every `tb_cursor_sync` status, after
/// the walk.
///
/// Lock order (V-2b): takes `ROOTS_SETTER`, so it must never run while
/// `cursor_sync`'s `IN_FLIGHT` or its commit lock is held; the takeover is
/// computed here with neither held. A failed capture commits nothing.
fn recheck_cursor_takeover() -> (cursor_sync::Takeover, bool) {
    let _setter = ROOTS_SETTER.lock().unwrap_or_else(|p| p.into_inner());
    let computed = cursor_sync::current_takeover(user_home_dir().as_deref());
    let held = cursor_takeover();
    if computed == held {
        return (computed, false);
    }
    let Ok(resolved) = capture_process_context(
        extra_scan_paths::snapshot(),
        &computed,
        user_scanner_settings::opencode_db_paths(),
    ) else {
        return (held, false);
    };
    commit_process_context(resolved, || {
        *CURSOR_TAKEOVER
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = computed.clone();
    });
    (computed, true)
}

/// Test seam: install already-validated roots through the setter's commit
/// path, so a POSIX fixture (which the drive-path rule refuses) can exercise
/// the same capture, commit, generation and cache clears on macOS.
#[cfg(test)]
pub(crate) fn apply_scan_roots_for_test(
    registry: std::collections::BTreeMap<String, Vec<PathBuf>>,
) -> Result<(), String> {
    let _setter = ROOTS_SETTER.lock().unwrap_or_else(|p| p.into_inner());
    apply_scan_roots(registry)
}

/// Replace the registry of extra Claude config directories
/// (`CLAUDE_CONFIG_DIR`-isolated accounts) with a JSON array of absolute drive
/// paths, e.g. `["C:\\Users\\me\\.claude-work"]`. Full-replace: `[]`
/// clears every extra account. Each registered directory becomes its own
/// Claude quota card on the next `tb_agent_usage`, with the login in
/// `<dir>\.credentials.json` and no other; once expired, that login is renewed
/// and written back to the same file. A removed directory's cached state is
/// dropped here.
///
/// Success data is `{"registeredCount":N,"rejected":[{"index":i,"reason":code}]}`.
/// Every error and reason is a fixed code (`nullPayload`, `invalidUtf8`,
/// `invalidJson`; `empty`, `unsupportedPath`, `rootDirectory`,
/// `invalidComponent`, `homeDirectory`, `defaultConfigDir`, `primaryScanRoot`,
/// `duplicate`, `limitExceeded`); the input is never echoed. Reads
/// `<home>\.cc-mirror` once (`claude_config_dirs::register`). On an error
/// envelope the registry is unchanged.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_claude_config_dirs(json: *const c_char) -> *mut c_char {
    guarded("tb_set_claude_config_dirs", || {
        envelope(unsafe { set_claude_config_dirs_from_c(json) })
    })
}

/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
unsafe fn set_claude_config_dirs_from_c(json: *const c_char) -> Result<serde_json::Value, String> {
    let raw = unsafe { json_arg(json) }?;
    set_claude_config_dirs(&raw)
}

/// The config-dir setter. The registry commit and the in-memory purge are
/// `replace_claude_config_dirs`, unchanged; only after it succeeds does the
/// root generation move, because the primary window's exclusions depend on
/// these directories. The process context is not re-captured (config dirs do
/// not change the process scan); an empty cell stays empty and only the
/// atomic moves (W4b lazy-fill rule). An `Err` moves nothing.
fn set_claude_config_dirs(raw: &str) -> Result<serde_json::Value, String> {
    let _setter = ROOTS_SETTER.lock().unwrap_or_else(|p| p.into_inner());
    let result = agent_usage::replace_claude_config_dirs(|| claude_config_dirs::set_from_json(raw))
        .map_err(str::to_string)?;
    bump_after_config_dirs_commit();
    Ok(result)
}

/// The config-dir setter's half after a successful registry commit. Caller
/// holds `ROOTS_SETTER`.
fn bump_after_config_dirs_commit() {
    #[cfg(test)]
    GENERATION_AT_CONFIG_DIR_COMMIT.store(ROOT_GENERATION.load(Ordering::SeqCst), Ordering::SeqCst);
    {
        let mut cell = lock_context_cell();
        let next = ROOT_GENERATION.load(Ordering::SeqCst).wrapping_add(1);
        if let Some((generation, _)) = cell.as_mut() {
            *generation = next;
        }
        ROOT_GENERATION.store(next, Ordering::SeqCst);
    }
    // Every gated cache, not only the window: the bump also gates the graph
    // and the tail, and a refresh in flight across it is dropped, so a stale
    // pre-refresh graph must not stay cached and keep being served.
    invalidate_scan_caches();
}

/// Test seam: install config directories through the setter's commit path
/// (registry replace + purge, then the generation bump and cache clears),
/// skipping only the drive-path rule, so a POSIX fixture can register one on
/// macOS (the twin of `apply_scan_roots_for_test`).
#[cfg(test)]
pub(crate) fn apply_config_dirs_for_test(dirs: Vec<String>) {
    let _setter = ROOTS_SETTER.lock().unwrap_or_else(|p| p.into_inner());
    agent_usage::replace_claude_config_dirs(|| {
        Ok::<_, ()>(((), claude_config_dirs::commit_for_test(dirs)))
    })
    .unwrap();
    bump_after_config_dirs_commit();
}

/// Whether `{"candidate": "<dir>", "existing": ["<dir>", ...]}` (the saved
/// list before the candidate) would add a working extra Claude account:
/// success data `{"reason": null}` or `{"reason": "<code>"}`: the config
/// setter's code for that position (any of `tb_set_claude_config_dirs`'s
/// reasons), else the scan setter's for the account's `projects` and
/// `transcripts`: `defaultConfigDir` (under the primary's `<home>\.claude`)
/// or `overlappingRoot` (at, under or above a root of an account already in
/// the list) (`claude_config_dirs::validate`).
/// Lets Settings refuse a path before saving it without re-implementing the
/// rule. Changes no registry and reads only `<home>\.cc-mirror`, never the
/// candidate; errors are fixed codes (`nullPayload`, `invalidUtf8`,
/// `invalidJson`); the input is never echoed.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_validate_claude_config_dir(json: *const c_char) -> *mut c_char {
    guarded("tb_validate_claude_config_dir", || {
        envelope(unsafe { validate_claude_config_dir_from_c(json) })
    })
}

/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
unsafe fn validate_claude_config_dir_from_c(
    json: *const c_char,
) -> Result<serde_json::Value, String> {
    #[derive(serde::Deserialize)]
    struct Request {
        candidate: String,
        existing: Vec<String>,
    }
    let raw = unsafe { json_arg(json) }?;
    let request: Request = serde_json::from_str(&raw).map_err(|_| "invalidJson".to_string())?;
    let reason = claude_config_dirs::validate(
        &request.candidate,
        &request.existing,
        user_home_dir().as_deref(),
    );
    Ok(serde_json::json!({ "reason": reason }))
}

/// Replace the registry of credential reads the user has agreed to (see the
/// `keychain_consent` module doc). `json` is `{"<public-client-id>": true|false}`,
/// e.g. `{"grok-bot":true,"cursor":true}`; full-replace (`{}` clears every
/// grant). Success data is `{"grantedCount":N,"rejectedCount":M}`; an id not
/// wired to the registry (`grok-bot`, `cursor`) is counted as rejected and
/// never stored. Errors are fixed codes (`nullPayload`, `invalidUtf8`,
/// `invalidJson`); the input is never echoed and on an error nothing changed.
///
/// On Windows this is the only gate in front of the credential reads DPAPI
/// would otherwise make silently. Without the `grok-bot` grant `tb_agent_usage`
/// publishes the Grok Bot card with `source == "keychain-consent"` and never
/// reads its `Local State`; without the `cursor` grant `cursor_sync` refuses a
/// sealed Cursor sign-in with `keychain_consent` and never opens Cursor's
/// `Local State`. The registry is in-memory and starts empty every launch; the
/// caller re-applies both stored answers (one composed payload).
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_keychain_consent(json: *const c_char) -> *mut c_char {
    guarded("tb_set_keychain_consent", || {
        envelope(unsafe { set_keychain_consent_from_c(json) })
    })
}

/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
unsafe fn set_keychain_consent_from_c(json: *const c_char) -> Result<serde_json::Value, String> {
    if json.is_null() {
        return Err("nullPayload".to_string());
    }
    let raw = unsafe { CStr::from_ptr(json) }
        .to_str()
        .map_err(|_| "invalidUtf8".to_string())?;
    keychain_consent::set_from_json(raw)
}

/// Test seam: the generation observed right after the config-dir registry
/// commit and before the bump. Equal to the pre-call generation iff the bump
/// comes after the commit (W4b ordering rule).
#[cfg(test)]
pub(crate) static GENERATION_AT_CONFIG_DIR_COMMIT: AtomicU64 = AtomicU64::new(u64::MAX);

/// Replace the process-wide registry of captured Antigravity accounts. `json`
/// is `[{"key":"<64 lowercase hex>","label":"<display label>"}]`, full-replace
/// semantics (`[]` clears it). Each entry is fetched as its own Antigravity
/// card after the primary, with `accountKey` = `key`. Success data is
/// `{"registeredCount":N,"rejected":[{"index":i,"reason":"..."}]}`; an entry is
/// rejected when it is not an object with string `key` and `label`, when its
/// key is not `^[0-9a-f]{64}$`, or when it repeats a key. Malformed JSON is the
/// error `invalid_accounts_json` and leaves the registry unchanged. The
/// registry holds no secret; the credentials live in Credential Manager.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_antigravity_accounts(json: *const c_char) -> *mut c_char {
    guarded("tb_set_antigravity_accounts", || {
        envelope(unsafe { set_antigravity_accounts_from_c(json) })
    })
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

/// Bind agy's current account for the next agent-usage fetches (plan E).
/// `json` is `{"key":"<64 lowercase hex>","marker":"<agy login marker>"}` to
/// set, or NULL / `{"key":null}` to clear. `marker` is exactly what
/// `tb_antigravity_login_marker` returns for a present login (a non-zero
/// FILETIME in decimal); `"absent"` is refused. Success data is
/// `{"bound":true|false}`. Any other input clears the binding first, then
/// fails with one fixed code (`invalid_binding_json`, `invalid_key`,
/// `invalid_marker`); the input is never echoed. Read only while Tiers 2 and
/// 3 are both on, and only when it names a registered captured account and
/// agy's live login marker, read before the fetch, equals it. That account
/// is then fetched first, and the primary Antigravity card's OAuth route
/// (reached only after agy, and the local IDE route when on, have failed) is
/// replaced by that account's result only when all of these hold at the
/// decision point: (a) Tiers 2 and 3 are both still on (read again there);
/// (b) the OAuth route ended in a Terminal failure (a success, or a Transient
/// failure, passes through unchanged, and a Transient keeps its own
/// last-good); (c) agy's login marker read there equals the one read before
/// the fetch (an absent or unreadable marker never matches); (d) the captured
/// account's own raw result is a success with at least one quota window (not
/// a last-good stand-in). The replacement has source `"oauth"`, carries the
/// marker, and has no cache binding. Holds no secret.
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

/// Allow or forbid the primary Antigravity card's OAuth routes (Tier 2,
/// macOS #596/#605): `oauth_creds.json`, token refresh, OAuth client scan and
/// Google's Code Assist endpoints, and, with Tier 3 also on, the bound
/// captured-account substitution and its agy login-marker read. It does not
/// gate the `agy` CLI (Tier 0), which Tier 2 follows. `json` is
/// `{"allowed":true|false}`; NULL turns them off. Off is the default of every
/// process. Success data is `{"allowed":true|false}`. Any other input turns
/// the routes off first, then fails with `invalid_remote_fallback_json`; the
/// input is never echoed.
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

/// Allow or forbid the primary Antigravity card's local IDE route (Tier 1):
/// finding the IDE's `language_server` process and calling its loopback RPC.
/// When on, it is tried first, and `agy` only when it misses (when off, `agy`
/// is first). `json` is `{"allowed":true|false}`; NULL turns it off,
/// which is every process's default. Success data is `{"allowed":true|false}`.
/// Any other input turns it off first, then fails with
/// `invalid_local_ide_rpc_json`; the input is never echoed.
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

/// Allow or forbid Antigravity captured accounts (Tier 3): capture, automatic
/// capture, per-account polling and (with Tier 2 also on) the bound
/// substitution. Off, `tb_antigravity_capture` and
/// `tb_antigravity_auto_capture` fail with `captured_accounts_disabled` and
/// each registered account is a paused card; `tb_antigravity_remove` and
/// `tb_antigravity_account_presence` are not gated. `json` is
/// `{"allowed":true|false}`; NULL turns it off, which is every process's
/// default. Success data is `{"allowed":true|false}`. Any other input turns it
/// off first, then fails with `invalid_captured_accounts_enabled_json`; the
/// input is never echoed.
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

/// Copy agy's current Google login into a Syrtis-owned Credential Manager
/// generic credential (target `com.nyanako.tokenbar.antigravity-account:<key>`,
/// persist local machine). Reads agy's credential (`gemini:antigravity-unified`,
/// else the older `gemini:antigravity`) once and never writes it, starts no
/// process, and proves the token with a refresh at Google. With a stored
/// `id_token`, the client named by its `aud` is used, the secrets found next
/// to that client id tried until one is accepted; any
/// other refusal, a non-OAuth answer included, is `refresh_rejected` (every
/// secret answering invalid_client or unauthorized_client is
/// `oauth_client_rejected`). For agy
/// 1.4.x's credential (no `id_token`, only `id_token_email`), the clients
/// found in agy's files (agy.exe's first) are tried in turn until one
/// succeeds; only an OAuth error answer (a JSON object with an `error` code)
/// moves on, while a 2xx without `access_token` stops with
/// `invalid_credential_format` (even if it carries an `error` field) and a non-OAuth answer (non-JSON, a JSON
/// non-object, or a non-2xx object without `error`) with
/// `refresh_unreachable`. Both stop on a transport failure
/// (`refresh_unreachable`), which includes HTTP 429 and 5xx answers even with
/// an OAuth `error` body. It writes only when that response carries an
/// `id_token` whose `aud` is the client used and that names agy's account:
/// agy's stored `sub`, or, for agy 1.4.x, an `email` equal to
/// `id_token_email` ignoring ASCII case (`account_mismatch` otherwise,
/// `invalid_credential_format` when there is no usable `id_token`). The key
/// is derived from Google's `sub`. Success data is
/// `{"key":"<64 hex>","label":"<email or fallback>"}`, the label being
/// Google's email, else agy's local one. The error text is
/// exactly one fixed code: `agy_not_signed_in`, `agy_login_unreadable`,
/// `agy_login_missing_identity`, `oauth_client_not_found`,
/// `oauth_client_rejected`, `refresh_rejected`, `refresh_unreachable`,
/// `account_mismatch`, `invalid_credential_format`, `keychain_write_failed`
/// (the macOS vocabulary, kept for both platforms), or
/// `captured_accounts_disabled` while Tier 3 is off
/// (`tb_set_antigravity_captured_accounts_enabled`), before anything is read.
/// Blocking (network): call off the UI thread. Does not register the account; the caller adds
/// `{key,label}` to its list and calls `tb_set_antigravity_accounts`.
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

/// agy's login marker for automatic capture: the `LastWritten` FILETIME of
/// its credential (`gemini:antigravity-unified`, else `gemini:antigravity`) as
/// a decimal string, or `"absent"` when agy has no login. Success data is
/// `{"marker":"..."}`; an unreadable credential is the error
/// `marker_unavailable`. The blob is zeroed unread.
#[no_mangle]
pub extern "C" fn tb_antigravity_login_marker() -> *mut c_char {
    guarded("tb_antigravity_login_marker", || {
        envelope(
            agent_antigravity::login_marker()
                .map(|marker| serde_json::json!({ "marker": marker }))
                .ok_or_else(|| "marker_unavailable".to_string()),
        )
    })
}

/// One automatic capture of agy's current login, run by the app once per
/// login-marker change while automatic capture is on. `removed_keys_json` is
/// a JSON array of the keys the user removed (`["<64 hex>", ...]`); an account
/// whose key is listed is never written: with agy's stored `id_token` it is
/// skipped before any request, while agy 1.4.x's credential (no `id_token`)
/// names its account only in Google's answer, so it is skipped after the
/// token was refreshed with each candidate client until one succeeded, and
/// before the write. Success data is
/// `{"status":"captured"|"unchanged","key":"<64 hex>","label":"..."}` or
/// `{"status":"skipped_removed"}`. `unchanged` means a Syrtis credential
/// already holds this refresh token (its own key's, or, for agy 1.4.x, any
/// registered account's not in the removed keys): nothing was scanned,
/// requested or written. `captured` requires Google's refresh response to
/// pass the checks of `tb_antigravity_capture` (`account_mismatch` for
/// another account or client, `invalid_credential_format` when there is no
/// usable `id_token`). The error is one fixed code: the
/// `tb_antigravity_capture` codes (except `agy_not_signed_in`), plus
/// `not_signed_in` (agy has no credential), `paused` (agy's credential read
/// failed any other way), `invalid_removed_keys`, and
/// `captured_accounts_disabled` while Tier 3 is off, before agy's credential
/// is read. Blocking (network): call
/// off the UI thread. Does not register the account.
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

/// Delete one captured account's Credential Manager credential and its
/// in-memory access token. `key` must be `^[0-9a-f]{64}$`, otherwise
/// `invalid_key` and Credential Manager is not called; only targets under
/// `com.nyanako.tokenbar.antigravity-account:` can be deleted. A credential
/// that is already gone counts as removed. Never revokes the token at Google.
/// Success data is `{"removed":true}`; errors are `invalid_key` or
/// `keychain_delete_failed`. Does not change the registry. Not gated by
/// Tier 3: removal stays available with captured accounts off.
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
            Some(key) => agent_antigravity::remove(key)
                .map(|()| serde_json::json!({ "removed": true }))
                .map_err(|error| error.code().to_string()),
            None => Err(agent_antigravity::CaptureError::InvalidKey
                .code()
                .to_string()),
        })
    })
}

/// Whether a captured account's Credential Manager credential exists on this
/// PC, for the one-time move of Antigravity settings out of the roaming
/// profile (slice W item 13). Existence only: the blob is zeroed in the OS
/// allocation and never copied, and only a `CRED_PERSIST_LOCAL_MACHINE`
/// credential counts. Success data is `{"presence":"present"|"absent"|"failed"}`;
/// an invalid or NULL key is `absent` without a Credential Manager call, and
/// `failed` is a read that failed other than "not found". Blocking: call it
/// off the UI thread with a time limit.
///
/// # Safety
/// `key` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_antigravity_account_presence(key: *const c_char) -> *mut c_char {
    guarded("tb_antigravity_account_presence", || {
        let key = if key.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(key) }.to_str().ok()
        };
        let presence = key.map_or(
            agent_antigravity::ItemPresence::Absent,
            agent_antigravity::captured_item_presence,
        );
        envelope(Ok(serde_json::json!({ "presence": presence.code() })))
    })
}

/// Configure Cursor desktop sync (see the `cursor_sync` module doc). `json`
/// is `{"enabled":bool,"cliTakeoverConfirmed":bool,"profiles":[{"id","root"}]}`
/// (`profiles` optional, each id an uppercase UUID, each root an added
/// `--user-data-dir` folder); any other key (a `dir` included) is
/// `invalidJson`. Rust chooses every Syrtis dir (Plan W1): the default
/// profile's `<%APPDATA%>\com.nyanako.tokenbar[.secure]\cursor-cache[.secure]`,
/// added profiles under the local
/// `<%LOCALAPPDATA%>\com.nyanako.tokenbar[.secure]\cursor-profiles[.secure]`
/// (WB5). Full replace, in-memory, default off: the caller re-applies it at
/// launch. Success data is `{"enabled","dir","profilesDir","profiles":[{"id"}],
/// "rejected":[{"index","reason"}],"cliTakeoverConfirmed","removedFiles":N,
/// "cleanupFailed","cleanupFailedProfiles"}`: `profiles` lists `default` then
/// each registered added id (never a root), `rejected` the refused roots by
/// index (the rest register). An off push is accepted whatever its
/// profiles and deletes Syrtis usage files from every existing candidate dir
/// (default and added) without creating any. An on push removes our files
/// from profile dirs no longer listed (non-fatal, `cleanupFailed`). Errors
/// are fixed codes: `nullPayload`, `invalidUtf8`, `invalidJson`,
/// `tooManyProfiles`, `invalidProfileId`, `storageUnavailable` (enabling), and
/// on any of these the registry keeps only profiles the refused input also
/// lists (WB3); `cleanupFailed` (disabling: sync IS off and the takeover
/// removed, but a Syrtis usage file could not be deleted, W7). Rechecks the
/// takeover (W5).
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_set_cursor_sync(json: *const c_char) -> *mut c_char {
    guarded("tb_set_cursor_sync", || {
        envelope(unsafe { json_arg(json) }.and_then(|raw| set_cursor_sync(&raw)))
    })
}

fn set_cursor_sync(raw: &str) -> Result<serde_json::Value, String> {
    let result = cursor_sync::set_from_json(raw);
    // Also after an error: `cleanupFailed` has already turned sync off, and a
    // refused push may have dropped profiles.
    recheck_cursor_takeover();
    result
}

/// Test-support builds only (`--features test-support`, never the shipping
/// DLL): `tb_set_cursor_sync` against caller-chosen roaming and local data
/// parents, so the C# seam test can push production JSON without touching
/// the real `%APPDATA%` / `%LOCALAPPDATA%`. Both must be absolute paths.
///
/// # Safety
/// Each argument must be NULL or a valid NUL-terminated string.
#[cfg(feature = "test-support")]
#[no_mangle]
pub unsafe extern "C" fn tb_test_set_cursor_sync(
    json: *const c_char,
    roaming: *const c_char,
    local: *const c_char,
) -> *mut c_char {
    guarded("tb_test_set_cursor_sync", || {
        let base = |raw: *const c_char| {
            unsafe { json_arg(raw) }
                .ok()
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .ok_or_else(|| "invalidBase".to_string())
        };
        envelope((|| {
            let bases = cursor_sync::Bases {
                roaming: Some(base(roaming)?),
                local: Some(base(local)?),
            };
            let result = cursor_sync::set_with_bases(&unsafe { json_arg(json) }?, &bases);
            recheck_cursor_takeover();
            result
        })())
    })
}

/// Turn the Cursor quota provider on or off: `{"enabled":bool}`. Success
/// data is `{"enabled":bool}`. In-memory and off at every launch, so the
/// caller re-applies the user's choice before the first `tb_agent_usage`.
/// Fail-closed: NULL, invalid UTF-8, bad JSON or a missing / non-bool
/// `enabled` turns it off and returns the error `cursor_quota_invalid` (one
/// code for every bad input, as macOS; the input is never echoed). Every
/// call, on or off, also drops the Cursor cards' last-good cache.
/// While off, the `cursor` provider reads no Cursor login database, opens no
/// `Local State` and sends no request (`agent_cursor::fetch_all_with`).
/// Turned off during a poll, that poll sends nothing more and returns no
/// Cursor rows, also when it goes off while other providers are still being
/// fetched (`agent_usage::run_with` reads it again before publishing). While
/// on, a plaintext sign-in is used as stored (the default profile, and added
/// sync profiles while Cursor sync is on); a sealed one is opened only while
/// Cursor sync is on, its profile is configured with the same id and folder
/// its login was read from and the `cursor` consent
/// (`tb_set_keychain_consent`) is given, read again before each request,
/// else its card has `source: "cursor-needs-key"`. Requests go only to
/// https://cursor.com.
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

/// Add-time check for a Cursor profile folder (CMP-W item 2), validate-only:
/// nothing is committed. `json` is `{"root":"X:\\...","existing":["..."]}`;
/// data is `{"accepted":bool,"reason":code|null}`, never a path. Reasons:
/// `tooManyProfiles`, the `normalize` codes (`empty`, `unsupportedPath`,
/// `rootDirectory`, `invalidComponent`), `notFixedDrive` (checked before any
/// I/O on the folder), `cursorDefault` (Cursor's own folder) and `duplicate`
/// (a listed folder), both by folded path or by directory identity. Metadata
/// only: no database is opened. Errors: `nullPayload`, `invalidUtf8`,
/// `invalidJson`.
///
/// # Safety
/// `json` must be NULL or a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn tb_validate_cursor_profile(json: *const c_char) -> *mut c_char {
    guarded("tb_validate_cursor_profile", || {
        envelope(unsafe { json_arg(json) }.and_then(|raw| cursor_sync::validate_from_json(&raw)))
    })
}

/// Run one Cursor desktop sync round now, every profile in turn. Blocking
/// (SQLite reads + network, up to 45 min for the whole round): never call on
/// the UI thread. `user_initiated` is the round's mode (`SyncMode::from_i32`):
/// `0` = background (the timer; the Full Sync budget while a profile that
/// could write a file has none, then 3 min per profile, at most 20 min; a
/// profile whose last round was a duplicate, not signed in or refused does not
/// count); `1` = Full Sync (15 min per profile, at most 45 min, the whole
/// history; what any non-zero value meant before); `2` = Quick Sync (the same
/// budget cap; per account, the last 3 days merged into its own
/// stored file; a profile with no file of its own, or whose 3-day first page
/// reads as Billing V2, runs Full); any other value = Full. The sealed
/// sign-in rule does not depend on the mode. Single-flight: a call made while one
/// runs waits for it and returns its status. Success data is
/// `{"state":"ok|partial|expired|notSignedIn|offline|error|disabled|cliPresent",
/// "events":N,"lastSuccessMs":ms|null,"changed":bool,"reason"?:"<fixed code>",
/// "profiles":[{"id","state","events","lastSuccessMs","reason"?,"duplicateOf"?}],
/// "cleanupFailedProfiles":["<id>"]}` (a profile one of whose files of ours
/// could not be deleted this round: a duplicate's other-account file, or a
/// superseded file after a commit; it can be `"default"`, the default
/// profile's id, which is not a stored profile):
/// `state`/`reason` are the headline (`ok` when every profile is `ok` or
/// `duplicate`, else the first other state, a `notSignedIn` profile ignored
/// while another synced); `changed` = some profile's usage file content
/// changed (new bytes written, or a usage file removed; not an orphan temp,
/// not a rewrite of the same bytes); a
/// profile's `duplicate` names the earlier profile that covered the same
/// account (`duplicateOf`), never the account. After the walk the takeover is
/// rechecked (W5); `cliPresent` (no reason) = a profile synced but CLI
/// Cursor files exist and the takeover is not confirmed, so reports read the
/// CLI's files.
#[no_mangle]
pub extern "C" fn tb_cursor_sync(user_initiated: i32) -> *mut c_char {
    guarded("tb_cursor_sync", || {
        envelope(Ok(cursor_sync_then_recheck(|| {
            cursor_sync::sync_now(cursor_sync::SyncMode::from_i32(user_initiated))
        })))
    })
}

/// `sync` holds and releases `cursor_sync`'s single-flight lock; the recheck
/// runs after it returns (V-2b).
fn cursor_sync_then_recheck(
    sync: impl FnOnce() -> (serde_json::Value, bool),
) -> serde_json::Value {
    let (status, changed) = sync();
    let (takeover, recaptured) = recheck_cursor_takeover();
    if changed && !recaptured {
        // Same takeover, new file content: no stale graph or window may stay.
        invalidate_scan_caches();
    }
    cursor_sync::status_for(status, &takeover)
}

/// Whether Cursor desktop's `state.vscdb` exists (the app's one-time notice,
/// W6/W-10): `{"present":bool}`. Metadata only; nothing in it is read.
#[no_mangle]
pub extern "C" fn tb_cursor_present() -> *mut c_char {
    guarded("tb_cursor_present", || {
        let present = cursor_desktop::state_db_path()
            .is_some_and(|path| cursor_desktop::is_present(&path));
        envelope(Ok(serde_json::json!({ "present": present })))
    })
}

/// The four dashboard payloads with the usage of paired producers folded in
/// (`remote_pages`), Windows only. Each takes, besides the existing
/// arguments, `devices_json` (`{"local": bool, "peers": ["<64 hex producer
/// static>", …]}`, at least one source, at most 16 peers, none twice),
/// `timezone` (an IANA identifier, which must be the zone the local rows are
/// computed in, this process's own: it is not checked, because the IANA name
/// of that zone is not known here; one the engine's bundled tzdb does not
/// accept is not an error: `ok` with every producer row `incompatible`, and
/// nothing is sent) and `mode`
/// (`cached`: the local part and each producer's last good body, no
/// connection; `refresh`: each selected producer is pulled). Success data is
/// the existing payload plus `devices`, `duplicateWarning`, `saturated` and
/// `remoteRangeLimited`. With only `local` selected the data is the existing
/// entry point's, byte for byte, plus those four keys. Malformed
/// `devices_json` or `mode`, or a NULL / non-UTF-8 `timezone`: `invalid`;
/// the local source selected and no process source context:
/// `sourceContextUnavailable` (a producers-only page never captures it). A
/// panic is `panic`. Blocking: a `refresh` waits for each selected
/// producer's pull; call on a background thread.
#[cfg(windows)]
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
            // Only a page that selects the local source reads (and captures)
            // the process source context: producers alone never need it.
            let context = if selection.local {
                Some(LocalSourceContext::process().map_err(|error| error.to_string())?)
            } else {
                None
            };
            body(&Call {
                agent: &AGENT,
                context: context.as_ref(),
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
        unsafe {
            page(
                "tb_graph_devices",
                year,
                none,
                devices_json,
                timezone,
                mode,
                remote_pages::graph,
            )
        }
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
        unsafe {
            page(
                "tb_model_report_devices",
                year,
                none,
                devices_json,
                timezone,
                mode,
                remote_pages::models,
            )
        }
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
        unsafe {
            page(
                "tb_hourly_report_devices",
                year,
                clients,
                devices_json,
                timezone,
                mode,
                remote_pages::hourly,
            )
        }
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
        unsafe {
            page(
                "tb_agents_report_devices",
                year,
                clients,
                devices_json,
                timezone,
                mode,
                remote_pages::agents,
            )
        }
    }
}

/// The embedded remote-usage agent (`remote_agent.rs`), Windows only. Every
/// entry is **blocking** (a store commit, a listener restart, a scan hook or,
/// for `tb_remote_pair_poll`, up to the frozen 960 s poll window, with no
/// cancellation): call it on a background thread, never on the UI thread.
/// Every entry returns the usual envelope; `err` is a fixed class string
/// (`notRunning`, `invalid`, `unauthorized`, `expired`, `busy`, `unsafeState`,
/// `internal`, `unsupported`, `control`, `homeRequired` (test builds only),
/// `identityChanged`, the pairing classes of `pair_claim`/`pair_poll`, or
/// `panic`), never a path, token, Pair URL or address. A panic returns
/// `panic` without its text.
#[cfg(windows)]
mod remote_ffi {
    use super::{c_char, CStr};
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

    /// Start the agent over the product roots: the secure root below the
    /// LocalAppData known folder (`Nyanako\Syrtis Agent`) and the four scan
    /// roots from the process token's known folders (no environment
    /// variable). Sharing stays as stored (off on a new root, no listener
    /// unless a `bindHost` is stored). `home_override` must be NULL: Windows
    /// has no override home, so any other value is `unsupported` and nothing
    /// is opened. Already running with the same inputs: returns the status.
    /// Changed scan inputs: restarts with them, and the new inputs need the
    /// owner's scope approval. The same re-check runs every 5 minutes on its
    /// own (a hand edit of the tokscale `settings.json` has no setter); if
    /// the roots can no longer be read there, the agent stops. Success data
    /// is the `tb_remote_status` object. An error from building the inputs or
    /// starting the agent means no agent runs (inputs that cannot be built
    /// stop a running one); an error from reading the status, or
    /// `unsupported` for a non-NULL `home_override`, leaves a running agent as
    /// it was. Blocking.
    ///
    /// # Safety
    /// `home_override` must be NULL or a valid NUL-terminated string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_start(home_override: *const c_char) -> *mut c_char {
        run("tb_remote_start", || {
            if !home_override.is_null() {
                return Err("unsupported".into());
            }
            AGENT.start(app_make_inputs())
        })
    }

    /// Stop the agent (drops it; grants and sharing stay as stored). Data
    /// `{"running":false}`. Blocking.
    #[no_mangle]
    pub extern "C" fn tb_remote_stop() -> *mut c_char {
        run("tb_remote_stop", || AGENT.stop())
    }

    /// `{"running":false}`, or control `status` (`activeGrantCount`,
    /// `activeOfferCount`, `pendingCount`, `bindHost`, `bindPort`, `nodeLabel`,
    /// `sharingEnabled`, `lastScanAt`, `scanStatus`, `sourceFamilies`) plus
    /// `running`, `scopeApproved`, `listening` and `identityFingerprint`.
    /// Blocking.
    #[no_mangle]
    pub extern "C" fn tb_remote_status() -> *mut c_char {
        run("tb_remote_status", || AGENT.status())
    }

    /// Sharing on (non-zero) or off. Off revokes every active grant and
    /// cancels open offers and pending claims. Data `null`. Blocking.
    #[no_mangle]
    pub extern "C" fn tb_remote_sharing_set(enabled: i32) -> *mut c_char {
        run("tb_remote_sharing_set", || AGENT.sharing_set(enabled != 0))
    }

    /// Listen address and node label (NULL: none). Data: the status.
    /// Blocking.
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

    /// The agent's own scope disclosure (`home`, `configDir`, `dataDir`,
    /// `xdgDataHome`, `sourceCacheDir`, `extraScanPaths`,
    /// `excludedScanPaths`, `opencodeDbPaths`: the exact strings it hashed)
    /// plus `ownerInputsSha256`, `clients`, `envRootsSet` and `envRoots`
    /// (see `RemoteAgent::scope_disclosure`). Blocking.
    #[no_mangle]
    pub extern "C" fn tb_remote_scope_disclosure() -> *mut c_char {
        run("tb_remote_scope_disclosure", || AGENT.scope_disclosure())
    }

    /// Approve the disclosed scope with the digest the owner was shown;
    /// `invalid` (nothing written) unless it is the running agent's. Data
    /// `null`. Blocking.
    ///
    /// # Safety
    /// `digest` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_scope_approve(digest: *const c_char) -> *mut c_char {
        run("tb_remote_scope_approve", || {
            AGENT.scope_approve(unsafe { text(digest) }?)
        })
    }

    /// Data `{expiresAt, offerId, pairUrl}`. The Pair URL is a secret.
    /// Blocking.
    #[no_mangle]
    pub extern "C" fn tb_remote_offer_create(ttl_seconds: i64) -> *mut c_char {
        run("tb_remote_offer_create", || AGENT.offer_create(ttl_seconds))
    }

    /// Data `null`. Blocking.
    ///
    /// # Safety
    /// `offer_id` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_offer_cancel(offer_id: *const c_char) -> *mut c_char {
        run("tb_remote_offer_cancel", || {
            AGENT.offer_cancel(unsafe { text(offer_id) }?)
        })
    }

    /// Data `[{expiresAt, pendingId, sasCode}]`. Blocking.
    #[no_mangle]
    pub extern "C" fn tb_remote_pending_list() -> *mut c_char {
        run("tb_remote_pending_list", || AGENT.pending_list())
    }

    /// Approve one pending claim, by its `pendingId`, after the owner
    /// confirmed the SAS. Data `null`. Blocking.
    ///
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

    /// Reject one pending claim, by its `pendingId`. Data `null`. Blocking.
    ///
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

    /// Data `[{grantId, peerFingerprint, createdAt, expiresAt, state}]`;
    /// `state` is `active`, `superseded`, `revoked` or `expired`. Blocking.
    #[no_mangle]
    pub extern "C" fn tb_remote_grants() -> *mut c_char {
        run("tb_remote_grants", || AGENT.grants())
    }

    /// Data `null`. Blocking.
    ///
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
    /// Blocking (a state read).
    ///
    /// # Safety
    /// `pair_url` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_pair_destination(pair_url: *const c_char) -> *mut c_char {
        run("tb_remote_pair_destination", || {
            AGENT.pair_destination(unsafe { text(pair_url) }?)
        })
    }

    /// Data `{handle, sas, expiresAt, producerFingerprint}`. Blocking (it
    /// connects to the producer).
    ///
    /// # Safety
    /// `pair_url` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_pair_claim(pair_url: *const c_char) -> *mut c_char {
        run("tb_remote_pair_claim", || {
            AGENT.pair_claim(unsafe { text(pair_url) }?)
        })
    }

    /// Blocking (up to the frozen 960 s poll window, no cancellation): never
    /// on the UI thread. Data `{producerStatic, fingerprint, expiresAt}`;
    /// `identityChanged` when the agent was restarted on another identity
    /// meanwhile (nothing is written).
    #[no_mangle]
    pub extern "C" fn tb_remote_pair_poll(handle: i64) -> *mut c_char {
        run("tb_remote_pair_poll", || {
            AGENT.pair_poll(u64::try_from(handle).map_err(|_| "invalid")?)
        })
    }

    /// Data `[{producerStatic, fingerprint, nodeLabel, host, port, createdAt,
    /// expiresAt, state}]`; `nodeLabel` is the name the producer last sent.
    /// Blocking.
    #[no_mangle]
    pub extern "C" fn tb_remote_peers() -> *mut c_char {
        run("tb_remote_peers", || AGENT.peers())
    }

    /// Forget one producer and delete its receiver cache entries. Data
    /// `null`. Blocking.
    ///
    /// # Safety
    /// `producer_static` must be a valid NUL-terminated UTF-8 string.
    #[no_mangle]
    pub unsafe extern "C" fn tb_remote_peer_remove(producer_static: *const c_char) -> *mut c_char {
        run("tb_remote_peer_remove", || {
            AGENT.peer_remove(unsafe { text(producer_static) }?)
        })
    }
}

/// Write to disk what live-tail ticks left in memory (they save at most every
/// few minutes), then what `HOLD_SOURCES` keeps, for the first scan of the next
/// launch. Call before the process exits.
#[no_mangle]
pub extern "C" fn tb_flush_caches() {
    let _ = std::panic::catch_unwind(|| {
        tokscale_core::flush_pending_cache_writes();
        tokscale_core::save_held_sources();
    });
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
mod tests {
    use super::*;
    use std::sync::{LazyLock, Mutex};
    use usage_tail::UsageTailer;

    static GRAPH_CACHE_TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
    const LOCAL_FIRST_CHILD_HOME: &str = "TB_TEST_LOCAL_FIRST_CHILD_HOME";

    fn test_context(label: &str) -> LocalSourceContext {
        let home = std::env::temp_dir().join(format!(
            "tokenbar-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        LocalSourceContext::capture(Some(home), false, tokscale_core::ScannerSettings::default())
            .unwrap()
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
    fn local_source_context_builders_preserve_filters() {
        let context = test_context("source-context-options");
        let year = Some("2026".to_string());
        let clients = Some(vec!["claude".to_string(), "codex".to_string()]);

        let report = context.report_options(year.clone(), clients.clone());
        let parse = context.parse_options(year.clone(), clients.clone());

        assert_eq!(report.year, year);
        assert_eq!(parse.year, year);
        assert_eq!(report.clients, clients);
        assert_eq!(parse.clients, clients);
        assert!(!context.resolved().use_env_roots());
    }

    /// Read a heap JSON pointer into an owned String and free it — the test-side
    /// equivalent of Swift's `decode`/`tb_free`.
    unsafe fn take(p: *mut c_char) -> String {
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { tb_free(p) };
        s
    }

    /// The Cursor quota C entry, off and invalid payloads only (no test turns
    /// the process switch on): NULL, bad UTF-8 and a non-bool `enabled` are the
    /// one fixed code with the switch off; `{"enabled":false}` succeeds.
    #[test]
    fn set_cursor_quota_entry_is_fail_closed() {
        let call = |payload: Option<&[u8]>| {
            let raw = payload.map(|bytes| {
                let mut bytes = bytes.to_vec();
                bytes.push(0);
                bytes
            });
            let ptr = raw
                .as_ref()
                .map_or(std::ptr::null(), |bytes| bytes.as_ptr().cast::<c_char>());
            let json = unsafe { take(tb_set_cursor_quota(ptr)) };
            serde_json::from_str::<serde_json::Value>(&json).unwrap()
        };
        let off = call(Some(br#"{"enabled":false}"#));
        assert_eq!(off["ok"], true);
        assert_eq!(off["data"]["enabled"], false);
        let bad_payloads: [Option<&[u8]>; 3] =
            [None, Some(&b"\xff"[..]), Some(&br#"{"enabled":"yes"}"#[..])];
        for bad in bad_payloads {
            let result = call(bad);
            assert_eq!(result["ok"], false, "{bad:?}");
            assert_eq!(result["err"], "cursor_quota_invalid", "{bad:?}");
        }
        assert!(!agent_cursor::quota_enabled());
    }

    /// The C entry the app's consent store calls: the exact payloads it sends
    /// grant and clear the registry; NULL and bad UTF-8 are fixed codes.
    #[test]
    fn set_keychain_consent_entry_grants_clears_and_rejects() {
        let _guard = keychain_consent::TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        keychain_consent::reset_for_test();
        let call = |payload: &[u8]| {
            let raw = CString::new(payload).unwrap();
            let json = unsafe { take(tb_set_keychain_consent(raw.as_ptr())) };
            serde_json::from_str::<serde_json::Value>(&json).unwrap()
        };
        assert_eq!(call(br#"{"grok-bot":true}"#)["ok"], true);
        assert!(keychain_consent::allowed("grok-bot"));
        assert_eq!(call(b"{}")["data"]["grantedCount"], 0);
        assert!(!keychain_consent::allowed("grok-bot"));
        assert_eq!(call(b"\xff")["err"], "invalidUtf8");
        let null = unsafe { take(tb_set_keychain_consent(std::ptr::null())) };
        assert!(null.contains("nullPayload"), "{null}");
        keychain_consent::reset_for_test();
    }

    #[test]
    fn source_context_identity_envelope_uses_exact_grammar_from_explicit_context() {
        let context = test_context("source-context-identity");
        let expected = context.resolved().identity_string();
        let json = unsafe {
            take(source_context_id_envelope(|| {
                Ok(context.resolved().identity_string())
            }))
        };
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let identity = value["data"].as_str().unwrap();

        assert_eq!(value["ok"], true);
        assert_eq!(identity, expected);
        assert_eq!(identity.len(), 68);
        assert!(identity.starts_with("sc1:"));
        assert!(identity[4..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')));
    }

    #[test]
    fn source_context_identity_failure_and_panic_are_exactly_redacted() {
        let failure = unsafe {
            take(source_context_id_envelope(|| {
                Err(tokscale_core::SourceContextUnavailable)
            }))
        };
        let panic = unsafe {
            take(source_context_id_envelope(|| {
                std::panic::resume_unwind(Box::new("injected source-context panic"))
            }))
        };

        assert_eq!(failure, r#"{"err":"sourceContextUnavailable","ok":false}"#);
        assert_eq!(panic, failure);
    }

    /// The remote-route switch round-trips with the exact envelopes; a bad
    /// input or NULL leaves it off, and the input is never echoed.
    #[test]
    fn antigravity_remote_fallback_round_trips_and_fails_closed() {
        let _guard = agent_antigravity::GATES_TEST_LOCK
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
    }

    /// The Tier 1 and Tier 3 switches round-trip with the exact envelopes; a
    /// bad input or NULL leaves each off, and the input is never echoed.
    #[test]
    fn antigravity_tier_switches_round_trip_and_fail_closed() {
        let _guard = agent_antigravity::GATES_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let on = CString::new(r#"{"allowed":true}"#).unwrap();
        let off = CString::new(r#"{"allowed":false}"#).unwrap();
        let bad = CString::new(r#"{"allowed":"CANARY"}"#).unwrap();

        let s = unsafe { take(tb_set_antigravity_local_ide_rpc(on.as_ptr())) };
        assert_eq!(s, r#"{"data":{"allowed":true},"ok":true}"#);
        assert!(agent_antigravity::local_ide_rpc_allowed());
        let s = unsafe { take(tb_set_antigravity_local_ide_rpc(bad.as_ptr())) };
        assert_eq!(s, r#"{"err":"invalid_local_ide_rpc_json","ok":false}"#);
        assert!(!agent_antigravity::local_ide_rpc_allowed());
        unsafe { take(tb_set_antigravity_local_ide_rpc(on.as_ptr())) };
        let s = unsafe { take(tb_set_antigravity_local_ide_rpc(off.as_ptr())) };
        assert_eq!(s, r#"{"data":{"allowed":false},"ok":true}"#);
        unsafe { take(tb_set_antigravity_local_ide_rpc(on.as_ptr())) };
        let s = unsafe { take(tb_set_antigravity_local_ide_rpc(std::ptr::null())) };
        assert_eq!(s, r#"{"data":{"allowed":false},"ok":true}"#);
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
        unsafe { take(tb_set_antigravity_captured_accounts_enabled(on.as_ptr())) };
        let s = unsafe { take(tb_set_antigravity_captured_accounts_enabled(off.as_ptr())) };
        assert_eq!(s, r#"{"data":{"allowed":false},"ok":true}"#);
        unsafe { take(tb_set_antigravity_captured_accounts_enabled(on.as_ptr())) };
        let s = unsafe { take(tb_set_antigravity_captured_accounts_enabled(std::ptr::null())) };
        assert_eq!(s, r#"{"data":{"allowed":false},"ok":true}"#);
        assert!(!agent_antigravity::captured_accounts_allowed());
        // `tb_antigravity_capture` / `_auto_capture` are not called here: a
        // mutated gate would make them read the real agy login. The refusal
        // is pinned on a fake in
        // `agent_antigravity::tests::the_captured_gate_blocks_every_entry_point_before_any_io`.
    }

    /// The Antigravity account exports validate their input before any
    /// Credential Manager call or request, and answer with fixed codes only.
    #[test]
    fn antigravity_account_exports_return_fixed_codes_and_validate_before_any_io() {
        let _guard = agent_antigravity::CAPTURED_ACCOUNTS_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = agent_antigravity::captured_key("sub-a");
        let json = CString::new(format!(r#"[{{"key":"{key}","label":"a@example.com"}}]"#)).unwrap();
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
        // one fixed code with no echo (the module tests cover every code and
        // that each clears first).
        let s = unsafe { take(tb_set_antigravity_binding(std::ptr::null())) };
        assert_eq!(s, r#"{"data":{"bound":false},"ok":true}"#);
        let bound = CString::new(format!(r#"{{"key":"{key}","marker":"134037498000000000"}}"#)).unwrap();
        let s = unsafe { take(tb_set_antigravity_binding(bound.as_ptr())) };
        assert_eq!(s, r#"{"data":{"bound":true},"ok":true}"#);
        let bad = CString::new(r#"{"key":"SENTINEL","marker":"1"}"#).unwrap();
        let s = unsafe { take(tb_set_antigravity_binding(bad.as_ptr())) };
        assert_eq!(s, r#"{"err":"invalid_key","ok":false}"#);
        assert!(agent_antigravity::antigravity_binding().is_none());
        let not_utf8 = CString::new(vec![b'{', 0xff, b'}']).unwrap();
        let s = unsafe { take(tb_set_antigravity_binding(not_utf8.as_ptr())) };
        assert_eq!(s, r#"{"err":"invalid_binding_json","ok":false}"#);
        let clear = CString::new(r#"{"key":null}"#).unwrap();
        let s = unsafe { take(tb_set_antigravity_binding(clear.as_ptr())) };
        assert_eq!(s, r#"{"data":{"bound":false},"ok":true}"#);

        // A NULL or malformed key is refused before Credential Manager is called.
        let s = unsafe { take(tb_antigravity_remove(std::ptr::null())) };
        assert_eq!(s, r#"{"err":"invalid_key","ok":false}"#);
        for bad in [
            format!("{} x", &key[..56]),
            "gemini:antigravity".to_string(),
            "gemini:antigravity-unified".to_string(),
        ] {
            let bad = CString::new(bad).unwrap();
            let s = unsafe { take(tb_antigravity_remove(bad.as_ptr())) };
            assert_eq!(s, r#"{"err":"invalid_key","ok":false}"#);
        }

        // The migration probe: a NULL or malformed key is absent before
        // Credential Manager is called.
        let s = unsafe { take(tb_antigravity_account_presence(std::ptr::null())) };
        assert_eq!(s, r#"{"data":{"presence":"absent"},"ok":true}"#);
        for bad in ["gemini:antigravity", "gemini:antigravity-unified"] {
            let bad = CString::new(bad).unwrap();
            let s = unsafe { take(tb_antigravity_account_presence(bad.as_ptr())) };
            assert_eq!(s, r#"{"data":{"presence":"absent"},"ok":true}"#);
        }

        // A NULL or non-array removed list is refused before agy's credential is read.
        let s = unsafe { take(tb_antigravity_auto_capture(std::ptr::null())) };
        assert_eq!(s, r#"{"err":"invalid_removed_keys","ok":false}"#);
        let bad = CString::new(r#"{"k":1}"#).unwrap();
        let s = unsafe { take(tb_antigravity_auto_capture(bad.as_ptr())) };
        assert_eq!(s, r#"{"err":"invalid_removed_keys","ok":false}"#);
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
    #[allow(clippy::undocumented_unsafe_blocks)]
    fn local_first_is_cache_isolated_in_both_call_orders_and_validates_abi_year() {
        if let Some(root) = std::env::var_os(LOCAL_FIRST_CHILD_HOME) {
            run_local_first_fixture(std::path::Path::new(&root));
            return;
        }

        let root = std::env::temp_dir().join(format!(
            "tokenbar-ffi-local-first-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(root.join("tmp")).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("tests::local_first_is_cache_isolated_in_both_call_orders_and_validates_abi_year")
            .arg("--exact")
            .env_clear()
            .env(LOCAL_FIRST_CHILD_HOME, &root)
            .env("HOME", &root)
            .env("TMPDIR", root.join("tmp"))
            .env("TOKSCALE_CONFIG_DIR", root.join("tokscale-config"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("TOKSCALE_PRICING_CACHE_ONLY", "1")
            .status()
            .unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(status.success(), "isolated local-first fixture failed");
    }

    #[allow(clippy::undocumented_unsafe_blocks)]
    fn run_local_first_fixture(root: &std::path::Path) {
        assert_eq!(std::env::var_os("HOME").as_deref(), Some(root.as_os_str()));
        let _lock = GRAPH_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        GRAPH_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();

        // Best-effort first populates the authoritative cache; local-first must
        // neither hit it nor change its payload.
        let best_effort = unsafe { take(tb_graph(std::ptr::null())) };
        assert!(best_effort.contains(r#""ok":true"#), "{best_effort}");
        let cached_after_best_effort = GRAPH_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get("")
            .cloned()
            .expect("best-effort graph should populate its cache");
        let local_first = unsafe { take(tb_graph_local_first(std::ptr::null())) };
        assert!(local_first.contains(r#""ok":true"#), "{local_first}");
        assert!(
            local_first.contains(r#""pricingMode":"localOnly""#),
            "{local_first}"
        );
        assert_eq!(
            GRAPH_CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get("")
                .cloned(),
            Some(cached_after_best_effort)
        );

        // Reverse order: local-first computes an empty fixture without creating
        // an authoritative cache entry, then the legacy path still can create it.
        GRAPH_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        let local_first_first = unsafe { take(tb_graph_local_first(std::ptr::null())) };
        assert!(
            local_first_first.contains(r#""ok":true"#),
            "{local_first_first}"
        );
        assert!(GRAPH_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty());
        let _best_effort_after = unsafe { take(tb_graph(std::ptr::null())) };
        assert!(GRAPH_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(""));

        let invalid_year = std::ffi::CString::new("26").unwrap();
        let invalid = unsafe { take(tb_graph_local_first(invalid_year.as_ptr())) };
        assert!(invalid.contains(r#""ok":false"#), "{invalid}");
        assert!(invalid.contains("invalid year filter"), "{invalid}");

        GRAPH_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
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
    fn block_on_shared_runtime_works_both_outside_and_nested_in_tokio() {
        assert_eq!(block_on_shared_runtime(async { 7_u32 }), Ok(7));
        let nested = RUNTIME.block_on(async { block_on_shared_runtime(async { 42_u32 }) });
        assert_eq!(nested, Ok(42));
    }

    #[test]
    fn graph_cache_evicts_oldest_entry_at_cap() {
        let mut cache: HashMap<String, GraphCacheEntry> = HashMap::new();
        let base = Instant::now();
        insert_graph_cache_entry(
            &mut cache,
            "2024".to_string(),
            (GraphStamp::at(base), 1, Arc::new("a".to_string())),
            2,
        );
        insert_graph_cache_entry(
            &mut cache,
            "2025".to_string(),
            (GraphStamp::at(base + Duration::from_secs(1)), 2, Arc::new("b".to_string())),
            2,
        );
        insert_graph_cache_entry(
            &mut cache,
            "2026".to_string(),
            (GraphStamp::at(base + Duration::from_secs(2)), 3, Arc::new("c".to_string())),
            2,
        );
        assert_eq!(cache.len(), 2);
        assert!(!cache.contains_key("2024"), "oldest entry must be evicted");
        assert!(cache.contains_key("2025"));
        assert!(cache.contains_key("2026"));
    }

    #[test]
    fn graph_cache_keeps_the_graph_whose_compute_started_later() {
        let mut cache: HashMap<String, GraphCacheEntry> = HashMap::new();
        let first = Instant::now();
        let at = |started: u64, good_at: u64| GraphStamp {
            started: first + Duration::from_millis(started),
            good_at: first + Duration::from_millis(good_at),
        };
        // The older one took longer, and was found unchanged after the newer
        // one had started.
        let (newer, older) = (at(1, 2), at(0, 3));
        let mut insert = |stamp, token| {
            insert_graph_cache_entry(
                &mut cache,
                "2026".to_string(),
                (stamp, token, Arc::new(String::new())),
                2,
            );
            cache["2026"].1
        };
        assert_eq!(insert(newer, 2), 2);
        assert_eq!(insert(older, 1), 2);
        // The other order: a compute that started later replaces it.
        assert_eq!(insert(at(2, 2), 3), 3);
    }

    /// syrtis #636: the low total of a scan that could not read a file was kept
    /// for as long as the file itself did not change.
    #[test]
    fn a_graph_of_an_unreadable_source_is_not_kept_past_its_age() {
        const CHILD_HOME: &str = "TOKENBAR_UNREADABLE_CHILD_HOME";
        if let Some(root) = std::env::var_os(CHILD_HOME) {
            run_unreadable_source_fixture(std::path::Path::new(&root));
            return;
        }

        // A process of its own: the second scan needs the cache entry of the
        // first, and other tests point this one at another cache folder.
        let root = std::env::temp_dir().join(format!(
            "tokenbar-ffi-unreadable-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(root.join("tmp")).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("tests::a_graph_of_an_unreadable_source_is_not_kept_past_its_age")
            .arg("--exact")
            .env_clear()
            .env(CHILD_HOME, &root)
            .env("HOME", &root)
            .env("TMPDIR", root.join("tmp"))
            .env("TMP", root.join("tmp"))
            .env("TEMP", root.join("tmp"))
            .env("TOKSCALE_CONFIG_DIR", root.join("tokscale-config"))
            .env("TOKSCALE_PRICING_CACHE_ONLY", "1")
            .status()
            .unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(status.success(), "isolated unreadable-source fixture failed");
    }

    /// Makes reading `path` fail until the returned value is dropped; its
    /// metadata stays readable.
    #[cfg(windows)]
    fn make_unreadable(path: &std::path::Path) -> impl Sized {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    }

    #[cfg(unix)]
    fn make_unreadable(path: &std::path::Path) -> impl Sized {
        use std::os::unix::fs::PermissionsExt;
        struct Restore(PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
            }
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        Restore(path.to_path_buf())
    }

    fn run_unreadable_source_fixture(root: &std::path::Path) {
        let home = root.join("home");
        let project = home.join(".claude").join("projects").join("p");
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join("s.jsonl");
        let turn = |n: u32| {
            format!(
                r#"{{"type":"assistant","timestamp":"2026-10-01T10:00:0{n}.000Z","requestId":"r{n}","message":{{"id":"m{n}","model":"claude-sonnet-4-5","usage":{{"input_tokens":10,"output_tokens":1}}}}}}"#
            ) + "\n"
        };
        let context =
            LocalSourceContext::capture(Some(home), false, tokscale_core::ScannerSettings::default())
                .unwrap();
        let total = |graph: serde_json::Value| graph["summary"]["totalTokens"].as_i64().unwrap();
        let token = || GRAPH_CACHE.lock().unwrap()[""].1;

        std::fs::write(&path, turn(1)).unwrap();
        let one = total(graph_compute(&context, "").unwrap());
        assert!(one > 0 && token() != NO_TOKEN);
        // A compute's age is counted from its end, its order from its start.
        let stamp = GRAPH_CACHE.lock().unwrap()[""].0;
        assert!(stamp.good_at > stamp.started, "{stamp:?}");

        std::fs::write(&path, turn(1) + &turn(2)).unwrap();
        let unreadable = {
            let _held = make_unreadable(&path);
            total(graph_compute(&context, "").unwrap())
        };
        assert_eq!(unreadable, one);
        // What `tb_graph` does with an entry past its age.
        let next = graph_cached(&context, "", Duration::ZERO)
            .unwrap_or_else(|| graph_compute(&context, "").unwrap());
        assert_eq!(total(next), 2 * one);
    }

    #[test]
    fn graph_value_wrappers_unwrap_preserialized_envelope_data() {
        let _lock = GRAPH_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        GRAPH_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();

        let context = test_context("graph-value-wrappers");
        let computed = graph_compute(&context, "").expect("graph_compute should succeed");
        assert!(computed.is_object(), "expected unwrapped data object");
        assert!(
            computed.get("ok").is_none(),
            "graph_compute must unwrap envelope data, not return outer ok wrapper"
        );
        assert!(computed.get("summary").is_some());
        assert!(computed.get("meta").is_some());

        // Populate a cache entry under the current generation and verify graph_cached unwraps it.
        let envelope =
            Arc::new(serialize_ok_envelope(&computed).expect("serialize envelope"));
        GRAPH_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert("2099".to_string(), (GraphStamp::at(Instant::now()), 0, envelope));
        let cached = graph_cached(&context, "2099", Duration::from_secs(60))
            .expect("graph_cached should hit freshly inserted entry");
        assert_eq!(cached, computed);

        GRAPH_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}
