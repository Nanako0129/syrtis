//! Schema-4 provider-neutral quota pace history transaction.
//!
//! The schema counter and the `v3` in the store's filename are two different
//! numbers: the filename names the store family and was fixed when the store
//! was introduced, while `HISTORY_SCHEMA_VERSION` is the shape of what is
//! inside it and is now `4`.
//!
//! The locked v3 transaction owns sampling, cycle-aware retention, migration,
//! and the coherent historical evaluator. Provider adapters resolve identity
//! and duration, then call the APIs here; no provider fetch lives in this module.

#![allow(dead_code)]

use crate::agent_account_scope::HistoryScope;
use crate::agent_quota_duration::{
    self, observe_reset, valid_duration, DurationEvidence, DurationResolution, DurationSource,
    DurationUnavailableReason, ObservedState,
};
use fs2::FileExt as _;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
#[cfg(all(test, unix))]
use std::io::Write as _;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

pub(crate) const HISTORY_SCHEMA_VERSION: u32 = 4;
/// The version this store shipped as from v1.10.0 through v1.13.3, which is
/// every version that has written the file. `migrate_store_to_current` upgrades
/// it in memory on load; see `load_store_at_with_mode`.
pub(crate) const HISTORY_SCHEMA_VERSION_V3: u32 = 3;
/// `v3` in these names is the store *family*, fixed when the file was
/// introduced — not its schema version. The version lives in
/// `HISTORY_SCHEMA_VERSION` and in the file's own `schemaVersion` field. A v4
/// store is read from and written to these same paths; renaming them would
/// strand every existing file.
pub(crate) const HISTORY_FILE_NAME: &str = "quota-pace-history-v3.json";
pub(crate) const HISTORY_LOCK_FILE_NAME: &str = "quota-pace-v3.lock";
pub(crate) const LEGACY_V2_FILE_NAME: &str = "codex-weekly-history-v2.json";
/// Floor for `phase_bucket_count`, and the count every window used to get.
pub(crate) const PHASE_BUCKET_COUNT: usize = 48;
/// The only factor `phase_bucket_count` may apply to the floor. Whole, so the
/// finer grid nests inside the coarser one and no existing sample can change
/// which cell it shares — see `phase_bucket_count`.
pub(crate) const PHASE_BUCKET_MULTIPLE: usize = 4;
/// Ceiling for `phase_bucket_count`, and what a long window actually gets.
pub(crate) const MAX_PHASE_BUCKET_COUNT: usize = PHASE_BUCKET_COUNT * PHASE_BUCKET_MULTIPLE;
pub(crate) const GRID_POINT_COUNT: usize = 169;
/// How many samples one transaction may drop to make a store writable again.
///
/// A store can become invalid through no fault of the sample being recorded:
/// `normalize_reset` and `sample_key` derive their quantum from a sample's own
/// `duration_seconds`, so a series holding both a contract duration and a
/// learned one is bucketed two ways, and a set that was valid can stop being
/// valid the moment eviction changes it. Refusing the write leaves the history
/// permanently unwritable and every window reporting "history unavailable",
/// which is what #370 measured.
///
/// The floor of the allowance, not the whole of it: `repair_drop_allowance`
/// takes the larger of this and `MAX_REPAIR_DROP_PERCENT` of the series. It
/// exists so a short series, where a percentage rounds to nothing, still has a
/// workable allowance.
pub(crate) const MAX_REPAIR_DROPS_PER_TRANSACTION: usize = 8;

/// The share of one series a repair may drop. 2% keeps the measured #370 case
/// inside the allowance (39 of 5815 samples, 0.67%) while still refusing the
/// failure this bound exists for: shredding a history to force a write through.
/// Raise it only against a measurement, never to make a particular store pass.
pub(crate) const MAX_REPAIR_DROP_PERCENT: usize = 2;

pub(crate) const MAX_SERIES: usize = 512;
pub(crate) const MAX_SAMPLES: usize = 65_536;
pub(crate) const MAX_SAMPLES_PER_CYCLE: usize = PHASE_BUCKET_COUNT;
pub(crate) const MIN_COMPLETE_BUCKETS: usize = 6;
pub(crate) const MAX_PHASE_GAP: f64 = 0.30;
pub(crate) const RETENTION_MIN_SECONDS: i64 = 56 * 86_400;
pub(crate) const RETENTION_MAX_SECONDS: i64 = 400 * 86_400;
pub(crate) const RETENTION_MIN_CYCLES: usize = 8;

/// How many groups retention keeps purely as a record — ones
/// `retention_cycle_descriptor` refuses, so no curve will ever be fitted to
/// them.
///
/// Its own budget, separate from `retention_limits`' cycle count, so a record
/// can never evict a cycle the model would have used. The floor rather than
/// the cap: a record earns its place by being recent and substantial, not by
/// being one of a long history, and the cases this exists for — a reset the
/// provider revised, a window whose tail a write outage swallowed — arrive one
/// or two at a time.
pub(crate) const RETENTION_RECORD_GROUPS: usize = RETENTION_MIN_CYCLES;
pub(crate) const RETENTION_MAX_CYCLES: usize = 128;

/// How long the quota polls keep their changes in memory. Saving rewrites the
/// whole file (5.6 MB for 37,000 readings), and every poll changes at least a
/// time stamp: saved each time, that was 19 KB/s, or 90 KB/s with a window open.
/// Only a process that ends without [`save_unsaved_history`] loses the readings
/// of this time. Each poll checks it, and they come every five minutes, so
/// nothing waits much longer than a quarter of an hour.
const SAVE_AFTER_SECONDS: i64 = 14 * 60;

/// When a transaction saves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Saving {
    /// Everything that is unsaved, now.
    All,
    /// Its own changes now. Without any, what is unsaved goes on waiting.
    Changes,
    /// Nothing before it has waited for [`SAVE_AFTER_SECONDS`].
    Later,
}
pub(crate) const RUNOUT_THRESHOLD_PERCENT: f64 = 100.0 - 1e-9;
pub(crate) const EPSILON: f64 = 1e-9;

#[derive(Debug, Clone, PartialEq, Eq)]
struct HistoryFileFingerprint {
    canonical_path: PathBuf,
    dev: u64,
    ino: u64,
    len: u64,
    mtime_ns: i128,
    ctime_ns: i128,
}

#[derive(Debug)]
struct CachedHistoryStore {
    fingerprint: HistoryFileFingerprint,
    /// Structurally validated (`validate_store == true`), migrated to
    /// `HISTORY_SCHEMA_VERSION`, after `drop_unplaceable_samples`, and BEFORE
    /// any `repair_store_at` clock repair (`SEC-S1-1`).
    store: Store,
    /// Whether `drop_unplaceable_samples` dropped samples when this file was
    /// loaded from disk, preserved so a subsequent no-op write transaction
    /// still performs housekeeping write-back (`SEC-S1-1`).
    dropped_on_load: bool,
    /// When the first change was made that `store` has and the file does not
    /// (see [`SAVE_AFTER_SECONDS`]). `fingerprint` is then still that of the
    /// file the change was made on: if another process writes it, its version
    /// wins and the change is gone.
    unsaved_since: Option<i64>,
}

struct OpenedRegularFile {
    file: File,
    metadata: fs::Metadata,
    permissions_tightened: bool,
}

struct OpenedReadonlyRegularFile {
    file: File,
    metadata: fs::Metadata,
}

enum DiskLoadOutcome {
    Missing,
    Quarantined,
    Loaded {
        store: Store,
        dropped_on_load: bool,
        fingerprint: Option<HistoryFileFingerprint>,
    },
}

#[cfg(unix)]
const OPEN_NOFOLLOW_NONBLOCK: i32 = {
    #[cfg(target_os = "macos")]
    {
        // macOS `<sys/fcntl.h>`: O_NOFOLLOW (0x0100) | O_NONBLOCK (0x0004)
        0x0100 | 0x0004
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        // Linux x86_64 `<asm-generic/fcntl.h>`: O_NOFOLLOW (0x20000) | O_NONBLOCK (0x0800)
        0x20000 | 0x0800
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        // Linux aarch64 `<asm/fcntl.h>`: O_NOFOLLOW (0o100000 = 0x8000) | O_NONBLOCK (0o4000 = 0x0800)
        0x8000 | 0x0800
    }
    #[cfg(not(any(
        target_os = "macos",
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64")
    )))]
    {
        compile_error!(
            "OPEN_NOFOLLOW_NONBLOCK flags must be verified and declared for this Unix target"
        )
    }
};

static HISTORY_PROCESS_LOCK: LazyLock<Mutex<Option<CachedHistoryStore>>> =
    LazyLock::new(|| Mutex::new(None));
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
thread_local! {
    static SAVE_CALL_COUNT: Cell<u64> = const { Cell::new(0) };
    static PARSE_CALL_COUNT: Cell<u64> = const { Cell::new(0) };
}

fn lock_history_cache<'a>(
    cache: &'a Mutex<Option<CachedHistoryStore>>,
) -> std::sync::MutexGuard<'a, Option<CachedHistoryStore>> {
    match cache.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            *guard = None;
            cache.clear_poison();
            guard
        }
    }
}

#[cfg(unix)]
fn verified_file_fingerprint(
    path: &Path,
    file_meta: &fs::Metadata,
) -> Option<HistoryFileFingerprint> {
    use std::os::unix::fs::MetadataExt as _;

    let canonical_path = fs::canonicalize(path).ok()?;
    let canonical_meta = fs::symlink_metadata(&canonical_path).ok()?;
    if !canonical_meta.file_type().is_file() || !same_file(file_meta, &canonical_meta) {
        return None;
    }
    let mtime_ns = i128::from(file_meta.mtime())
        .saturating_mul(1_000_000_000)
        .saturating_add(i128::from(file_meta.mtime_nsec()));
    let ctime_ns = i128::from(file_meta.ctime())
        .saturating_mul(1_000_000_000)
        .saturating_add(i128::from(file_meta.ctime_nsec()));
    Some(HistoryFileFingerprint {
        canonical_path,
        dev: file_meta.dev(),
        ino: file_meta.ino(),
        len: file_meta.len(),
        mtime_ns,
        ctime_ns,
    })
}

#[cfg(not(unix))]
fn verified_file_fingerprint(
    _path: &Path,
    _file_meta: &fs::Metadata,
) -> Option<HistoryFileFingerprint> {
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StorageMode {
    System,
    Generic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryError {
    StorageUnavailable,
    LockOpen,
    LockAcquire,
    LockRelease,
    Read,
    Corrupt,
    CorruptQuarantine,
    InvalidSeriesKey,
    StoreCapacity,
    Serialize,
    AtomicSave,
}

impl std::fmt::Display for HistoryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::StorageUnavailable => "quota pace storage is unavailable",
            Self::LockOpen => "quota pace lock could not be opened",
            Self::LockAcquire => "quota pace lock could not be acquired",
            Self::LockRelease => "quota pace lock could not be released",
            Self::Read => "quota pace history could not be read",
            Self::Corrupt => "quota pace history is corrupt and was quarantined",
            Self::CorruptQuarantine => "quota pace history could not be quarantined",
            Self::InvalidSeriesKey => "quota pace series key is invalid",
            Self::StoreCapacity => "quota pace history store capacity is exhausted",
            Self::Serialize => "quota pace history could not be serialized",
            Self::AtomicSave => "quota pace history could not be saved atomically",
        })
    }
}

impl std::error::Error for HistoryError {}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SeriesKey {
    pub(crate) provider_id: String,
    pub(crate) account_scope: String,
    pub(crate) window_key: String,
}

impl SeriesKey {
    /// The scope argument is a `HistoryScope`, never an `AccountScope`: a key
    /// that outlives a credential rotation cannot be derived from the credential.
    /// The persisted field name stays `accountScope` because renaming it would
    /// orphan every record already on disk, and no migration renames fields —
    /// the version-4 upgrade adds `QuotaSample.plan` and touches nothing else.
    pub(crate) fn new(
        provider_id: impl Into<String>,
        history_scope: &HistoryScope,
        window_key: impl Into<String>,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            account_scope: history_scope.as_str().to_string(),
            window_key: window_key.into(),
        }
    }

    /// Rebuild a key from strings already persisted in the store. This is not
    /// choosing a scope, so it deliberately does not go through `HistoryScope`;
    /// giving `HistoryScope` a string constructor would reopen the hole `new`
    /// closes.
    fn from_stored_parts(provider_id: &str, account_scope: &str, window_key: &str) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            account_scope: account_scope.to_string(),
            window_key: window_key.to_string(),
        }
    }

    fn is_valid(&self) -> bool {
        !self.provider_id.trim().is_empty()
            && !self.account_scope.trim().is_empty()
            && !self.window_key.trim().is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SampleOrigin {
    LiveV3,
    ImportedV2,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct QuotaSample {
    pub(crate) reset_at: i64,
    pub(crate) duration_seconds: i64,
    pub(crate) duration_source: DurationSource,
    pub(crate) used_percent: f64,
    pub(crate) sampled_at: i64,
    pub(crate) origin: SampleOrigin,
    /// The subscription plan this sample was taken under. Always `None` for
    /// now: the field exists so the schema bump and its migration land once,
    /// ahead of the contract that decides where a plan value may be read from.
    /// `None` means "not recorded", never "no plan" — nothing may infer a
    /// value for a sample taken before this field existed, because a plan
    /// change in the user's past would be recorded as a fact that never
    /// happened, and no downstream check could tell.
    ///
    /// `default` covers v3 samples, which carry no key. Deliberately not
    /// `skip_serializing_if`: writing `"plan": null` is what makes a v4 file
    /// unreadable by a v3 build's `deny_unknown_fields`, which is a property
    /// the downgrade test pins rather than papers over.
    ///
    /// **This field must never enter `sample_key`.** Anything that changes
    /// that key's range is a data migration even when it looks like a
    /// constant: two samples the old range separated can collide under the
    /// new one, a duplicate key makes `validate_series` call the series
    /// corrupt, and the remedy is quarantining the whole file. A per-sample
    /// flaw then destroys every series. That is not hypothetical — it
    /// happened on this store when the phase-bucket count moved from a fixed
    /// 48 to a per-duration value, and 168 is not a multiple of 48 (see
    /// `PHASE_BUCKET_MULTIPLE`). Pooling by plan belongs in the consumer, not
    /// in the identity of a stored sample.
    #[serde(default)]
    pub(crate) plan: Option<Box<str>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SeriesState {
    pub(crate) provider_id: String,
    pub(crate) account_scope: String,
    pub(crate) window_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) active_reset_at: Option<i64>,
    pub(crate) last_activity_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rollover: Option<ObservedState>,
    pub(crate) samples: Vec<QuotaSample>,
}

impl SeriesState {
    fn new(key: &SeriesKey, now: i64) -> Self {
        Self {
            provider_id: key.provider_id.clone(),
            account_scope: key.account_scope.clone(),
            window_key: key.window_key.clone(),
            active_reset_at: None,
            last_activity_at: now,
            rollover: None,
            samples: Vec::new(),
        }
    }

    fn key(&self) -> SeriesKey {
        SeriesKey::from_stored_parts(&self.provider_id, &self.account_scope, &self.window_key)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Store {
    schema_version: u32,
    series: Vec<SeriesState>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryOutcome {
    Ready {
        duration_seconds: i64,
        source: DurationSource,
        sampled: bool,
    },
    LearningDuration,
    Unavailable(DurationUnavailableReason),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HistoricalPace {
    pub(crate) expected_percent: f64,
    pub(crate) eta_seconds: Option<f64>,
    pub(crate) will_last_to_reset: bool,
    pub(crate) run_out_probability: Option<f64>,
}

/// The one product-wide out-of-sample quality threshold shared by v3 and v2.
pub(crate) const EXPECTED_FIT_RMSE_PP: f64 = 6.0;
pub(crate) const TAIL_PHASE_THRESHOLD: f64 = 0.75;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FitPoint {
    pub(crate) phase: f64,
    pub(crate) bucket: usize,
    pub(crate) used_percent: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FitCycleInput {
    pub(crate) recency_weight: f64,
    pub(crate) points: Vec<FitPoint>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompletedFitResult {
    pub(crate) historical_curve: Vec<f64>,
    pub(crate) overall_rmse: f64,
    pub(crate) tail_rmse: Option<f64>,
    pub(crate) tail_cycle_count: usize,
    pub(crate) total_weight: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PartialFitResult {
    pub(crate) beta: f64,
    pub(crate) walk_forward_rmse: f64,
}

pub(crate) fn fit_quality(rmse: f64) -> Option<f64> {
    if !rmse.is_finite() || rmse < 0.0 || rmse > EXPECTED_FIT_RMSE_PP + EPSILON {
        return None;
    }
    Some((1.0 - rmse / 12.0).clamp(0.0, 1.0))
}

pub(crate) fn completed_blend_weight(fit_quality: f64, total_weight: f64) -> Option<f64> {
    if !fit_quality.is_finite()
        || !total_weight.is_finite()
        || !(0.0..=1.0).contains(&fit_quality)
        || total_weight <= EPSILON
    {
        return None;
    }
    let evidence_share = total_weight / (total_weight + 1.0);
    let weight = fit_quality * evidence_share;
    weight.is_finite().then_some(weight.clamp(0.0, 1.0))
}

pub(crate) fn partial_blend_weight(fit_quality: f64) -> Option<f64> {
    if !fit_quality.is_finite() || !(0.0..=1.0).contains(&fit_quality) {
        return None;
    }
    Some((0.5 * fit_quality).clamp(0.0, 0.5))
}

fn weighted_median(values: &[f64], weights: &[f64]) -> f64 {
    if values.len() != weights.len() || values.is_empty() {
        return 0.0;
    }
    let mut pairs = values
        .iter()
        .copied()
        .zip(weights.iter().copied().map(|weight| weight.max(0.0)))
        .collect::<Vec<_>>();
    pairs.sort_by(|lhs, rhs| lhs.0.total_cmp(&rhs.0));
    let total_weight = pairs.iter().map(|(_, weight)| *weight).sum::<f64>();
    if total_weight <= EPSILON {
        let mut sorted = values.to_vec();
        sorted.sort_by(f64::total_cmp);
        return sorted[sorted.len() / 2];
    }
    let threshold = total_weight / 2.0;
    let mut cumulative = 0.0;
    let fallback = pairs.last().map(|(value, _)| *value).unwrap_or(0.0);
    for (value, weight) in pairs {
        cumulative += weight;
        if cumulative >= threshold {
            return value;
        }
    }
    fallback
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MigrationOutcome {
    pub(crate) imported_samples: usize,
    pub(crate) skipped_samples: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct QuotaObservation {
    pub(crate) key: SeriesKey,
    pub(crate) reset_at: Option<i64>,
    pub(crate) used_percent: f64,
    pub(crate) provider: Option<DurationEvidence>,
    pub(crate) contract: Option<DurationEvidence>,
}

pub(crate) type BatchObservationResult =
    Result<(HistoryOutcome, Option<HistoricalPace>, usize), HistoryError>;

#[derive(Debug, Clone)]
pub(crate) struct ObservationBatchEntry {
    pub(crate) emitted_active_keys: Vec<SeriesKey>,
    pub(crate) observations: Vec<QuotaObservation>,
    pub(crate) now: i64,
}

pub(crate) type BatchEntryResult = Result<Vec<BatchObservationResult>, HistoryError>;

#[derive(Debug, Clone)]
enum PreparedObservation {
    Early(BatchObservationResult),
    Candidate(DurationResolution),
}

#[derive(Debug, Clone, Copy)]
struct ObservationAdmission {
    index: usize,
    resolution: DurationResolution,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyV2Sample {
    account_key: String,
    resets_at: i64,
    window_minutes: i64,
    used_percent: f64,
    sampled_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyV2Store {
    schema_version: u32,
    samples: Vec<LegacyV2Sample>,
}

#[derive(Debug)]
struct LoadedStore {
    store: Store,
    quarantined: bool,
    /// The loader changed the store it parsed: `drop_unplaceable_samples`
    /// dropped a sample or `repair_store_at` ran. A transaction saves when this
    /// is set even if its body changes nothing, so a repair reaches disk once
    /// instead of re-running on every load and leaving the file readable only
    /// by a build that repeats it (#207). The v3 → v4 version stamp does not
    /// set it; that upgrade stays lazy, see `migrate_store_to_current`.
    repaired: bool,
}

/// Record a provider-neutral quota observation in the production v3 store.
/// Account scope and stable window identity must already have been resolved by
/// the caller; this function never invents either value.
pub(crate) fn record_observation(
    key: SeriesKey,
    reset_at: Option<i64>,
    used_percent: f64,
    now: i64,
    provider: Option<DurationEvidence>,
    contract: Option<DurationEvidence>,
) -> Result<HistoryOutcome, HistoryError> {
    record_observation_and_evaluate(key, reset_at, used_percent, now, provider, contract)
        .map(|(outcome, _)| outcome)
}

/// Record and evaluate in one locked v3 transaction. Stage 4 provider adapters
/// use this entry point so the returned projection describes the same committed
/// store snapshot that accepted the observation.
pub(crate) fn record_observation_and_evaluate(
    key: SeriesKey,
    reset_at: Option<i64>,
    used_percent: f64,
    now: i64,
    provider: Option<DurationEvidence>,
    contract: Option<DurationEvidence>,
) -> Result<(HistoryOutcome, Option<HistoricalPace>), HistoryError> {
    let path = production_history_path().ok_or(HistoryError::StorageUnavailable)?;
    record_observation_at_path_and_evaluate_with_clock_and_mode(
        key,
        reset_at,
        used_percent,
        now,
        provider,
        contract,
        &path,
        StorageMode::System,
        unix_now,
    )
}

pub(crate) fn production_history_path() -> Option<PathBuf> {
    let preferred = dirs::data_dir()?.join("com.nyanako.tokenbar");
    let directory = preferred;
    Some(directory.join(HISTORY_FILE_NAME))
}

pub(crate) fn read_series_at_path(
    key: &SeriesKey,
    path: &Path,
    now: i64,
) -> Result<Option<SeriesState>, HistoryError> {
    read_series_at_path_with_mode(StorageMode::Generic, key, path, now)
}

pub(crate) fn read_series(key: &SeriesKey, now: i64) -> Result<Option<SeriesState>, HistoryError> {
    let path = production_history_path().ok_or(HistoryError::StorageUnavailable)?;
    read_series_at_path_with_mode(StorageMode::System, key, &path, now)
}

fn read_series_at_path_with_mode(
    mode: StorageMode,
    key: &SeriesKey,
    path: &Path,
    now: i64,
) -> Result<Option<SeriesState>, HistoryError> {
    read_series_at_path_with_cache(
        mode,
        key,
        path,
        now,
        &HISTORY_PROCESS_LOCK,
        verified_file_fingerprint,
    )
}

fn store_within_cache_bounds(store: &Store) -> bool {
    store.series.len() <= MAX_SERIES
        && store
            .series
            .iter()
            .try_fold(0usize, |acc, series| acc.checked_add(series.samples.len()))
            .is_some_and(|total| total <= MAX_SAMPLES)
}

fn read_series_at_path_with_cache(
    mode: StorageMode,
    key: &SeriesKey,
    path: &Path,
    now: i64,
    cache: &Mutex<Option<CachedHistoryStore>>,
    fingerprint_fn: impl Fn(&Path, &fs::Metadata) -> Option<HistoryFileFingerprint>,
) -> Result<Option<SeriesState>, HistoryError> {
    if !key.is_valid() {
        return Err(HistoryError::InvalidSeriesKey);
    }
    let directory = path.parent().ok_or(HistoryError::StorageUnavailable)?;
    ensure_real_directory_with_mode(mode, directory)
        .map_err(|_| HistoryError::StorageUnavailable)?;

    let mut cache_guard = lock_history_cache(cache);
    let lock_file = open_history_lock(mode, &directory.join(HISTORY_LOCK_FILE_NAME))?;
    let result = (|| -> Result<Option<SeriesState>, HistoryError> {
        let opened = match open_existing_owner_only_with_meta_and_mode(mode, path) {
            Ok(Some(opened)) => opened,
            Ok(None) => {
                *cache_guard = None;
                return Ok(None);
            }
            Err(_) => {
                cache_guard.take_if(|cached| cached.unsaved_since.is_none());
                return Err(HistoryError::Read);
            }
        };

        let probe_fp = (!opened.permissions_tightened)
            .then(|| fingerprint_fn(path, &opened.metadata))
            .flatten();
        if let (Some(fp), Some(cached)) = (probe_fp.as_ref(), cache_guard.as_ref()) {
            if cached.fingerprint == *fp {
                return Ok(if store_clock_valid(&cached.store, now) {
                    find_target_series(&cached.store, key).cloned()
                } else {
                    let repaired = repair_store_at(cached.store.clone(), now, now);
                    find_target_series(&repaired, key).cloned()
                });
            }
        }

        // Cache miss: clear stale entry before loading or quarantining (`SEC-S1-3`).
        *cache_guard = None;
        match load_from_opened_file(mode, path, opened, now, &fingerprint_fn)? {
            DiskLoadOutcome::Missing => Ok(None),
            DiskLoadOutcome::Quarantined => Err(HistoryError::Corrupt),
            DiskLoadOutcome::Loaded {
                mut store,
                dropped_on_load,
                fingerprint,
            } => {
                if let Some(fingerprint) = fingerprint.filter(|_| store_within_cache_bounds(&store))
                {
                    let clock_valid = store_clock_valid(&store, now);
                    shrink_store_for_cache(&mut store);
                    *cache_guard = Some(CachedHistoryStore {
                        fingerprint,
                        store,
                        dropped_on_load,
                        unsaved_since: None,
                    });
                    let cached = cache_guard
                        .as_ref()
                        .expect("just populated cached history store");
                    Ok(if clock_valid {
                        find_target_series(&cached.store, key).cloned()
                    } else {
                        let repaired = repair_store_at(cached.store.clone(), now, now);
                        find_target_series(&repaired, key).cloned()
                    })
                } else {
                    let store = if store_clock_valid(&store, now) {
                        store
                    } else {
                        repair_store_at(store, now, now)
                    };
                    Ok(find_target_series(&store, key).cloned())
                }
            }
        }
    })();

    let unlock = fs2::FileExt::unlock(&lock_file).map_err(|_| HistoryError::LockRelease);
    match (result, unlock) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Ok(series), Ok(())) => Ok(series),
    }
}

/// Import only the legacy Codex records bound to the account ID used by the
/// successful request. The caller supplies the already-resolved opaque history
/// scope — the same one the live recording path keys on, so imported samples
/// cannot land in a series the live path never touches again — and this API
/// never turns a legacy raw key into a v3 scope.
pub(crate) fn migrate_codex_v2(
    request_account_id: &str,
    history_scope: &HistoryScope,
    now: i64,
) -> Result<MigrationOutcome, HistoryError> {
    let Some(preferred) = dirs::data_dir().map(|directory| directory.join("com.nyanako.tokenbar"))
    else {
        return Err(HistoryError::StorageUnavailable);
    };
    let destination = preferred.clone();
    migrate_codex_v2_at_paths_with_clock_and_mode(
        request_account_id,
        history_scope,
        now,
        &preferred.join(LEGACY_V2_FILE_NAME),
        &destination.join(HISTORY_FILE_NAME),
        StorageMode::System,
        unix_now,
    )
}

pub(crate) fn migrate_codex_v2_at_paths(
    request_account_id: &str,
    history_scope: &HistoryScope,
    now: i64,
    v2_path: &Path,
    v3_path: &Path,
) -> Result<MigrationOutcome, HistoryError> {
    migrate_codex_v2_at_paths_with_clock_and_mode(
        request_account_id,
        history_scope,
        now,
        v2_path,
        v3_path,
        StorageMode::Generic,
        unix_now,
    )
}

fn migrate_codex_v2_at_paths_with_clock_and_mode(
    request_account_id: &str,
    history_scope: &HistoryScope,
    now: i64,
    v2_path: &Path,
    v3_path: &Path,
    mode: StorageMode,
    transaction_clock: impl FnOnce() -> i64,
) -> Result<MigrationOutcome, HistoryError> {
    migrate_codex_v2_at_paths_with_cache(
        request_account_id,
        history_scope,
        now,
        v2_path,
        v3_path,
        mode,
        transaction_clock,
        &HISTORY_PROCESS_LOCK,
        verified_file_fingerprint,
    )
}

#[allow(clippy::too_many_arguments)]
fn migrate_codex_v2_at_paths_with_cache(
    request_account_id: &str,
    history_scope: &HistoryScope,
    now: i64,
    v2_path: &Path,
    v3_path: &Path,
    mode: StorageMode,
    transaction_clock: impl FnOnce() -> i64,
    cache: &Mutex<Option<CachedHistoryStore>>,
    fingerprint_fn: impl Fn(&Path, &fs::Metadata) -> Option<HistoryFileFingerprint>,
) -> Result<MigrationOutcome, HistoryError> {
    let accepted_account = request_account_id.trim();
    if accepted_account.is_empty() || history_scope.as_str().trim().is_empty() {
        return Ok(MigrationOutcome {
            imported_samples: 0,
            skipped_samples: 0,
        });
    }

    // Single-fd bounded read-only open of legacy `v2` without mutating
    // permissions (`SEC-S1b-3`).
    let bytes = match read_legacy_v2_with_mode(mode, v2_path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) | Err(_) => {
            return Ok(MigrationOutcome {
                imported_samples: 0,
                skipped_samples: 0,
            });
        }
    };

    let legacy = match serde_json::from_slice::<LegacyV2Store>(&bytes) {
        Ok(store) if store.schema_version == 2 => store,
        _ => {
            // Corrupt or unsupported v2 is deliberately left byte-for-byte at
            // its original path. It is evidence, not a migration marker.
            return Ok(MigrationOutcome {
                imported_samples: 0,
                skipped_samples: 0,
            });
        }
    };

    let mut candidates = Vec::new();
    let mut skipped = 0;
    for sample in legacy.samples {
        if sample.account_key.trim() != accepted_account
            || sample.window_minutes != 10_080
            || !sample.used_percent.is_finite()
            || !(0.0 < sample.used_percent && sample.used_percent <= 100.0)
            || sample.sampled_at > now
        {
            skipped += 1;
            continue;
        }
        let normalized_reset = normalize_legacy_reset(sample.resets_at);
        let Some(cycle_started_at) = normalized_reset.checked_sub(10_080 * 60) else {
            skipped += 1;
            continue;
        };
        if sample.sampled_at < cycle_started_at || sample.sampled_at > normalized_reset {
            skipped += 1;
            continue;
        }
        candidates.push(QuotaSample {
            reset_at: normalized_reset,
            duration_seconds: 10_080 * 60,
            duration_source: DurationSource::Provider,
            used_percent: sample.used_percent,
            sampled_at: sample.sampled_at,
            origin: SampleOrigin::ImportedV2,
            plan: None,
        });
    }
    if candidates.is_empty() {
        return Ok(MigrationOutcome {
            imported_samples: 0,
            skipped_samples: skipped,
        });
    }

    let key = SeriesKey::new("codex", history_scope, "main.weekly.v1");
    if !key.is_valid() {
        return Err(HistoryError::InvalidSeriesKey);
    }
    let transaction = |store: &mut Store, mutated: &mut bool| {
        let before_target = store
            .series
            .binary_search_by(|series| series.key().cmp(&key))
            .ok()
            .map(|index| store.series[index].clone());
        let merge = match store
            .series
            .binary_search_by(|series| series.key().cmp(&key))
        {
            Ok(index) => {
                let series = &mut store.series[index];
                let merge = merge_imported_samples(series, &candidates);
                if let Some(activity) = merge.accepted_last_activity_at {
                    series.last_activity_at = series.last_activity_at.max(activity);
                }
                merge
            }
            Err(index) => {
                let mut series = SeriesState::new(&key, now);
                let merge = merge_imported_samples(&mut series, &candidates);
                if merge.imported_samples == 0 {
                    return Ok(0);
                }
                series.last_activity_at = merge.accepted_last_activity_at.unwrap_or(now);
                store.series.insert(index, series);
                merge
            }
        };
        if merge.imported_samples == 0 {
            let after_target = store
                .series
                .binary_search_by(|series| series.key().cmp(&key))
                .ok()
                .map(|index| &store.series[index]);
            *mutated = before_target.as_ref() != after_target;
            return Ok(0);
        }
        let active_keys = BTreeSet::from([key.clone()]);
        let other_mutated = retain_store_tracking_other(store, now, &active_keys, &|series_key| {
            series_key != &key
        })?;
        let after_target = store
            .series
            .binary_search_by(|series| series.key().cmp(&key))
            .ok()
            .map(|index| &store.series[index]);
        *mutated = other_mutated || before_target.as_ref() != after_target;
        Ok(merge.imported_samples)
    };
    let imported = with_locked_transaction_with_cache(
        mode,
        v3_path,
        now,
        transaction_clock,
        cache,
        fingerprint_fn,
        |path, store| save_store_atomic_with_mode(mode, path, store),
        transaction,
    )?;
    Ok(MigrationOutcome {
        imported_samples: imported,
        skipped_samples: skipped,
    })
}

#[derive(Debug, Clone, Copy)]
struct MergeOutcome {
    imported_samples: usize,
    accepted_last_activity_at: Option<i64>,
}

fn merge_imported_samples(series: &mut SeriesState, imported: &[QuotaSample]) -> MergeOutcome {
    let mut merged = BTreeMap::new();
    for sample in series
        .samples
        .iter()
        .cloned()
        .chain(imported.iter().cloned())
    {
        let key = sample_key(&sample);
        let selected = match merged.remove(&key) {
            Some(existing) => choose_sample(existing, sample),
            None => sample,
        };
        merged.insert(key, selected);
    }
    let before = series.samples.clone();
    series.samples = merged.into_values().collect();
    series.samples.sort_by(sample_order);
    let accepted = series
        .samples
        .iter()
        .filter(|sample| sample.origin == SampleOrigin::ImportedV2)
        .filter(|sample| !before.iter().any(|old| old == *sample))
        .collect::<Vec<_>>();
    MergeOutcome {
        imported_samples: accepted.len(),
        accepted_last_activity_at: accepted.iter().map(|sample| sample.sampled_at).max(),
    }
}

fn choose_sample(existing: QuotaSample, candidate: QuotaSample) -> QuotaSample {
    if origin_order(candidate.origin) != origin_order(existing.origin) {
        return if origin_order(candidate.origin) > origin_order(existing.origin) {
            candidate
        } else {
            existing
        };
    }
    if candidate.sampled_at != existing.sampled_at {
        return if candidate.sampled_at > existing.sampled_at {
            candidate
        } else {
            existing
        };
    }
    if candidate.used_percent.total_cmp(&existing.used_percent) != std::cmp::Ordering::Equal {
        return if candidate.used_percent > existing.used_percent {
            candidate
        } else {
            existing
        };
    }
    let candidate_bytes = serde_json::to_vec(&candidate).unwrap_or_default();
    let existing_bytes = serde_json::to_vec(&existing).unwrap_or_default();
    if candidate_bytes < existing_bytes {
        candidate
    } else {
        existing
    }
}

/// Record multiple provider snapshots from one poll round in a single locked
/// transaction while preserving each card's own `now` timestamp and per-card
/// key-validation isolation (`SEC-S1b-1`, `SEC-S1b-2`, `SEC-S1b-6`).
pub(crate) fn record_observation_batches_and_evaluate(
    batches: &[ObservationBatchEntry],
) -> Result<Vec<BatchEntryResult>, HistoryError> {
    if batches.is_empty() {
        return Ok(Vec::new());
    }
    let path = production_history_path().ok_or(HistoryError::StorageUnavailable)?;
    record_observation_batches_at_path_and_evaluate_with_clock_and_mode(
        batches,
        &path,
        StorageMode::System,
        unix_now,
    )
}

/// Testable path-injected multi-card batch variant.
pub(crate) fn record_observation_batches_at_path_and_evaluate(
    batches: &[ObservationBatchEntry],
    path: &Path,
) -> Result<Vec<BatchEntryResult>, HistoryError> {
    record_observation_batches_at_path_and_evaluate_with_clock_and_mode(
        batches,
        path,
        StorageMode::Generic,
        unix_now,
    )
}

fn record_observation_batches_at_path_and_evaluate_with_clock_and_mode(
    batches: &[ObservationBatchEntry],
    path: &Path,
    mode: StorageMode,
    transaction_clock: impl FnOnce() -> i64,
) -> Result<Vec<BatchEntryResult>, HistoryError> {
    record_observation_batches_at_path_and_evaluate_with_wait(
        batches,
        path,
        mode,
        transaction_clock,
        &HISTORY_PROCESS_LOCK,
        verified_file_fingerprint,
        |path, store| save_store_atomic_with_mode(mode, path, store),
        match mode {
            StorageMode::System => Saving::Later,
            StorageMode::Generic => Saving::All,
        },
    )
}

/// Saves what the quota polls still hold in memory (see
/// [`SAVE_AFTER_SECONDS`]). Call it before the process exits.
pub(crate) fn save_unsaved_history() -> Result<(), HistoryError> {
    save_unsaved_production_history(false)
}

/// Saves it if it has waited long enough. Call it after a poll: one whose
/// providers all failed records nothing, so nothing else would check.
pub(crate) fn save_overdue_history() -> Result<(), HistoryError> {
    save_unsaved_production_history(true)
}

fn save_unsaved_production_history(only_overdue: bool) -> Result<(), HistoryError> {
    let path = production_history_path().ok_or(HistoryError::StorageUnavailable)?;
    save_unsaved_history_at_path(
        StorageMode::System,
        &path,
        unix_now,
        only_overdue,
        &HISTORY_PROCESS_LOCK,
        verified_file_fingerprint,
    )
}

fn save_unsaved_history_at_path(
    mode: StorageMode,
    path: &Path,
    clock: impl Fn() -> i64,
    only_overdue: bool,
    cache: &Mutex<Option<CachedHistoryStore>>,
    fingerprint_fn: impl Fn(&Path, &fs::Metadata) -> Option<HistoryFileFingerprint>,
) -> Result<(), HistoryError> {
    let now = clock();
    let due = lock_history_cache(cache)
        .as_ref()
        .and_then(|cached| cached.unsaved_since)
        .is_some_and(|since| !only_overdue || !may_wait_since(since, now));
    if !due {
        return Ok(());
    }
    // A transaction that changes nothing. It reads the clock again: a poll may
    // have recorded a reading since.
    with_locked_transaction_with_cache_and_span(
        mode,
        path,
        now,
        now,
        clock,
        cache,
        fingerprint_fn,
        |path, store| save_store_atomic_with_mode(mode, path, store),
        Saving::All,
        |_, _| Ok(()),
    )
}

/// Also false when the clock went back, so that it cannot stretch the wait.
fn may_wait_since(since: i64, now: i64) -> bool {
    (0..SAVE_AFTER_SECONDS).contains(&now.saturating_sub(since))
}

struct PreparedBatchEntry {
    batch_index: usize,
    now: i64,
    candidate_keys: BTreeSet<SeriesKey>,
    admissions: Vec<ObservationAdmission>,
    results: Vec<Option<BatchObservationResult>>,
    card_error: Option<HistoryError>,
}

fn snapshot_series_before_mutation(
    store: &Store,
    key: &SeriesKey,
    before_series: &mut BTreeMap<SeriesKey, Option<SeriesState>>,
) {
    before_series.entry(key.clone()).or_insert_with(|| {
        store
            .series
            .binary_search_by(|series| series.key().cmp(key))
            .ok()
            .map(|index| store.series[index].clone())
    });
}

fn total_store_samples(store: &Store) -> usize {
    store.series.iter().map(|series| series.samples.len()).sum()
}

/// Apply one prepared card to `store` with exact standalone single-card
/// semantics inside a shared locked transaction.
fn apply_prepared_card_to_store(
    store: &mut Store,
    prepared: &mut PreparedBatchEntry,
    batch_observations: &[QuotaObservation],
    merged_active_keys: &BTreeSet<SeriesKey>,
    before_series: &BTreeMap<SeriesKey, Option<SeriesState>>,
    other_mutated: &mut bool,
) -> Result<(), HistoryError> {
    let card_now = prepared.now;

    // Take an atomic pre-card rollback snapshot BEFORE Step 1 whenever this card
    // has candidate observations and could trigger `MAX_SERIES` eviction or
    // `MAX_SAMPLES` overflow (zero overhead on normal polls; ensures a Step 4
    // `StoreCapacity` rollback restores Steps 1–4 completely with zero stray
    // deletions leaked to disk).
    let new_keys_needed = prepared
        .candidate_keys
        .iter()
        .filter(|key| {
            store
                .series
                .binary_search_by(|series| series.key().cmp(key))
                .is_err()
        })
        .count();
    let pre_card_snapshot = if !prepared.admissions.is_empty()
        && (store.series.len().saturating_add(new_keys_needed) > MAX_SERIES
            || total_store_samples(store).saturating_add(prepared.admissions.len()) > MAX_SAMPLES)
    {
        Some((store.clone(), *other_mutated))
    } else {
        None
    };

    // 1) Pre-apply full-store closed-cycle repair and retention at THIS card's
    //    `card_now`. If the loaded store is already unrecoverably over capacity
    //    before this card adds anything, propagate `Err(StoreCapacity)` out of
    //    the transaction (`SEC-S1b-6`).
    for series in &mut store.series {
        let key = series.key();
        let changed = repair_series_closed_cycles_with_hook(series, card_now, &mut |_| {});
        if changed && !before_series.contains_key(&key) {
            *other_mutated = true;
        }
    }
    *other_mutated |= retain_store_tracking_other(store, card_now, merged_active_keys, &|key| {
        !before_series.contains_key(key)
    })?;

    if prepared.admissions.is_empty() {
        return Ok(());
    }

    // 2) Admit this card's candidate keys at `card_now`.
    let (admitted, evicted_inactive) = admit_observation_keys(
        store,
        merged_active_keys,
        &prepared.candidate_keys,
        card_now,
    )?;
    *other_mutated |= evicted_inactive;

    // 3) Apply this card's observations at `card_now`.
    for admission in &prepared.admissions {
        let observation = &batch_observations[admission.index];
        if !admitted.contains(&observation.key) {
            prepared.results[admission.index] = Some(Err(HistoryError::StoreCapacity));
            continue;
        }
        let key_index = store
            .series
            .binary_search_by(|series| series.key().cmp(&observation.key))
            .map_err(|_| HistoryError::Serialize)?;
        let reset_at = observation.reset_at.ok_or(HistoryError::Serialize)?;
        let stale = is_stale_observation(&store.series[key_index], reset_at, card_now);
        let outcome = if stale {
            stale_outcome(admission.resolution)
        } else {
            let series = &mut store.series[key_index];
            let (outcome, _applied_mutated) = match admission.resolution {
                DurationResolution::Ready {
                    duration_seconds,
                    source,
                } => apply_known_duration(
                    series,
                    reset_at,
                    duration_seconds,
                    source,
                    observation.used_percent,
                    card_now,
                ),
                DurationResolution::LearningDuration => {
                    apply_observed_duration(series, reset_at, observation.used_percent, card_now)?
                }
                DurationResolution::Unavailable(_) => return Err(HistoryError::Serialize),
            };
            if !matches!(outcome, HistoryOutcome::Unavailable(_)) {
                series.last_activity_at = series.last_activity_at.max(card_now);
            }
            outcome
        };
        prepared.results[admission.index] = Some(Ok((outcome, None, 0)));
    }

    // 4) Post-apply full-store retention at `card_now` (enforces per-series
    //    8-cycle cap, `MAX_SAMPLES` eviction, immediate empty-series pruning,
    //    and canonical series order before the next card or `calculate_target`).
    //    On `StoreCapacity`, atomically roll back Steps 1–4 for this card only.
    match retain_store_tracking_other(store, card_now, merged_active_keys, &|key| {
        !before_series.contains_key(key)
    }) {
        Ok(retained_other) => {
            *other_mutated |= retained_other;
        }
        Err(HistoryError::StoreCapacity) => {
            if let Some((prev_store, prev_other_mutated)) = pre_card_snapshot {
                *store = prev_store;
                *other_mutated = prev_other_mutated;
                prepared.card_error = Some(HistoryError::StoreCapacity);
                return Ok(());
            }
            return Err(HistoryError::StoreCapacity);
        }
        Err(error) => return Err(error),
    }

    // 5) Immediately evaluate `calculate_target` for this card at `card_now`.
    for admission in &prepared.admissions {
        let Some(Ok((outcome, _, _))) = prepared.results[admission.index].as_ref() else {
            continue;
        };
        let observation = &batch_observations[admission.index];
        let Some(reset_at) = observation.reset_at else {
            continue;
        };
        let (pace, complete_cycles) = duration_for_outcome(*outcome)
            .map(|duration| {
                let calculation = calculate_target(
                    store,
                    &observation.key,
                    reset_at,
                    duration,
                    observation.used_percent,
                    card_now,
                );
                (calculation.pace, calculation.complete_cycles)
            })
            .unwrap_or((None, 0));
        prepared.results[admission.index] = Some(Ok((*outcome, pace, complete_cycles)));
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_observation_batches_at_path_and_evaluate_with_cache(
    batches: &[ObservationBatchEntry],
    path: &Path,
    mode: StorageMode,
    transaction_clock: impl FnOnce() -> i64,
    cache: &Mutex<Option<CachedHistoryStore>>,
    fingerprint_fn: impl Fn(&Path, &fs::Metadata) -> Option<HistoryFileFingerprint>,
    save: impl FnOnce(&Path, &mut Store) -> io::Result<()>,
) -> Result<Vec<BatchEntryResult>, HistoryError> {
    record_observation_batches_at_path_and_evaluate_with_wait(
        batches,
        path,
        mode,
        transaction_clock,
        cache,
        fingerprint_fn,
        save,
        Saving::All,
    )
}

#[allow(clippy::too_many_arguments)]
fn record_observation_batches_at_path_and_evaluate_with_wait(
    batches: &[ObservationBatchEntry],
    path: &Path,
    mode: StorageMode,
    transaction_clock: impl FnOnce() -> i64,
    cache: &Mutex<Option<CachedHistoryStore>>,
    fingerprint_fn: impl Fn(&Path, &fs::Metadata) -> Option<HistoryFileFingerprint>,
    save: impl FnOnce(&Path, &mut Store) -> io::Result<()>,
    saving: Saving,
) -> Result<Vec<BatchEntryResult>, HistoryError> {
    if batches.is_empty() {
        return Ok(Vec::new());
    }

    let mut final_results: Vec<Option<BatchEntryResult>> = vec![None; batches.len()];
    let mut prepared_batches: Vec<PreparedBatchEntry> = Vec::with_capacity(batches.len());
    let mut merged_active_keys: BTreeSet<SeriesKey> = BTreeSet::new();
    let mut all_candidate_keys: BTreeSet<SeriesKey> = BTreeSet::new();

    for (batch_index, batch) in batches.iter().enumerate() {
        let card_active_keys =
            match validate_batch_keys(&batch.emitted_active_keys, &batch.observations) {
                Ok(keys) => keys,
                Err(error) => {
                    // Per-card key-validation isolation (`SEC-S1b-2`): an invalid or
                    // duplicate key on one card fails only that card and contributes
                    // zero keys / observations to the shared transaction.
                    final_results[batch_index] = Some(Err(error));
                    continue;
                }
            };
        merged_active_keys.extend(card_active_keys);
        let mut results = vec![None; batch.observations.len()];
        let mut admissions = Vec::new();
        let mut card_candidate_keys = BTreeSet::new();
        for (index, observation) in batch.observations.iter().enumerate() {
            match prepare_observation(observation, batch.now) {
                PreparedObservation::Early(result) => results[index] = Some(result),
                PreparedObservation::Candidate(resolution) => {
                    admissions.push(ObservationAdmission { index, resolution });
                    card_candidate_keys.insert(observation.key.clone());
                    all_candidate_keys.insert(observation.key.clone());
                }
            }
        }
        prepared_batches.push(PreparedBatchEntry {
            batch_index,
            now: batch.now,
            candidate_keys: card_candidate_keys,
            admissions,
            results,
            card_error: None,
        });
    }

    if prepared_batches.is_empty() {
        return final_results
            .into_iter()
            .map(|result| result.ok_or(HistoryError::Serialize))
            .collect();
    }

    // Execute participating cards in monotonic `(batch.now, batch_index)` order
    // so earlier-timestamp cards always run before later-timestamp cards (matching
    // standalone concurrent polls, preserving deterministic table order on ties,
    // and creating every brand-new `SeriesState` at its earliest `batch.now` per
    // `SEC-S1b-1`).
    prepared_batches.sort_by_key(|prepared| (prepared.now, prepared.batch_index));

    let min_batch_now = prepared_batches
        .first()
        .expect("non-empty participating batches")
        .now;
    let max_batch_now = prepared_batches
        .last()
        .expect("non-empty participating batches")
        .now;

    let transaction = |store: &mut Store, mutated: &mut bool| {
        let mut before_series: BTreeMap<SeriesKey, Option<SeriesState>> = BTreeMap::new();
        for key in &all_candidate_keys {
            snapshot_series_before_mutation(store, key, &mut before_series);
        }
        let mut other_mutated = false;

        // Pass round-wide `merged_active_keys` intentionally (`SEC-S1b-2`) so a
        // sibling card fetched in the same poll round cannot evict another live
        // card's active series under `MAX_SERIES`.
        for prepared in &mut prepared_batches {
            let batch_observations = &batches[prepared.batch_index].observations;
            apply_prepared_card_to_store(
                store,
                prepared,
                batch_observations,
                &merged_active_keys,
                &before_series,
                &mut other_mutated,
            )?;
        }

        let touched_changed = before_series.iter().any(|(key, before)| {
            let after = store
                .series
                .binary_search_by(|series| series.key().cmp(key))
                .ok()
                .map(|index| &store.series[index]);
            before.as_ref() != after
        });
        *mutated = other_mutated || touched_changed;
        Ok(())
    };

    with_locked_transaction_with_cache_and_span(
        mode,
        path,
        max_batch_now,
        min_batch_now,
        transaction_clock,
        cache,
        fingerprint_fn,
        save,
        saving,
        transaction,
    )?;

    for prepared in prepared_batches {
        if let Some(error) = prepared.card_error {
            final_results[prepared.batch_index] = Some(Err(error));
            continue;
        }
        let card_results = prepared
            .results
            .into_iter()
            .map(|result| result.ok_or(HistoryError::Serialize))
            .collect::<Result<Vec<_>, _>>()?;
        final_results[prepared.batch_index] = Some(Ok(card_results));
    }

    final_results
        .into_iter()
        .map(|result| result.ok_or(HistoryError::Serialize))
        .collect()
}

/// Record a complete provider snapshot in one locked transaction. The active
/// key set may include emitted cards that have no observation in this poll.
pub(crate) fn record_observations_and_evaluate(
    emitted_active_keys: &[SeriesKey],
    observations: &[QuotaObservation],
    now: i64,
) -> Result<Vec<BatchObservationResult>, HistoryError> {
    let path = production_history_path().ok_or(HistoryError::StorageUnavailable)?;
    record_observations_at_path_and_evaluate_with_clock_and_mode(
        emitted_active_keys,
        observations,
        now,
        &path,
        StorageMode::System,
        unix_now,
    )
}

/// Testable path-injected batch variant. Load, admission, mutation, retention,
/// atomic save, and all evaluations share one v3 transaction.
pub(crate) fn record_observations_at_path_and_evaluate(
    emitted_active_keys: &[SeriesKey],
    observations: &[QuotaObservation],
    now: i64,
    path: &Path,
) -> Result<Vec<BatchObservationResult>, HistoryError> {
    record_observations_at_path_and_evaluate_with_clock_and_mode(
        emitted_active_keys,
        observations,
        now,
        path,
        StorageMode::Generic,
        unix_now,
    )
}

/// Testable path-injected single-observation compatibility wrapper.
pub(crate) fn record_observation_at_path(
    key: SeriesKey,
    reset_at: Option<i64>,
    used_percent: f64,
    now: i64,
    provider: Option<DurationEvidence>,
    contract: Option<DurationEvidence>,
    path: &Path,
) -> Result<HistoryOutcome, HistoryError> {
    record_observation_at_path_and_evaluate(
        key,
        reset_at,
        used_percent,
        now,
        provider,
        contract,
        path,
    )
    .map(|(outcome, _)| outcome)
}

pub(crate) fn record_observation_at_path_and_evaluate(
    key: SeriesKey,
    reset_at: Option<i64>,
    used_percent: f64,
    now: i64,
    provider: Option<DurationEvidence>,
    contract: Option<DurationEvidence>,
    path: &Path,
) -> Result<(HistoryOutcome, Option<HistoricalPace>), HistoryError> {
    record_observation_at_path_and_evaluate_with_clock_and_mode(
        key,
        reset_at,
        used_percent,
        now,
        provider,
        contract,
        path,
        StorageMode::Generic,
        unix_now,
    )
}

#[allow(clippy::too_many_arguments)]
fn record_observation_at_path_with_clock(
    key: SeriesKey,
    reset_at: Option<i64>,
    used_percent: f64,
    now: i64,
    provider: Option<DurationEvidence>,
    contract: Option<DurationEvidence>,
    path: &Path,
    transaction_clock: impl FnOnce() -> i64,
) -> Result<HistoryOutcome, HistoryError> {
    record_observation_at_path_and_evaluate_with_clock_and_mode(
        key,
        reset_at,
        used_percent,
        now,
        provider,
        contract,
        path,
        StorageMode::Generic,
        transaction_clock,
    )
    .map(|(outcome, _)| outcome)
}

#[allow(clippy::too_many_arguments)]
fn record_observation_at_path_and_evaluate_with_clock_and_mode(
    key: SeriesKey,
    reset_at: Option<i64>,
    used_percent: f64,
    now: i64,
    provider: Option<DurationEvidence>,
    contract: Option<DurationEvidence>,
    path: &Path,
    mode: StorageMode,
    transaction_clock: impl FnOnce() -> i64,
) -> Result<(HistoryOutcome, Option<HistoricalPace>), HistoryError> {
    let observation = QuotaObservation {
        key,
        reset_at,
        used_percent,
        provider,
        contract,
    };
    if let Some(result) = preflight_single_observation(&observation, now)? {
        return result.map(|(outcome, historical, _)| (outcome, historical));
    }
    let active_keys = [observation.key.clone()];
    let observations = [observation];
    let mut results = record_observations_at_path_and_evaluate_with_clock_and_mode(
        &active_keys,
        &observations,
        now,
        path,
        mode,
        transaction_clock,
    )?;
    let (outcome, historical, _) = results.pop().ok_or(HistoryError::Serialize)??;
    Ok((outcome, historical))
}

fn preflight_single_observation(
    observation: &QuotaObservation,
    now: i64,
) -> Result<Option<BatchObservationResult>, HistoryError> {
    if !observation.key.is_valid() {
        return Err(HistoryError::InvalidSeriesKey);
    }
    Ok(match prepare_observation(observation, now) {
        PreparedObservation::Early(result) => Some(result),
        PreparedObservation::Candidate(_) => None,
    })
}

fn prepare_observation(observation: &QuotaObservation, now: i64) -> PreparedObservation {
    let resolution = agent_quota_duration::resolve_duration(
        now,
        observation.reset_at,
        observation.provider,
        observation.contract,
        None,
    );
    if let DurationResolution::Unavailable(reason) = resolution {
        return PreparedObservation::Early(Ok((HistoryOutcome::Unavailable(reason), None, 0)));
    }
    if !observation.used_percent.is_finite() || !(0.0..=100.0).contains(&observation.used_percent) {
        return PreparedObservation::Early(Ok((
            HistoryOutcome::Unavailable(DurationUnavailableReason::InvalidEvidence),
            None,
            0,
        )));
    }
    PreparedObservation::Candidate(resolution)
}

#[allow(clippy::too_many_arguments)]
fn record_observations_at_path_and_evaluate_with_clock_and_mode(
    emitted_active_keys: &[SeriesKey],
    observations: &[QuotaObservation],
    now: i64,
    path: &Path,
    mode: StorageMode,
    transaction_clock: impl FnOnce() -> i64,
) -> Result<Vec<BatchObservationResult>, HistoryError> {
    let batch = ObservationBatchEntry {
        emitted_active_keys: emitted_active_keys.to_vec(),
        observations: observations.to_vec(),
        now,
    };
    let mut results = record_observation_batches_at_path_and_evaluate_with_cache(
        std::slice::from_ref(&batch),
        path,
        mode,
        transaction_clock,
        &HISTORY_PROCESS_LOCK,
        verified_file_fingerprint,
        |path, store| save_store_atomic_with_mode(mode, path, store),
    )?;
    results.pop().ok_or(HistoryError::Serialize)?
}

#[allow(clippy::too_many_arguments)]
fn record_observations_at_path_and_evaluate_with_clock_and_mode_and_save(
    emitted_active_keys: &[SeriesKey],
    observations: &[QuotaObservation],
    now: i64,
    path: &Path,
    mode: StorageMode,
    transaction_clock: impl FnOnce() -> i64,
    save: impl FnOnce(&Path, &mut Store) -> io::Result<()>,
) -> Result<Vec<BatchObservationResult>, HistoryError> {
    record_observations_at_path_and_evaluate_with_cache(
        emitted_active_keys,
        observations,
        now,
        path,
        mode,
        transaction_clock,
        &HISTORY_PROCESS_LOCK,
        verified_file_fingerprint,
        save,
    )
}

#[allow(clippy::too_many_arguments)]
fn record_observations_at_path_and_evaluate_with_cache(
    emitted_active_keys: &[SeriesKey],
    observations: &[QuotaObservation],
    now: i64,
    path: &Path,
    mode: StorageMode,
    transaction_clock: impl FnOnce() -> i64,
    cache: &Mutex<Option<CachedHistoryStore>>,
    fingerprint_fn: impl Fn(&Path, &fs::Metadata) -> Option<HistoryFileFingerprint>,
    save: impl FnOnce(&Path, &mut Store) -> io::Result<()>,
) -> Result<Vec<BatchObservationResult>, HistoryError> {
    let batch = ObservationBatchEntry {
        emitted_active_keys: emitted_active_keys.to_vec(),
        observations: observations.to_vec(),
        now,
    };
    let mut results = record_observation_batches_at_path_and_evaluate_with_cache(
        std::slice::from_ref(&batch),
        path,
        mode,
        transaction_clock,
        cache,
        fingerprint_fn,
        save,
    )?;
    results.pop().ok_or(HistoryError::Serialize)?
}

fn validate_batch_keys(
    emitted_active_keys: &[SeriesKey],
    observations: &[QuotaObservation],
) -> Result<BTreeSet<SeriesKey>, HistoryError> {
    let mut active_keys = BTreeSet::new();
    for key in emitted_active_keys {
        if !key.is_valid() || !active_keys.insert(key.clone()) {
            return Err(HistoryError::InvalidSeriesKey);
        }
    }
    let mut observation_keys = BTreeSet::new();
    for observation in observations {
        if !observation.key.is_valid() || !observation_keys.insert(observation.key.clone()) {
            return Err(HistoryError::InvalidSeriesKey);
        }
        active_keys.insert(observation.key.clone());
    }
    Ok(active_keys)
}

fn admit_observation_keys(
    store: &mut Store,
    active_keys: &BTreeSet<SeriesKey>,
    candidate_keys: &BTreeSet<SeriesKey>,
    now: i64,
) -> Result<(BTreeSet<SeriesKey>, bool), HistoryError> {
    if store.series.len() > MAX_SERIES {
        return Err(HistoryError::StoreCapacity);
    }
    let mut evicted_inactive = false;
    let existing_candidates = candidate_keys
        .iter()
        .filter(|key| {
            store
                .series
                .binary_search_by(|series| series.key().cmp(key))
                .is_ok()
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    let new_candidates = candidate_keys
        .iter()
        .filter(|key| !existing_candidates.contains(*key))
        .cloned()
        .collect::<Vec<_>>();
    let available = MAX_SERIES.saturating_sub(store.series.len());
    let needed_evictions = new_candidates.len().saturating_sub(available);
    if needed_evictions > 0 {
        let mut inactive = store
            .series
            .iter()
            .filter(|series| {
                let key = series.key();
                !series_is_active(series, &key, active_keys, now)
                    && !existing_candidates.contains(&key)
            })
            .map(|series| (series.last_activity_at, series.key()))
            .collect::<Vec<_>>();
        inactive.sort();
        for (_, key) in inactive.into_iter().take(needed_evictions) {
            if let Ok(index) = store
                .series
                .binary_search_by(|series| series.key().cmp(&key))
            {
                store.series.remove(index);
                evicted_inactive = true;
            }
        }
    }
    let mut admitted = existing_candidates;
    let available = MAX_SERIES.saturating_sub(store.series.len());
    for key in new_candidates.into_iter().take(available) {
        let index = store
            .series
            .binary_search_by(|series| series.key().cmp(&key))
            .unwrap_or_else(|index| index);
        store.series.insert(index, SeriesState::new(&key, now));
        admitted.insert(key);
    }
    Ok((admitted, evicted_inactive))
}

fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn stale_outcome(resolution: DurationResolution) -> HistoryOutcome {
    match resolution {
        DurationResolution::Ready {
            duration_seconds,
            source,
        } => HistoryOutcome::Ready {
            duration_seconds,
            source,
            sampled: false,
        },
        DurationResolution::LearningDuration => HistoryOutcome::LearningDuration,
        DurationResolution::Unavailable(reason) => HistoryOutcome::Unavailable(reason),
    }
}

fn rollover_reset_at(state: &ObservedState) -> i64 {
    match state {
        ObservedState::Watching { reset_at, .. } | ObservedState::Ready { reset_at, .. } => {
            *reset_at
        }
        ObservedState::Candidate { new_reset_at, .. } => *new_reset_at,
    }
}

fn tracked_reset_at(series: &SeriesState) -> Option<i64> {
    series
        .active_reset_at
        .or_else(|| series.rollover.as_ref().map(rollover_reset_at))
        .or_else(|| series.samples.iter().map(|sample| sample.reset_at).max())
}

fn is_stale_observation(series: &SeriesState, reset_at: i64, now: i64) -> bool {
    now < series.last_activity_at
        || (now == series.last_activity_at
            && tracked_reset_at(series).is_some_and(|tracked| reset_at < tracked))
}

fn is_backward_reset(series: &SeriesState, reset_at: i64, duration_seconds: i64) -> bool {
    tracked_reset_at(series).is_some_and(|tracked| {
        normalize_reset(reset_at, duration_seconds) < normalize_reset(tracked, duration_seconds)
    })
}

fn requires_observed_relearning(series: &SeriesState) -> bool {
    if series.active_reset_at.is_some() || series.samples.is_empty() {
        return false;
    }
    let Some(rollover) = series.rollover.as_ref() else {
        return false;
    };
    let newest_sample = series.samples.iter().map(|sample| sample.reset_at).max();
    match rollover {
        ObservedState::Watching { reset_at, .. } => {
            newest_sample.is_some_and(|sample_reset| sample_reset > *reset_at)
        }
        ObservedState::Candidate { old_reset_at, .. } => {
            newest_sample.is_some_and(|sample_reset| sample_reset > *old_reset_at)
        }
        ObservedState::Ready { .. } => false,
    }
}

fn resets_differ_beyond_quantum(left: i64, right: i64, duration_seconds: i64) -> bool {
    normalize_reset(left, duration_seconds) != normalize_reset(right, duration_seconds)
}

fn duration_quantum(duration_seconds: i64) -> i64 {
    duration_seconds
        .checked_div(100)
        .unwrap_or(0)
        .clamp(60, 300)
        .max(1)
}

/// How far a reset must move before it describes a *different* window.
///
/// This is deliberately not `duration_quantum`. That quantum exists to collapse
/// the jitter a provider reports within one window, and on a long window its
/// 300-second ceiling is thousands of times smaller than the window itself.
/// Reusing it here answers "did the reported reset change at all", not "is this
/// another window", and Codex reports a rolling weekly reset that drifts
/// continuously while usage sits at zero.
///
/// Measured against 10,911 real Codex weekly samples, with ground truth taken
/// from usage drops that persist over the following samples — a signal that
/// does not involve `reset_at` at all, so it cannot agree with either candidate
/// by construction. Fifteen real resets; comparison is `>=`:
///
/// | threshold | fires | correct | false | missed |
/// |-----------|-------|---------|-------|--------|
/// | 300s      | 1268  | 15      | 1253  | 0      |
/// | 1200s     | 19    | 15      | 4     | 0      |
/// | 1800s     | 17    | 15      | 2     | 0      |
/// | 2400s     | 16    | 14      | 2     | 1      |
///
/// Thirty minutes is therefore the weekly figure, expressed as the fraction of
/// the window it represents so shorter windows scale down rather than inherit a
/// constant tuned on a week. The floor keeps a short window exactly where it is
/// today: at five hours the fraction is 53 seconds, below the 180-second
/// quantum, so the quantum governs and behaviour is unchanged there.
fn supersede_threshold(duration_seconds: i64) -> i64 {
    duration_seconds
        .saturating_mul(30 * 60)
        .checked_div(7 * 86_400)
        .unwrap_or(0)
        .max(duration_quantum(duration_seconds))
}

/// Whether `right` names a different window from `left`.
///
/// `>=` rather than `>`: normalized resets are multiples of the quantum, and
/// the floor of [`supersede_threshold`] is that same quantum, so `>` would
/// require two quanta and would silently double the trigger point on every
/// window short enough for the floor to apply.
fn reset_superseded(left: i64, right: i64, duration_seconds: i64) -> bool {
    normalize_reset(right, duration_seconds)
        .saturating_sub(normalize_reset(left, duration_seconds))
        .saturating_abs()
        >= supersede_threshold(duration_seconds)
}

fn group_already_closed(samples: &[QuotaSample], now: i64, handover_is_undatable: bool) -> bool {
    if samples.is_empty() {
        return true;
    }
    let reset = normalize_reset(samples[0].reset_at, samples[0].duration_seconds);
    // Coverage becomes satisfiable once the newest sample reaches `1 - b`,
    // which on a weekly window is 90% elapsed, so on its own it cannot tell a
    // window that finished from one still running with most of a day to go. It
    // counts only where nothing dates the handover: a dated one was decided
    // before this call, on time or early. It does not depend on the caller's
    // clock — which is the property a stale observation needs, and which no
    // comparison against `now` can offer.
    if handover_is_undatable && cycle_meets_retention_coverage(reset, samples) {
        return true;
    }
    let quantum = cycle_duration(samples).map(duration_quantum).unwrap_or(60);
    samples.iter().all(|sample| {
        sample.duration_source == DurationSource::Observed
            && sample.reset_at <= now.saturating_add(quantum)
    })
}

fn successor_duration_from_series(series: &SeriesState, successor_reset: i64) -> Option<i64> {
    if let Some(ObservedState::Ready {
        reset_at,
        duration_seconds,
        ..
    }) = series.rollover
    {
        if reset_at == successor_reset {
            return Some(duration_seconds);
        }
    }
    // Deliberately the quantum, not `supersede_threshold`. This asks which
    // stored group *is* the successor, not whether one window replaced another,
    // and it is a first match over a `BTreeMap`: widening the window would make
    // it take the lowest key rather than the nearest one. The duration it
    // returns becomes `inferred_new_start`, then `close_at`, then the restamped
    // reset of every sample in the cycle being closed, so a match one group off
    // mis-lengths a recovered window with nothing to signal it.
    grouped_samples(&series.samples)
        .into_iter()
        .find(|(reset, samples)| {
            cycle_duration(samples).is_some_and(|duration| {
                !resets_differ_beyond_quantum(*reset, successor_reset, duration)
            })
        })
        .and_then(|(_, samples)| cycle_duration(&samples))
}

fn dedupe_restamped_group(samples: Vec<QuotaSample>, duration_seconds: i64) -> Vec<QuotaSample> {
    let cap = phase_bucket_count(duration_seconds);
    let mut ordered = samples;
    ordered.sort_by_key(|sample| sample.sampled_at);
    let mut kept = Vec::new();
    let mut keys = BTreeMap::new();
    if let Some(zero) = ordered
        .iter()
        .find(|sample| sample.used_percent == 0.0)
        .cloned()
    {
        keys.insert(sample_key(&zero), 0);
        kept.push(zero);
    }
    for sample in ordered {
        if sample.used_percent == 0.0 {
            continue;
        }
        let key = sample_key(&sample);
        if keys.contains_key(&key) {
            continue;
        }
        if kept.len() >= cap {
            continue;
        }
        keys.insert(key, kept.len());
        kept.push(sample);
    }
    kept
}

/// Restamp remaining points of a superseded group onto its observed duration.
/// A 0% reading belongs to the new cycle and is never a fake end cap here.
fn close_superseded_cycle(
    series: &mut SeriesState,
    old_reset: i64,
    successor_reset: i64,
    successor_duration: Option<i64>,
    now: i64,
) -> bool {
    close_superseded_cycle_with_hook(
        series,
        old_reset,
        successor_reset,
        successor_duration,
        now,
        &mut |_| {},
    )
}

fn close_superseded_cycle_with_hook(
    series: &mut SeriesState,
    old_reset: i64,
    successor_reset: i64,
    successor_duration: Option<i64>,
    now: i64,
    on_before_mutate: &mut impl FnMut(&SeriesState),
) -> bool {
    let Some(old_samples) = grouped_samples(&series.samples).remove(&old_reset) else {
        return false;
    };
    if old_samples.is_empty() {
        return false;
    }
    let Some(old_duration) = cycle_duration(&old_samples) else {
        return false;
    };
    // `repair_closed_cycles` walks every adjacent pair of groups, so a window
    // that simply finished and handed over to the next one arrives here too.
    // What separates that from an irregular reset is where the successor
    // *began*: on time it begins at the old window's advertised end or later,
    // and an irregular reset begins before it. Reading the distinction from the
    // successor rather than from `now` is what lets a stale caller be wrong
    // about the time without re-opening a cycle that already finished.
    //
    // It does not matter how far the readings reach. A window that ended while
    // the app was closed has a gap at its end and still lasted exactly as long
    // as it advertised; restamping it to its successor's start recorded a
    // five-hour window as two days long.
    let ran_to_its_end = |at: i64| at >= old_reset.saturating_sub(duration_quantum(old_duration));
    let inferred_new_start =
        successor_duration.and_then(|duration| successor_reset.checked_sub(duration));
    if inferred_new_start.is_some_and(ran_to_its_end) {
        return false;
    }
    // With nothing to say where the successor began, the conservative reading
    // stands and a coverage-complete group counts as finished. Closing on a
    // guess would restamp healthy cycles.
    if group_already_closed(&old_samples, now, inferred_new_start.is_none()) {
        return false;
    }
    if !reset_superseded(old_reset, successor_reset, old_duration) {
        return false;
    }
    if normalize_reset(successor_reset, old_duration) < normalize_reset(old_reset, old_duration) {
        return false;
    }
    let Some(advertised_start) = old_reset.checked_sub(old_duration) else {
        return false;
    };
    let last_sampled_at = old_samples
        .iter()
        .map(|sample| sample.sampled_at)
        .max()
        .unwrap_or(now);
    let close_at = inferred_new_start
        .unwrap_or(now)
        .min(now)
        .max(last_sampled_at);
    // The undatable case falls back to `now`, which may be long after the end.
    if ran_to_its_end(close_at) {
        return false;
    }
    let Some(observed_duration) = close_at.checked_sub(advertised_start) else {
        return false;
    };
    if !valid_duration(observed_duration) {
        return false;
    }

    let restamped = old_samples
        .iter()
        .cloned()
        .filter_map(|sample| {
            let restamped = QuotaSample {
                reset_at: normalize_sample_reset(close_at, observed_duration, sample.sampled_at),
                duration_seconds: observed_duration,
                duration_source: DurationSource::Observed,
                used_percent: sample.used_percent,
                sampled_at: sample.sampled_at,
                origin: sample.origin,
                plan: sample.plan,
            };
            validate_sample(&restamped).then_some(restamped)
        })
        .collect::<Vec<_>>();
    let restamped = dedupe_restamped_group(restamped, observed_duration);
    if restamped.is_empty() {
        return false;
    }

    let mut changed = old_samples.len() != restamped.len();
    if !changed {
        let mut sorted_old = old_samples;
        sorted_old.sort_by(sample_order);
        let mut sorted_new = restamped.clone();
        sorted_new.sort_by(sample_order);
        changed = sorted_old != sorted_new;
    }
    if !changed {
        if series
            .samples
            .windows(2)
            .all(|pair| sample_order(&pair[0], &pair[1]).is_le())
        {
            return false;
        }
        on_before_mutate(series);
        series.samples.sort_by(sample_order);
        return true;
    }

    on_before_mutate(series);
    series
        .samples
        .retain(|sample| normalize_reset(sample.reset_at, sample.duration_seconds) != old_reset);
    series.samples.extend(restamped);
    series.samples.sort_by(sample_order);
    true
}

fn close_groups_superseded_by(
    series: &mut SeriesState,
    successor_reset: i64,
    successor_duration: Option<i64>,
    now: i64,
) -> bool {
    let mut mutated = false;
    let old_resets = grouped_samples(&series.samples)
        .into_keys()
        .collect::<Vec<_>>();
    for old_reset in old_resets {
        mutated |=
            close_superseded_cycle(series, old_reset, successor_reset, successor_duration, now);
    }
    mutated
}

fn repair_series_closed_cycles_with_hook(
    series: &mut SeriesState,
    now: i64,
    on_before_mutate: &mut impl FnMut(&SeriesState),
) -> bool {
    let mut mutated = false;
    let groups = grouped_samples(&series.samples)
        .into_iter()
        .collect::<Vec<_>>();
    for pair in groups.windows(2) {
        let older_reset = pair[0].0;
        let newer_reset = pair[1].0;
        let newer_duration = cycle_duration(&pair[1].1);
        mutated |= close_superseded_cycle_with_hook(
            series,
            older_reset,
            newer_reset,
            newer_duration,
            now,
            on_before_mutate,
        );
    }
    let Some(active_reset) = series.active_reset_at else {
        return mutated;
    };
    let successor_duration = successor_duration_from_series(series, active_reset);
    let remaining = grouped_samples(&series.samples)
        .into_iter()
        .filter_map(|(reset, samples)| {
            let duration = cycle_duration(&samples)?;
            (reset > now && reset_superseded(reset, active_reset, duration)).then_some(reset)
        })
        .collect::<Vec<_>>();
    for old_reset in remaining {
        mutated |= close_superseded_cycle_with_hook(
            series,
            old_reset,
            active_reset,
            successor_duration,
            now,
            on_before_mutate,
        );
    }
    mutated
}

fn repair_closed_cycles(store: &mut Store, now: i64) -> bool {
    let mut mutated = false;
    for series in &mut store.series {
        mutated |= repair_series_closed_cycles_with_hook(series, now, &mut |_| {});
    }
    mutated
}

fn apply_known_duration(
    series: &mut SeriesState,
    reset_at: i64,
    duration_seconds: i64,
    source: DurationSource,
    used_percent: f64,
    now: i64,
) -> (HistoryOutcome, bool) {
    let mut mutated = false;
    let backward = is_backward_reset(series, reset_at, duration_seconds);
    let relearning = requires_observed_relearning(series);
    let transition = match observe_reset(series.rollover.as_ref(), reset_at, now) {
        Ok(transition) => transition,
        Err(reason) => return (HistoryOutcome::Unavailable(reason), false),
    };
    let next_rollover = Some(transition.state);
    if series.rollover != next_rollover {
        series.rollover = next_rollover;
        mutated = true;
    }
    if backward || relearning {
        if series.active_reset_at.is_some() {
            series.active_reset_at = None;
            mutated = true;
        }
        return (HistoryOutcome::LearningDuration, mutated);
    }
    mutated |= close_groups_superseded_by(series, reset_at, Some(duration_seconds), now);
    if series.active_reset_at != Some(reset_at) {
        series.active_reset_at = Some(reset_at);
        mutated = true;
    }
    mutated |= clean_active_partial_duration(series, reset_at, duration_seconds, now);
    let sampled = add_sample_if_new(
        series,
        reset_at,
        duration_seconds,
        source,
        used_percent,
        now,
    );
    mutated |= sampled;
    (
        HistoryOutcome::Ready {
            duration_seconds,
            source,
            sampled,
        },
        mutated,
    )
}

fn apply_observed_duration(
    series: &mut SeriesState,
    reset_at: i64,
    used_percent: f64,
    now: i64,
) -> Result<(HistoryOutcome, bool), HistoryError> {
    let mut mutated = false;
    let transition = match observe_reset(series.rollover.as_ref(), reset_at, now) {
        Ok(transition) => transition,
        Err(reason) => return Ok((HistoryOutcome::Unavailable(reason), false)),
    };
    let duration_seconds = transition.duration_seconds;
    let next_rollover = Some(transition.state);
    if series.rollover != next_rollover {
        series.rollover = next_rollover;
        mutated = true;
    }
    if let Some(duration_seconds) = duration_seconds {
        mutated |= close_groups_superseded_by(series, reset_at, Some(duration_seconds), now);
        if series.active_reset_at != Some(reset_at) {
            series.active_reset_at = Some(reset_at);
            mutated = true;
        }
        mutated |= clean_active_partial_duration(series, reset_at, duration_seconds, now);
        // Once an observed rollover is confirmed, subsequent polls use the
        // same phase-bucket admission rules as provider/contract samples. The
        // duplicate flag only describes the rollover state transition; it must
        // not suppress useful later samples in the ready cycle.
        let sampled = add_sample_if_new(
            series,
            reset_at,
            duration_seconds,
            DurationSource::Observed,
            used_percent,
            now,
        );
        mutated |= sampled;
        Ok((
            HistoryOutcome::Ready {
                duration_seconds,
                source: DurationSource::Observed,
                sampled,
            },
            mutated,
        ))
    } else {
        if series.active_reset_at != Some(reset_at) {
            mutated |= close_groups_superseded_by(series, reset_at, None, now);
            if series.active_reset_at.is_some() {
                series.active_reset_at = None;
                mutated = true;
            }
        }
        Ok((HistoryOutcome::LearningDuration, mutated))
    }
}

fn clean_active_partial_duration(
    series: &mut SeriesState,
    active_reset_at: i64,
    accepted_duration: i64,
    now: i64,
) -> bool {
    let active_samples = series
        .samples
        .iter()
        .filter(|sample| is_active_group_sample(active_reset_at, sample))
        .cloned()
        .collect::<Vec<_>>();
    if active_samples.is_empty() {
        return false;
    }

    let group_reset = active_samples
        .first()
        .map(|sample| normalize_reset(sample.reset_at, sample.duration_seconds));
    let is_complete = active_reset_at <= now
        && group_reset
            .filter(|reset| {
                active_samples.iter().all(|sample| {
                    normalize_reset(sample.reset_at, sample.duration_seconds) == *reset
                })
            })
            .and_then(|reset| retention_cycle_descriptor(reset, &active_samples, now))
            .is_some();
    if is_complete {
        return false;
    }

    let before_len = series.samples.len();
    series.samples.retain(|sample| {
        !is_active_group_sample(active_reset_at, sample)
            || sample.duration_seconds == accepted_duration
    });
    let mut mutated = series.samples.len() != before_len;
    mutated |= sort_samples_tracking_change(&mut series.samples);
    mutated
}

fn add_sample_if_new(
    series: &mut SeriesState,
    reset_at: i64,
    duration_seconds: i64,
    source: DurationSource,
    used_percent: f64,
    sampled_at: i64,
) -> bool {
    // `0.0 <=`, not `0.0 <`. A fresh window reads 0% used, and rejecting it
    // meant no cycle ever recorded its own start: the first stored sample was
    // always after some consumption, so `usedPercent` — the span between the
    // lowest and highest reading — understated every cycle by whatever had been
    // spent before the app first saw a non-zero number.
    //
    // Zero is not a "no data" sentinel here. By the time `enrich_snapshot_with`
    // builds an observation it has already dropped `PaceState::Unavailable`,
    // an unparseable reset and any non-finite reading, and its own range check
    // is `(0.0..=100.0)` — inclusive. The store was the only layer treating a
    // measured zero as an absence.
    if !(valid_duration(duration_seconds)
        && used_percent.is_finite()
        && (0.0..=100.0).contains(&used_percent))
    {
        return false;
    }
    let normalized_reset = normalize_sample_reset(reset_at, duration_seconds, sampled_at);
    let candidate = QuotaSample {
        reset_at: normalized_reset,
        duration_seconds,
        duration_source: source,
        used_percent,
        sampled_at,
        origin: SampleOrigin::LiveV3,
        plan: None,
    };
    if !validate_sample(&candidate) {
        return false;
    }
    let candidate_key = sample_key(&candidate);
    if let Some(index) = series
        .samples
        .iter()
        .position(|sample| sample_key(sample) == candidate_key)
    {
        let existing = &series.samples[index];
        // A cycle's own zero is never replaced. Admitting it (see the range
        // check above) bought nothing while this path could overwrite it: a
        // window that moves a point before its first bucket closes puts the
        // later reading in the same bucket, and the replacement guards below
        // all pass — later timestamp, larger value — so the stored cycle began
        // at a nonzero minimum again and `usedPercent`, the span between the
        // lowest and highest reading, understated it by exactly the amount the
        // zero was recorded to capture.
        //
        // Only the zero. Every other bucket keeps "newest wins", because
        // elsewhere the latest level is what the profile wants; at the start of
        // a cycle the BASELINE is, and there is only one sample that can carry
        // it.
        if existing.used_percent == 0.0 && used_percent > 0.0 {
            return false;
        }
        if (used_percent - existing.used_percent).abs() < 1.0
            || sampled_at < existing.sampled_at
            || (sampled_at == existing.sampled_at && used_percent <= existing.used_percent)
        {
            return false;
        }
        series.samples[index] = candidate;
        return true;
    }

    let cycle_count = series
        .samples
        .iter()
        .filter(|sample| {
            normalize_reset(sample.reset_at, sample.duration_seconds) == normalized_reset
        })
        .count();
    if cycle_count >= phase_bucket_count(duration_seconds) {
        return false;
    }
    series.samples.push(candidate);
    true
}

fn sample_key(sample: &QuotaSample) -> (i64, usize) {
    let normalized_reset = normalize_reset(sample.reset_at, sample.duration_seconds);
    (
        normalized_reset,
        phase_bucket(normalized_reset, sample.duration_seconds, sample.sampled_at),
    )
}

fn sample_order(left: &QuotaSample, right: &QuotaSample) -> std::cmp::Ordering {
    left.reset_at
        .cmp(&right.reset_at)
        .then(left.duration_seconds.cmp(&right.duration_seconds))
        .then(left.sampled_at.cmp(&right.sampled_at))
        .then(left.used_percent.total_cmp(&right.used_percent))
        .then_with(|| origin_order(left.origin).cmp(&origin_order(right.origin)))
        .then_with(|| source_order(left.duration_source).cmp(&source_order(right.duration_source)))
}

fn origin_order(origin: SampleOrigin) -> u8 {
    match origin {
        SampleOrigin::ImportedV2 => 0,
        SampleOrigin::LiveV3 => 1,
    }
}

fn source_order(source: DurationSource) -> u8 {
    match source {
        DurationSource::Provider => 0,
        DurationSource::Contract => 1,
        DurationSource::Observed => 2,
    }
}

fn series_order(left: &SeriesState, right: &SeriesState) -> std::cmp::Ordering {
    left.key().cmp(&right.key())
}

fn sort_samples_tracking_change(samples: &mut [QuotaSample]) -> bool {
    if samples
        .windows(2)
        .all(|pair| sample_order(&pair[0], &pair[1]).is_le())
    {
        return false;
    }
    samples.sort_by(sample_order);
    true
}

fn sort_series_tracking_change(series: &mut [SeriesState]) -> bool {
    if series
        .windows(2)
        .all(|pair| series_order(&pair[0], &pair[1]).is_le())
    {
        return false;
    }
    series.sort_by(series_order);
    true
}

fn normalize_reset(reset_at: i64, duration_seconds: i64) -> i64 {
    let quantum = duration_seconds
        .checked_div(100)
        .unwrap_or(0)
        .clamp(60, 300);
    let quantum = quantum.max(1);
    let quotient = reset_at.div_euclid(quantum);
    let remainder = reset_at.rem_euclid(quantum);
    let rounded = if remainder.saturating_mul(2) >= quantum {
        quotient.saturating_add(1)
    } else {
        quotient
    };
    rounded.saturating_mul(quantum)
}

fn normalize_sample_reset(reset_at: i64, duration_seconds: i64, sampled_at: i64) -> i64 {
    normalize_reset(reset_at, duration_seconds).clamp(
        sampled_at,
        sampled_at.saturating_add(duration_seconds.max(1)),
    )
}

fn normalize_legacy_reset(reset_at: i64) -> i64 {
    let quantum = 300_i64;
    let quotient = reset_at.div_euclid(quantum);
    let remainder = reset_at.rem_euclid(quantum);
    let rounded = if remainder >= quantum / 2 {
        quotient.saturating_add(1)
    } else {
        quotient
    };
    rounded.saturating_mul(quantum)
}

fn phase(sample: &QuotaSample) -> f64 {
    let normalized_reset = normalize_reset(sample.reset_at, sample.duration_seconds);
    let Some(remaining) = normalized_reset.checked_sub(sample.sampled_at) else {
        return 0.0;
    };
    (1.0 - remaining as f64 / sample.duration_seconds as f64).clamp(0.0, 1.0)
}

/// How many phase buckets a cycle of this length is divided into.
///
/// Derived from the duration rather than fixed, because a fixed count divides
/// every window into the same NUMBER of buckets and therefore gives long
/// windows coarse ones: at 48, a 5-hour session window buckets every six
/// minutes and a 7-day weekly window every 3.5 hours. A freshly reset weekly
/// window then holds one sample for its first 3.5 hours no matter how often
/// the app polls, because a second sample in the same bucket replaces the
/// first rather than joining it.
///
/// A WHOLE MULTIPLE of the floor, never an arbitrary hourly count. This is the
/// part that cannot be relaxed, and it cost a real store to learn: bucket
/// boundaries sit at `k / count` of the cycle, so a count that is not a
/// multiple of the previous one produces a grid that does not NEST inside it,
/// and two samples separated by the old grid can land in one new cell.
///
/// The first attempt was `duration / 1 hour`, which gives 168 for a weekly
/// window — and 168/48 is 3.5. On this author's own store that merged three
/// pairs of samples that 48 buckets had kept apart. `validate_series` treats a
/// duplicate sample key as corruption, and the response to a corrupt store is
/// quarantine, so a resolution change silently became a history wipe. The data
/// survived in the `.corrupt-*` file, which is the only reason this is a story
/// rather than a loss.
///
/// So: 48, or 4x that. A 7-day window at 192 buckets is 52.5 minutes each —
/// past the "one per hour" this was asked for — and a monthly one lands at
/// 3.75 hours. Short windows keep 48 and are byte-identical: five hours at 48
/// is already finer than the 60-second poll can fill.
pub(crate) fn phase_bucket_count(duration_seconds: i64) -> usize {
    // Above two days. A 48-hour window already buckets at one hour with the
    // floor, so nothing shorter has anything to gain.
    if duration_seconds > 2 * 86_400 {
        PHASE_BUCKET_COUNT * PHASE_BUCKET_MULTIPLE
    } else {
        PHASE_BUCKET_COUNT
    }
}

fn phase_bucket(reset_at: i64, duration_seconds: i64, sampled_at: i64) -> usize {
    let count = phase_bucket_count(duration_seconds);
    let remaining = reset_at.saturating_sub(sampled_at);
    let u = (1.0 - remaining as f64 / duration_seconds.max(1) as f64).clamp(0.0, 1.0);
    ((u * count as f64).floor() as usize).min(count - 1)
}

fn validate_sample(sample: &QuotaSample) -> bool {
    let Some(cycle_started_at) = sample.reset_at.checked_sub(sample.duration_seconds) else {
        return false;
    };
    valid_duration(sample.duration_seconds)
        && cycle_started_at <= sample.sampled_at
        && sample.sampled_at <= sample.reset_at
        && sample.used_percent.is_finite()
        // Inclusive of zero — see the admission rule in `admit`. `QuotaCurve`'s
        // Swift decoder mirrors this function exactly and must widen with it,
        // or a store containing a legitimate 0 would decode as corrupt.
        && (0.0 <= sample.used_percent && sample.used_percent <= 100.0)
}

fn validate_series(series: &SeriesState) -> bool {
    let key = series.key();
    let mut sample_keys = BTreeSet::new();
    let mut cycle_counts: BTreeMap<i64, usize> = BTreeMap::new();
    let samples_valid = series.samples.iter().all(|sample| {
        if !validate_sample(sample) || !sample_keys.insert(sample_key(sample)) {
            return false;
        }
        let reset = normalize_reset(sample.reset_at, sample.duration_seconds);
        let count = cycle_counts.entry(reset).or_default();
        *count += 1;
        // Same duration-derived cap `admit` enforces. A fixed one here would
        // call a store the writer legitimately produced corrupt — a weekly
        // cycle now holds up to 168 samples — and quarantine would then delete
        // the history this cap exists to bound.
        *count <= phase_bucket_count(sample.duration_seconds)
    });
    let rollover_valid = series.rollover.as_ref().is_none_or(|rollover| {
        if !agent_quota_duration::validate_observed_state(rollover) {
            return false;
        }
        match rollover {
            ObservedState::Watching { reset_at, .. }
            | ObservedState::Candidate {
                new_reset_at: reset_at,
                ..
            } => series
                .active_reset_at
                .is_none_or(|active_reset| active_reset == *reset_at),
            ObservedState::Ready { reset_at, .. } => series.active_reset_at == Some(*reset_at),
        }
    });
    let activity_valid = series
        .samples
        .iter()
        .all(|sample| series.last_activity_at >= sample.sampled_at)
        && series
            .rollover
            .as_ref()
            .is_none_or(|rollover| match rollover {
                ObservedState::Watching { last_seen_at, .. } => {
                    series.last_activity_at >= *last_seen_at
                }
                ObservedState::Candidate {
                    first_new_seen_at, ..
                } => series.last_activity_at >= *first_new_seen_at,
                ObservedState::Ready { last_seen_at, .. } => {
                    series.last_activity_at >= *last_seen_at
                }
            });
    key.is_valid() && rollover_valid && samples_valid && activity_valid
}

fn validate_store(store: &Store) -> bool {
    store.schema_version == HISTORY_SCHEMA_VERSION
        && store
            .series
            .windows(2)
            .all(|pair| series_order(&pair[0], &pair[1]).is_lt())
        && store.series.iter().all(validate_series)
}

/// Drop the fewest samples that make every series valid again, or report that
/// it cannot be done within the bound.
///
/// Every rule applied here is the one `validate_series` enforces, read through
/// the same functions: a duplicate `sample_key`, and a cycle carrying more
/// samples than `phase_bucket_count` allows. Oldest first, so the reading that
/// has been stored longest is the one kept and the newest observation — the
/// one this transaction exists to record — is never the casualty.
///
/// Returns `None` when the repair would exceed one series' `repair_drop_allowance`
/// or when the result still fails validation, leaving the caller to refuse the
/// write as it did before. Silence is not an option either way: a store that
/// needs more than a handful of drops is a different problem, and this must not
/// be the thing that hides it.
fn repair_invalid_series(store: &mut Store, now: i64) -> Option<usize> {
    let mut dropped = 0usize;
    for series in &mut store.series {
        if validate_series(series) {
            continue;
        }
        let mut ordered = series.samples.clone();
        ordered.sort_by(sample_order);
        let mut keys: BTreeSet<(i64, usize)> = BTreeSet::new();
        let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
        let mut kept: Vec<QuotaSample> = Vec::with_capacity(ordered.len());
        let mut series_dropped = 0usize;
        for sample in ordered {
            // Reserve the key only for a sample that is kept. Both the key and
            // the cap are derived from `duration_seconds`, and `sample_order`
            // sorts by `reset_at` before `duration_seconds`, so a short sample
            // (cap 48) can be cap-rejected ahead of a long one (cap 192) that
            // shares its key and is under its own cap. Inserting first made
            // that long sample a duplicate of a sample nobody kept, costing a
            // drop that was not needed -- and drops are what the allowance
            // spends before it refuses the write entirely.
            let key = sample_key(&sample);
            if keys.contains(&key) {
                series_dropped += 1;
                continue;
            }
            let reset = normalize_reset(sample.reset_at, sample.duration_seconds);
            let count = counts.entry(reset).or_default();
            if *count + 1 > phase_bucket_count(sample.duration_seconds) {
                series_dropped += 1;
                continue;
            }
            keys.insert(key);
            *count += 1;
            kept.push(sample);
        }
        // The allowance is a share of the series, not a flat count, because the
        // two quantities it has to separate scale with the series. Measured on
        // the store that produced #370: `claude/session.v1` needed 39 drops out
        // of 5815 samples (0.67%) after ten different `duration_seconds` values
        // bucketed one window ten ways, while the case this must still refuse —
        // a history being shredded — takes most of the series with it. A flat
        // bound cannot hold both ends: 8 refused the real repair and left every
        // provider's card dark for ever, and a flat 64 would be no bound at all
        // on a series of 80.
        if series_dropped > repair_drop_allowance(series.samples.len()) {
            return None;
        }
        dropped += series_dropped;
        series.samples = kept;
        if let Some(newest) = series.samples.iter().map(|s| s.sampled_at).max() {
            series.last_activity_at = series.last_activity_at.max(newest);
        }
    }
    validate_store_at(store, now).then_some(dropped)
}

/// How many samples a repair may drop from one series: `MAX_REPAIR_DROP_PERCENT`
/// of it, never fewer than `MAX_REPAIR_DROPS_PER_TRANSACTION` so that a short
/// series still has a workable allowance.
fn repair_drop_allowance(samples: usize) -> usize {
    (samples * MAX_REPAIR_DROP_PERCENT / 100).max(MAX_REPAIR_DROPS_PER_TRANSACTION)
}

fn store_clock_valid(store: &Store, upper_bound: i64) -> bool {
    debug_assert!(validate_store(store));
    store
        .series
        .iter()
        .all(|series| series.last_activity_at <= upper_bound)
}

fn validate_store_at(store: &Store, now: i64) -> bool {
    validate_store(store)
        && store
            .series
            .iter()
            .all(|series| series.last_activity_at <= now)
}

/// The activity timestamp `validate_series`'s `activity_valid` holds a
/// rollover to, per variant. `Candidate` has no `last_seen_at`; its activity
/// timestamp is `first_new_seen_at`. Cycle boundaries (`reset_at`,
/// `new_reset_at`, `old_reset_at`, `cycle_started_at`) are deliberately not
/// consulted here — see the module-level design note on `repair_store_at`.
fn rollover_activity_at(rollover: &ObservedState) -> i64 {
    match rollover {
        ObservedState::Watching { last_seen_at, .. }
        | ObservedState::Ready { last_seen_at, .. } => *last_seen_at,
        ObservedState::Candidate {
            first_new_seen_at, ..
        } => *first_new_seen_at,
    }
}

/// Repair a structurally valid store (`validate_store` already passed) whose
/// clock disagrees with the reading transaction: some series' derived
/// timestamps lead `upper_bound`. Structural failures never reach this
/// function; they still quarantine at the call site.
///
/// Every detection threshold below is `upper_bound` — the same ceiling
/// `validate_store_at` failed against, which is what "leads the ceiling"
/// means. Only the clamp target is `observation_now`: `is_stale_observation`
/// compares against `observation_now`, so clamping to `upper_bound` would
/// leave a repaired series' clock above the transaction body's clock, reject
/// this poll's observation as stale, and repeat identically on every future
/// load. Rollover detection only ever looks at activity timestamps
/// (`rollover_activity_at`), never at cycle boundaries: `reset_at` and
/// friends are future boundaries that lead `upper_bound` in essentially
/// every healthy rollover, and including them would drop every in-flight
/// rollover on every load.
///
/// **Precondition: `observation_now <= upper_bound`.** Every current caller
/// satisfies it — the transaction passes `observation_now.max(lock_time)` as
/// the ceiling, and the two read paths pass the same value for both. A caller
/// that broke it could produce a clamped `last_activity_at` above the ceiling,
/// which the post-body `validate_store_at` would reject, failing the whole
/// transaction for every provider rather than just one series.
/// Forget samples this build cannot place, keeping everything it can.
///
/// The three sample-level invariants `validate_series` enforces — each sample
/// individually valid, no two sharing a `sample_key`, and no cycle over its
/// bucket cap — are all statements about ONE sample being unusable. Failing the
/// store on them means one unusable sample discards every usable one beside it,
/// and the pace history's whole value is that it accumulates over weeks.
///
/// The newest sample wins a key collision, matching `admit`, which replaces
/// within a bucket rather than appending. Order is preserved otherwise, so a
/// store that needed no repair comes out byte-identical.
///
/// Also returns whether anything was dropped. Every branch that does not push
/// a sample drops one, so "fewer kept than offered" is exactly that.
fn drop_unplaceable_samples(mut store: Store) -> (Store, bool) {
    let mut dropped = false;
    for series in &mut store.series {
        let offered = series.samples.len();
        let mut seen: BTreeMap<(i64, usize), usize> = BTreeMap::new();
        let mut per_cycle: BTreeMap<i64, usize> = BTreeMap::new();
        let mut kept: Vec<QuotaSample> = Vec::with_capacity(series.samples.len());
        for sample in series.samples.drain(..) {
            if !validate_sample(&sample) {
                continue;
            }
            let key = sample_key(&sample);
            if let Some(index) = seen.get(&key).copied() {
                // Same bucket: keep the newer reading, as `admit` would.
                if sample.sampled_at > kept[index].sampled_at {
                    kept[index] = sample;
                }
                continue;
            }
            let reset = normalize_reset(sample.reset_at, sample.duration_seconds);
            let count = per_cycle.entry(reset).or_default();
            if *count >= phase_bucket_count(sample.duration_seconds) {
                continue;
            }
            *count += 1;
            seen.insert(key, kept.len());
            kept.push(sample);
        }
        dropped |= kept.len() < offered;
        series.samples = kept;
    }
    (store, dropped)
}

fn repair_store_at(mut store: Store, upper_bound: i64, observation_now: i64) -> Store {
    debug_assert!(
        observation_now <= upper_bound,
        "repair_store_at requires observation_now <= upper_bound"
    );
    for series in &mut store.series {
        if series.last_activity_at <= upper_bound {
            continue; // gated: a series at or below the ceiling is untouched
        }
        // A sample stamped past the ceiling cannot be verified against any
        // clock the reader trusts, so it goes. Only the sample: the ceiling
        // comes from the wall clock, and a clock that stepped back produces
        // exactly this shape, so dropping the whole series (as #206 did)
        // erased a history nothing was wrong with, and any later save made
        // that permanent. The gate above is enough to find every such sample:
        // `validate_store` has already passed, and its `activity_valid` puts
        // `last_activity_at` at or above every `sampled_at`.
        series
            .samples
            .retain(|sample| sample.sampled_at <= upper_bound);
        if series
            .rollover
            .as_ref()
            .is_some_and(|rollover| rollover_activity_at(rollover) > upper_bound)
        {
            series.rollover = None;
        }
        let floor = series
            .samples
            .iter()
            .map(|sample| sample.sampled_at)
            .max()
            .into_iter()
            .chain(series.rollover.as_ref().map(rollover_activity_at))
            .max();
        // `observation_now`, unless a surviving sample or rollover activity
        // sits between it and the ceiling, in which case that one.
        let clamped = series.last_activity_at.min(observation_now);
        series.last_activity_at = floor.map_or(clamped, |floor| floor.max(clamped));
    }
    store
}

fn duration_for_resolution(resolution: DurationResolution) -> Option<i64> {
    match resolution {
        DurationResolution::Ready {
            duration_seconds, ..
        } => Some(duration_seconds),
        DurationResolution::LearningDuration | DurationResolution::Unavailable(_) => None,
    }
}

fn duration_for_outcome(outcome: HistoryOutcome) -> Option<i64> {
    match outcome {
        HistoryOutcome::Ready {
            duration_seconds, ..
        } => Some(duration_seconds),
        HistoryOutcome::LearningDuration | HistoryOutcome::Unavailable(_) => None,
    }
}

fn find_target_series<'a>(store: &'a Store, key: &SeriesKey) -> Option<&'a SeriesState> {
    store.series.iter().find(|series| series.key() == *key)
}

#[derive(Debug, Clone)]
struct RetentionCycleDescriptor {
    reset_at: i64,
    duration_seconds: i64,
    cycle_started_at: i64,
    samples: Vec<QuotaSample>,
}

#[derive(Debug, Clone)]
struct CycleProfile {
    reset_at: i64,
    duration_seconds: i64,
    cycle_started_at: i64,
    points: Vec<FitPoint>,
    curve: Vec<f64>,
}

fn median_i64(values: impl IntoIterator<Item = i64>) -> Option<i64> {
    let mut values = values.into_iter().collect::<Vec<_>>();
    if values.is_empty() {
        return None;
    }
    values.sort_unstable();
    let middle = values.len() / 2;
    if values.len() % 2 == 1 {
        Some(values[middle])
    } else {
        Some(values[middle - 1].saturating_add(values[middle]) / 2)
    }
}

fn cycle_duration(samples: &[QuotaSample]) -> Option<i64> {
    median_i64(samples.iter().map(|sample| sample.duration_seconds))
        .filter(|duration| valid_duration(*duration))
}

fn grouped_samples(samples: &[QuotaSample]) -> BTreeMap<i64, Vec<QuotaSample>> {
    let mut groups = BTreeMap::new();
    for sample in samples.iter().filter(|sample| validate_sample(sample)) {
        groups
            .entry(normalize_reset(sample.reset_at, sample.duration_seconds))
            .or_insert_with(Vec::new)
            .push(sample.clone());
    }
    groups
}

fn cycle_meets_retention_coverage(reset_at: i64, samples: &[QuotaSample]) -> bool {
    if samples.len() < MIN_COMPLETE_BUCKETS {
        return false;
    }
    let Some(duration_seconds) = cycle_duration(samples) else {
        return false;
    };
    let mut buckets = BTreeSet::new();
    let mut phases = Vec::with_capacity(samples.len());
    for sample in samples {
        if !validate_sample(sample)
            || normalize_reset(sample.reset_at, sample.duration_seconds) != reset_at
        {
            return false;
        }
        buckets.insert(sample_key(sample).1);
        phases.push(phase(sample));
    }
    if buckets.len() < MIN_COMPLETE_BUCKETS {
        return false;
    }
    phases.sort_by(f64::total_cmp);
    let boundary = (0.10_f64).min(86_400.0 / duration_seconds as f64);
    let has_start = phases
        .first()
        .is_some_and(|phase| *phase <= boundary + EPSILON);
    let has_end = phases
        .last()
        .is_some_and(|phase| *phase + EPSILON >= 1.0 - boundary);
    if !has_start || !has_end {
        return false;
    }
    let max_gap = phases
        .iter()
        .copied()
        .fold((0.0_f64, 0.0_f64), |(largest, previous), current| {
            (largest.max(current - previous), current)
        })
        .0
        .max(1.0 - phases.last().copied().unwrap_or(0.0));
    max_gap <= MAX_PHASE_GAP + EPSILON
}

fn retention_cycle_descriptor(
    reset_at: i64,
    samples: &[QuotaSample],
    now: i64,
) -> Option<RetentionCycleDescriptor> {
    if samples.iter().any(|sample| sample.sampled_at > now) {
        return None;
    }
    let duration_seconds = cycle_duration(samples)?;
    // Restamped observed closes can quantize one duration-quantum past `now`.
    // An still-open window's reset sits hours or days ahead of that slack.
    if reset_at > now.saturating_add(duration_quantum(duration_seconds)) {
        return None;
    }
    if !cycle_meets_retention_coverage(reset_at, samples) {
        return None;
    }
    let cycle_started_at = reset_at.checked_sub(duration_seconds)?;
    Some(RetentionCycleDescriptor {
        reset_at,
        duration_seconds,
        cycle_started_at,
        samples: samples.to_vec(),
    })
}

fn fit_points_from_samples(samples: &[QuotaSample]) -> Vec<FitPoint> {
    samples
        .iter()
        .map(|sample| FitPoint {
            phase: phase(sample),
            bucket: sample_key(sample).1,
            used_percent: sample.used_percent,
        })
        .collect()
}

fn cycle_profile_from_descriptor(descriptor: &RetentionCycleDescriptor) -> Option<CycleProfile> {
    if descriptor
        .samples
        .iter()
        .any(|sample| sample.duration_seconds != descriptor.duration_seconds)
    {
        return None;
    }
    let points = fit_points_from_samples(&descriptor.samples);
    Some(CycleProfile {
        reset_at: descriptor.reset_at,
        duration_seconds: descriptor.duration_seconds,
        cycle_started_at: descriptor.cycle_started_at,
        curve: reconstruct_fit_curve(&points),
        points,
    })
}

fn cycle_profile(reset_at: i64, samples: &[QuotaSample], now: i64) -> Option<CycleProfile> {
    retention_cycle_descriptor(reset_at, samples, now)
        .and_then(|descriptor| cycle_profile_from_descriptor(&descriptor))
}

/// Every sample group the series holds except the one the window is still
/// inside.
///
/// This answers the RETENTION question — what stays on disk — and it is
/// deliberately not the modelling question. `retention_cycles` narrows this to
/// the groups a pace curve can be fitted to, which is a strictly smaller set:
/// `retention_cycle_descriptor` refuses a group whose reset sits in the future
/// and one whose samples do not reach the end of the window. Those are real
/// readings either way, and `retain_series` keeps them rather than deleting
/// them for failing a test about modelling (#370).
fn retainable_groups(series: &SeriesState, now: i64) -> Vec<(i64, Vec<QuotaSample>)> {
    let active_future = series.active_reset_at.filter(|reset| *reset > now);
    grouped_samples(&series.samples)
        .into_iter()
        .filter(|(_, samples)| {
            !active_future.is_some_and(|active| {
                samples
                    .iter()
                    .any(|sample| is_active_group_sample(active, sample))
            })
        })
        .collect()
}

/// Whether a group holds enough distinct readings to be worth keeping once it
/// can no longer be modelled.
///
/// This is a strict superset of what `retention_cycle_descriptor` accepts —
/// that function already requires `MIN_COMPLETE_BUCKETS` distinct buckets — so
/// one predicate covers both the cycles a curve is fitted to and the groups
/// that are only a record. The line it draws is substance, not modelability:
/// the two groups #370 lost held 51 readings each, while a reset the provider
/// moved backward leaves one or two samples stranded against a reset that will
/// never arrive, and those stay discardable.
fn group_holds_substance(samples: &[QuotaSample]) -> bool {
    samples
        .iter()
        .map(|sample| sample_key(sample).1)
        .collect::<BTreeSet<_>>()
        .len()
        >= MIN_COMPLETE_BUCKETS
}

fn retention_cycles(series: &SeriesState, now: i64) -> Vec<RetentionCycleDescriptor> {
    retainable_groups(series, now)
        .into_iter()
        .filter_map(|(reset_at, samples)| retention_cycle_descriptor(reset_at, &samples, now))
        .collect()
}

/// Whether a stored sample belongs to the cycle the window is still inside.
///
/// Both sides are normalized, and that is the whole point. `series.active_reset_at`
/// holds the RAW provider value while every stored sample holds
/// `normalize_sample_reset(...)`, so an exact comparison between them fails
/// whenever the provider's reset is not already on the quantum — which is the
/// ordinary case, not the exotic one (codex was off by 62s, grok by 19s). This
/// predicate is the producer's own answer and is published per point so no
/// consumer has to re-derive a quantization rule across the FFI boundary.
pub(crate) fn is_active_group_sample(active_reset_at: i64, sample: &QuotaSample) -> bool {
    validate_sample(sample)
        && normalize_reset(sample.reset_at, sample.duration_seconds)
            == normalize_reset(active_reset_at, sample.duration_seconds)
}
fn reconstruct_cycle_curve(samples: &[QuotaSample]) -> Vec<f64> {
    reconstruct_fit_curve(&fit_points_from_samples(samples))
}

fn reconstruct_fit_curve(points: &[FitPoint]) -> Vec<f64> {
    let mut points = points
        .iter()
        .filter(|point| {
            point.phase.is_finite()
                && (0.0..=1.0).contains(&point.phase)
                && point.used_percent.is_finite()
        })
        .map(|point| (point.phase, point.used_percent.clamp(0.0, 100.0)))
        .collect::<Vec<_>>();
    points.sort_by(|left, right| left.0.total_cmp(&right.0).then(left.1.total_cmp(&right.1)));

    let mut monotone = Vec::with_capacity(points.len() + 2);
    let mut running_max = 0.0_f64;
    for (phase, value) in points {
        running_max = running_max.max(value);
        monotone.push((phase, running_max));
    }
    let end = monotone.last().map(|(_, value)| *value).unwrap_or(0.0);
    monotone.push((0.0, 0.0));
    monotone.push((1.0, end));
    monotone.sort_by(|left, right| left.0.total_cmp(&right.0).then(left.1.total_cmp(&right.1)));
    running_max = 0.0;
    for (_, value) in &mut monotone {
        running_max = running_max.max(*value);
        *value = running_max.clamp(0.0, 100.0);
    }

    let mut curve = vec![0.0; GRID_POINT_COUNT];
    let mut upper = 1usize;
    for (index, value) in curve.iter_mut().enumerate() {
        let phase = index as f64 / (GRID_POINT_COUNT - 1) as f64;
        while upper < monotone.len() && monotone[upper].0 < phase {
            upper += 1;
        }
        if phase <= monotone[0].0 {
            *value = monotone[0].1;
        } else if phase >= monotone[monotone.len() - 1].0 {
            *value = monotone[monotone.len() - 1].1;
        } else {
            let high = monotone[upper.min(monotone.len() - 1)];
            let low = monotone[upper.saturating_sub(1)];
            let ratio = if high.0 <= low.0 {
                0.0
            } else {
                ((phase - low.0) / (high.0 - low.0)).clamp(0.0, 1.0)
            };
            *value = low.1 + (high.1 - low.1) * ratio;
        }
    }
    let mut maximum = 0.0_f64;
    for value in &mut curve {
        maximum = maximum.max(*value);
        *value = maximum.clamp(0.0, 100.0);
    }
    curve
}

fn historical_cycles(series: &SeriesState, current_reset_at: i64, now: i64) -> Vec<CycleProfile> {
    retention_cycles(series, now)
        .into_iter()
        .filter(|descriptor| descriptor.reset_at < current_reset_at)
        .filter_map(|descriptor| cycle_profile_from_descriptor(&descriptor))
        .collect()
}

fn series_nominal_duration(series: &SeriesState, now: i64) -> i64 {
    let completed = retention_cycles(series, now);
    median_i64(completed.iter().map(|cycle| cycle.duration_seconds))
        .or_else(|| {
            series
                .rollover
                .as_ref()
                .and_then(agent_quota_duration::observed_duration)
        })
        .or_else(|| median_i64(series.samples.iter().map(|sample| sample.duration_seconds)))
        .unwrap_or(1)
        .clamp(1, agent_quota_duration::MAX_DURATION_SECONDS)
}

fn retention_limits(nominal_duration: i64) -> (usize, i64) {
    let nominal = nominal_duration.max(1) as f64;
    let cycles = (28.0 * 86_400.0 / nominal).ceil() as usize;
    let retained = cycles.clamp(RETENTION_MIN_CYCLES, RETENTION_MAX_CYCLES);
    let horizon = (retained as i64)
        .saturating_mul(nominal_duration.max(1))
        .max(RETENTION_MIN_SECONDS)
        .clamp(RETENTION_MIN_SECONDS, RETENTION_MAX_SECONDS);
    (retained, horizon)
}

fn clear_stale_rollover(series: &mut SeriesState, now: i64) -> bool {
    let stale = series
        .rollover
        .as_ref()
        .is_some_and(|rollover| match rollover {
            ObservedState::Watching { reset_at, .. } => reset_at
                .checked_add(agent_quota_duration::ROLLOVER_GRACE_SECONDS)
                .is_some_and(|deadline| now > deadline),
            ObservedState::Candidate { old_reset_at, .. } => old_reset_at
                .checked_add(agent_quota_duration::ROLLOVER_GRACE_SECONDS)
                .is_some_and(|deadline| now > deadline),
            ObservedState::Ready { reset_at, .. } => reset_at
                .checked_add(agent_quota_duration::ROLLOVER_GRACE_SECONDS)
                .is_some_and(|deadline| now > deadline),
        });
    if stale {
        let changed = series.rollover.is_some() || series.active_reset_at.is_some();
        series.rollover = None;
        series.active_reset_at = None;
        return changed;
    }
    false
}

fn retain_series(series: &mut SeriesState, now: i64) -> bool {
    let now = now.max(series.last_activity_at);
    let mut mutated = clear_stale_rollover(series, now);
    let nominal = series_nominal_duration(series, now);
    let (retained_cycles, horizon) = retention_limits(nominal);
    let cutoff = now.saturating_sub(horizon);
    // Two budgets, because the groups have two jobs. `retained_cycles` is the
    // modelling budget and only cycles a curve can be fitted to may spend it;
    // a group kept purely as a record gets its own, so it cannot cost
    // `historical_cycles` a cycle it would have drawn from. Sharing one budget
    // looks harmless until it is full, which is where a real store lives:
    // `claude/session.v1` on the store behind #370 holds 133 groups against a
    // cap of 128.
    let modelable = retention_cycles(series, now)
        .into_iter()
        .map(|cycle| cycle.reset_at)
        .collect::<BTreeSet<_>>();
    let mut keep_completed = modelable
        .iter()
        .copied()
        .filter(|reset_at| *reset_at >= cutoff)
        .collect::<Vec<_>>();
    keep_completed.sort_unstable_by(|left, right| right.cmp(left));
    keep_completed.truncate(retained_cycles);

    // A window whose samples stop short of its end, or whose reset the
    // provider later revised so the recorded one now sits in the future, fails
    // `retention_cycle_descriptor` and used to be deleted outright — the
    // history card then reported no history for a window that had been sampled
    // for days. Measured on the store behind #370: two weekly groups of 51
    // samples each, and a session group of 38 whose last reading landed at
    // phase 0.796 against the 0.90 the coverage test wants.
    let mut keep_records = retainable_groups(series, now)
        .into_iter()
        .filter(|(reset_at, samples)| {
            !modelable.contains(reset_at) && *reset_at >= cutoff && group_holds_substance(samples)
        })
        .map(|(reset_at, samples)| {
            let used = samples.iter().any(|sample| sample.used_percent > 0.0);
            (used, reset_at)
        })
        .collect::<Vec<_>>();
    // Used windows first, then the newest: an unused one is worth a place only
    // while no used one needs it.
    keep_records.sort_unstable_by(|left, right| right.cmp(left));
    keep_records.truncate(RETENTION_RECORD_GROUPS);

    let keep_completed = keep_completed
        .into_iter()
        .chain(keep_records.into_iter().map(|(_, reset_at)| reset_at))
        .collect::<BTreeSet<_>>();
    let active_reset = series.active_reset_at;
    let before_len = series.samples.len();
    series.samples.retain(|sample| {
        let reset = normalize_reset(sample.reset_at, sample.duration_seconds);
        keep_completed.contains(&reset)
            || active_reset.is_some_and(|active| is_active_group_sample(active, sample))
    });
    mutated |= series.samples.len() != before_len;
    mutated |= sort_samples_tracking_change(&mut series.samples);

    if series.samples.is_empty()
        && series.rollover.is_some()
        && series.last_activity_at < now.saturating_sub(RETENTION_MIN_SECONDS)
    {
        series.rollover = None;
        series.active_reset_at = None;
        mutated = true;
    }
    if series.samples.is_empty() && series.rollover.is_none() && series.active_reset_at.is_some() {
        series.active_reset_at = None;
        mutated = true;
    }
    mutated
}

fn series_is_active(
    series: &SeriesState,
    key: &SeriesKey,
    active_keys: &BTreeSet<SeriesKey>,
    now: i64,
) -> bool {
    if active_keys.contains(key) {
        return true;
    }
    let reset_active = series.active_reset_at.is_some_and(|reset| {
        reset >= now.saturating_sub(agent_quota_duration::ROLLOVER_GRACE_SECONDS)
    });
    let rollover_active = series.rollover.as_ref().is_some_and(|rollover| {
        rollover_reset_at(rollover)
            >= now.saturating_sub(agent_quota_duration::ROLLOVER_GRACE_SECONDS)
    });
    reset_active || rollover_active
}

fn evict_inactive_series(
    store: &mut Store,
    active_keys: &BTreeSet<SeriesKey>,
    now: i64,
) -> Result<bool, HistoryError> {
    evict_inactive_series_tracking_other(store, active_keys, now, &|_| true)
}

fn evict_inactive_series_tracking_other(
    store: &mut Store,
    active_keys: &BTreeSet<SeriesKey>,
    now: i64,
    track_key: &impl Fn(&SeriesKey) -> bool,
) -> Result<bool, HistoryError> {
    if store.series.len() <= MAX_SERIES {
        return Ok(false);
    }
    let mut mutated = false;
    let mut inactive = store
        .series
        .iter()
        .filter(|series| !series_is_active(series, &series.key(), active_keys, now))
        .map(|series| (series.last_activity_at, series.key()))
        .collect::<Vec<_>>();
    inactive.sort();
    for (_, key) in inactive {
        if store.series.len() <= MAX_SERIES {
            break;
        }
        if let Ok(index) = store
            .series
            .binary_search_by(|series| series.key().cmp(&key))
        {
            store.series.remove(index);
            if track_key(&key) {
                mutated = true;
            }
        }
    }
    if store.series.len() > MAX_SERIES {
        return Err(HistoryError::StoreCapacity);
    }
    Ok(mutated)
}

fn evict_old_completed_samples(store: &mut Store, now: i64) -> Result<bool, HistoryError> {
    evict_old_completed_samples_tracking_other(store, now, &|_| true)
}

fn evict_old_completed_samples_tracking_other(
    store: &mut Store,
    _now: i64,
    track_key: &impl Fn(&SeriesKey) -> bool,
) -> Result<bool, HistoryError> {
    let total_samples = total_store_samples(store);
    if total_samples <= MAX_SAMPLES {
        return Ok(false);
    }
    let mut mutated = false;
    let mut candidates = Vec::new();
    let mut evictable_samples: usize = 0;
    for series in &store.series {
        let active_reset = series.active_reset_at;
        for (reset_at, samples) in grouped_samples(&series.samples) {
            if active_reset.is_some_and(|active| {
                samples
                    .iter()
                    .any(|sample| is_active_group_sample(active, sample))
            }) {
                continue;
            }
            // Every non-active group is a candidate, matching what
            // `retain_series` now keeps. Gating this on
            // `retention_cycle_descriptor` was consistent only while retention
            // deleted the groups that fail it: once they persist, a store can
            // reach `MAX_SAMPLES` holding nothing this loop is willing to
            // evict, and the `None` below turns a data-loss defect into a
            // `StoreCapacity` write failure instead of fixing it.
            evictable_samples = evictable_samples.saturating_add(samples.len());
            candidates.push((
                reset_at,
                series.provider_id.clone(),
                series.account_scope.clone(),
                series.window_key.clone(),
            ));
        }
    }
    // Fail atomically before mutating any series when completed-cycle eviction
    // cannot bring the store back within `MAX_SAMPLES` (`r4868360166`).
    if evictable_samples < total_samples - MAX_SAMPLES {
        return Err(HistoryError::StoreCapacity);
    }
    candidates.sort();
    while total_store_samples(store) > MAX_SAMPLES {
        let Some((reset_at, provider_id, account_scope, window_key)) = candidates.first().cloned()
        else {
            return Err(HistoryError::StoreCapacity);
        };
        candidates.remove(0);
        if let Some(series) = store.series.iter_mut().find(|series| {
            series.provider_id == provider_id
                && series.account_scope == account_scope
                && series.window_key == window_key
        }) {
            let before_len = series.samples.len();
            series.samples.retain(|sample| {
                normalize_reset(sample.reset_at, sample.duration_seconds) != reset_at
            });
            if series.samples.len() != before_len && track_key(&series.key()) {
                mutated = true;
            }
        }
    }
    Ok(mutated)
}

fn retain_store(
    store: &mut Store,
    now: i64,
    active_keys: &BTreeSet<SeriesKey>,
) -> Result<bool, HistoryError> {
    retain_store_tracking_other(store, now, active_keys, &|_| true)
}

fn retain_store_tracking_other(
    store: &mut Store,
    now: i64,
    active_keys: &BTreeSet<SeriesKey>,
    track_key: &impl Fn(&SeriesKey) -> bool,
) -> Result<bool, HistoryError> {
    let mut other_mutated = false;
    for series in &mut store.series {
        let key = series.key();
        let changed = retain_series(series, now);
        if changed && track_key(&key) {
            other_mutated = true;
        }
    }
    store.series.retain(|series| {
        let keep = !series.samples.is_empty()
            || series.rollover.is_some()
            || active_keys.contains(&series.key());
        if !keep && track_key(&series.key()) {
            other_mutated = true;
        }
        keep
    });
    other_mutated |= sort_series_tracking_change(&mut store.series);
    other_mutated |= evict_inactive_series_tracking_other(store, active_keys, now, track_key)?;
    other_mutated |= evict_old_completed_samples_tracking_other(store, now, track_key)?;
    store.series.retain(|series| {
        let keep = !series.samples.is_empty()
            || series.rollover.is_some()
            || active_keys.contains(&series.key());
        if !keep && track_key(&series.key()) {
            other_mutated = true;
        }
        keep
    });
    other_mutated |= sort_series_tracking_change(&mut store.series);
    Ok(other_mutated)
}

fn interpolate_curve(curve: &[f64], phase: f64) -> f64 {
    if curve.is_empty() {
        return 0.0;
    }
    if curve.len() == 1 {
        return curve[0];
    }
    let scaled = phase.clamp(0.0, 1.0) * (curve.len() - 1) as f64;
    let lower = scaled.floor() as usize;
    let upper = (lower + 1).min(curve.len() - 1);
    if lower == upper {
        curve[lower]
    } else {
        curve[lower] + (curve[upper] - curve[lower]) * (scaled - lower as f64)
    }
}

#[derive(Debug, Clone, Copy)]
struct BucketError {
    mse: f64,
    tail_mse: Option<f64>,
    tail_count: usize,
}

fn compare_fit_point_slices(left: &[FitPoint], right: &[FitPoint]) -> std::cmp::Ordering {
    for (left, right) in left.iter().zip(right) {
        let order = left
            .bucket
            .cmp(&right.bucket)
            .then(left.phase.total_cmp(&right.phase))
            .then(left.used_percent.total_cmp(&right.used_percent));
        if order != std::cmp::Ordering::Equal {
            return order;
        }
    }
    left.len().cmp(&right.len())
}

fn fit_points_by_bucket(points: &[FitPoint]) -> Option<Vec<(usize, Vec<FitPoint>)>> {
    let mut buckets = BTreeMap::<usize, Vec<FitPoint>>::new();
    for point in points {
        if !point.phase.is_finite()
            || !(0.0..=1.0).contains(&point.phase)
            || !point.used_percent.is_finite()
            || !(0.0 < point.used_percent && point.used_percent <= 100.0)
        {
            return None;
        }
        buckets.entry(point.bucket).or_default().push(*point);
    }
    let mut buckets = buckets.into_iter().collect::<Vec<_>>();
    for (_, points) in &mut buckets {
        points.sort_by(|left, right| {
            left.phase
                .total_cmp(&right.phase)
                .then(left.used_percent.total_cmp(&right.used_percent))
        });
    }
    buckets.sort_by(|left, right| {
        left.1[0]
            .phase
            .total_cmp(&right.1[0].phase)
            .then(left.0.cmp(&right.0))
    });
    (!buckets.is_empty()).then_some(buckets)
}

fn through_origin_beta(points: &[FitPoint]) -> Option<f64> {
    let mut ordered = points.to_vec();
    ordered.sort_by(|left, right| {
        left.bucket
            .cmp(&right.bucket)
            .then(left.phase.total_cmp(&right.phase))
            .then(left.used_percent.total_cmp(&right.used_percent))
    });
    let mut numerator = 0.0;
    let mut denominator = 0.0;
    for point in &ordered {
        numerator += point.phase * point.used_percent;
        denominator += point.phase * point.phase;
    }
    if !numerator.is_finite() || !denominator.is_finite() || denominator <= EPSILON {
        return None;
    }
    let beta = numerator / denominator;
    beta.is_finite().then_some(beta)
}

fn bucket_error(model: &[f64], points: &[FitPoint]) -> Option<BucketError> {
    let mut sum = 0.0;
    let mut count = 0usize;
    let mut tail_sum = 0.0;
    let mut tail_count = 0usize;
    for point in points {
        let residual = interpolate_curve(model, point.phase) - point.used_percent;
        if !residual.is_finite() {
            return None;
        }
        sum += residual * residual;
        count += 1;
        if point.phase + EPSILON >= TAIL_PHASE_THRESHOLD {
            tail_sum += residual * residual;
            tail_count += 1;
        }
    }
    if count == 0 || !sum.is_finite() {
        return None;
    }
    let mse = sum / count as f64;
    let tail_mse = (tail_count > 0).then(|| tail_sum / tail_count as f64);
    mse.is_finite().then_some(BucketError {
        mse,
        tail_mse,
        tail_count,
    })
}

fn aggregate_weighted_rms(values: &[(f64, f64)]) -> Option<f64> {
    let mut weighted_sum = 0.0;
    let mut total_weight = 0.0;
    for (value, weight) in values {
        if !value.is_finite() || !weight.is_finite() || *weight <= EPSILON {
            return None;
        }
        weighted_sum += value * weight;
        total_weight += weight;
    }
    if !weighted_sum.is_finite() || !total_weight.is_finite() || total_weight <= EPSILON {
        return None;
    }
    let rms = (weighted_sum / total_weight).sqrt();
    rms.is_finite().then_some(rms)
}

fn fit_lobo_cycle(points: &[FitPoint]) -> Option<(f64, Option<f64>, usize)> {
    let buckets = fit_points_by_bucket(points)?;
    let mut bucket_mse = Vec::with_capacity(buckets.len());
    let mut tail_sum = 0.0;
    let mut tail_count = 0usize;
    for (held_bucket, held_points) in &buckets {
        let training = points
            .iter()
            .copied()
            .filter(|point| point.bucket != *held_bucket)
            .collect::<Vec<_>>();
        if training.is_empty() {
            return None;
        }
        let model = reconstruct_fit_curve(&training);
        let error = bucket_error(&model, held_points)?;
        bucket_mse.push(error.mse);
        if let Some(mse) = error.tail_mse {
            tail_sum += mse * error.tail_count as f64;
            tail_count += error.tail_count;
        }
    }
    if bucket_mse.is_empty() {
        return None;
    }
    let mse = bucket_mse.iter().sum::<f64>() / bucket_mse.len() as f64;
    let tail_mse = (tail_count > 0).then_some(tail_sum / tail_count as f64);
    mse.is_finite().then_some((mse, tail_mse, tail_count))
}

fn fit_loco_cycle(
    held_out: &FitCycleInput,
    other_curves: &[(&[f64], f64)],
) -> Option<(f64, Option<f64>, usize)> {
    if other_curves.is_empty() {
        return None;
    }
    let buckets = fit_points_by_bucket(&held_out.points)?;
    let mut bucket_mse = Vec::with_capacity(buckets.len());
    let mut tail_sum = 0.0;
    let mut tail_count = 0usize;
    for (_, held_points) in buckets {
        let mut residual_sum = 0.0;
        let mut count = 0usize;
        let mut bucket_tail_sum = 0.0;
        let mut bucket_tail_count = 0usize;
        for point in &held_points {
            let values = other_curves
                .iter()
                .map(|(curve, _)| interpolate_curve(curve, point.phase))
                .collect::<Vec<_>>();
            let weights = other_curves
                .iter()
                .map(|(_, weight)| *weight)
                .collect::<Vec<_>>();
            let predicted = weighted_median(&values, &weights);
            let residual = predicted - point.used_percent;
            if !residual.is_finite() {
                return None;
            }
            residual_sum += residual * residual;
            count += 1;
            if point.phase + EPSILON >= TAIL_PHASE_THRESHOLD {
                bucket_tail_sum += residual * residual;
                bucket_tail_count += 1;
            }
        }
        if count == 0 {
            return None;
        }
        bucket_mse.push(residual_sum / count as f64);
        tail_sum += bucket_tail_sum;
        tail_count += bucket_tail_count;
    }
    if bucket_mse.is_empty() {
        return None;
    }
    let mse = bucket_mse.iter().sum::<f64>() / bucket_mse.len() as f64;
    let tail_mse = (tail_count > 0).then_some(tail_sum / tail_count as f64);
    mse.is_finite().then_some((mse, tail_mse, tail_count))
}

pub(crate) fn fit_completed_cycles(cycles: &[FitCycleInput]) -> Option<CompletedFitResult> {
    if cycles.is_empty() {
        return None;
    }
    let mut normalized = Vec::with_capacity(cycles.len());
    for cycle in cycles {
        if !cycle.recency_weight.is_finite()
            || cycle.recency_weight <= EPSILON
            || cycle.points.is_empty()
        {
            return None;
        }
        let points = fit_points_by_bucket(&cycle.points)?
            .into_iter()
            .flat_map(|(_, points)| points)
            .collect::<Vec<_>>();
        normalized.push((
            cycle.recency_weight,
            points,
            reconstruct_fit_curve(&cycle.points),
        ));
    }
    normalized.sort_by(|left, right| {
        left.0
            .total_cmp(&right.0)
            .then_with(|| compare_fit_point_slices(&left.1, &right.1))
            .then_with(|| {
                left.2
                    .iter()
                    .zip(&right.2)
                    .map(|(left, right)| left.total_cmp(right))
                    .find(|order| *order != std::cmp::Ordering::Equal)
                    .unwrap_or_else(|| left.2.len().cmp(&right.2.len()))
            })
    });

    let mut lobo = Vec::with_capacity(normalized.len());
    for (weight, points, _) in &normalized {
        let (mse, tail_mse, tail_count) = fit_lobo_cycle(points)?;
        lobo.push((*weight, mse, tail_mse, tail_count));
    }
    let lobo_overall = aggregate_weighted_rms(
        &lobo
            .iter()
            .map(|(weight, mse, _, _)| (*mse, *weight))
            .collect::<Vec<_>>(),
    )?;

    let loco = if normalized.len() >= 2 {
        let mut values = Vec::with_capacity(normalized.len());
        for (index, (weight, points, _)) in normalized.iter().enumerate() {
            let held_out = FitCycleInput {
                recency_weight: *weight,
                points: points.clone(),
            };
            let other_curves = normalized
                .iter()
                .enumerate()
                .filter(|(other_index, _)| *other_index != index)
                .map(|(_, (other_weight, _, curve))| (curve.as_slice(), *other_weight))
                .collect::<Vec<_>>();
            let (mse, tail_mse, tail_count) = fit_loco_cycle(&held_out, &other_curves)?;
            values.push((*weight, mse, tail_mse, tail_count));
        }
        Some(values)
    } else {
        None
    };
    let overall_rmse = match &loco {
        Some(values) => lobo_overall.max(aggregate_weighted_rms(
            &values
                .iter()
                .map(|(weight, mse, _, _)| (*mse, *weight))
                .collect::<Vec<_>>(),
        )?),
        None => lobo_overall,
    };

    let total_weight = normalized.iter().map(|(weight, _, _)| *weight).sum::<f64>();
    if !total_weight.is_finite() || total_weight <= EPSILON {
        return None;
    }
    let historical_curve = (0..GRID_POINT_COUNT)
        .map(|index| {
            let values = normalized
                .iter()
                .map(|(weight, _, curve)| (curve[index], *weight))
                .collect::<Vec<_>>();
            let values_only = values.iter().map(|(value, _)| *value).collect::<Vec<_>>();
            let weights = values.iter().map(|(_, weight)| *weight).collect::<Vec<_>>();
            weighted_median(&values_only, &weights)
        })
        .collect::<Vec<_>>();
    if historical_curve.iter().any(|value| !value.is_finite()) {
        return None;
    }

    let (tail_rmse, tail_cycle_count) = match loco {
        Some(values) => {
            let lobo_tail_values: Option<Vec<(f64, f64)>> = lobo
                .iter()
                .filter(|(_, _, _, count)| *count >= 3)
                .map(|(weight, _, mse, _)| mse.map(|value| (value, *weight)))
                .collect();
            let lobo_tail = lobo_tail_values.and_then(|values| aggregate_weighted_rms(&values));
            let loco_tail_values: Option<Vec<(f64, f64)>> = values
                .iter()
                .filter(|(_, _, _, count)| *count >= 3)
                .map(|(weight, _, mse, _)| mse.map(|value| (value, *weight)))
                .collect();
            let loco_tail = loco_tail_values.and_then(|values| aggregate_weighted_rms(&values));
            let complete_tail = lobo
                .iter()
                .zip(values.iter())
                .filter(
                    |((_, _, lobo_mse, lobo_count), (_, _, loco_mse, loco_count))| {
                        lobo_count >= &3
                            && loco_count >= &3
                            && lobo_mse.is_some()
                            && loco_mse.is_some()
                    },
                )
                .count();
            (
                lobo_tail.zip(loco_tail).map(|(lobo, loco)| lobo.max(loco)),
                complete_tail,
            )
        }
        None => {
            let tail_values: Option<Vec<(f64, f64)>> = lobo
                .iter()
                .filter(|(_, _, _, count)| *count >= 3)
                .map(|(weight, _, mse, _)| mse.map(|value| (value, *weight)))
                .collect();
            let tail = tail_values.and_then(|values| aggregate_weighted_rms(&values));
            let count = lobo.iter().filter(|(_, _, _, count)| *count >= 3).count();
            (tail, count)
        }
    };

    Some(CompletedFitResult {
        historical_curve,
        overall_rmse,
        tail_rmse,
        tail_cycle_count,
        total_weight,
    })
}

pub(crate) fn fit_partial_current(points: &[FitPoint]) -> Option<PartialFitResult> {
    let buckets = fit_points_by_bucket(points)?;
    if buckets.len() < 6 {
        return None;
    }
    let mut holdout_mse = Vec::with_capacity(buckets.len().saturating_sub(3));
    for index in 3..buckets.len() {
        let training = buckets[..index]
            .iter()
            .flat_map(|(_, points)| points.iter().copied())
            .collect::<Vec<_>>();
        let beta = through_origin_beta(&training)?;
        holdout_mse.push(heldout_linear_error(beta, &buckets[index].1)?);
    }
    if holdout_mse.len() < 3 {
        return None;
    }
    let walk_forward_rmse = (holdout_mse.iter().sum::<f64>() / holdout_mse.len() as f64).sqrt();
    let beta = through_origin_beta(points)?;
    if !walk_forward_rmse.is_finite() || !beta.is_finite() {
        return None;
    }
    Some(PartialFitResult {
        beta,
        walk_forward_rmse,
    })
}

fn heldout_linear_error(beta: f64, points: &[FitPoint]) -> Option<f64> {
    if !beta.is_finite() || points.is_empty() {
        return None;
    }
    let mse = points
        .iter()
        .map(|point| {
            let residual = beta * point.phase - point.used_percent;
            residual * residual
        })
        .sum::<f64>()
        / points.len() as f64;
    mse.is_finite().then_some(mse)
}

fn first_crossing(phase_now: f64, curve: &[f64], shift: f64, actual_at_now: f64) -> Option<f64> {
    if curve.len() < 2 {
        return None;
    }
    let denominator = (curve.len() - 1) as f64;
    let mut previous_phase = phase_now;
    let mut previous_value = actual_at_now;
    let start = ((phase_now * denominator).floor() as usize + 1).clamp(1, curve.len() - 1);
    for (index, value) in curve.iter().enumerate().skip(start) {
        let phase = index as f64 / denominator;
        if phase <= phase_now + EPSILON {
            continue;
        }
        let shifted = *value + shift;
        if previous_value < RUNOUT_THRESHOLD_PERCENT && shifted >= RUNOUT_THRESHOLD_PERCENT {
            let delta = shifted - previous_value;
            if delta.abs() <= EPSILON {
                return Some(phase);
            }
            let ratio = ((100.0 - previous_value) / delta).clamp(0.0, 1.0);
            return Some((previous_phase + ratio * (phase - previous_phase)).clamp(phase_now, 1.0));
        }
        previous_phase = phase;
        previous_value = shifted;
    }
    None
}

#[derive(Debug, Clone)]
struct TargetCalculation {
    complete_cycles: usize,
    pace: Option<HistoricalPace>,
}

fn calculate_target(
    store: &Store,
    key: &SeriesKey,
    reset_at: i64,
    duration_seconds: i64,
    actual: f64,
    now: i64,
) -> TargetCalculation {
    let Some(series) = find_target_series(store, key) else {
        return TargetCalculation {
            complete_cycles: 0,
            pace: None,
        };
    };
    let current_reset = normalize_reset(reset_at, duration_seconds);
    let cycles = historical_cycles(series, current_reset, now);
    TargetCalculation {
        complete_cycles: cycles.len(),
        pace: evaluate_current_from_series(
            series,
            &cycles,
            reset_at,
            duration_seconds,
            actual,
            now,
        ),
    }
}

fn evaluate_current(
    store: &Store,
    key: &SeriesKey,
    reset_at: i64,
    duration_seconds: i64,
    actual: f64,
    now: i64,
) -> Option<HistoricalPace> {
    let series = find_target_series(store, key)?;
    let cycles = historical_cycles(series, normalize_reset(reset_at, duration_seconds), now);
    evaluate_current_from_series(series, &cycles, reset_at, duration_seconds, actual, now)
}

/// The duration this window is advertised as lasting, read only from samples
/// that carry an advertised source.
///
/// `DurationSource::Observed` cannot identify a cut-short cycle by itself: it is
/// stamped both by [`close_superseded_cycle`] and by `apply_observed_duration`,
/// which is how a duration is legitimately learned from a provider that never
/// states one. Taking the nominal from the advertised samples alone, and then
/// measuring each cycle against it, separates those two without adding a field
/// to anything on disk.
///
/// `None` means nothing here ever advertised a duration.
fn advertised_nominal_duration(series: &SeriesState) -> Option<i64> {
    median_i64(
        series
            .samples
            .iter()
            .filter(|sample| sample.duration_source != DurationSource::Observed)
            .map(|sample| sample.duration_seconds),
    )
}

fn evaluate_current_from_series(
    series: &SeriesState,
    cycles: &[CycleProfile],
    reset_at: i64,
    duration_seconds: i64,
    actual: f64,
    now: i64,
) -> Option<HistoricalPace> {
    if !valid_duration(duration_seconds)
        || !actual.is_finite()
        || !(0.0..=100.0).contains(&actual)
        || reset_at <= now
    {
        return None;
    }
    // A cycle that an irregular reset cut short ended wherever the provider
    // chose to reset, not where the quota ran out: of fifteen real Codex
    // resets, twelve ended between 5% and 64% used. Fitting one puts that
    // value at u = 1.0 and teaches the curve that a full cycle ends there, so
    // the estimate is biased low, and biased further the more windows are
    // recovered. Such cycles stay retained and stay counted in
    // `complete_cycles` — the filter lives here rather than in
    // `historical_cycles` precisely so the window history still shows them.
    //
    // Reset jitter is bounded by the quantum, a fraction of one percent of the
    // window, while the cut-short cycles measured ran between 2% and 15% of
    // nominal. Nine tenths sits in the empty band between the two.
    let full_length;
    let cycles = match advertised_nominal_duration(series) {
        Some(nominal) => {
            full_length = cycles
                .iter()
                .filter(|cycle| {
                    cycle.duration_seconds.saturating_mul(10) >= nominal.saturating_mul(9)
                })
                .cloned()
                .collect::<Vec<_>>();
            full_length.as_slice()
        }
        // Nothing advertised a duration, so there is no nominal for a cycle to
        // fall short of, and every cycle here was learned the same way.
        None => cycles,
    };
    let normalized_current_reset = normalize_reset(reset_at, duration_seconds);
    let nominal_duration = median_i64(cycles.iter().map(|cycle| cycle.duration_seconds))
        .unwrap_or(duration_seconds)
        .clamp(1, agent_quota_duration::MAX_DURATION_SECONDS);
    let tau_cycles = (7.0 * 86_400.0 / nominal_duration as f64).clamp(3.0, 64.0);
    let weighted = cycles
        .iter()
        .map(|cycle| {
            let age_cycles = ((normalized_current_reset - cycle.reset_at).max(0) as f64)
                / nominal_duration as f64;
            let weight = (-age_cycles / tau_cycles).exp();
            (cycle, weight)
        })
        .collect::<Vec<_>>();
    if weighted
        .iter()
        .any(|(_, weight)| !weight.is_finite() || *weight <= EPSILON)
    {
        return None;
    }
    let fit_inputs = weighted
        .iter()
        .map(|(cycle, weight)| FitCycleInput {
            recency_weight: *weight,
            points: cycle.points.clone(),
        })
        .collect::<Vec<_>>();
    if let Some(fit) = fit_completed_cycles(&fit_inputs) {
        if let Some(quality) = fit_quality(fit.overall_rmse) {
            if let Some(pace) = evaluate_completed_projection(
                cycles,
                &weighted,
                fit,
                quality,
                reset_at,
                duration_seconds,
                actual,
                now,
            ) {
                return Some(pace);
            }
        }
    }
    evaluate_partial_projection(
        series,
        normalized_current_reset,
        reset_at,
        duration_seconds,
        actual,
        now,
    )
}

#[allow(clippy::too_many_arguments)]
fn evaluate_completed_projection(
    cycles: &[CycleProfile],
    weighted: &[(&CycleProfile, f64)],
    fit: CompletedFitResult,
    quality: f64,
    reset_at: i64,
    duration_seconds: i64,
    actual: f64,
    now: i64,
) -> Option<HistoricalPace> {
    let lambda = completed_blend_weight(quality, fit.total_weight)?;
    if fit.historical_curve.len() != GRID_POINT_COUNT {
        return None;
    }
    let denominator = (GRID_POINT_COUNT - 1) as f64;
    let mut expected_curve = fit.historical_curve;
    for (index, value) in expected_curve.iter_mut().enumerate() {
        let linear = 100.0 * index as f64 / denominator;
        *value = (lambda * *value + (1.0 - lambda) * linear).clamp(0.0, 100.0);
    }
    let mut expected_max = 0.0_f64;
    for value in &mut expected_curve {
        expected_max = expected_max.max(*value);
        *value = expected_max;
    }

    let elapsed = duration_seconds.saturating_sub(reset_at.saturating_sub(now));
    let phase_now = (elapsed as f64 / duration_seconds as f64).clamp(0.0, 1.0);
    let expected_now = interpolate_curve(&expected_curve, phase_now).clamp(0.0, 100.0);
    let total_weight = weighted.iter().map(|(_, weight)| *weight).sum::<f64>();
    let squared_weight = weighted
        .iter()
        .map(|(_, weight)| weight * weight)
        .sum::<f64>();
    if !total_weight.is_finite() || total_weight <= EPSILON || squared_weight <= EPSILON {
        return None;
    }
    let n_eff = total_weight * total_weight / squared_weight;
    if !n_eff.is_finite() {
        return None;
    }

    let mut weighted_run_out_mass = 0.0;
    let mut crossing_candidates = Vec::new();
    for (cycle, weight) in weighted {
        let mut extended = cycle.curve.clone();
        if let Some(cap_index) = extended
            .iter()
            .position(|value| *value >= RUNOUT_THRESHOLD_PERCENT)
            .filter(|index| *index > 0 && *index < extended.len() - 1)
        {
            let cap_phase = cap_index as f64 / denominator;
            let slope = extended[cap_index] / cap_phase;
            if slope.is_finite() {
                for (index, value) in extended.iter_mut().enumerate().skip(cap_index) {
                    *value = slope * index as f64 / denominator;
                }
            }
        }
        let historical_now = interpolate_curve(&extended, phase_now);
        let shift = actual - historical_now;
        let shifted_end = extended.last().copied().unwrap_or(0.0) + shift;
        if shifted_end >= RUNOUT_THRESHOLD_PERCENT {
            weighted_run_out_mass += *weight;
            if let Some(crossing) = first_crossing(phase_now, &extended, shift, actual) {
                crossing_candidates.push((
                    (crossing - phase_now).max(0.0) * duration_seconds as f64,
                    *weight,
                ));
            }
        }
    }

    let smoothed = ((weighted_run_out_mass + 0.5) / (total_weight + 1.0)).clamp(0.0, 1.0);
    let span = cycles
        .iter()
        .map(|cycle| cycle.reset_at)
        .max()?
        .saturating_sub(cycles.iter().map(|cycle| cycle.cycle_started_at).min()?);
    let risk_span =
        (4 * median_i64(cycles.iter().map(|cycle| cycle.duration_seconds))?.max(1)).max(7 * 86_400);
    let tail_pass = fit.tail_cycle_count == cycles.len()
        && fit
            .tail_rmse
            .is_some_and(|rmse| fit_quality(rmse).is_some());
    let risk_gate = cycles.len() >= 5 && n_eff >= 4.0 && span >= risk_span && tail_pass;
    let mut run_out_probability = risk_gate.then_some(smoothed);
    let mut will_last = smoothed < 0.5;
    let mut eta_seconds = None;
    if actual >= 100.0 {
        run_out_probability = Some(1.0);
        will_last = false;
        eta_seconds = Some(0.0);
    } else if !will_last {
        if crossing_candidates.is_empty() {
            will_last = true;
        } else {
            let values = crossing_candidates
                .iter()
                .map(|(eta, _)| *eta)
                .collect::<Vec<_>>();
            let weights = crossing_candidates
                .iter()
                .map(|(_, weight)| *weight)
                .collect::<Vec<_>>();
            eta_seconds = Some(weighted_median(&values, &weights).max(0.0));
        }
    }
    Some(HistoricalPace {
        expected_percent: expected_now,
        eta_seconds,
        will_last_to_reset: will_last,
        run_out_probability,
    })
}

fn evaluate_partial_projection(
    series: &SeriesState,
    normalized_current_reset: i64,
    reset_at: i64,
    duration_seconds: i64,
    actual: f64,
    now: i64,
) -> Option<HistoricalPace> {
    let active_reset = series.active_reset_at?;
    if normalize_reset(active_reset, duration_seconds) != normalized_current_reset {
        return None;
    }
    let active_samples = series
        .samples
        .iter()
        .filter(|sample| is_active_group_sample(active_reset, sample))
        .filter(|sample| sample.sampled_at <= now)
        .collect::<Vec<_>>();
    if active_samples.is_empty()
        || active_samples.iter().any(|sample| {
            sample.duration_seconds != duration_seconds
                || normalize_reset(sample.reset_at, sample.duration_seconds)
                    != normalized_current_reset
        })
    {
        return None;
    }
    let points = active_samples
        .iter()
        .map(|sample| FitPoint {
            phase: phase(sample),
            bucket: sample_key(sample).1,
            used_percent: sample.used_percent,
        })
        .collect::<Vec<_>>();
    let buckets = fit_points_by_bucket(&points)?;
    let phases = points.iter().map(|point| point.phase).collect::<Vec<_>>();
    let span =
        phases.iter().copied().reduce(f64::max)? - phases.iter().copied().reduce(f64::min)?;
    if buckets.len() < MIN_COMPLETE_BUCKETS || span + EPSILON < 0.10 {
        return None;
    }
    let fit = fit_partial_current(&points)?;
    let quality = fit_quality(fit.walk_forward_rmse)?;
    let lambda = partial_blend_weight(quality)?;
    let elapsed = duration_seconds.saturating_sub(reset_at.saturating_sub(now));
    let u_now = (elapsed as f64 / duration_seconds as f64).clamp(0.0, 1.0);
    let trend_demand = |phase: f64| (fit.beta * phase).max(0.0);
    let linear_demand = |phase: f64| 100.0 * phase;
    let base_demand =
        |phase: f64| lambda * trend_demand(phase) + (1.0 - lambda) * linear_demand(phase);
    let expected_now = base_demand(u_now).clamp(0.0, 100.0);
    if actual >= 100.0 {
        return Some(HistoricalPace {
            expected_percent: expected_now,
            eta_seconds: Some(0.0),
            will_last_to_reset: false,
            run_out_probability: Some(1.0),
        });
    }
    let base_slope = lambda * fit.beta + (1.0 - lambda) * 100.0;
    if !base_slope.is_finite() || base_slope <= EPSILON {
        return None;
    }
    let shift = actual - base_demand(u_now);
    let shifted_end = base_demand(1.0) + shift;
    let (eta_seconds, will_last_to_reset) = if shifted_end < 100.0 - EPSILON {
        (None, true)
    } else {
        let crossing = (100.0 - shift) / base_slope;
        if !crossing.is_finite() || crossing <= u_now || crossing > 1.0 {
            return None;
        }
        (
            Some(((crossing.clamp(u_now, 1.0) - u_now) * duration_seconds as f64).max(0.0)),
            false,
        )
    };
    if will_last_to_reset != eta_seconds.is_none() {
        return None;
    }
    Some(HistoricalPace {
        expected_percent: expected_now,
        eta_seconds,
        will_last_to_reset,
        run_out_probability: None,
    })
}

fn with_locked_transaction_with_mode<T>(
    mode: StorageMode,
    path: &Path,
    observation_now: i64,
    transaction_clock: impl FnOnce() -> i64,
    body: impl FnOnce(&mut Store, &mut bool) -> Result<T, HistoryError>,
) -> Result<T, HistoryError> {
    with_locked_transaction_with_cache(
        mode,
        path,
        observation_now,
        transaction_clock,
        &HISTORY_PROCESS_LOCK,
        verified_file_fingerprint,
        |path, store| save_store_atomic_with_mode(mode, path, store),
        body,
    )
}

fn with_locked_transaction_with_save_and_mode<T>(
    mode: StorageMode,
    path: &Path,
    observation_now: i64,
    transaction_clock: impl FnOnce() -> i64,
    save: impl FnOnce(&Path, &mut Store) -> io::Result<()>,
    body: impl FnOnce(&mut Store, &mut bool) -> Result<T, HistoryError>,
) -> Result<T, HistoryError> {
    with_locked_transaction_with_cache(
        mode,
        path,
        observation_now,
        transaction_clock,
        &HISTORY_PROCESS_LOCK,
        verified_file_fingerprint,
        save,
        body,
    )
}

#[allow(clippy::too_many_arguments)]
fn with_locked_transaction_with_cache<T>(
    mode: StorageMode,
    path: &Path,
    observation_now: i64,
    transaction_clock: impl FnOnce() -> i64,
    cache: &Mutex<Option<CachedHistoryStore>>,
    fingerprint_fn: impl Fn(&Path, &fs::Metadata) -> Option<HistoryFileFingerprint>,
    save: impl FnOnce(&Path, &mut Store) -> io::Result<()>,
    body: impl FnOnce(&mut Store, &mut bool) -> Result<T, HistoryError>,
) -> Result<T, HistoryError> {
    with_locked_transaction_with_cache_and_span(
        mode,
        path,
        observation_now,
        observation_now,
        transaction_clock,
        cache,
        fingerprint_fn,
        save,
        Saving::Changes,
        body,
    )
}

/// Whatever the loader repaired, and a file whose writer could not be told from
/// another one, is saved at once, whatever `saving` says.
#[allow(clippy::too_many_arguments)]
fn with_locked_transaction_with_cache_and_span<T>(
    mode: StorageMode,
    path: &Path,
    validation_now: i64,
    repair_clamp_now: i64,
    transaction_clock: impl FnOnce() -> i64,
    cache: &Mutex<Option<CachedHistoryStore>>,
    fingerprint_fn: impl Fn(&Path, &fs::Metadata) -> Option<HistoryFileFingerprint>,
    save: impl FnOnce(&Path, &mut Store) -> io::Result<()>,
    saving: Saving,
    body: impl FnOnce(&mut Store, &mut bool) -> Result<T, HistoryError>,
) -> Result<T, HistoryError> {
    debug_assert!(
        repair_clamp_now <= validation_now,
        "with_locked_transaction_with_cache_and_span requires repair_clamp_now <= validation_now"
    );
    let directory = path.parent().ok_or(HistoryError::StorageUnavailable)?;
    ensure_real_directory_with_mode(mode, directory)
        .map_err(|_| HistoryError::StorageUnavailable)?;

    let mut cache_guard = lock_history_cache(cache);
    let lock_file = open_history_lock(mode, &directory.join(HISTORY_LOCK_FILE_NAME))?;
    let lock_time = transaction_clock();
    let upper_bound = validation_now.max(lock_time);
    let mut unsaved_since = None;

    let loaded: Result<(LoadedStore, Option<HistoryFileFingerprint>, bool), HistoryError> =
        (|| {
            let opened = match open_existing_owner_only_with_meta_and_mode(mode, path) {
                Ok(Some(opened)) => opened,
                Ok(None) => {
                    *cache_guard = None;
                    return Ok((
                        LoadedStore {
                            store: Store::default(),
                            quarantined: false,
                            repaired: false,
                        },
                        None,
                        false,
                    ));
                }
                Err(_) => {
                    cache_guard.take_if(|cached| cached.unsaved_since.is_none());
                    return Err(HistoryError::Read);
                }
            };

            let probe_fp = (!opened.permissions_tightened)
                .then(|| fingerprint_fn(path, &opened.metadata))
                .flatten();
            if probe_fp.as_ref().is_some_and(|fp| {
                cache_guard
                    .as_ref()
                    .is_some_and(|cached| cached.fingerprint == *fp)
            }) {
                // Take the cached store out of the lock BEFORE any in-place mutation (`SEC-S1-2`).
                let cached = cache_guard
                    .take()
                    .expect("checked cached history entry above");
                unsaved_since = cached.unsaved_since;
                let clock_repaired = !store_clock_valid(&cached.store, upper_bound);
                let store = if clock_repaired {
                    repair_store_at(cached.store, upper_bound, repair_clamp_now)
                } else {
                    cached.store
                };
                return Ok((
                    LoadedStore {
                        store,
                        quarantined: false,
                        repaired: cached.dropped_on_load || clock_repaired,
                    },
                    Some(cached.fingerprint),
                    false,
                ));
            }

            // Cache miss: clear stale entry before loading or quarantining (`SEC-S1-3`).
            *cache_guard = None;
            match load_from_opened_file(mode, path, opened, validation_now, &fingerprint_fn)? {
                DiskLoadOutcome::Missing => Ok((
                    LoadedStore {
                        store: Store::default(),
                        quarantined: false,
                        repaired: false,
                    },
                    None,
                    false,
                )),
                DiskLoadOutcome::Quarantined => Ok((
                    LoadedStore {
                        store: Store::default(),
                        quarantined: true,
                        repaired: false,
                    },
                    None,
                    false,
                )),
                DiskLoadOutcome::Loaded {
                    store,
                    dropped_on_load,
                    fingerprint,
                } => {
                    let clock_repaired = !store_clock_valid(&store, upper_bound);
                    let store = if clock_repaired {
                        repair_store_at(store, upper_bound, repair_clamp_now)
                    } else {
                        store
                    };
                    Ok((
                        LoadedStore {
                            store,
                            quarantined: false,
                            repaired: dropped_on_load || clock_repaired,
                        },
                        fingerprint,
                        true,
                    ))
                }
            }
        })();

    let result = match loaded {
        Ok((mut loaded, loaded_fingerprint, loaded_from_disk)) => {
            #[cfg(test)]
            let before_snapshot = loaded.store.clone();
            // A transaction that fails must not take earlier unsaved changes
            // with it.
            let keep = |store, fingerprint: &Option<HistoryFileFingerprint>| {
                Some(CachedHistoryStore {
                    fingerprint: fingerprint.clone()?,
                    store,
                    dropped_on_load: false,
                    unsaved_since: Some(unsaved_since?),
                })
            };
            let earlier = unsaved_since.map(|_| loaded.store.clone());
            let mut body_mutated = false;
            let result = body(&mut loaded.store, &mut body_mutated);
            match result {
                Ok(value) => {
                    #[cfg(test)]
                    assert_eq!(
                        body_mutated,
                        loaded.store != before_snapshot,
                        "transaction body mutated flag diverged from actual store equality"
                    );

                    // Sort canonically BEFORE validation/repair so any mixed-duration
                    // cap violation exposed by canonical ordering is repaired before
                    // saving and caching (guaranteeing cached & persisted stores always
                    // satisfy `validate_store`).
                    let mut store_mutated = body_mutated;
                    if store_mutated || loaded.repaired {
                        store_mutated |= sort_store_in_place(&mut loaded.store);
                    }
                    let repair_ok = if !validate_store_at(&loaded.store, upper_bound) {
                        match repair_invalid_series(&mut loaded.store, upper_bound) {
                            Some(_dropped) => {
                                store_mutated = true;
                                true
                            }
                            None => false,
                        }
                    } else {
                        true
                    };

                    // Not housekeeping, which may fail in silence.
                    let must_save =
                        body_mutated || (saving == Saving::All && unsaved_since.is_some());
                    if !repair_ok {
                        // A canonicalization-triggered violation exceeding the bounded
                        // repair allowance when the body changed nothing is loader-only
                        // housekeeping: skip the write, leave cache empty, and preserve
                        // the body's result instead of turning a read-like poll into
                        // `HistoryError::Serialize`.
                        *cache_guard = earlier.and_then(|store| keep(store, &loaded_fingerprint));
                        if !must_save {
                            Ok(value)
                        } else {
                            Err(HistoryError::Serialize)
                        }
                    } else {
                        #[cfg(test)]
                        assert_eq!(
                            store_mutated,
                            loaded.store != before_snapshot,
                            "post-repair mutated flag diverged from actual store equality"
                        );

                        let wait_from = unsaved_since.unwrap_or(lock_time);
                        let may_wait = match saving {
                            Saving::All => false,
                            Saving::Changes => !store_mutated,
                            Saving::Later => true,
                        } && may_wait_since(wait_from, lock_time)
                            && !loaded.repaired
                            && !loaded.quarantined
                            && loaded_fingerprint.is_some()
                            && store_within_cache_bounds(&loaded.store);
                        if may_wait && (store_mutated || unsaved_since.is_some()) {
                            if loaded_from_disk {
                                shrink_store_for_cache(&mut loaded.store);
                            }
                            *cache_guard =
                                loaded_fingerprint.map(|fingerprint| CachedHistoryStore {
                                    fingerprint,
                                    store: loaded.store,
                                    dropped_on_load: false,
                                    unsaved_since: Some(wait_from),
                                });
                            Ok(value)
                        } else if !store_mutated && !loaded.repaired && unsaved_since.is_none() {
                            // Clean no-op: disk was not rewritten and `loaded.store` is still the
                            // untouched pre-clock-repair store with `dropped_on_load == false`.
                            if let Some(fingerprint) = loaded_fingerprint
                                .filter(|_| store_within_cache_bounds(&loaded.store))
                            {
                                if loaded_from_disk {
                                    shrink_store_for_cache(&mut loaded.store);
                                }
                                *cache_guard = Some(CachedHistoryStore {
                                    fingerprint,
                                    store: loaded.store,
                                    dropped_on_load: false,
                                    unsaved_since: None,
                                });
                            }
                            Ok(value)
                        } else {
                            match save(path, &mut loaded.store) {
                                Err(_) => {
                                    // Writing back only the loader's repair (including any
                                    // canonicalization-triggered bounded repair when the body
                                    // changed nothing) is housekeeping: the body's result does
                                    // not depend on it, and the next load repeats the repair in
                                    // memory. Failing here would turn a full disk into "history
                                    // unavailable" for every provider on every poll. Cache
                                    // remains empty (`SEC-S1-2`), unless it has to keep
                                    // changes of earlier polls for the next try.
                                    *cache_guard = keep(loaded.store, &loaded_fingerprint);
                                    if !must_save {
                                        Ok(value)
                                    } else {
                                        Err(HistoryError::AtomicSave)
                                    }
                                }
                                Ok(()) => {
                                    // Leave `*cache_guard` empty (`None`) after a mutating save
                                    // until the next verified disk load populates it: every
                                    // cached `Store` then originates from a verified disk parse
                                    // with zero post-save reopen TOCTOU.
                                    Ok(value)
                                }
                            }
                        }
                    }
                }
                Err(error) => {
                    *cache_guard = earlier.and_then(|store| keep(store, &loaded_fingerprint));
                    Err(error)
                }
            }
        }
        Err(error) => Err(error),
    };
    let unlock = fs2::FileExt::unlock(&lock_file).map_err(|_| HistoryError::LockRelease);
    match (result, unlock) {
        (Err(error), _) => Err(error),
        (Ok(_value), Err(error)) => Err(error),
        (Ok(value), Ok(())) => Ok(value),
    }
}

fn read_legacy_v2_with_mode(_mode: StorageMode, path: &Path) -> io::Result<Option<Vec<u8>>> {
    read_legacy_v2_with_limit(path, MAX_PREALLOC_READ_BYTES)
}

fn read_legacy_v2_with_limit(path: &Path, max_bytes: usize) -> io::Result<Option<Vec<u8>>> {
    let Some(mut opened) = open_existing_regular_file_readonly(path)? else {
        return Ok(None);
    };
    let cap = usize::try_from(opened.metadata.len())
        .unwrap_or(0)
        .min(max_bytes)
        .saturating_add(1);
    let mut bytes = Vec::with_capacity(cap);
    let limit = (max_bytes as u64).saturating_add(1);
    (&mut opened.file).take(limit).read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "legacy history artifact exceeds maximum readable size",
        ));
    }
    verify_open_regular_file(path, &opened.file)?;
    Ok(Some(bytes))
}

fn load_store(path: &Path, now: i64) -> Result<LoadedStore, HistoryError> {
    load_store_at_with_mode(StorageMode::Generic, path, now, now)
}

/// Upgrade a store deserialized from disk to `HISTORY_SCHEMA_VERSION`.
///
/// v3 → v4 adds `QuotaSample::plan`, which `#[serde(default)]` has already
/// filled with `None` by the time this runs. Nothing else differs, so the
/// upgrade is the version stamp alone — and deliberately nothing more. Reading
/// a plan for samples taken before the field existed would turn a known
/// unknown into an unknown error: the user's history contains a real plan
/// change, and a backfilled value would be wrong for one side of it while
/// every downstream check kept working on the wrong answer.
///
/// **Placed between deserialization and `validate_store`, and the version
/// equality inside `validate_store` is left exactly as strict.** That check
/// demands an exact version match
/// and is also the gate `validate_store_at` applies before a transaction
/// writes (`save_store_atomic_with_mode`). Relaxing it there would let a store
/// still stamped `3` reach the writer and produce a file whose version field
/// says 3 while its samples carry `plan` — a shape no version of this code can
/// read back, written irreversibly.
///
/// **The upgrade is lazy, and that is the chosen semantics.** The transaction
/// snapshots `before` from the value this function returns and writes only when
/// the store actually changed or `LoadedStore::repaired` is set, and a bare
/// version bump sets neither, so it does not trigger a write;
/// `read_series_at_path_with_mode` never writes at all. The file therefore
/// stays `"schemaVersion": 3` on disk until the next
/// transaction that had a reason to write anyway, re-upgrading in memory on
/// every load until then. Chosen over an eager upgrade because writing is the
/// only irreversible act here, and because a file still stamped 3 is one an
/// older build can still read — the downgrade window closes when the file is
/// rewritten, not when this code ships. The cost is that the on-disk format
/// converts at an unpredictable moment, which is why it is documented here,
/// in `architecture.md`, and in `verification.md`: someone inspecting the file
/// and finding `3` would otherwise read it as a failed migration.
///
/// A store at any other version is returned untouched for `validate_store` to
/// reject, which quarantines it. That covers a file written by a future build.
///
/// **Ordering against `drop_unplaceable_samples`** (PR #227, which occupies
/// this same position): the upgrade runs first. The two are commutative today
/// — that pass reads only `series.samples` and this one writes only
/// `schema_version` — so the order is chosen for the case where they stop
/// being commutative. A migration that ever rewrites samples must run before
/// the pass that judges whether a sample is placeable, or the judging happens
/// against the shape the previous version wrote. Version first, samples
/// second, and a future migration inherits the order rather than re-deciding
/// it under merge pressure.
fn migrate_store_to_current(mut store: Store) -> Store {
    if store.schema_version == HISTORY_SCHEMA_VERSION_V3 {
        store.schema_version = HISTORY_SCHEMA_VERSION;
    }
    store
}

fn parse_and_validate_store_bytes(bytes: &[u8]) -> Option<(Store, bool)> {
    #[cfg(test)]
    PARSE_CALL_COUNT.with(|count| count.set(count.get().saturating_add(1)));

    // Drop offending SAMPLES before condemning the FILE. A duplicate sample key
    // and a cycle over its bucket cap are per-sample facts, and quarantine is
    // per-store: a resolution change once turned three bad keys out of 2,775
    // samples into 31 series moved aside and every window back to "learning
    // history". Nothing about that file was untrustworthy — 99.9% of it was the
    // same data it had been a minute earlier.
    //
    // Quarantine stays for what it was for: bytes that will not parse, a
    // schema version this build does not speak, series out of order — things
    // that say the file did not come from here. A sample this build cannot
    // place is a sample to forget, not a history to burn.
    serde_json::from_slice::<Store>(bytes)
        .ok()
        // Version before samples, and the reason is not one you can observe
        // here. `drop_unplaceable_samples` judges every sample against the
        // CURRENT bucket rules and per-cycle cap, so a migration that rewrites
        // `sampled_at`, `reset_at`, or `duration_seconds` must run before it —
        // otherwise its output is judged by coordinates it was in the middle
        // of changing. v3→v4 rewrites none of those (it stamps the version and
        // relies on `serde(default)` for `plan`), so these two commute today:
        // read and write sets are disjoint. The constraint is prospective, and
        // it is written down now because the migration that needs it will not
        // be able to add it retroactively.
        .map(migrate_store_to_current)
        .map(drop_unplaceable_samples)
        .filter(|(store, _)| validate_store(store))
}

const MAX_PREALLOC_READ_BYTES: usize = 64 * 1024 * 1024;

fn shrink_store_for_cache(store: &mut Store) {
    store.series.shrink_to_fit();
    for series in &mut store.series {
        series.samples.shrink_to_fit();
    }
}

fn load_from_opened_file(
    mode: StorageMode,
    path: &Path,
    mut opened: OpenedRegularFile,
    quarantine_now: i64,
    fingerprint_fn: &impl Fn(&Path, &fs::Metadata) -> Option<HistoryFileFingerprint>,
) -> Result<DiskLoadOutcome, HistoryError> {
    let cap = usize::try_from(opened.metadata.len())
        .unwrap_or(0)
        .min(MAX_PREALLOC_READ_BYTES)
        .saturating_add(1);
    let mut bytes = Vec::with_capacity(cap);
    opened
        .file
        .read_to_end(&mut bytes)
        .map_err(|_| HistoryError::Read)?;
    let post_meta = verify_open_regular_file_with_mode(mode, path, &opened.file)
        .map_err(|_| HistoryError::Read)?;

    if let Some((store, dropped_on_load)) = parse_and_validate_store_bytes(&bytes) {
        let fingerprint = match (
            fingerprint_fn(path, &opened.metadata),
            fingerprint_fn(path, &post_meta),
        ) {
            (Some(before), Some(after)) if before == after => Some(after),
            _ => None,
        };
        return Ok(DiskLoadOutcome::Loaded {
            store,
            dropped_on_load,
            fingerprint,
        });
    }

    quarantine_corrupt_with_mode(mode, path, quarantine_now)
        .map_err(|_| HistoryError::CorruptQuarantine)?;
    Ok(DiskLoadOutcome::Quarantined)
}

fn load_store_at_with_mode(
    mode: StorageMode,
    path: &Path,
    validation_now: i64,
    quarantine_now: i64,
) -> Result<LoadedStore, HistoryError> {
    let Some(opened) =
        open_existing_owner_only_with_meta_and_mode(mode, path).map_err(|_| HistoryError::Read)?
    else {
        return Ok(LoadedStore {
            store: Store::default(),
            quarantined: false,
            repaired: false,
        });
    };

    match load_from_opened_file(mode, path, opened, quarantine_now, &|_, _| None)? {
        DiskLoadOutcome::Missing => Ok(LoadedStore {
            store: Store::default(),
            quarantined: false,
            repaired: false,
        }),
        DiskLoadOutcome::Quarantined => Ok(LoadedStore {
            store: Store::default(),
            quarantined: true,
            repaired: false,
        }),
        DiskLoadOutcome::Loaded {
            store,
            dropped_on_load,
            ..
        } => {
            // `repair_store_at` always changes a store that failed this check: the
            // failure is some `last_activity_at` above the ceiling, and the repair
            // drops the samples stamped past the ceiling and lowers the timestamp.
            let clock_repaired = !store_clock_valid(&store, validation_now);
            let store = if clock_repaired {
                repair_store_at(store, validation_now, quarantine_now)
            } else {
                store
            };
            Ok(LoadedStore {
                store,
                quarantined: false,
                repaired: dropped_on_load || clock_repaired,
            })
        }
    }
}

fn quarantine_corrupt_with_mode(_mode: StorageMode, path: &Path, now: i64) -> io::Result<PathBuf> {
    quarantine_corrupt(path, now)
}

fn quarantine_corrupt(path: &Path, now: i64) -> io::Result<PathBuf> {
    quarantine_corrupt_with(path, now, |source| fs::remove_file(source))
}

fn quarantine_corrupt_with<U>(path: &Path, now: i64, unlink: U) -> io::Result<PathBuf>
where
    U: Fn(&Path) -> io::Result<()>,
{
    quarantine_corrupt_with_ops(
        path,
        now,
        |source, candidate| fs::hard_link(source, candidate),
        unlink,
    )
}

fn quarantine_corrupt_with_ops<L, U>(
    path: &Path,
    now: i64,
    mut link: L,
    unlink: U,
) -> io::Result<PathBuf>
where
    L: FnMut(&Path, &Path) -> io::Result<()>,
    U: Fn(&Path) -> io::Result<()>,
{
    let source = open_existing_owner_only(path)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "quota pace history disappeared before quarantine",
        )
    })?;
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    for suffix in 0..=u32::MAX {
        let name = if suffix == 0 {
            format!("quota-pace-history-v3.corrupt-{now}.json")
        } else {
            format!("quota-pace-history-v3.corrupt-{now}.{suffix}.json")
        };
        let candidate = directory.join(name);
        verify_open_regular_file(path, &source)?;
        match link(path, &candidate) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
        if let Err(error) = verify_open_regular_file(path, &source) {
            rollback_quarantine_link(&candidate, &source);
            return Err(error);
        }
        if let Err(error) = verify_open_regular_file(&candidate, &source) {
            rollback_quarantine_link(&candidate, &source);
            return Err(error);
        }
        if let Err(error) = unlink(path) {
            rollback_quarantine_link(&candidate, &source);
            return Err(error);
        }
        return Ok(candidate);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to choose a quota pace quarantine name",
    ))
}

fn save_store_atomic_with_mode(
    mode: StorageMode,
    path: &Path,
    store: &mut Store,
) -> io::Result<()> {
    #[cfg(test)]
    SAVE_CALL_COUNT.with(|count| count.set(count.get().saturating_add(1)));
    save_store_atomic_with_sync(
        path,
        store,
        tokscale_core::fs_atomic::replace_file,
        |directory| sync_directory_with_mode(mode, directory),
    )
}

#[cfg(test)]
pub(crate) fn save_call_count() -> u64 {
    SAVE_CALL_COUNT.with(Cell::get)
}

#[cfg(test)]
pub(crate) fn reset_save_call_count() {
    SAVE_CALL_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
fn parse_call_count() -> u64 {
    PARSE_CALL_COUNT.with(Cell::get)
}

#[cfg(test)]
fn reset_parse_call_count() {
    PARSE_CALL_COUNT.with(|count| count.set(0));
}

fn save_store_atomic_with<F>(path: &Path, store: &mut Store, replace: F) -> io::Result<()>
where
    F: Fn(&Path, &Path) -> io::Result<()>,
{
    save_store_atomic_with_sync(path, store, replace, sync_directory)
}

fn sort_store_in_place(store: &mut Store) -> bool {
    let mut changed = sort_series_tracking_change(&mut store.series);
    for series in &mut store.series {
        changed |= sort_samples_tracking_change(&mut series.samples);
    }
    changed
}

fn save_store_atomic_with_sync<F, S>(
    path: &Path,
    store: &mut Store,
    replace: F,
    sync: S,
) -> io::Result<()>
where
    F: Fn(&Path, &Path) -> io::Result<()>,
    S: Fn(&Path) -> io::Result<()>,
{
    let directory = path.parent().unwrap_or_else(|| Path::new("."));
    ensure_real_directory(directory)?;
    sort_store_in_place(store);
    let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(HISTORY_FILE_NAME);
    let temp_path = directory.join(format!(".{file_name}.tmp-{}-{counter}", std::process::id()));

    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temp_path)?;
        {
            let mut writer = io::BufWriter::with_capacity(64 * 1024, &mut file);
            serde_json::to_writer(&mut writer, store).map_err(io::Error::other)?;
            writer
                .into_inner()
                .map_err(io::IntoInnerError::into_error)?;
        }
        file.sync_all()?;
        drop(file);
        replace(&temp_path, path)?;
        Ok::<(), io::Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
        return result;
    }

    // replace is the commit point; directory sync is best-effort because it
    // cannot restore the previous file after the rename has succeeded.
    let _ = sync(directory);
    Ok(())
}

fn sync_directory_with_mode(_mode: StorageMode, directory: &Path) -> io::Result<()> {
    sync_directory(directory)
}

pub(crate) fn sync_directory(directory: &Path) -> io::Result<()> {
    File::open(directory)?.sync_all()
}

fn ensure_real_directory_with_mode(_mode: StorageMode, directory: &Path) -> io::Result<()> {
    ensure_real_directory(directory)
}

pub(crate) fn ensure_real_directory(directory: &Path) -> io::Result<()> {
    match fs::symlink_metadata(directory) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "quota pace storage is not a real directory",
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(directory)?;
        }
        Err(error) => return Err(error),
    }

    let path_metadata = fs::symlink_metadata(directory)?;
    if !path_metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "quota pace storage is not a real directory",
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let file = File::open(directory)?;
        verify_open_directory(directory, &file)?;
        file.set_permissions(fs::Permissions::from_mode(0o700))?;
        verify_open_directory(directory, &file)?;
    }
    Ok(())
}

fn open_history_lock(_mode: StorageMode, path: &Path) -> Result<File, HistoryError> {
    let file = open_owner_only(path).map_err(|_| HistoryError::LockOpen)?;
    file.lock_exclusive()
        .map_err(|_| HistoryError::LockAcquire)?;
    Ok(file)
}

pub(crate) fn open_owner_only(path: &Path) -> io::Result<File> {
    let mut create = OpenOptions::new();
    create.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        create.mode(0o600);
    }
    match create.open(path) {
        Ok(file) => secure_open_regular_file(path, file),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            require_regular_file_path(path)?;
            let mut open = OpenOptions::new();
            open.read(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                open.custom_flags(OPEN_NOFOLLOW_NONBLOCK);
            }
            let file = open.open(path)?;
            secure_open_regular_file(path, file)
        }
        Err(error) => Err(error),
    }
}

fn open_existing_owner_only_with_meta_and_mode(
    _mode: StorageMode,
    path: &Path,
) -> io::Result<Option<OpenedRegularFile>> {
    open_existing_owner_only_with_meta(path)
}

fn open_existing_owner_only(path: &Path) -> io::Result<Option<File>> {
    open_existing_owner_only_with_meta(path).map(|opened| opened.map(|entry| entry.file))
}

/// Open an existing regular file strictly read-only without modifying its
/// permissions (`SEC-S1b-3`). Rejects symlinks, FIFOs, directories, and
/// non-regular files via `symlink_metadata`, Unix `O_NOFOLLOW | O_NONBLOCK`,
/// and post-open `verify_open_regular_file`.
fn open_existing_regular_file_readonly(
    path: &Path,
) -> io::Result<Option<OpenedReadonlyRegularFile>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "legacy history artifact is not a regular file",
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(OPEN_NOFOLLOW_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = verify_open_regular_file(path, &file)?;
    Ok(Some(OpenedReadonlyRegularFile { file, metadata }))
}

fn open_existing_owner_only_with_meta(path: &Path) -> io::Result<Option<OpenedRegularFile>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "quota pace artifact is not a regular file",
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(OPEN_NOFOLLOW_NONBLOCK);
    }
    let file = options.open(path)?;
    secure_open_regular_file_with_meta(path, file).map(Some)
}

fn require_regular_file_path(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_file() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "quota pace artifact is not a regular file",
        ))
    }
}

fn secure_open_regular_file_with_meta(path: &Path, file: File) -> io::Result<OpenedRegularFile> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut metadata = verify_open_regular_file(path, &file)?;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut permissions_tightened = false;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if metadata.permissions().mode() & 0o7777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            permissions_tightened = true;
            metadata = verify_open_regular_file(path, &file)?;
        }
    }
    Ok(OpenedRegularFile {
        file,
        metadata,
        permissions_tightened,
    })
}

fn secure_open_regular_file(path: &Path, file: File) -> io::Result<File> {
    secure_open_regular_file_with_meta(path, file).map(|opened| opened.file)
}

fn verify_open_regular_file_with_mode(
    _mode: StorageMode,
    path: &Path,
    file: &File,
) -> io::Result<fs::Metadata> {
    verify_open_regular_file(path, file)
}

fn verify_open_regular_file(path: &Path, file: &File) -> io::Result<fs::Metadata> {
    let file_metadata = file.metadata()?;
    let path_metadata = fs::symlink_metadata(path)?;
    if !file_metadata.file_type().is_file() || !path_metadata.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "quota pace artifact is not a regular file",
        ));
    }
    #[cfg(unix)]
    if !same_file(&file_metadata, &path_metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "quota pace artifact changed while opening",
        ));
    }
    Ok(file_metadata)
}

#[cfg(unix)]
fn verify_open_directory(path: &Path, file: &File) -> io::Result<()> {
    let file_metadata = file.metadata()?;
    let path_metadata = fs::symlink_metadata(path)?;
    if !file_metadata.file_type().is_dir()
        || !path_metadata.file_type().is_dir()
        || !same_file(&file_metadata, &path_metadata)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "quota pace storage changed while opening",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    left.dev() == right.dev() && left.ino() == right.ino()
}

fn rollback_quarantine_link(path: &Path, source: &File) {
    if verify_open_regular_file(path, source).is_ok() {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod recovery {
    //! A one-off recovery lane for a store that was quarantined, run by hand.
    //!
    //! `#[ignore]`, so it never runs in CI, and it reads its paths from the
    //! environment so no user path is compiled in. It exists because the first
    //! attempt at this merge was validated by a REIMPLEMENTATION of the
    //! engine's rules in another language, that copy was missing
    //! `validate_store`'s "series must be sorted by key" clause, and the result
    //! was a store the engine quarantined on sight — a history wiped by a
    //! check that said it had passed.
    //!
    //! So nothing here restates a rule. The merge goes through
    //! `add_sample_if_new`, which owns the sample key and the per-cycle cap;
    //! the write goes through `save_store_atomic_with_mode`, which owns the
    //! series ordering; and the verdict comes from `load_store`, which is the
    //! same function the app calls. The only thing this file contributes is
    //! deciding WHICH samples to offer.
    use super::*;
    use std::path::PathBuf;

    fn path_from(var: &str) -> PathBuf {
        PathBuf::from(std::env::var(var).unwrap_or_else(|_| panic!("{var} must be set")))
    }

    /// Build a series holding `count` samples that all collide on one
    /// `sample_key`, which is what a duration change can leave behind: the
    /// quantum comes from each sample's own `duration_seconds`, so a series
    /// carrying both a contract duration and a learned one is bucketed two
    /// ways and a set that was valid stops being valid.
    fn series_with_colliding_samples(count: usize) -> SeriesState {
        let reset = 1_789_933_140_i64;
        let duration = 18_000_i64;
        let mut series = SeriesState {
            provider_id: "claude".to_string(),
            account_scope: "scope".to_string(),
            window_key: "session.v1".to_string(),
            active_reset_at: None,
            last_activity_at: reset,
            rollover: None,
            samples: Vec::new(),
        };
        for index in 0..count {
            series.samples.push(QuotaSample {
                reset_at: reset,
                duration_seconds: duration,
                duration_source: DurationSource::Observed,
                used_percent: index as f64,
                // The same phase bucket for every one of them, so each is a
                // duplicate key rather than a new bucket.
                sampled_at: reset - 10,
                origin: SampleOrigin::LiveV3,
                plan: None,
            });
        }
        series
    }

    #[test]
    fn repair_drops_the_duplicates_that_make_a_series_invalid() {
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series_with_colliding_samples(3)],
        };
        let now = 1_789_933_200_i64;
        // Control: the fixture really is invalid, or the repair below is
        // reported as a success over a store that never needed one.
        assert!(
            !validate_store_at(&store, now),
            "fixture must start invalid"
        );

        let dropped = repair_invalid_series(&mut store, now);

        assert_eq!(dropped, Some(2), "two of the three collide and go");
        assert!(
            validate_store_at(&store, now),
            "the repaired store must validate"
        );
        assert_eq!(store.series[0].samples.len(), 1);
    }

    #[test]
    fn repair_refuses_rather_than_shredding_a_history() {
        let over = MAX_REPAIR_DROPS_PER_TRANSACTION + 2;
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series_with_colliding_samples(over + 1)],
        };
        let before = store.series[0].samples.len();
        let now = 1_789_933_200_i64;
        assert!(
            !validate_store_at(&store, now),
            "fixture must start invalid"
        );

        let dropped = repair_invalid_series(&mut store, now);

        assert_eq!(dropped, None, "past the bound the repair must refuse");
        assert_eq!(
            store.series[0].samples.len(),
            before,
            "a refused repair must leave every sample where it was"
        );
    }

    #[test]
    fn the_allowance_scales_with_the_series_and_never_falls_below_the_floor() {
        // A flat bound is what #370 shipped and what refused the real repair,
        // so the scaling half needs an assertion of its own: without it,
        // `MAX_REPAIR_DROP_PERCENT` could go to 0 and every test above would
        // still pass.
        assert_eq!(repair_drop_allowance(0), MAX_REPAIR_DROPS_PER_TRANSACTION);
        assert_eq!(
            repair_drop_allowance(100),
            MAX_REPAIR_DROPS_PER_TRANSACTION,
            "2% of 100 is under the floor, so the floor answers"
        );
        // The measured #370 series: 5815 samples needing 39 drops. 116 is the
        // allowance it gets, which is why the repair now runs instead of
        // leaving every provider's card dark.
        assert_eq!(repair_drop_allowance(5815), 116);
        assert!(repair_drop_allowance(5815) > 39);
    }

    #[test]
    fn a_cap_rejected_sample_does_not_reserve_the_key_a_later_one_needs() {
        // `sample_order` compares `reset_at` before `duration_seconds`, so a
        // short sample can be processed ahead of a long one that shares its
        // key. Reserving the key for the short one — which the cap then
        // rejects — made the long one a duplicate of a sample nobody kept.
        //
        // R is a multiple of 900, so both `normalize_reset` quanta (180 for
        // 18000s, 300 for 300000s) round every raw reset below to exactly R.
        const R: i64 = 1_789_933_500;
        const SHORT: i64 = 18_000; // quantum 180, cap 48
        const LONG: i64 = 300_000; // quantum 300, cap 192

        let sample = |raw_reset: i64, duration: i64, sampled_at: i64, used: f64| QuotaSample {
            reset_at: raw_reset,
            duration_seconds: duration,
            duration_source: DurationSource::Observed,
            used_percent: used,
            sampled_at,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };

        let mut samples = Vec::new();
        // Buckets 48..=95 of the long window, filling the reset group to 48 —
        // the short cap — without touching any bucket a short sample can take.
        for bucket in 48..96i64 {
            samples.push(sample(
                R - 100,
                LONG,
                R - 300_000 + 1562 * bucket + 781,
                bucket as f64,
            ));
        }
        // Bucket 0, short: a unique key, but the group already holds 48.
        samples.push(sample(R - 50, SHORT, R - 17_800, 99.0));
        // Bucket 0, long: the same key, and 49 is well inside its own cap.
        samples.push(sample(R - 20, LONG, R - 299_000, 98.0));

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: "claude".to_string(),
                account_scope: "scope".to_string(),
                window_key: "session.v1".to_string(),
                active_reset_at: None,
                last_activity_at: R,
                rollover: None,
                samples,
            }],
        };
        let now = R + 60;

        // Controls: the fixture is invalid for the reason claimed, and the two
        // bucket-0 samples really do collide, or the assertion below passes on
        // a fixture that never exercised the path.
        assert!(
            !validate_store_at(&store, now),
            "fixture must start invalid"
        );
        let short = sample(R - 50, SHORT, R - 17_800, 99.0);
        let long = sample(R - 20, LONG, R - 299_000, 98.0);
        assert_eq!(
            sample_key(&short),
            sample_key(&long),
            "the fixture's two bucket-0 samples must share a key"
        );
        assert!(
            phase_bucket_count(LONG) > phase_bucket_count(SHORT),
            "the later sample must have the larger cap"
        );

        let dropped = repair_invalid_series(&mut store, now);

        assert_eq!(
            dropped,
            Some(1),
            "only the cap-rejected short sample goes; reserving its key cost a second drop"
        );
        assert_eq!(store.series[0].samples.len(), 49);
        assert!(
            store.series[0]
                .samples
                .iter()
                .any(|kept| kept.used_percent == 98.0),
            "the long bucket-0 sample is under its own cap and must survive"
        );
    }

    #[test]
    fn repair_keeps_the_oldest_reading_of_a_colliding_pair() {
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series_with_colliding_samples(2)],
        };
        // `used_percent` doubles as an identity here: the fixture numbers them
        // 0, 1, ... in insertion order and `sample_order` sorts oldest first,
        // so keeping index 0 is keeping the reading stored longest.
        let now = 1_789_933_200_i64;
        assert_eq!(repair_invalid_series(&mut store, now), Some(1));
        assert_eq!(store.series[0].samples[0].used_percent, 0.0);
    }

    /// Drop the samples that make a stored series fail `validate_series`,
    /// keeping everything else.
    ///
    /// A store can hold a duplicate `sample_key`, or a cycle carrying more
    /// samples than its phase buckets allow, and still load — `load_store`
    /// repairs what it can. What it cannot do is make the next WRITE succeed:
    /// `with_locked_transaction_with_save_and_mode` validates after the body
    /// runs, the series is still invalid, and the whole transaction returns
    /// `HistoryError::Serialize`. The caller then reports every window in the
    /// batch as `unavailable("history")`, so one old sample silently disables
    /// pace for every provider, indefinitely, with nothing written and nothing
    /// quarantined to show for it.
    ///
    /// Every rule here is the engine's. `sample_key`, `phase_bucket_count` and
    /// `validate_series` decide what goes; `save_store_atomic_with_mode`
    /// orders and writes; `load_store` gives the verdict. This lane only
    /// chooses the ORDER samples are offered in — oldest first, so the reading
    /// that has been in the store longest is the one kept.
    /// Report, for a real store, which sample groups `retain_series` keeps and
    /// which it drops.
    ///
    /// A fixture can prove the rule; only a store that actually lost data can
    /// prove the rule reaches it. This runs the engine's own `retain_series`
    /// and prints each group's reset, size and verdict, so the groups #370
    /// erased can be checked against the version of the code that is meant to
    /// keep them. It writes nothing.
    #[test]
    #[ignore = "run by hand with RETAIN_IN"]
    fn report_which_groups_retention_keeps() {
        let in_path = path_from("RETAIN_IN");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let raw = std::fs::read_to_string(&in_path).expect("read store");
        let store: Store = serde_json::from_str(&raw).expect("parse store");

        for series in &store.series {
            let before = grouped_samples(&series.samples)
                .into_iter()
                .map(|(reset_at, samples)| (reset_at, samples.len()))
                .collect::<Vec<_>>();
            let mut copy = series.clone();
            retain_series(&mut copy, now);
            let after = grouped_samples(&copy.samples)
                .into_iter()
                .map(|(reset_at, samples)| (reset_at, samples.len()))
                .collect::<BTreeMap<_, _>>();
            for (reset_at, size) in before {
                if after.get(&reset_at).copied() != Some(size) {
                    eprintln!(
                        "[RETAIN] {}/{} reset={reset_at} {size} -> {:?}",
                        series.provider_id,
                        series.window_key,
                        after.get(&reset_at).copied().unwrap_or(0)
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "run by hand with REPAIR_IN / REPAIR_OUT"]
    fn drop_samples_that_make_a_series_invalid() {
        let in_path = path_from("REPAIR_IN");
        let out_path = path_from("REPAIR_OUT");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;

        let raw = std::fs::read_to_string(&in_path).expect("read store");
        let mut store: Store = serde_json::from_str(&raw).expect("parse store");
        let before: usize = store.series.iter().map(|s| s.samples.len()).sum();

        let mut dropped_dup = 0usize;
        let mut dropped_cap = 0usize;
        for series in &mut store.series {
            let mut ordered = series.samples.clone();
            ordered.sort_by(sample_order);
            let mut keys: BTreeSet<(i64, usize)> = BTreeSet::new();
            let mut counts: BTreeMap<i64, usize> = BTreeMap::new();
            let mut kept: Vec<QuotaSample> = Vec::with_capacity(ordered.len());
            for sample in ordered {
                if !keys.insert(sample_key(&sample)) {
                    dropped_dup += 1;
                    continue;
                }
                let reset = normalize_reset(sample.reset_at, sample.duration_seconds);
                let cap = phase_bucket_count(sample.duration_seconds);
                let count = counts.entry(reset).or_default();
                if *count + 1 > cap {
                    dropped_cap += 1;
                    continue;
                }
                *count += 1;
                kept.push(sample);
            }
            series.samples = kept;
            if let Some(newest) = series.samples.iter().map(|s| s.sampled_at).max() {
                series.last_activity_at = series.last_activity_at.max(newest);
            }
        }

        save_store_atomic_with_mode(StorageMode::Generic, &out_path, &mut store).expect("save");
        let loaded = load_store(&out_path, now).expect("load back");
        let after: usize = loaded.store.series.iter().map(|s| s.samples.len()).sum();
        let still_invalid = loaded
            .store
            .series
            .iter()
            .filter(|s| !validate_series(s))
            .count();

        eprintln!(
            "repaired: samples {before} -> {after} (dropped dup {dropped_dup}, over-cap {dropped_cap}), \
             series still invalid {still_invalid}"
        );
        assert!(
            !loaded.quarantined,
            "the engine quarantined the repaired store"
        );
        assert_eq!(
            still_invalid, 0,
            "a series is still invalid after the repair"
        );
        assert!(
            validate_store_at(&loaded.store, now),
            "the repaired store still fails the check that blocks every write"
        );
    }

    #[test]
    #[ignore = "run by hand with RECOVER_LIVE / RECOVER_QUARANTINE / RECOVER_OUT"]
    fn merge_quarantined_history_and_prove_the_engine_accepts_it() {
        let live_path = path_from("RECOVER_LIVE");
        let quarantine_path = path_from("RECOVER_QUARANTINE");
        let out_path = path_from("RECOVER_OUT");
        let now = std::env::var("RECOVER_NOW")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or_else(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64
            });

        let live_raw = std::fs::read_to_string(&live_path).expect("read live");
        let quarantine_raw = std::fs::read_to_string(&quarantine_path).expect("read quarantine");
        let mut live: Store = serde_json::from_str(&live_raw).expect("parse live");
        let quarantined: Store = serde_json::from_str(&quarantine_raw).expect("parse quarantined");
        let before = live.series.iter().map(|s| s.samples.len()).sum::<usize>();

        let mut added = 0usize;
        let mut refused = 0usize;
        for source in &quarantined.series {
            let key = SeriesKey::from_stored_parts(
                &source.provider_id,
                &source.account_scope,
                &source.window_key,
            );
            let index = match live.series.iter().position(|s| s.key() == key) {
                Some(i) => i,
                None => {
                    live.series.push(SeriesState::new(&key, now));
                    live.series.len() - 1
                }
            };
            let target = &mut live.series[index];
            let mut ordered = source.samples.clone();
            ordered.sort_by(sample_order);
            for sample in ordered {
                // `add_sample_if_new` owns every admission rule. A false here
                // is the engine refusing, not this lane deciding.
                if add_sample_if_new(
                    target,
                    sample.reset_at,
                    sample.duration_seconds,
                    sample.duration_source,
                    sample.used_percent,
                    sample.sampled_at,
                ) {
                    added += 1;
                    // `validate_series` requires `last_activity_at` to be at
                    // or after every sample's `sampled_at`, and
                    // `add_sample_if_new` only touches `samples`. Appending
                    // without this leaves a store the loader quarantines --
                    // the outcome this lane exists to avoid. It did not fire
                    // on the store it was written for, because every merged
                    // sample predated the live series' activity, which is the
                    // kind of luck that hides a defect rather than removing
                    // it.
                    target.last_activity_at = target.last_activity_at.max(sample.sampled_at);
                } else {
                    refused += 1;
                }
            }
        }

        save_store_atomic_with_mode(StorageMode::Generic, &out_path, &mut live).expect("save");
        let loaded = load_store(&out_path, now).expect("load back");
        let after = loaded
            .store
            .series
            .iter()
            .map(|s| s.samples.len())
            .sum::<usize>();

        eprintln!(
            "merged: series {} -> {}, samples {before} -> {after} (offered-added {added}, refused {refused})",
            quarantined.series.len(),
            loaded.store.series.len()
        );
        assert!(
            !loaded.quarantined,
            "the engine quarantined the merged store; it is NOT safe to install"
        );
        assert!(after >= before, "the merge must not lose samples");
    }

    #[test]
    #[ignore = "run by hand with QUOTA_BENCH_IN"]
    fn bench_real_store_read_series_and_compact_size() {
        let in_path = path_from("QUOTA_BENCH_IN");
        let original_bytes = fs::read(&in_path).expect("read QUOTA_BENCH_IN");
        let tempdir = tempfile::tempdir().expect("create benchmark tempdir");
        let bench_path = tempdir.path().join(HISTORY_FILE_NAME);
        fs::write(&bench_path, &original_bytes).expect("copy store into tempdir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&bench_path, fs::Permissions::from_mode(0o600))
                .expect("set 0o600 on benchmark copy");
        }

        let mut loaded = load_store(&bench_path, i64::MAX).expect("load benchmark store");
        assert!(
            !loaded.quarantined,
            "QUOTA_BENCH_IN store must not quarantine"
        );
        assert!(
            !loaded.store.series.is_empty(),
            "QUOTA_BENCH_IN store must contain at least one series"
        );
        let max_activity = loaded
            .store
            .series
            .iter()
            .map(|series| series.last_activity_at)
            .max()
            .unwrap_or(0);
        let now = unix_now().max(max_activity);

        let keys: Vec<SeriesKey> = loaded
            .store
            .series
            .iter()
            .take(10)
            .map(SeriesState::key)
            .collect();
        let query_keys: Vec<SeriesKey> = (0..10).map(|i| keys[i % keys.len()].clone()).collect();
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);

        // 1. Uncached baseline: 10 consecutive read_series calls (`fingerprint == None`).
        reset_parse_call_count();
        let uncached_start = std::time::Instant::now();
        for key in &query_keys {
            let state = read_series_at_path_with_cache(
                StorageMode::Generic,
                key,
                &bench_path,
                now,
                &cache,
                |_, _| None,
            )
            .expect("uncached read_series");
            assert!(state.is_some());
        }
        let uncached_ms = uncached_start.elapsed().as_secs_f64() * 1_000.0;
        let uncached_parses = parse_call_count();

        // 2a. Cold + 9 warm (10 consecutive calls from cold cache).
        *cache.lock().unwrap() = None;
        reset_parse_call_count();
        let cold_total_start = std::time::Instant::now();
        let cold_first_start = std::time::Instant::now();
        let first_state = read_series_at_path_with_cache(
            StorageMode::Generic,
            &query_keys[0],
            &bench_path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .expect("cold cached read_series");
        assert!(first_state.is_some());
        let cold_first_ms = cold_first_start.elapsed().as_secs_f64() * 1_000.0;
        let cold_first_parses = parse_call_count();

        let nine_warm_start = std::time::Instant::now();
        for key in &query_keys[1..] {
            let state = read_series_at_path_with_cache(
                StorageMode::Generic,
                key,
                &bench_path,
                now,
                &cache,
                verified_file_fingerprint,
            )
            .expect("warm cached read_series");
            assert!(state.is_some());
        }
        let nine_warm_ms = nine_warm_start.elapsed().as_secs_f64() * 1_000.0;
        let cold_plus_nine_ms = cold_total_start.elapsed().as_secs_f64() * 1_000.0;
        let nine_warm_parses = parse_call_count() - cold_first_parses;
        let cold_plus_nine_parses = parse_call_count();

        // 2b. 10 consecutive warm cache-hit calls.
        let before_warm10_parses = parse_call_count();
        let warm10_start = std::time::Instant::now();
        for key in &query_keys {
            let state = read_series_at_path_with_cache(
                StorageMode::Generic,
                key,
                &bench_path,
                now,
                &cache,
                verified_file_fingerprint,
            )
            .expect("warm10 cached read_series");
            assert!(state.is_some());
        }
        let warm10_ms = warm10_start.elapsed().as_secs_f64() * 1_000.0;
        let warm10_parses = parse_call_count() - before_warm10_parses;

        // 3. Compact save to a second temp file in the same tempdir.
        let compact_path = tempdir.path().join("quota-pace-history-v3-compact.json");
        save_store_atomic_with_mode(StorageMode::Generic, &compact_path, &mut loaded.store)
            .expect("save compact store");
        let compact_bytes = fs::read(&compact_path).expect("read compact store");
        let pretty_bytes =
            serde_json::to_vec_pretty(&loaded.store).expect("serialize canonical pretty store");
        let input_len = original_bytes.len();
        let pretty_len = pretty_bytes.len();
        let compact_len = compact_bytes.len();
        let reduction_pct = if pretty_len > 0 {
            (1.0 - (compact_len as f64 / pretty_len as f64)) * 100.0
        } else {
            0.0
        };

        eprintln!(
            "[QUOTA_BENCH] series={} samples={}",
            loaded.store.series.len(),
            loaded
                .store
                .series
                .iter()
                .map(|s| s.samples.len())
                .sum::<usize>()
        );
        eprintln!("[QUOTA_BENCH] uncached_10x={uncached_ms:.3}ms (parses={uncached_parses})");
        eprintln!(
            "[QUOTA_BENCH] cold_1st={cold_first_ms:.3}ms (parses={cold_first_parses}) + warm_9x={nine_warm_ms:.3}ms (parses={nine_warm_parses}) => total_10x={cold_plus_nine_ms:.3}ms (parses={cold_plus_nine_parses})"
        );
        eprintln!("[QUOTA_BENCH] warm_10x={warm10_ms:.3}ms (parses={warm10_parses})");
        eprintln!(
            "[QUOTA_BENCH] size: input={input_len}B pretty={pretty_len}B compact={compact_len}B reduction={reduction_pct:.2}%"
        );

        let cache_eligible = store_within_cache_bounds(&loaded.store);
        #[cfg(unix)]
        if cache_eligible {
            assert_eq!(cold_plus_nine_parses, 1);
            assert_eq!(warm10_parses, 0);
        } else {
            eprintln!(
                "[QUOTA_BENCH] note: input store exceeds cache bounds (MAX_SERIES={MAX_SERIES}, MAX_SAMPLES={MAX_SAMPLES}); warm-cache parse assertions skipped"
            );
        }
        #[cfg(not(unix))]
        let _ = cache_eligible;
        assert_eq!(uncached_parses, 10);
        assert!(!compact_bytes.contains(&b'\n'));
        let reloaded = load_store(&compact_path, now).expect("reload compact store");
        assert!(!reloaded.quarantined);
    }
}

#[cfg(test)]
mod tests {

    /// Mechanical bridge for fixtures that only need a distinct scope identity.
    fn test_key(
        provider_id: impl Into<String>,
        history_scope: impl AsRef<str>,
        window_key: impl Into<String>,
    ) -> SeriesKey {
        SeriesKey::new(
            provider_id,
            &HistoryScope::for_test(history_scope.as_ref()),
            window_key,
        )
    }
    use super::*;
    use chrono::Utc;
    use std::time::{SystemTime, UNIX_EPOCH};

    const HOUR: i64 = 3_600;
    const DAY: i64 = 86_400;

    fn key(account: &str) -> SeriesKey {
        test_key("copilot", account, "premium_interactions.v1")
    }

    fn temp_path(label: &str) -> (PathBuf, PathBuf) {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "tokenbar-quota-v3-{}-{}-{label}",
            std::process::id(),
            nonce
        ));
        fs::create_dir_all(&directory).unwrap();
        (directory.clone(), directory.join(HISTORY_FILE_NAME))
    }

    #[cfg(unix)]
    fn unix_mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn provider(reset_at: i64, duration_seconds: i64) -> Option<DurationEvidence> {
        Some(DurationEvidence::provider(reset_at, duration_seconds))
    }

    fn observation(
        key: SeriesKey,
        reset_at: i64,
        used_percent: f64,
        duration_seconds: i64,
    ) -> QuotaObservation {
        QuotaObservation {
            key,
            reset_at: Some(reset_at),
            used_percent,
            provider: provider(reset_at, duration_seconds),
            contract: None,
        }
    }

    fn batch_series(key: SeriesKey, now: i64, active_reset_at: Option<i64>) -> SeriesState {
        let rollover = active_reset_at.map(|reset_at| ObservedState::Watching {
            reset_at,
            first_seen_at: now,
            last_seen_at: now,
            consecutive_count: 1,
        });
        SeriesState {
            provider_id: key.provider_id,
            account_scope: key.account_scope,
            window_key: key.window_key,
            active_reset_at,
            last_activity_at: now,
            rollover,
            samples: complete_cycle(now - DAY, DAY, 60.0),
        }
    }

    fn rollover_only_series(
        key: SeriesKey,
        last_activity_at: i64,
        reset_at: i64,
        candidate: bool,
    ) -> SeriesState {
        let rollover = if candidate {
            ObservedState::Candidate {
                old_reset_at: last_activity_at,
                old_seen_at: last_activity_at - 60,
                new_reset_at: reset_at,
                first_new_seen_at: last_activity_at,
            }
        } else {
            ObservedState::Watching {
                reset_at,
                first_seen_at: last_activity_at,
                last_seen_at: last_activity_at,
                consecutive_count: 1,
            }
        };
        SeriesState {
            provider_id: key.provider_id,
            account_scope: key.account_scope,
            window_key: key.window_key,
            active_reset_at: Some(reset_at),
            last_activity_at,
            rollover: Some(rollover),
            samples: Vec::new(),
        }
    }

    fn record(
        path: &Path,
        account: &str,
        reset_at: Option<i64>,
        used_percent: f64,
        now: i64,
        provider: Option<DurationEvidence>,
        contract: Option<DurationEvidence>,
    ) -> HistoryOutcome {
        record_observation_at_path(
            key(account),
            reset_at,
            used_percent,
            now,
            provider,
            contract,
            path,
        )
        .unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn record_at_lock_time(
        path: &Path,
        account: &str,
        reset_at: Option<i64>,
        used_percent: f64,
        now: i64,
        provider: Option<DurationEvidence>,
        contract: Option<DurationEvidence>,
        lock_time: i64,
    ) -> HistoryOutcome {
        record_observation_at_path_with_clock(
            key(account),
            reset_at,
            used_percent,
            now,
            provider,
            contract,
            path,
            || lock_time,
        )
        .unwrap()
    }

    fn read_store(path: &Path) -> Store {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }

    fn quota_sample(
        reset_at: i64,
        duration_seconds: i64,
        phase: f64,
        used_percent: f64,
        origin: SampleOrigin,
    ) -> QuotaSample {
        let sampled_at =
            reset_at - duration_seconds + (phase.clamp(0.0, 1.0) * duration_seconds as f64) as i64;
        QuotaSample {
            reset_at: normalize_sample_reset(reset_at, duration_seconds, sampled_at),
            duration_seconds,
            duration_source: DurationSource::Provider,
            used_percent,
            sampled_at,
            origin,
            plan: None,
        }
    }

    fn complete_cycle(reset_at: i64, duration_seconds: i64, end: f64) -> Vec<QuotaSample> {
        [0.01, 0.10, 0.25, 0.40, 0.60, 0.75, 0.90, 0.99]
            .into_iter()
            .enumerate()
            .map(|(index, phase)| {
                quota_sample(
                    reset_at,
                    duration_seconds,
                    phase,
                    (end * phase).max(0.1) + index as f64 * 0.01,
                    SampleOrigin::LiveV3,
                )
            })
            .collect()
    }

    fn seeded_series(
        provider_id: &str,
        account_scope: &str,
        window_key: &str,
        current_reset: i64,
        duration_seconds: i64,
        cycles: usize,
    ) -> SeriesState {
        let key = test_key(provider_id, account_scope, window_key);
        let mut samples = Vec::new();
        for offset in 1..=cycles {
            samples.extend(complete_cycle(
                current_reset - offset as i64 * duration_seconds,
                duration_seconds,
                80.0,
            ));
        }
        SeriesState {
            provider_id: key.provider_id,
            account_scope: key.account_scope,
            window_key: key.window_key,
            active_reset_at: Some(current_reset),
            last_activity_at: current_reset - duration_seconds / 2,
            rollover: Some(ObservedState::Watching {
                reset_at: current_reset,
                first_seen_at: current_reset - duration_seconds / 2,
                last_seen_at: current_reset - duration_seconds / 2,
                consecutive_count: 1,
            }),
            samples,
        }
    }

    /// Rewrite an on-disk v4 store into the exact shape a v3 build wrote:
    /// version stamp back to 3, `plan` key gone from every sample.
    ///
    /// Derived from a real file rather than hand-written JSON so it cannot
    /// drift out of sync with the rest of the schema, and it asserts the key
    /// was actually there to remove — otherwise a regression that stopped
    /// serializing `plan` would quietly turn this into a v4-loads-v4 test.
    fn downgrade_file_to_v3(path: &Path) -> usize {
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(value["schemaVersion"], HISTORY_SCHEMA_VERSION);
        value["schemaVersion"] = serde_json::json!(HISTORY_SCHEMA_VERSION_V3);
        let mut samples = 0;
        for series in value["series"].as_array_mut().unwrap() {
            for sample in series["samples"].as_array_mut().unwrap() {
                assert!(
                    sample.as_object_mut().unwrap().remove("plan").is_some(),
                    "the fixture must start from a file that serializes `plan`"
                );
                samples += 1;
            }
        }
        assert!(
            samples > 0,
            "an empty fixture makes every later claim vacuous"
        );
        fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
        samples
    }

    /// V1a, V1b and V2 in one function, because the order is load-bearing and
    /// invisible in the code: if the v3 store were quarantined instead of
    /// upgraded, the store would be empty and "every sample's plan is None"
    /// would pass on the empty set. The sample count is asserted first and
    /// carried forward so that cannot happen silently.
    #[test]
    fn a_v3_store_upgrades_in_memory_keeps_every_sample_and_converts_on_disk_only_when_written() {
        let (directory, path) = temp_path("v3-upgrade");
        let now = 1_000_000;
        let reset = now + 7 * DAY;

        // Build a real multi-series, multi-sample store through the shipping
        // write path, then take it back to v3.
        // Offsets are spaced by more than one phase bucket. A 7-day window is
        // split into `phase_bucket_count(7 * DAY)` buckets — 192, since
        // anything over two days takes the `PHASE_BUCKET_MULTIPLE` step — so a
        // bucket is 52.5 minutes and 4h apart is comfortably clear. Samples
        // inside one bucket replace each other, which would leave a fixture far
        // smaller than it reads as; the spacing is deliberately loose enough to
        // survive another change to the bucket count.
        for (account, offset, used) in [
            ("a", 0, 10.0),
            ("a", 4 * HOUR, 20.0),
            ("a", 8 * HOUR, 30.0),
            ("b", 0, 15.0),
            ("b", 4 * HOUR, 25.0),
        ] {
            assert!(matches!(
                record(
                    &path,
                    account,
                    Some(reset),
                    used,
                    now + offset,
                    provider(reset, 7 * DAY),
                    None
                ),
                HistoryOutcome::Ready { sampled: true, .. }
            ));
        }
        let before = read_store(&path);
        let series_count = before.series.len();
        assert_eq!(series_count, 2);
        let sample_count = downgrade_file_to_v3(&path);
        assert_eq!(sample_count, 5);

        // V1a — the upgrade happens on load, loses nothing, and does not
        // quarantine.
        let loaded =
            load_store_at_with_mode(StorageMode::System, &path, now + 12 * HOUR, now + 12 * HOUR)
                .unwrap();
        assert!(
            !loaded.quarantined,
            "a v3 store was quarantined instead of upgraded"
        );
        assert_eq!(loaded.store.schema_version, HISTORY_SCHEMA_VERSION);
        assert_eq!(loaded.store.series.len(), series_count);
        assert_eq!(
            loaded
                .store
                .series
                .iter()
                .map(|series| series.samples.len())
                .sum::<usize>(),
            sample_count
        );
        assert_eq!(
            loaded.store, before,
            "the upgrade changed something other than the version"
        );

        // V1b — the upgrade is lazy. Loading is not a reason to write, so the
        // file is still stamped 3 and still carries no `plan` key.
        let on_disk: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            on_disk["schemaVersion"], HISTORY_SCHEMA_VERSION_V3,
            "loading rewrote the file, so the eager-upgrade risk this slice avoids is present"
        );
        assert!(on_disk["series"][0]["samples"][0]
            .as_object()
            .unwrap()
            .get("plan")
            .is_none());

        // V2 — a transaction that had a reason to write converts the file, and
        // every sample it writes, old and new, has no plan.
        assert!(matches!(
            record(
                &path,
                "a",
                Some(reset),
                40.0,
                now + 12 * HOUR,
                provider(reset, 7 * DAY),
                None
            ),
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        let after = read_store(&path);
        assert_eq!(after.schema_version, HISTORY_SCHEMA_VERSION);
        assert_eq!(
            after
                .series
                .iter()
                .map(|series| series.samples.len())
                .sum::<usize>(),
            sample_count + 1
        );
        assert!(
            after
                .series
                .iter()
                .flat_map(|series| series.samples.iter())
                .all(|sample| sample.plan.is_none()),
            "a plan value was written, and nothing in this slice has one to write"
        );

        fs::remove_dir_all(directory).unwrap();
    }

    fn observed_cycle(reset_at: i64, duration_seconds: i64, end: f64) -> Vec<QuotaSample> {
        complete_cycle(reset_at, duration_seconds, end)
            .into_iter()
            .map(|sample| QuotaSample {
                duration_source: DurationSource::Observed,
                ..sample
            })
            .collect()
    }

    /// T0. A reset in the last tenth of the window is still an irregular reset.
    ///
    /// Coverage becomes satisfiable once the newest sample reaches `1 - b`,
    /// which on a weekly window is 90% elapsed — roughly the final seventeen
    /// hours. `group_already_closed` accepted that as proof the window had
    /// finished, but `retention_cycle_descriptor` refuses any group whose reset
    /// is still more than a quantum ahead of `now`. The two disagreed, so the
    /// close was skipped as redundant and the following `retain_store` deleted
    /// the group as incomplete: exactly the loss this change exists to stop,
    /// surviving in the one part of the cycle where the window is most nearly
    /// finished and therefore worth the most.
    #[test]
    fn a_reset_in_the_final_tenth_of_the_window_still_closes_it() {
        let (directory, path) = temp_path("late-window-reset");
        let duration = 7 * DAY;
        let start = 10_080_000;
        let reset = start + duration;
        // Coverage passes on these: seven buckets, first at 0.01, last at 0.95,
        // widest gap 0.20. The advertised reset is still 8.4 hours away.
        record_partial_provider_window(
            &path,
            "acct",
            reset,
            duration,
            start,
            &[0.01, 0.15, 0.35, 0.55, 0.75, 0.90, 0.95],
        );
        let now = start + (0.95 * duration as f64) as i64;
        assert!(reset > now, "the advertised reset must still be ahead");

        record_observations_at_path_and_evaluate(
            std::slice::from_ref(&key("acct")),
            &[observation(key("acct"), now + duration, 0.0, duration)],
            now,
            &path,
        )
        .unwrap();

        let store = read_store(&path);
        let closed = closed_observed_groups(&store.series[0], now);
        assert_eq!(
            closed.len(),
            1,
            "the window was dropped instead of closed: a coverage-complete group \
             whose reset has not elapsed is not a finished window"
        );
        assert_eq!(closed[0].1.len(), 7, "closing must keep every sample");
        fs::remove_dir_all(directory).unwrap();
    }

    /// T0b. Guards the other arm of the same decision. When no evidence states
    /// how long the successor lasts, its start cannot be inferred and the
    /// handover cannot be dated. The conservative reading has to stand — a
    /// coverage-complete group counts as finished — because closing on a guess
    /// restamps healthy cycles, and `apply_observed_duration` reaches this with
    /// `None` on the path where duration evidence is unavailable.
    #[test]
    fn an_undatable_handover_leaves_a_complete_cycle_alone() {
        let (directory, path) = temp_path("undatable-handover");
        let duration = 7 * DAY;
        let completed_reset = 10_080_000 + duration;
        let mut series = SeriesState::new(&key("acct"), completed_reset);
        series.active_reset_at = Some(completed_reset);
        series.last_activity_at = completed_reset;
        series.samples = complete_cycle(completed_reset, duration, 80.0);
        let before = series.samples.clone();
        fs::write(
            &path,
            serde_json::to_vec_pretty(&Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![series],
            })
            .unwrap(),
        )
        .unwrap();

        // No provider and no contract evidence: the duration is unavailable, so
        // nothing can say where the successor window began.
        let now = completed_reset + DAY;
        record(&path, "acct", Some(now + duration), 5.0, now, None, None);

        let after = read_store(&path);
        let kept = after.series[0]
            .samples
            .iter()
            .filter(|sample| {
                normalize_reset(sample.reset_at, sample.duration_seconds)
                    == normalize_reset(completed_reset, duration)
            })
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            kept, before,
            "an undatable handover restamped a cycle that had already finished"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    /// T1. `supersede_threshold`'s floor exists so that windows short enough for
    /// it to govern keep exactly today's trigger point. Pinning only the
    /// boundary would leave the rest of the range free to move, so this
    /// compares the two predicates across it — below, at, and above one
    /// quantum, and at gaps that are not multiples of one.
    ///
    /// The floor governs every window under 28 hours, so the sweep covers a
    /// spread of them rather than the one duration that prompted the check.
    #[test]
    fn short_window_supersede_trigger_is_unchanged_at_every_gap() {
        for duration in [HOUR, 5 * HOUR, 12 * HOUR, DAY] {
            let quantum = duration_quantum(duration);
            assert_eq!(
                supersede_threshold(duration),
                quantum,
                "under 28h the fraction is below the quantum, so the floor must govern"
            );
            let base = 10_080_000;
            for gap in [
                0, 1, 29, 30, 31, 89, 90, 91, 179, 180, 181, 300, 359, 360, 900, 3600,
            ] {
                assert_eq!(
                    reset_superseded(base, base + gap, duration),
                    resets_differ_beyond_quantum(base, base + gap, duration),
                    "supersede behaviour moved at duration {duration}s, gap {gap}s"
                );
            }
        }
    }

    /// T2. The weekly figure, and the reason it is not the quantum. A rolling
    /// reset that drifts twenty minutes inside one window must not manufacture
    /// a closed cycle; a reset three hours out must.
    ///
    /// Both halves run the same fixture through the real transaction, so the
    /// only difference is the advance. Restoring `!=` at the guard closes the
    /// drifting case too and the first half fails.
    #[test]
    fn weekly_rolling_drift_closes_nothing_but_a_real_reset_closes_the_window() {
        assert_eq!(supersede_threshold(7 * DAY), 30 * 60);
        for (advance, expected_closed) in [(20 * 60, 0usize), (3 * 3600, 1usize)] {
            let (directory, path) = temp_path(&format!("weekly-advance-{advance}"));
            let duration = 7 * DAY;
            let start = 10_080_000;
            let reset = start + duration;
            record_partial_provider_window(
                &path,
                "acct",
                reset,
                duration,
                start,
                &[0.01, 0.08, 0.16, 0.24, 0.32, 0.42],
            );
            let now = start + (0.42 * duration as f64) as i64;
            record_observations_at_path_and_evaluate(
                std::slice::from_ref(&key("acct")),
                &[observation(key("acct"), reset + advance, 0.0, duration)],
                now,
                &path,
            )
            .unwrap();
            let store = read_store(&path);
            assert_eq!(
                closed_observed_groups(&store.series[0], now).len(),
                expected_closed,
                "a {advance}s advance produced the wrong number of closed cycles"
            );
            fs::remove_dir_all(directory).unwrap();
        }
    }

    /// T3. `successor_duration_from_series` answers "which stored group *is*
    /// the successor" and must keep the quantum. It is a first match over a
    /// `BTreeMap`, so widening it to the supersede threshold makes it take the
    /// lowest key instead of the nearest one.
    ///
    /// The two candidates therefore carry *different* durations. With equal
    /// durations a wrong match returns an identical `i64` and nothing can
    /// observe it — the function never returns the group it chose.
    #[test]
    fn successor_lookup_takes_the_nearest_group_not_the_lowest_key() {
        let nominal = 7 * DAY;
        let cut_short = nominal / 8;
        let base = 10_080_000;
        let successor = base + 20 * 60;
        // The decoy carries the *long* duration and the lower key. That
        // arrangement is load-bearing: `supersede_threshold`'s floor governs
        // every window under 28 hours, so a short-duration decoy would compute
        // a 300-second threshold and a widened predicate would behave exactly
        // like the quantum one — the mutation would survive and this test
        // would prove nothing.
        let mut series = SeriesState::new(&key("acct"), base);
        series.samples = complete_cycle(base, nominal, 80.0);
        series
            .samples
            .extend(observed_cycle(successor, cut_short, 12.0));
        series.samples.sort_by(sample_order);
        assert!(
            !reset_superseded(base, successor, nominal),
            "the decoy must fall inside the widened predicate, or the mutation \
             has nothing to get wrong"
        );
        assert!(
            resets_differ_beyond_quantum(base, successor, nominal),
            "and outside the quantum one, or today's code is already wrong"
        );
        assert_eq!(
            successor_duration_from_series(&series, successor),
            Some(cut_short),
            "the successor is the group at the queried reset, not the lower-keyed one"
        );
    }

    /// T4. A cycle an irregular reset cut short stays visible and stays
    /// counted, and never reaches the fit.
    ///
    /// Both halves are asserted on returned values: `complete_cycles` must
    /// differ by exactly one, and the pace must be identical. Removing the
    /// filter from `evaluate_current_from_series` while leaving
    /// `advertised_nominal_duration` in place makes the two paces diverge.
    #[test]
    fn a_cut_short_cycle_is_counted_but_never_reaches_the_fit() {
        let duration = 7 * DAY;
        let now = 60 * DAY;
        let current_reset = now + duration / 2;
        let mut base = SeriesState::new(&key("acct"), now);
        base.active_reset_at = Some(current_reset);
        base.last_activity_at = now;
        for index in 1..=5 {
            base.samples
                .extend(complete_cycle(now - index * duration, duration, 80.0));
        }
        base.samples.sort_by(sample_order);

        let mut with_short = base.clone();
        with_short
            .samples
            .extend(observed_cycle(now - duration / 2, duration / 8, 12.0));
        with_short.samples.sort_by(sample_order);

        let target = |series: &SeriesState| {
            calculate_target(
                &Store {
                    schema_version: HISTORY_SCHEMA_VERSION,
                    series: vec![series.clone()],
                },
                &key("acct"),
                current_reset,
                duration,
                40.0,
                now,
            )
        };
        let plain = target(&base);
        let extended = target(&with_short);

        assert!(plain.pace.is_some(), "the baseline must produce a pace");
        assert_eq!(
            extended.complete_cycles,
            plain.complete_cycles + 1,
            "the cut-short window must still be counted and displayed"
        );
        assert_eq!(
            extended.pace.map(|pace| pace.expected_percent),
            plain.pace.map(|pace| pace.expected_percent),
            "the cut-short window changed the fit, so it reached the fit"
        );
    }

    /// T5. Guards the `None` arm. When nothing ever advertised a duration there
    /// is no nominal for a cycle to fall short of, so a short cycle among long
    /// ones must still be fitted.
    ///
    /// The durations are deliberately heterogeneous: with uniform ones the
    /// filter is a no-op and replacing the `None` arm with a median over every
    /// sample would go unnoticed. Under that mutation the short cycle here is
    /// dropped and the pace moves.
    #[test]
    fn a_series_that_never_advertised_a_duration_fits_every_cycle() {
        let duration = 7 * DAY;
        let now = 60 * DAY;
        let current_reset = now + duration / 2;
        let mut base = SeriesState::new(&key("acct"), now);
        base.active_reset_at = Some(current_reset);
        base.last_activity_at = now;
        for index in 1..=5 {
            base.samples
                .extend(observed_cycle(now - index * duration, duration, 80.0));
        }
        base.samples.sort_by(sample_order);
        assert_eq!(
            advertised_nominal_duration(&base),
            None,
            "no sample here advertises a duration"
        );

        let mut with_short = base.clone();
        with_short
            .samples
            .extend(observed_cycle(now - duration / 2, duration / 8, 12.0));
        with_short.samples.sort_by(sample_order);

        let target = |series: &SeriesState| {
            calculate_target(
                &Store {
                    schema_version: HISTORY_SCHEMA_VERSION,
                    series: vec![series.clone()],
                },
                &key("acct"),
                current_reset,
                duration,
                40.0,
                now,
            )
        };
        let plain = target(&base);
        let extended = target(&with_short);
        assert!(
            plain.pace.is_some(),
            "the baseline must produce a pace, or the comparison is vacuous"
        );
        // `extended` is deliberately allowed to be `None`: an unfitted short
        // cycle does not merely bias the curve, it can push the residual past
        // the quality gate and remove the estimate altogether. Either way the
        // value moved, which is the whole claim.
        assert_ne!(
            extended.pace.map(|pace| pace.expected_percent),
            plain.pace.map(|pace| pace.expected_percent),
            "with no advertised nominal the short cycle must reach the fit"
        );
    }

    /// V3. Uses a `Some` value even though nothing writes one yet: with only
    /// `None` in play, a field that was dropped from the wire entirely would
    /// still round-trip.
    #[test]
    fn the_plan_field_round_trips_through_the_wire_format() {
        let sample = quota_sample(2_000_000, 7 * DAY, 0.5, 42.0, SampleOrigin::LiveV3);
        let with_plan = QuotaSample {
            plan: Some("pro".into()),
            ..sample.clone()
        };
        for original in [sample, with_plan] {
            let bytes = serde_json::to_vec(&original).unwrap();
            let restored = serde_json::from_slice::<QuotaSample>(&bytes).unwrap();
            assert_eq!(restored, original);
        }
        #[cfg(target_pointer_width = "64")]
        assert!(
            std::mem::size_of::<QuotaSample>() <= 56,
            "QuotaSample with Option<Box<str>> must stay <= 56 bytes on 64-bit, got {}",
            std::mem::size_of::<QuotaSample>()
        );
    }

    /// V6. Makes the one-way nature of the conversion falsifiable rather than
    /// asserted in prose: a build that predates `plan` rejects a v4 file, so a
    /// user who downgrades after their file has been rewritten loses the
    /// history to quarantine. That is the cost the lazy upgrade defers — it
    /// does not remove it.
    #[test]
    fn a_v3_reader_cannot_parse_a_v4_store() {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        #[allow(dead_code)]
        struct V3Sample {
            reset_at: i64,
            duration_seconds: i64,
            duration_source: DurationSource,
            used_percent: f64,
            sampled_at: i64,
            origin: SampleOrigin,
        }

        let v4 = serde_json::to_vec(&QuotaSample {
            plan: None,
            ..quota_sample(2_000_000, 7 * DAY, 0.5, 42.0, SampleOrigin::LiveV3)
        })
        .unwrap();
        assert!(
            serde_json::from_slice::<V3Sample>(&v4).is_err(),
            "a v3 reader accepted a v4 sample, so this test proves nothing about the downgrade"
        );
    }

    #[test]
    fn writes_current_schema_sorted_series_and_exact_sample_fields() {
        let (directory, path) = temp_path("schema");
        let now = 1_000_000;
        let reset = now + 7 * DAY;
        assert!(matches!(
            record(&path, "b", Some(reset), 10.0, now, provider(reset, 7 * DAY), None),
            HistoryOutcome::Ready {
                duration_seconds,
                source: DurationSource::Provider,
                sampled: true
            } if duration_seconds == 7 * DAY
        ));
        assert!(matches!(
            record(
                &path,
                "a",
                Some(reset),
                20.0,
                now,
                provider(reset, 7 * DAY),
                None
            ),
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        let store = read_store(&path);
        assert_eq!(store.schema_version, HISTORY_SCHEMA_VERSION);
        assert_eq!(
            store
                .series
                .iter()
                .map(|series| series.account_scope.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert_eq!(store.series[0].samples[0].duration_seconds, 7 * DAY);
        assert_eq!(store.series[0].samples[0].origin, SampleOrigin::LiveV3);
        assert_eq!(store.series[0].samples[0].sampled_at, now);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn restart_continues_watching_and_candidate_across_transactions() {
        let (directory, path) = temp_path("restart");
        let old_reset = 2_000_000;
        let new_reset = old_reset + 7 * DAY;
        assert_eq!(
            record(
                &path,
                "acct",
                Some(old_reset),
                0.0,
                old_reset - 20 * 60,
                None,
                None
            ),
            HistoryOutcome::LearningDuration
        );
        assert_eq!(
            record(
                &path,
                "acct",
                Some(old_reset),
                0.0,
                old_reset - 5 * 60,
                None,
                None
            ),
            HistoryOutcome::LearningDuration
        );
        assert_eq!(
            record(
                &path,
                "acct",
                Some(new_reset),
                10.0,
                old_reset + 5 * 60,
                None,
                None,
            ),
            HistoryOutcome::LearningDuration
        );
        assert!(matches!(
            record(
                &path,
                "acct",
                Some(new_reset),
                12.0,
                old_reset + 10 * 60,
                None,
                None,
            ),
            HistoryOutcome::Ready {
                duration_seconds,
                source: DurationSource::Observed,
                sampled: true
            } if duration_seconds == 7 * DAY
        ));
        let store = read_store(&path);
        assert_eq!(store.series[0].samples.len(), 1);
        assert_eq!(store.series[0].samples[0].sampled_at, old_reset + 10 * 60);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn corrupt_history_is_quarantined_byte_for_byte_then_rebuilt() {
        let (directory, path) = temp_path("corrupt");
        let corrupt = b"{not-json\nquota-v3";
        fs::write(&path, corrupt).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let now = 3_000_000;
        let reset = now + 7 * DAY;
        assert!(matches!(
            record(
                &path,
                "acct",
                Some(reset),
                10.0,
                now,
                provider(reset, 7 * DAY),
                None
            ),
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        let quarantined = directory.join(format!("quota-pace-history-v3.corrupt-{now}.json"));
        assert_eq!(fs::read(&quarantined).unwrap(), corrupt);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&quarantined).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let recovered = read_store(&path);
        assert_eq!(recovered.schema_version, HISTORY_SCHEMA_VERSION);
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn history_lock_symlink_fails_closed_without_touching_target() {
        use std::os::unix::fs::{symlink, PermissionsExt as _};

        let (directory, path) = temp_path("lock-symlink");
        let target = directory.with_extension("external-lock");
        let lock_path = directory.join(HISTORY_LOCK_FILE_NAME);
        let original = b"external-lock-target";
        fs::write(&target, original).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let original_mode = unix_mode(&target);
        symlink(&target, &lock_path).unwrap();

        let now = 3_100_000;
        let reset = now + DAY;
        assert_eq!(
            record_observation_at_path(
                key("acct"),
                Some(reset),
                10.0,
                now,
                provider(reset, DAY),
                None,
                &path,
            ),
            Err(HistoryError::LockOpen)
        );
        assert_eq!(fs::read(&target).unwrap(), original);
        assert_eq!(unix_mode(&target), original_mode);
        assert!(fs::symlink_metadata(&lock_path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!path.exists());

        fs::remove_dir_all(directory).unwrap();
        fs::remove_file(target).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn active_history_symlink_fails_closed_without_touching_target() {
        use std::os::unix::fs::{symlink, PermissionsExt as _};

        let (directory, path) = temp_path("active-symlink");
        let target = directory.with_extension("external-history");
        let original = b"external-history-target";
        fs::write(&target, original).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        let original_mode = unix_mode(&target);
        symlink(&target, &path).unwrap();

        let now = 3_200_000;
        let reset = now + DAY;
        assert_eq!(
            record_observation_at_path(
                key("acct"),
                Some(reset),
                10.0,
                now,
                provider(reset, DAY),
                None,
                &path,
            ),
            Err(HistoryError::Read)
        );
        assert_eq!(fs::read(&target).unwrap(), original);
        assert_eq!(unix_mode(&target), original_mode);
        assert!(fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!directory
            .join(format!("quota-pace-history-v3.corrupt-{now}.json"))
            .exists());

        fs::remove_dir_all(directory).unwrap();
        fs::remove_file(target).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn history_final_directory_symlink_fails_before_chmod_or_lock_creation() {
        use std::os::unix::fs::{symlink, PermissionsExt as _};

        let (directory, path) = temp_path("directory-symlink");
        fs::remove_dir(&directory).unwrap();
        let target = directory.with_extension("external-directory");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        let original_mode = unix_mode(&target);
        symlink(&target, &directory).unwrap();

        let now = 3_300_000;
        let reset = now + DAY;
        assert_eq!(
            record_observation_at_path(
                key("acct"),
                Some(reset),
                10.0,
                now,
                provider(reset, DAY),
                None,
                &path,
            ),
            Err(HistoryError::StorageUnavailable)
        );
        assert_eq!(unix_mode(&target), original_mode);
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        assert!(fs::symlink_metadata(&directory)
            .unwrap()
            .file_type()
            .is_symlink());

        fs::remove_file(directory).unwrap();
        fs::remove_dir(target).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn atomic_history_quarantine_hard_link_closes_collision_race() {
        use std::cell::Cell;
        use std::os::unix::fs::{symlink, MetadataExt as _, PermissionsExt as _};

        let (directory, path) = temp_path("quarantine-reservation-race");
        let corrupt = b"history-race-source";
        fs::write(&path, corrupt).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let source_inode = fs::metadata(&path).unwrap().ino();
        let now = 3_350_000;
        let collision = directory.join(format!("quota-pace-history-v3.corrupt-{now}.json"));
        let missing_target = directory.with_extension("race-dangling-target");
        let raced = Cell::new(false);

        let quarantined = quarantine_corrupt_with_ops(
            &path,
            now,
            |source, candidate| {
                if !raced.replace(true) {
                    symlink(&missing_target, candidate)?;
                }
                fs::hard_link(source, candidate)
            },
            |source| fs::remove_file(source),
        )
        .unwrap();

        assert_eq!(
            quarantined,
            directory.join(format!("quota-pace-history-v3.corrupt-{now}.1.json"))
        );
        assert!(fs::symlink_metadata(&collision)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!missing_target.exists());
        assert_eq!(fs::read(&quarantined).unwrap(), corrupt);
        assert_eq!(unix_mode(&quarantined), 0o600);
        assert_eq!(fs::metadata(&quarantined).unwrap().ino(), source_inode);
        assert!(!path.exists());

        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn dangling_history_quarantine_collision_is_not_overwritten() {
        use std::os::unix::fs::{symlink, PermissionsExt as _};

        let (directory, path) = temp_path("dangling-quarantine");
        let corrupt = b"corrupt-history-with-dangling-collision";
        fs::write(&path, corrupt).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let now = 3_400_000;
        let collision = directory.join(format!("quota-pace-history-v3.corrupt-{now}.json"));
        let missing_target = directory.with_extension("missing-quarantine-target");
        symlink(&missing_target, &collision).unwrap();

        let reset = now + DAY;
        assert!(matches!(
            record_observation_at_path(
                key("acct"),
                Some(reset),
                10.0,
                now,
                provider(reset, DAY),
                None,
                &path,
            ),
            Ok(HistoryOutcome::Ready { sampled: true, .. })
        ));
        assert!(fs::symlink_metadata(&collision)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!missing_target.exists());
        let quarantined = directory.join(format!("quota-pace-history-v3.corrupt-{now}.1.json"));
        assert_eq!(fs::read(&quarantined).unwrap(), corrupt);
        assert_eq!(unix_mode(&quarantined), 0o600);
        assert_eq!(unix_mode(&path), 0o600);

        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn restored_history_is_tightened_before_read_without_changing_bytes() {
        use std::os::unix::fs::PermissionsExt as _;

        let (directory, path) = temp_path("restored-mode");
        let bytes = serde_json::to_vec_pretty(&Store::default()).unwrap();
        fs::write(&path, &bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let loaded = load_store(&path, 3_500_000).unwrap();
        assert_eq!(loaded.store, Store::default());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(unix_mode(&path), 0o600);

        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_ancestor_is_allowed_when_final_history_directory_is_real() {
        use std::os::unix::fs::symlink;

        let (seed, _) = temp_path("ancestor-symlink");
        fs::remove_dir(&seed).unwrap();
        let real_parent = seed.with_extension("real-parent");
        let linked_parent = seed.with_extension("linked-parent");
        let final_directory = linked_parent.join("com.nyanako.tokenbar");
        let path = final_directory.join(HISTORY_FILE_NAME);
        fs::create_dir(&real_parent).unwrap();
        symlink(&real_parent, &linked_parent).unwrap();

        let now = 3_600_000;
        let reset = now + DAY;
        assert!(matches!(
            record_observation_at_path(
                key("acct"),
                Some(reset),
                10.0,
                now,
                provider(reset, DAY),
                None,
                &path,
            ),
            Ok(HistoryOutcome::Ready { sampled: true, .. })
        ));
        assert!(fs::symlink_metadata(&final_directory)
            .unwrap()
            .file_type()
            .is_dir());

        fs::remove_file(linked_parent).unwrap();
        fs::remove_dir_all(real_parent).unwrap();
    }

    #[test]
    fn quarantine_unlink_failure_rolls_back_link_and_preserves_source() {
        let (directory, path) = temp_path("quarantine-failure");
        let corrupt = b"preserve-me";
        fs::write(&path, corrupt).unwrap();
        let result = quarantine_corrupt_with(&path, 123, |_source| {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "injected"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), corrupt);
        #[cfg(unix)]
        assert_eq!(unix_mode(&path), 0o600);
        let candidate = directory.join("quota-pace-history-v3.corrupt-123.json");
        assert!(matches!(
            fs::symlink_metadata(candidate),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn atomic_failure_keeps_last_valid_bytes_and_removes_temp() {
        let (directory, path) = temp_path("atomic-failure");
        let now = 4_000_000;
        let reset = now + 7 * DAY;
        let mut store = Store::default();
        let original = b"last-valid-v3-bytes";
        fs::write(&path, original).unwrap();
        let result = save_store_atomic_with(&path, &mut store, |_temp, _destination| {
            Err(io::Error::other("injected replace failure"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(!directory
            .join(format!(".{HISTORY_FILE_NAME}.tmp-{}-0", std::process::id()))
            .exists());
        let _ = reset;
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn post_replace_directory_sync_failure_keeps_committed_bytes() {
        let (directory, path) = temp_path("post-replace-sync");
        let original = b"old-v3-bytes";
        fs::write(&path, original).unwrap();
        let mut store = Store::default();
        let result = save_store_atomic_with_sync(
            &path,
            &mut store,
            tokscale_core::fs_atomic::replace_file,
            |_directory| Err(io::Error::other("injected directory sync failure")),
        );
        assert!(result.is_ok());
        assert_ne!(fs::read(&path).unwrap(), original);
        assert_eq!(
            serde_json::from_slice::<Store>(&fs::read(&path).unwrap()).unwrap(),
            store
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn account_isolation_and_concurrent_transactions_do_not_lose_updates() {
        let (directory, path) = temp_path("concurrency");
        let now = 5_000_000;
        let reset = now + 7 * DAY;
        let left = path.clone();
        let right = path.clone();
        let one = std::thread::spawn(move || {
            record_observation_at_path(
                key("account-a"),
                Some(reset),
                10.0,
                now,
                provider(reset, 7 * DAY),
                None,
                &left,
            )
            .unwrap()
        });
        let two = std::thread::spawn(move || {
            record_observation_at_path(
                key("account-b"),
                Some(reset),
                20.0,
                now,
                provider(reset, 7 * DAY),
                None,
                &right,
            )
            .unwrap()
        });
        assert!(matches!(one.join().unwrap(), HistoryOutcome::Ready { .. }));
        assert!(matches!(two.join().unwrap(), HistoryOutcome::Ready { .. }));
        let store = read_store(&path);
        assert_eq!(store.series.len(), 2);
        assert_eq!(store.series[0].account_scope, "account-a");
        assert_eq!(store.series[1].account_scope, "account-b");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn missing_reset_and_invalid_reading_are_typed_without_touching_store() {
        let (directory, path) = temp_path("invalid");
        let now = 6_000_000;
        assert_eq!(
            record(
                &path,
                "acct",
                None,
                10.0,
                now,
                provider(now + DAY, DAY),
                Some(DurationEvidence::contract(DAY)),
            ),
            HistoryOutcome::Unavailable(DurationUnavailableReason::MissingReset)
        );
        assert!(!path.exists());
        assert_eq!(
            record(&path, "acct", Some(now + DAY), f64::NAN, now, None, None),
            HistoryOutcome::Unavailable(DurationUnavailableReason::InvalidEvidence)
        );
        assert!(!path.exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn malformed_duration_evidence_does_not_create_series_or_store() {
        let (directory, path) = temp_path("invalid-duration");
        let now = 6_500_000;
        let reset = now + 7 * DAY;
        assert_eq!(
            record(
                &path,
                "acct",
                Some(reset),
                10.0,
                now,
                Some(DurationEvidence::provider(reset + 1, 5 * HOUR)),
                Some(DurationEvidence::contract(7 * DAY)),
            ),
            HistoryOutcome::Unavailable(DurationUnavailableReason::InvalidEvidence)
        );
        assert!(!path.exists());
        assert!(!directory.join(HISTORY_LOCK_FILE_NAME).exists());

        assert_eq!(
            record(
                &path,
                "acct",
                Some(reset),
                10.0,
                now,
                None,
                Some(DurationEvidence::contract(5 * HOUR)),
            ),
            HistoryOutcome::Unavailable(DurationUnavailableReason::InvalidEvidence)
        );
        assert!(!path.exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn provider_precedes_contract_and_invalid_provider_does_not_fall_through() {
        let (directory, path) = temp_path("precedence");
        let now = 7_000_000;
        let provider_reset = now + 5 * HOUR;
        let result = record(
            &path,
            "acct",
            Some(provider_reset),
            10.0,
            now,
            provider(provider_reset, 5 * HOUR),
            Some(DurationEvidence::contract(7 * DAY)),
        );
        assert_eq!(
            result,
            HistoryOutcome::Ready {
                duration_seconds: 5 * HOUR,
                source: DurationSource::Provider,
                sampled: true,
            }
        );

        let contract_reset = now + 7 * DAY;
        let result = record(
            &path,
            "other",
            Some(contract_reset),
            10.0,
            now,
            Some(DurationEvidence::provider(contract_reset + 1, 5 * HOUR)),
            Some(DurationEvidence::contract(7 * DAY)),
        );
        assert_eq!(
            result,
            HistoryOutcome::Unavailable(DurationUnavailableReason::InvalidEvidence)
        );
        assert_eq!(read_store(&path).series.len(), 1);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn observed_confirmation_accepts_exact_boundary_and_rejects_timeout() {
        let (directory, path) = temp_path("boundary");
        let old = 8_000_000;
        let new = old + 7 * DAY;
        record(
            &path,
            "exact",
            Some(old),
            0.0,
            old - agent_quota_duration::ROLLOVER_GRACE_SECONDS,
            None,
            None,
        );
        record(&path, "exact", Some(old), 0.0, old - 60, None, None);
        record(&path, "exact", Some(new), 10.0, old, None, None);
        assert!(matches!(
            record(&path, "exact", Some(new), 20.0, old + agent_quota_duration::ROLLOVER_GRACE_SECONDS, None, None),
            HistoryOutcome::Ready {
                duration_seconds,
                source: DurationSource::Observed,
                sampled: true,
            } if duration_seconds == 7 * DAY
        ));

        record(
            &path,
            "timeout",
            Some(old),
            0.0,
            old - agent_quota_duration::ROLLOVER_GRACE_SECONDS,
            None,
            None,
        );
        record(&path, "timeout", Some(old), 0.0, old - 60, None, None);
        record(&path, "timeout", Some(new), 10.0, old, None, None);
        assert_eq!(
            record(
                &path,
                "timeout",
                Some(new),
                20.0,
                old + agent_quota_duration::ROLLOVER_GRACE_SECONDS + 1,
                None,
                None,
            ),
            HistoryOutcome::LearningDuration
        );
        let store = read_store(&path);
        let timeout_series = store
            .series
            .iter()
            .find(|series| series.account_scope == "timeout")
            .unwrap();
        assert!(timeout_series.samples.is_empty());
        assert!(matches!(
            timeout_series.rollover,
            Some(ObservedState::Watching {
                reset_at,
                consecutive_count: 1,
                ..
            }) if reset_at == new
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn observed_duplicate_sliding_backward_and_missed_boundaries_do_not_sample() {
        let (directory, path) = temp_path("edges");
        let old = 8_000_000;
        let new = old + 7 * DAY;
        assert_eq!(
            record(&path, "acct", Some(old), 10.0, old - 20 * 60, None, None),
            HistoryOutcome::LearningDuration
        );
        assert_eq!(
            record(&path, "acct", Some(old), 10.0, old - 5 * 60, None, None),
            HistoryOutcome::LearningDuration
        );
        assert_eq!(
            record(&path, "acct", Some(new), 10.0, old + 5 * 60, None, None),
            HistoryOutcome::LearningDuration
        );
        let duplicate = record(&path, "acct", Some(new), 10.0, old + 6 * 60, None, None);
        assert!(matches!(
            duplicate,
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        let before = read_store(&path).series[0].samples.len();
        let duplicate_again = record(&path, "acct", Some(new), 20.0, old + 7 * 60, None, None);
        assert!(matches!(
            duplicate_again,
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        assert_eq!(read_store(&path).series[0].samples.len(), before);

        let sliding = record(
            &path,
            "acct",
            Some(new + DAY),
            20.0,
            new - 2 * DAY,
            None,
            None,
        );
        assert_eq!(sliding, HistoryOutcome::LearningDuration);
        let backward = record(
            &path,
            "acct",
            Some(new - DAY),
            20.0,
            new - 2 * DAY + HOUR,
            None,
            None,
        );
        assert_eq!(backward, HistoryOutcome::LearningDuration);
        let missed = record(
            &path,
            "acct",
            Some(new + 7 * DAY),
            20.0,
            new + agent_quota_duration::ROLLOVER_GRACE_SECONDS + 1,
            None,
            None,
        );
        assert_eq!(missed, HistoryOutcome::LearningDuration);
        assert_eq!(read_store(&path).series[0].samples.len(), 0);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn unready_readings_never_become_retroactive_samples() {
        let (directory, path) = temp_path("no-retroactive");
        let old = 9_000_000;
        let new = old + 7 * DAY;
        record(&path, "acct", Some(old), 80.0, old - 20 * 60, None, None);
        record(&path, "acct", Some(old), 90.0, old - 5 * 60, None, None);
        record(&path, "acct", Some(new), 95.0, old + 5 * 60, None, None);
        assert!(read_store(&path).series[0].samples.is_empty());
        record(&path, "acct", Some(new), 100.0, old + 10 * 60, None, None);
        let store = read_store(&path);
        assert_eq!(store.series[0].samples.len(), 1);
        assert_eq!(store.series[0].samples[0].reset_at, new);
        assert_eq!(store.series[0].samples[0].sampled_at, old + 10 * 60);
        fs::remove_dir_all(directory).unwrap();
    }

    /// A fresh window reads 0% used, and the store used to reject it, so no
    /// cycle ever recorded its own start: the first stored sample was always
    /// after some consumption, and the span between the lowest and highest
    /// reading understated every cycle by whatever had been spent before the
    /// app first saw a non-zero number.
    ///
    /// Zero is a reading, not an absence. `enrich_snapshot_with` has already
    /// dropped `PaceState::Unavailable`, an unparseable reset and any
    /// non-finite value before it builds an observation, and its own range
    /// check is inclusive — the store was the only layer disagreeing.
    #[test]
    fn a_fresh_window_records_its_own_zero() {
        let (directory, path) = temp_path("zero-start");
        let reset = 9_000_000 + 7 * DAY;
        // Provider duration evidence, so the series is ready on the first poll
        // rather than spending it learning the window length — which is the
        // production case for every window that reports its own reset.
        let provider = Some(DurationEvidence::provider(reset, 7 * DAY));
        record(
            &path,
            "acct",
            Some(reset),
            0.0,
            reset - 7 * DAY + 60,
            provider,
            None,
        );
        let store = read_store(&path);
        assert_eq!(store.series[0].samples.len(), 1);
        assert_eq!(store.series[0].samples[0].used_percent, 0.0);
        // And the cycle's span now starts where the cycle did: a later reading
        // makes the difference the full 30 points, not 30 minus whatever was
        // spent before the first non-zero sample landed.
        record(
            &path,
            "acct",
            Some(reset),
            30.0,
            reset - 3 * DAY,
            provider,
            None,
        );
        let grown = read_store(&path);
        let used: Vec<f64> = grown.series[0]
            .samples
            .iter()
            .map(|sample| sample.used_percent)
            .collect();
        assert!(used.contains(&0.0) && used.contains(&30.0));
        fs::remove_dir_all(directory).unwrap();
    }

    /// A fixed bucket count gives long windows coarse buckets: at 48, a 7-day
    /// cycle buckets every 3.5 hours, so readings an hour apart replaced each
    /// other and a freshly reset weekly window held one sample for hours while
    /// its headline moved. The count now follows the duration — one bucket per
    /// hour, floored at 48 so short windows are untouched and capped at 168.
    /// Admitting the zero bought nothing while the in-bucket replacement could
    /// overwrite it: a window that moves a point before its first bucket closes
    /// puts the later reading in the same bucket, every replacement guard
    /// passes, and the cycle starts at a nonzero minimum again — understating
    /// `usedPercent` by exactly the amount the zero was recorded to capture.
    #[test]
    fn a_cycles_zero_survives_a_later_reading_in_its_bucket() {
        let (directory, path) = temp_path("zero-not-replaced");
        let reset = 9_000_000 + 5 * HOUR;
        let provider = Some(DurationEvidence::provider(reset, 5 * HOUR));
        let start = reset - 5 * HOUR;
        record(&path, "acct", Some(reset), 0.0, start + 60, provider, None);
        // Same bucket (5h / 48 = 6.25 minutes), later, and far enough above to
        // clear the one-point replacement threshold.
        record(&path, "acct", Some(reset), 4.0, start + 240, provider, None);
        let store = read_store(&path);
        let used: Vec<f64> = store.series[0]
            .samples
            .iter()
            .map(|sample| sample.used_percent)
            .collect();
        assert_eq!(
            used,
            vec![0.0],
            "the zero is kept, and the later reading in its bucket does not replace it"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn long_windows_bucket_by_the_hour() {
        assert_eq!(phase_bucket_count(5 * HOUR), 48, "short windows unchanged");
        assert_eq!(
            phase_bucket_count(7 * DAY),
            192,
            "a weekly window is sub-hourly"
        );
        assert_eq!(
            phase_bucket_count(30 * DAY),
            192,
            "and a monthly one is capped"
        );
        // The invariant that matters more than any of those numbers: every
        // count is a whole multiple of the floor, so each grid NESTS inside the
        // coarser one. A count that is not — 168, which is 3.5x — puts samples
        // that 48 buckets separated into one cell, and `validate_series` reads
        // a duplicate sample key as corruption, which quarantines the store.
        // A resolution change then becomes a history wipe.
        for seconds in [HOUR, 5 * HOUR, DAY, 2 * DAY, 7 * DAY, 30 * DAY, 400 * DAY] {
            let count = phase_bucket_count(seconds);
            assert_eq!(
                count % PHASE_BUCKET_COUNT,
                0,
                "bucket count for {seconds}s must be a whole multiple of the floor"
            );
            assert!(count <= MAX_PHASE_BUCKET_COUNT);
        }

        // The behaviour the count exists for: two readings an hour apart inside
        // a weekly cycle are two samples, not one replacing the other.
        let (directory, path) = temp_path("hourly-buckets");
        let reset = 9_000_000 + 7 * DAY;
        let provider = Some(DurationEvidence::provider(reset, 7 * DAY));
        record(
            &path,
            "acct",
            Some(reset),
            10.0,
            reset - 5 * DAY,
            provider,
            None,
        );
        record(
            &path,
            "acct",
            Some(reset),
            12.0,
            // An hour and a minute, not exactly an hour: a bucket boundary
            // falls on every hour here, and `1 - 428400/604800` evaluates to
            // 48.99999999999999 rather than 49, so a sample landing exactly on
            // one is a knife-edge that says nothing about the rule. Real polls
            // are a minute apart and never sit on the boundary.
            reset - 5 * DAY + HOUR + 60,
            provider,
            None,
        );
        let store = read_store(&path);
        assert_eq!(
            store.series[0].samples.len(),
            2,
            "an hour apart is two buckets in a weekly cycle"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    /// A duplicate sample key is one unusable SAMPLE, and quarantine discards
    /// the whole FILE. Changing the bucket resolution once produced three
    /// duplicates out of 2,775 samples and cost 31 series — every window back
    /// to "learning history" — for data that was 99.9% intact.
    #[test]
    fn one_unplaceable_sample_does_not_discard_the_rest() {
        let (directory, path) = temp_path("repair-not-quarantine");
        let reset = 9_000_000 + 7 * DAY;
        let duration = 7 * DAY;
        let mut series = SeriesState::new(&key("acct"), reset - duration);
        // Two readings the CURRENT bucket rule puts in one cell, which is what a
        // resolution change produces from a store written under the old one.
        // 0.100 and 0.101 of a 7-day cycle are ten minutes apart and share one
        // 52.5-minute bucket, so they collide while still having an order —
        // which is what makes "the newer one wins" testable at all.
        series.samples = vec![
            quota_sample(reset, duration, 0.100, 10.0, SampleOrigin::LiveV3),
            quota_sample(reset, duration, 0.101, 11.0, SampleOrigin::LiveV3),
            quota_sample(reset, duration, 0.500, 40.0, SampleOrigin::LiveV3),
        ];
        series.last_activity_at = reset - 60;
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };
        fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();

        let loaded = load_store_at_with_mode(StorageMode::System, &path, reset, reset).unwrap();
        assert!(
            !loaded.quarantined,
            "one unplaceable sample must not condemn the file"
        );
        let kept = &loaded.store.series[0].samples;
        assert_eq!(kept.len(), 2, "the collision is dropped, the rest survives");
        assert!(
            kept.iter().any(|sample| sample.used_percent == 40.0),
            "the sample in its own bucket is untouched"
        );
        // The newer reading wins the collision, matching `admit`'s replacement.
        assert!(kept.iter().any(|sample| sample.used_percent == 11.0));
        assert!(!path.with_extension("corrupt").exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn copilot_calendar_contract_accepts_exact_month_boundaries() {
        let (directory, path) = temp_path("copilot-calendar");
        let reset = "2024-03-01T00:00:00Z"
            .parse::<chrono::DateTime<Utc>>()
            .unwrap()
            .timestamp();
        let now = reset - HOUR;
        assert_eq!(
            record(
                &path,
                "acct",
                Some(reset),
                10.0,
                now,
                None,
                Some(DurationEvidence::contract(
                    crate::agent_quota_duration::copilot_calendar_duration(reset).unwrap(),
                )),
            ),
            HistoryOutcome::Ready {
                duration_seconds: 29 * DAY,
                source: DurationSource::Contract,
                sampled: true,
            }
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn known_route_can_coexist_with_real_observed_confirmation() {
        let (directory, path) = temp_path("known-and-observed");
        let old = 12_000_000;
        let new = old + 7 * DAY;
        let known_duration = 7 * DAY;
        assert!(matches!(
            record(
                &path,
                "acct",
                Some(old),
                10.0,
                old - 20 * 60,
                provider(old, known_duration),
                None,
            ),
            HistoryOutcome::Ready {
                source: DurationSource::Provider,
                ..
            }
        ));
        assert_eq!(
            record(&path, "acct", Some(old), 0.0, old - 5 * 60, None, None),
            HistoryOutcome::LearningDuration
        );
        assert_eq!(
            record(&path, "acct", Some(new), 0.0, old + 5 * 60, None, None),
            HistoryOutcome::LearningDuration
        );
        assert!(matches!(
            record(&path, "acct", Some(new), 20.0, old + 10 * 60, None, None),
            HistoryOutcome::Ready {
                source: DurationSource::Observed,
                duration_seconds,
                ..
            } if duration_seconds == 7 * DAY
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn history_directory_file_and_lock_are_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let (directory, path) = temp_path("permissions");
        let now = 10_000_000;
        let reset = now + DAY;
        let _ = record(
            &path,
            "acct",
            Some(reset),
            10.0,
            now,
            provider(reset, DAY),
            None,
        );
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(directory.join(HISTORY_LOCK_FILE_NAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn validate_series_rejects_cross_field_mismatches_and_stale_activity() {
        let key = key("acct");
        let mut series = SeriesState::new(&key, 2_000_000);
        let watching_reset = 2_100_000;
        let watching_last_seen = watching_reset - 60;
        series.rollover = Some(ObservedState::Watching {
            reset_at: watching_reset,
            first_seen_at: watching_reset - 120,
            last_seen_at: watching_last_seen,
            consecutive_count: 2,
        });
        series.active_reset_at = Some(watching_reset + 1);
        series.last_activity_at = watching_last_seen;
        assert!(!validate_series(&series));

        let old_reset = 3_000_000;
        let new_reset = old_reset + DAY;
        let first_new_seen_at = old_reset + 60;
        series.rollover = Some(ObservedState::Candidate {
            old_reset_at: old_reset,
            old_seen_at: old_reset - 60,
            new_reset_at: new_reset,
            first_new_seen_at,
        });
        series.active_reset_at = Some(old_reset);
        series.last_activity_at = first_new_seen_at;
        assert!(!validate_series(&series));
        series.active_reset_at = Some(new_reset);
        series.last_activity_at = first_new_seen_at - 1;
        assert!(!validate_series(&series));

        series.rollover = None;
        series.active_reset_at = Some(new_reset);
        series.last_activity_at = first_new_seen_at;
        series.samples.clear();
        assert!(validate_series(&series));

        let sample_reset = 4_000_000;
        series.active_reset_at = None;
        series.last_activity_at = sample_reset - 1;
        series.samples = vec![QuotaSample {
            reset_at: sample_reset,
            duration_seconds: DAY,
            duration_source: DurationSource::Provider,
            used_percent: 10.0,
            sampled_at: sample_reset,
            origin: SampleOrigin::LiveV3,
            plan: None,
        }];
        assert!(!validate_series(&series));
        series.last_activity_at = sample_reset + 60;
        let retained_activity = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series.clone()],
        };
        assert!(validate_store_at(&retained_activity, sample_reset + 60));
        assert!(!validate_store_at(&retained_activity, sample_reset + 59));
    }

    #[test]
    fn late_ready_history_is_quarantined_before_observed_fallback() {
        let (directory, path) = temp_path("late-ready");
        let now = 14_000_000;
        let reset = now + DAY;
        let late_confirmed = now + agent_quota_duration::ROLLOVER_GRACE_SECONDS + 1;
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: "copilot".into(),
                account_scope: "acct".into(),
                window_key: "premium_interactions.v1".into(),
                active_reset_at: Some(reset),
                last_activity_at: late_confirmed,
                rollover: Some(ObservedState::Ready {
                    cycle_started_at: now,
                    reset_at: reset,
                    duration_seconds: DAY,
                    confirmed_at: late_confirmed,
                    last_seen_at: late_confirmed,
                }),
                samples: Vec::new(),
            }],
        };
        let bytes = serde_json::to_vec_pretty(&store).unwrap();
        fs::write(&path, &bytes).unwrap();

        assert_eq!(
            record(&path, "acct", Some(reset), 10.0, now, None, None),
            HistoryOutcome::LearningDuration
        );
        assert_eq!(
            fs::read(directory.join(format!("quota-pace-history-v3.corrupt-{now}.json"))).unwrap(),
            bytes
        );
        let recovered = read_store(&path);
        assert_eq!(recovered.series.len(), 1);
        assert_eq!(recovered.series[0].active_reset_at, None);
        assert!(recovered.series[0].samples.is_empty());
        assert!(matches!(
            recovered.series[0].rollover,
            Some(ObservedState::Watching {
                reset_at,
                consecutive_count: 1,
                ..
            }) if reset_at == reset
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn future_last_activity_is_repaired_not_quarantined() {
        // This used to be the pre-repair quarantine fixture: a purely
        // structural false-alarm — a metadata-only clock lead, no future
        // sample, no rollover — that used to discard the sample below along
        // with the rest of the store. The loader now repairs it in place.
        let (directory, path) = temp_path("future-activity");
        let now = 16_000_000;
        let lock_time = now + 1;
        let reset = now + DAY;
        let existing_sample = QuotaSample {
            reset_at: reset,
            duration_seconds: DAY,
            duration_source: DurationSource::Provider,
            used_percent: 10.0,
            sampled_at: now,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: "copilot".into(),
                account_scope: "acct".into(),
                window_key: "premium_interactions.v1".into(),
                active_reset_at: Some(reset),
                last_activity_at: lock_time + 1,
                rollover: None,
                samples: vec![existing_sample.clone()],
            }],
        };
        let bytes = serde_json::to_vec_pretty(&store).unwrap();
        fs::write(&path, &bytes).unwrap();

        assert_eq!(
            record_at_lock_time(&path, "acct", Some(reset), 10.0, now, None, None, lock_time,),
            HistoryOutcome::LearningDuration
        );
        assert!(
            !directory
                .join(format!("quota-pace-history-v3.corrupt-{now}.json"))
                .exists(),
            "a purely metadata-ahead series must not quarantine the store"
        );
        let recovered = read_store(&path);
        assert_eq!(recovered.series.len(), 1);
        assert_eq!(recovered.series[0].active_reset_at, Some(reset));
        assert_eq!(
            recovered.series[0].samples,
            vec![existing_sample],
            "the pre-existing sample must survive the repair"
        );
        assert!(matches!(
            recovered.series[0].rollover,
            Some(ObservedState::Watching {
                reset_at,
                consecutive_count: 1,
                ..
            }) if reset_at == reset
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_caller_after_newer_commit_preserves_history_without_quarantine_or_lost_update() {
        let (directory, path) = temp_path("stale-caller-order");
        let now = 17_000_000;
        let newer_now = now + 10;
        let stale_lock_time = newer_now + 10;
        let reset = now + DAY;

        assert!(matches!(
            record_at_lock_time(
                &path,
                "acct",
                Some(reset),
                10.0,
                newer_now,
                provider(reset, DAY),
                None,
                newer_now,
            ),
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        assert!(matches!(
            record_at_lock_time(
                &path,
                "acct",
                Some(reset),
                20.0,
                now,
                provider(reset, DAY),
                None,
                stale_lock_time,
            ),
            HistoryOutcome::Ready { sampled: false, .. }
        ));

        assert!(!directory
            .join(format!("quota-pace-history-v3.corrupt-{now}.json"))
            .exists());
        let store = read_store(&path);
        assert_eq!(store.series.len(), 1);
        assert_eq!(store.series[0].active_reset_at, Some(reset));
        assert_eq!(store.series[0].last_activity_at, newer_now);
        assert_eq!(store.series[0].samples.len(), 1);
        assert_eq!(store.series[0].samples[0].sampled_at, newer_now);
        assert!(matches!(
            store.series[0].rollover,
            Some(ObservedState::Watching {
                reset_at,
                consecutive_count: 1,
                ..
            }) if reset_at == reset
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    // --- Clock disagreement is repaired per series, not quarantined
    // wholesale. Contract and the four cross-baseline traps that shaped it:
    // docs/knowledge/plans/provider-quota-pace.md, section
    // "Clock disagreement is repaired, not quarantined".
    // section 4 for the design this fixture set proves.

    fn watching_rollover(reset_at: i64, first_seen_at: i64, last_seen_at: i64) -> ObservedState {
        ObservedState::Watching {
            reset_at,
            first_seen_at,
            last_seen_at,
            consecutive_count: 1,
        }
    }

    #[test]
    fn clock_lead_incident_both_series_survive_with_every_sample_and_no_quarantine() {
        let (directory, path) = temp_path("clock-incident");
        let upper_bound = 20_000_000;
        let observation_now = upper_bound;
        let cycle_started_at = upper_bound - 3 * HOUR;
        let duration_seconds = 5 * HOUR;
        let reset = cycle_started_at + duration_seconds;

        let session_samples = vec![
            quota_sample(reset, duration_seconds, 0.10, 12.0, SampleOrigin::LiveV3),
            quota_sample(reset, duration_seconds, 0.30, 30.0, SampleOrigin::LiveV3),
            quota_sample(reset, duration_seconds, 0.55, 55.0, SampleOrigin::LiveV3),
        ];
        let session = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "session.v1".into(),
            active_reset_at: Some(reset),
            last_activity_at: session_samples.iter().map(|s| s.sampled_at).max().unwrap(),
            rollover: None,
            samples: session_samples.clone(),
        };

        let weekly_samples = vec![
            quota_sample(reset, duration_seconds, 0.20, 20.0, SampleOrigin::LiveV3),
            quota_sample(reset, duration_seconds, 0.45, 48.0, SampleOrigin::LiveV3),
        ];
        let lead_activity = upper_bound + 48;
        let weekly = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "weekly.v1".into(),
            active_reset_at: Some(reset),
            last_activity_at: lead_activity,
            rollover: Some(watching_rollover(reset, lead_activity - 120, lead_activity)),
            samples: weekly_samples.clone(),
        };

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![session.clone(), weekly],
        };
        store.series.sort_by(series_order);
        assert!(!validate_store_at(&store, upper_bound)); // fails before the fix
        let bytes = serde_json::to_vec_pretty(&store).unwrap();
        fs::write(&path, &bytes).unwrap();

        let loaded =
            load_store_at_with_mode(StorageMode::Generic, &path, upper_bound, observation_now)
                .unwrap();
        assert!(!loaded.quarantined);
        assert!(validate_store_at(&loaded.store, upper_bound)); // passes after the fix
        assert!(!directory
            .join(format!(
                "quota-pace-history-v3.corrupt-{observation_now}.json"
            ))
            .exists());

        let recovered_session = loaded
            .store
            .series
            .iter()
            .find(|s| s.window_key == "session.v1")
            .unwrap();
        assert_eq!(
            *recovered_session, session,
            "sibling series must be untouched, field for field"
        );

        let recovered_weekly = loaded
            .store
            .series
            .iter()
            .find(|s| s.window_key == "weekly.v1")
            .unwrap();
        assert_eq!(
            recovered_weekly.samples, weekly_samples,
            "every sample survives"
        );
        assert_eq!(recovered_weekly.samples.len(), 2);
        assert!(recovered_weekly.last_activity_at <= upper_bound);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn future_sample_evidence_drops_only_that_sample() {
        let (directory, path) = temp_path("clock-future-sample");
        let upper_bound = 21_000_000;
        let observation_now = upper_bound;
        let reset = upper_bound + DAY;

        let healthy_samples = vec![quota_sample(
            reset,
            2 * DAY,
            0.10,
            10.0,
            SampleOrigin::LiveV3,
        )];
        let healthy = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "session.v1".into(),
            active_reset_at: Some(reset),
            last_activity_at: healthy_samples[0].sampled_at,
            rollover: None,
            samples: healthy_samples.clone(),
        };

        // This sample's own sampled_at leads the ceiling, which forces
        // last_activity_at (>= every sample) to lead it too, per
        // activity_valid — this series is structurally valid but
        // unverifiable, not merely metadata-ahead. The earlier reading beside
        // it is verifiable and must survive.
        let past_sample = quota_sample(reset, 2 * DAY, 0.20, 20.0, SampleOrigin::LiveV3);
        let tainted_sample = QuotaSample {
            reset_at: reset,
            duration_seconds: 2 * DAY,
            duration_source: DurationSource::Provider,
            used_percent: 40.0,
            sampled_at: upper_bound + 5,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        assert!(past_sample.sampled_at <= upper_bound);
        let tainted = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "weekly.v1".into(),
            active_reset_at: Some(reset),
            last_activity_at: tainted_sample.sampled_at,
            rollover: None,
            samples: vec![past_sample.clone(), tainted_sample],
        };

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![healthy.clone(), tainted],
        };
        store.series.sort_by(series_order);
        assert!(!validate_store_at(&store, upper_bound));
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        let loaded =
            load_store_at_with_mode(StorageMode::Generic, &path, upper_bound, observation_now)
                .unwrap();
        assert!(!loaded.quarantined);
        assert!(validate_store_at(&loaded.store, upper_bound));
        assert_eq!(loaded.store.series.len(), 2, "no series is dropped");
        let sibling = loaded
            .store
            .series
            .iter()
            .find(|s| s.window_key == "session.v1")
            .unwrap();
        assert_eq!(*sibling, healthy, "sibling is untouched");
        let repaired = loaded
            .store
            .series
            .iter()
            .find(|s| s.window_key == "weekly.v1")
            .unwrap();
        assert_eq!(
            repaired.samples,
            vec![past_sample],
            "only the sample past the ceiling goes"
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn rollover_drop_per_variant_keeps_every_sample() {
        let (directory, path) = temp_path("clock-rollover-variants");
        let upper_bound = 22_000_000;
        let observation_now = upper_bound;
        let lead = upper_bound + 30;
        let reset = upper_bound + DAY;

        let sample = || quota_sample(reset, 2 * DAY, 0.10, 10.0, SampleOrigin::LiveV3);

        let watching = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "watching.v1".into(),
            active_reset_at: Some(reset),
            last_activity_at: lead,
            rollover: Some(watching_rollover(reset, lead - 100, lead)),
            samples: vec![sample()],
        };

        // Ready's confirmed_at must land within ROLLOVER_GRACE_SECONDS of its
        // own cycle_started_at (not of `lead`), so this cycle is built with
        // its own well-separated reset rather than reusing `reset`.
        let ready_cycle_started_at = upper_bound - DAY;
        let ready_duration_seconds = 3 * DAY;
        let ready_reset_at = ready_cycle_started_at + ready_duration_seconds;
        let ready = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "ready.v1".into(),
            active_reset_at: Some(ready_reset_at),
            last_activity_at: lead,
            rollover: Some(ObservedState::Ready {
                cycle_started_at: ready_cycle_started_at,
                reset_at: ready_reset_at,
                duration_seconds: ready_duration_seconds,
                confirmed_at: ready_cycle_started_at + 50,
                last_seen_at: lead,
            }),
            samples: vec![sample()],
        };

        // Candidate has no last_seen_at at all; its activity timestamp for
        // activity_valid is first_new_seen_at. Its confirmation window is
        // ROLLOVER_GRACE_SECONDS around old_reset_at, so old_reset_at must
        // sit close to upper_bound for first_new_seen_at (== lead, beyond
        // upper_bound) to still fall inside that window.
        let old_reset = upper_bound - 100;
        let candidate = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "candidate.v1".into(),
            active_reset_at: None,
            last_activity_at: lead,
            rollover: Some(ObservedState::Candidate {
                old_reset_at: old_reset,
                old_seen_at: old_reset - 60,
                new_reset_at: reset,
                first_new_seen_at: lead,
            }),
            samples: vec![sample()],
        };

        for series in [watching, ready, candidate] {
            let store = Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![series.clone()],
            };
            assert!(!validate_store_at(&store, upper_bound));
            fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

            let loaded =
                load_store_at_with_mode(StorageMode::Generic, &path, upper_bound, observation_now)
                    .unwrap();
            assert!(!loaded.quarantined, "{}", series.window_key);
            assert!(
                validate_store_at(&loaded.store, upper_bound),
                "{}",
                series.window_key
            );
            assert_eq!(loaded.store.series.len(), 1, "{}", series.window_key);
            assert!(
                loaded.store.series[0].rollover.is_none(),
                "{} rollover must be dropped",
                series.window_key
            );
            assert_eq!(
                loaded.store.series[0].samples, series.samples,
                "{} keeps every sample",
                series.window_key
            );
        }

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn repaired_series_resumes_recording_in_same_transaction() {
        let (directory, path) = temp_path("clock-resume-same-txn");
        let observation_now = 23_000_000;
        let lock_time = observation_now + 500;
        let upper_bound = lock_time;
        let reset = observation_now + DAY;
        let duration_seconds = 2 * DAY;

        let existing_sample = QuotaSample {
            reset_at: reset,
            duration_seconds,
            duration_source: DurationSource::Provider,
            used_percent: 5.0,
            // Far enough from observation_now to land in a different
            // phase bucket, so the new poll adds a sample rather than
            // updating this one in place.
            sampled_at: observation_now - 50_000,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        let series = SeriesState {
            provider_id: "copilot".into(),
            account_scope: "acct".into(),
            window_key: "premium_interactions.v1".into(),
            active_reset_at: Some(reset),
            last_activity_at: upper_bound + 10, // leads the ceiling
            rollover: None,
            samples: vec![existing_sample.clone()],
        };
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };
        assert!(!validate_store_at(&store, upper_bound));
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        let outcome = record_at_lock_time(
            &path,
            "acct",
            Some(reset),
            10.0,
            observation_now,
            provider(reset, duration_seconds),
            None,
            lock_time,
        );
        assert!(
            !matches!(outcome, HistoryOutcome::Ready { sampled: false, .. })
                && !matches!(outcome, HistoryOutcome::Unavailable(_)),
            "the repaired series must accept this poll's observation, got {outcome:?}"
        );
        assert!(!directory
            .join(format!(
                "quota-pace-history-v3.corrupt-{observation_now}.json"
            ))
            .exists());

        let recovered = read_store(&path);
        assert_eq!(recovered.series.len(), 1);
        assert_eq!(
            recovered.series[0].samples.len(),
            2,
            "recovery must not depend on any sibling series changing"
        );
        assert!(recovered.series[0]
            .samples
            .iter()
            .any(|sample| sample.sampled_at == observation_now));
        assert!(recovered.series[0].samples.contains(&existing_sample));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn repair_floor_binds_for_a_surviving_sample() {
        let upper_bound = 100;
        let observation_now = 50;
        let sample = QuotaSample {
            reset_at: 1_000,
            duration_seconds: 1_000,
            duration_source: DurationSource::Provider,
            used_percent: 10.0,
            sampled_at: 80, // strictly between observation_now and upper_bound
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        let series = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "session.v1".into(),
            active_reset_at: None,
            last_activity_at: upper_bound + 5,
            rollover: None,
            samples: vec![sample],
        };
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };

        let repaired = repair_store_at(store, upper_bound, observation_now);
        assert_eq!(
            repaired.series[0].last_activity_at, 80,
            "floor must not clamp below the surviving sample"
        );
        assert!(validate_series(&repaired.series[0]));
        assert!(validate_store_at(&repaired, upper_bound));
    }

    #[test]
    fn clock_repair_loader_ignores_future_rollover_boundary() {
        let (directory, path) = temp_path("clock-rollover-boundary");
        let upper_bound = 32_000_000;
        let observation_now = upper_bound - 100;
        let rollover_activity = upper_bound - 50;
        let far_reset = upper_bound + 10 * DAY;
        let trigger = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "weekly.v1".into(),
            active_reset_at: Some(far_reset),
            last_activity_at: upper_bound + 5,
            rollover: Some(watching_rollover(
                far_reset,
                rollover_activity - 10,
                rollover_activity,
            )),
            samples: Vec::new(),
        };
        let sibling = SeriesState {
            provider_id: "copilot".into(),
            account_scope: "acct".into(),
            window_key: "premium_interactions.v1".into(),
            active_reset_at: None,
            last_activity_at: upper_bound - 10,
            rollover: None,
            samples: Vec::new(),
        };
        let sibling_only = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![sibling.clone()],
        };
        assert!(validate_store_at(&sibling_only, upper_bound));

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![trigger.clone(), sibling.clone()],
        };
        store.series.sort_by(series_order);
        assert!(validate_store(&store));
        assert!(
            !validate_store_at(&store, upper_bound),
            "the trigger's observed activity must force the loader through repair"
        );
        let original_bytes = serde_json::to_vec_pretty(&store).unwrap();
        fs::write(&path, &original_bytes).unwrap();

        reset_save_call_count();
        let loaded =
            load_store_at_with_mode(StorageMode::Generic, &path, upper_bound, observation_now)
                .unwrap();
        assert!(!loaded.quarantined);

        let mut expected_trigger = trigger;
        expected_trigger.last_activity_at = rollover_activity;
        let mut expected = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![expected_trigger, sibling],
        };
        expected.series.sort_by(series_order);
        assert_eq!(
            loaded.store, expected,
            "repair must retain a rollover whose activity is trusted even when its reset boundary is in the future"
        );
        assert!(validate_store_at(&loaded.store, upper_bound));
        assert_eq!(save_call_count(), 0, "loader repair must remain zero-save");
        assert_eq!(
            fs::read(&path).unwrap(),
            original_bytes,
            "loader repair must not rewrite fixture bytes"
        );
        assert!(!directory
            .join(format!(
                "quota-pace-history-v3.corrupt-{observation_now}.json"
            ))
            .exists());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn repair_gate_leaves_a_series_at_or_below_the_ceiling_untouched_and_unsaved() {
        let (directory, path) = temp_path("clock-gate");
        let observation_now = 30_000_000;
        let lock_time = observation_now + 100;
        let upper_bound = lock_time;
        let reset = observation_now + DAY;
        // observation_now < last_activity_at <= upper_bound: a healthy band,
        // e.g. a fresh SeriesState::new() from a faster concurrent writer.
        // No active_reset_at/rollover/samples: retain_series clears a stray
        // active_reset_at whenever both are empty, which would look like an
        // unrelated mutation and defeat the "no save occurs" assertion below.
        let series = SeriesState {
            provider_id: "copilot".into(),
            account_scope: "acct".into(),
            window_key: "premium_interactions.v1".into(),
            active_reset_at: None,
            last_activity_at: observation_now + 50,
            rollover: None,
            samples: Vec::new(),
        };
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series.clone()],
        };
        assert!(
            validate_store_at(&store, upper_bound),
            "this store is already healthy"
        );
        let original_bytes = serde_json::to_vec_pretty(&store).unwrap();
        fs::write(&path, &original_bytes).unwrap();

        // Not a substitute for this fixture: there floor == last_activity_at,
        // so an ungated clamp would be a no-op and this gate's absence would
        // be invisible.
        let outcome = record_at_lock_time(
            &path,
            "acct",
            Some(reset),
            10.0,
            observation_now,
            provider(reset, DAY),
            None,
            lock_time,
        );
        assert!(
            matches!(outcome, HistoryOutcome::Ready { sampled: false, .. })
                || matches!(outcome, HistoryOutcome::LearningDuration),
            "an untouched series is above the body's clock and must reject as stale, got {outcome:?}"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            original_bytes,
            "a series at or below the ceiling must not be rewritten"
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn clock_repair_loader_preserves_sibling_at_upper_bound() {
        let (directory, path) = temp_path("clock-gate-loader");
        let upper_bound = 31_000_000;
        let observation_now = upper_bound - 100;
        let trigger = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "session.v1".into(),
            active_reset_at: None,
            last_activity_at: upper_bound + 50,
            rollover: None,
            samples: Vec::new(),
        };
        let sibling = SeriesState {
            provider_id: "copilot".into(),
            account_scope: "acct".into(),
            window_key: "premium_interactions.v1".into(),
            active_reset_at: None,
            last_activity_at: upper_bound,
            rollover: None,
            samples: Vec::new(),
        };
        let sibling_only = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![sibling.clone()],
        };
        assert!(validate_store_at(&sibling_only, upper_bound));

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![trigger.clone(), sibling.clone()],
        };
        store.series.sort_by(series_order);
        assert!(validate_store(&store));
        assert!(
            !validate_store_at(&store, upper_bound),
            "the trigger must force the loader through repair"
        );
        let original_bytes = serde_json::to_vec_pretty(&store).unwrap();
        fs::write(&path, &original_bytes).unwrap();

        reset_save_call_count();
        let loaded =
            load_store_at_with_mode(StorageMode::Generic, &path, upper_bound, observation_now)
                .unwrap();
        assert!(!loaded.quarantined);

        let mut expected_trigger = trigger;
        expected_trigger.last_activity_at = observation_now;
        let mut expected = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![expected_trigger, sibling],
        };
        expected.series.sort_by(series_order);
        assert_eq!(
            loaded.store, expected,
            "repair must not lower a sibling timestamp at the inclusive ceiling"
        );
        assert!(validate_store_at(&loaded.store, upper_bound));
        assert_eq!(save_call_count(), 0, "loader repair must remain zero-save");
        assert_eq!(
            fs::read(&path).unwrap(),
            original_bytes,
            "loader repair must not rewrite fixture bytes"
        );
        assert!(!directory
            .join(format!(
                "quota-pace-history-v3.corrupt-{observation_now}.json"
            ))
            .exists());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn healthy_store_with_far_future_reset_at_is_untouched_no_repair_no_save() {
        let (directory, path) = temp_path("clock-healthy");
        let upper_bound = 24_000_000;
        let observation_now = upper_bound;
        let far_reset = upper_bound + 30 * DAY; // days beyond upper_bound, as normal
                                                // A cycle that started well before upper_bound, so the sample's own
                                                // sampled_at (unlike the far-future reset_at boundary) stays behind
                                                // the ceiling.
        let sample = QuotaSample {
            reset_at: far_reset,
            duration_seconds: 60 * DAY,
            duration_source: DurationSource::Provider,
            used_percent: 8.0,
            sampled_at: upper_bound - 20,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        let series = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "weekly.v1".into(),
            active_reset_at: Some(far_reset),
            last_activity_at: upper_bound - 10,
            rollover: Some(watching_rollover(
                far_reset,
                upper_bound - 200,
                upper_bound - 10,
            )),
            samples: vec![sample],
        };
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series.clone()],
        };
        assert!(validate_store_at(&store, upper_bound));
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        let loaded =
            load_store_at_with_mode(StorageMode::Generic, &path, upper_bound, observation_now)
                .unwrap();
        assert!(!loaded.quarantined);
        assert_eq!(loaded.store, store, "no repair on an already-healthy store");

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn structural_corruption_still_quarantines_under_the_new_loader_branch() {
        let (directory, path) = temp_path("clock-structural");
        let now = 25_000_000;
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION + 1, // structural: wrong schema
            series: Vec::new(),
        };
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        let loaded = load_store_at_with_mode(StorageMode::Generic, &path, now, now).unwrap();
        assert!(loaded.quarantined);
        assert_eq!(loaded.store, Store::default());
        assert!(directory
            .join(format!("quota-pace-history-v3.corrupt-{now}.json"))
            .exists());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn malformed_json_still_quarantines_under_the_new_loader_branch() {
        let (directory, path) = temp_path("clock-malformed");
        let now = 26_000_000;
        fs::write(&path, b"{not-json-at-all").unwrap();

        let loaded = load_store_at_with_mode(StorageMode::Generic, &path, now, now).unwrap();
        assert!(loaded.quarantined);
        assert_eq!(loaded.store, Store::default());
        assert!(directory
            .join(format!("quota-pace-history-v3.corrupt-{now}.json"))
            .exists());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn repair_is_a_fixed_point() {
        let upper_bound = 27_000_000;
        let observation_now = upper_bound - 1_000;
        let reset = upper_bound + DAY;
        let lead = upper_bound + 60;
        let series = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "weekly.v1".into(),
            active_reset_at: Some(reset),
            last_activity_at: lead,
            rollover: Some(watching_rollover(reset, lead - 100, lead)),
            samples: vec![
                quota_sample(reset, 2 * DAY, 0.10, 20.0, SampleOrigin::LiveV3),
                // Between `observation_now` and the ceiling: kept, and it
                // becomes the clamp's floor.
                QuotaSample {
                    sampled_at: upper_bound - 500,
                    used_percent: 30.0,
                    ..quota_sample(reset, 2 * DAY, 0.10, 20.0, SampleOrigin::LiveV3)
                },
                // Past the ceiling: dropped by the first pass.
                QuotaSample {
                    sampled_at: lead,
                    used_percent: 40.0,
                    ..quota_sample(reset, 2 * DAY, 0.10, 20.0, SampleOrigin::LiveV3)
                },
            ],
        };
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };

        let once = repair_store_at(store.clone(), upper_bound, observation_now);
        // Control: the first pass really did remove the future sample.
        assert_eq!(once.series[0].samples.len(), 2);
        assert_eq!(once.series[0].last_activity_at, upper_bound - 500);
        let twice = repair_store_at(once.clone(), upper_bound, observation_now);
        assert_eq!(once, twice);
    }

    /// Run a transaction whose body changes nothing, so any save it makes is
    /// the loader's repair reaching disk and nothing else.
    fn no_op_transaction(path: &Path, observation_now: i64, lock_time: i64) {
        with_locked_transaction_with_mode(
            StorageMode::Generic,
            path,
            observation_now,
            || lock_time,
            |_store, _mutated| Ok(()),
        )
        .unwrap();
    }

    #[test]
    fn a_load_time_clock_repair_reaches_disk_once() {
        let (directory, path) = temp_path("persist-clock-repair");
        let upper_bound = 33_000_000;
        let observation_now = upper_bound - 100;
        let trigger = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "session.v1".into(),
            active_reset_at: None,
            last_activity_at: upper_bound + 50,
            rollover: None,
            samples: Vec::new(),
        };
        let sibling = SeriesState {
            provider_id: "copilot".into(),
            account_scope: "acct".into(),
            window_key: "premium_interactions.v1".into(),
            active_reset_at: None,
            last_activity_at: upper_bound - 10,
            rollover: None,
            samples: Vec::new(),
        };
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![trigger, sibling],
        };
        store.series.sort_by(series_order);
        // Control: the file on disk leads the ceiling, so the loader repairs it.
        assert!(validate_store(&store));
        assert!(!validate_store_at(&store, upper_bound));
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        reset_save_call_count();
        no_op_transaction(&path, observation_now, upper_bound);
        assert_eq!(save_call_count(), 1, "the repair must be written once");
        let on_disk = read_store(&path);
        assert!(
            validate_store_at(&on_disk, upper_bound),
            "the written file must no longer need the repair"
        );
        let mut windows = on_disk
            .series
            .iter()
            .map(|series| series.window_key.as_str())
            .collect::<Vec<_>>();
        windows.sort_unstable();
        assert_eq!(
            windows,
            ["premium_interactions.v1", "session.v1"],
            "the clamped trigger and the sibling are both written"
        );

        no_op_transaction(&path, observation_now, upper_bound);
        assert_eq!(save_call_count(), 1, "a repaired file is not rewritten");

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_load_time_sample_drop_reaches_disk_once() {
        let (directory, path) = temp_path("persist-sample-drop");
        let now = 34_000_000;
        let reset = now + 3 * HOUR;
        let duration_seconds = 5 * HOUR;
        // Phase 0.2 puts both readings an hour before `now`, so the only
        // repair the loader has to make is the collision, not the clock.
        let first = quota_sample(reset, duration_seconds, 0.20, 30.0, SampleOrigin::LiveV3);
        // Same phase bucket as `first`, so the two share a `sample_key`.
        let second = QuotaSample {
            sampled_at: first.sampled_at + 10,
            used_percent: 31.0,
            ..first.clone()
        };
        let series = SeriesState {
            provider_id: "claude".into(),
            account_scope: "acct".into(),
            window_key: "session.v1".into(),
            active_reset_at: Some(reset),
            last_activity_at: second.sampled_at,
            rollover: None,
            samples: vec![first.clone(), second.clone()],
        };
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };
        // Control: the two samples collide, so the loader has to drop one.
        assert_eq!(sample_key(&first), sample_key(&second));
        assert!(!validate_store(&store));
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        reset_save_call_count();
        no_op_transaction(&path, now, now);
        assert_eq!(save_call_count(), 1, "the drop must be written once");
        let on_disk = read_store(&path);
        assert!(validate_store_at(&on_disk, now));
        assert_eq!(
            on_disk.series[0].samples,
            vec![second],
            "the newer reading is kept"
        );

        no_op_transaction(&path, now, now);
        assert_eq!(save_call_count(), 1, "a repaired file is not rewritten");

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_future_sample_drop_reaches_disk_once_and_keeps_the_series() {
        let (directory, path) = temp_path("persist-future-sample");
        let upper_bound = 37_000_000;
        let observation_now = upper_bound - 1_000;
        let reset = upper_bound + DAY;
        let past_sample = quota_sample(reset, 2 * DAY, 0.20, 20.0, SampleOrigin::LiveV3);
        // A clock that stepped back leaves this reading stamped past the
        // ceiling; it is the only thing the repair may remove.
        let future_sample = QuotaSample {
            reset_at: reset,
            duration_seconds: 2 * DAY,
            duration_source: DurationSource::Provider,
            used_percent: 40.0,
            // Two hours past, so its phase bucket differs from the reading at
            // the ceiling and the loader's duplicate pass cannot touch either.
            sampled_at: upper_bound + 2 * HOUR,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        // Both at or below the ceiling, one of them above `observation_now`:
        // the boundary is `<= upper_bound`, and neither may be lost.
        let at_ceiling = QuotaSample {
            sampled_at: upper_bound,
            used_percent: 35.0,
            ..past_sample.clone()
        };
        let before_ceiling = QuotaSample {
            sampled_at: upper_bound - 500,
            used_percent: 34.0,
            ..past_sample.clone()
        };
        assert!(before_ceiling.sampled_at > observation_now);
        let keys = [&past_sample, &before_ceiling, &at_ceiling, &future_sample]
            .map(sample_key)
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(keys.len(), 4, "every reading sits in its own bucket");
        let kept = vec![past_sample.clone(), before_ceiling, at_ceiling];
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: "grok".into(),
                account_scope: "acct".into(),
                window_key: "weekly.v1".into(),
                active_reset_at: Some(reset),
                last_activity_at: future_sample.sampled_at,
                rollover: None,
                samples: kept.iter().cloned().chain([future_sample]).collect(),
            }],
        };
        // Control: the file needs the clock repair.
        assert!(validate_store(&store));
        assert!(!validate_store_at(&store, upper_bound));
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        reset_save_call_count();
        no_op_transaction(&path, observation_now, upper_bound);
        assert_eq!(save_call_count(), 1, "the repair must be written once");
        let on_disk = read_store(&path);
        assert!(validate_store_at(&on_disk, upper_bound));
        assert_eq!(on_disk.series.len(), 1, "the series survives on disk");
        assert_eq!(
            on_disk.series[0].samples, kept,
            "every reading at or below the ceiling survives on disk"
        );

        no_op_transaction(&path, observation_now, upper_bound);
        assert_eq!(save_call_count(), 1, "a repaired file is not rewritten");

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_failed_repair_write_back_does_not_fail_the_transaction() {
        let (directory, path) = temp_path("persist-save-failure");
        let upper_bound = 36_000_000;
        let observation_now = upper_bound - 100;
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: "claude".into(),
                account_scope: "acct".into(),
                window_key: "session.v1".into(),
                active_reset_at: None,
                last_activity_at: upper_bound + 50,
                rollover: None,
                samples: Vec::new(),
            }],
        };
        assert!(!validate_store_at(&store, upper_bound));
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
        let failing_save = |_: &Path, _: &mut Store| Err(io::Error::other("disk full"));

        let repair_only = with_locked_transaction_with_save_and_mode(
            StorageMode::Generic,
            &path,
            observation_now,
            || upper_bound,
            failing_save,
            |_store, _mutated| Ok(7),
        );
        assert_eq!(repair_only, Ok(7), "the body's result survives");

        // Control: a body that changed the store still reports the failure.
        let body_changed = with_locked_transaction_with_save_and_mode(
            StorageMode::Generic,
            &path,
            observation_now,
            || upper_bound,
            failing_save,
            |store, mutated| {
                store.series.clear();
                *mutated = true;
                Ok(7)
            },
        );
        assert_eq!(body_changed, Err(HistoryError::AtomicSave));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_v3_stamp_alone_is_not_written_by_a_no_op_transaction() {
        let (directory, path) = temp_path("persist-v3-lazy");
        let now = 35_000_000;
        let reset = now + 3 * HOUR;
        let sample = quota_sample(reset, 5 * HOUR, 0.40, 30.0, SampleOrigin::LiveV3);
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: "claude".into(),
                account_scope: "acct".into(),
                window_key: "session.v1".into(),
                active_reset_at: Some(reset),
                last_activity_at: sample.sampled_at,
                rollover: None,
                samples: vec![sample],
            }],
        };
        assert!(validate_store_at(&store, now));
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
        // Control: the fixture really is a v3 file, not a v4 one.
        assert_eq!(downgrade_file_to_v3(&path), 1);
        let v3_bytes = fs::read(&path).unwrap();

        reset_save_call_count();
        no_op_transaction(&path, now, now);
        assert_eq!(
            save_call_count(),
            0,
            "the version stamp alone must not write"
        );
        assert_eq!(fs::read(&path).unwrap(), v3_bytes);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_caller_does_not_fit_active_samples_from_its_future() {
        let (directory, path) = temp_path("stale-caller-future-fit");
        let duration = DAY;
        let cycle_start = 17_100_000;
        let reset_at = cycle_start + duration;
        let key = test_key("fixture", "stale-scope", "window.v1");
        let mut newest_result = None;
        for phase in [0.10, 0.20, 0.30, 0.40, 0.50, 0.60] {
            let now = cycle_start + (phase * duration as f64) as i64;
            let results = record_observations_at_path_and_evaluate(
                std::slice::from_ref(&key),
                &[observation(key.clone(), reset_at, phase * 80.0, duration)],
                now,
                &path,
            )
            .unwrap();
            newest_result = Some(results[0].as_ref().unwrap().clone());
        }
        let (_, newest_pace, complete_cycles) = newest_result.unwrap();
        assert_eq!(complete_cycles, 0);
        assert!(newest_pace.is_some());

        let stale_now = cycle_start + (0.05 * duration as f64) as i64;
        let results = record_observations_at_path_and_evaluate(
            std::slice::from_ref(&key),
            &[observation(key.clone(), reset_at, 4.0, duration)],
            stale_now,
            &path,
        )
        .unwrap();
        let (outcome, stale_pace, complete_cycles) = results[0].as_ref().unwrap();
        assert!(matches!(
            outcome,
            HistoryOutcome::Ready { sampled: false, .. }
        ));
        assert_eq!(*complete_cycles, 0);
        assert!(stale_pace.is_none());

        let store = read_store(&path);
        assert_eq!(store.series[0].samples.len(), 6);
        assert!(store.series[0]
            .samples
            .iter()
            .all(|sample| sample.sampled_at > stale_now));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_previous_cycle_caller_preserves_newer_completed_history() {
        let (directory, path) = temp_path("stale-previous-cycle-retention");
        let duration = DAY;
        let completed_reset = 17_200_000 + duration;
        let active_reset = completed_reset + duration;
        let key = test_key("fixture", "stale-rollover-scope", "window.v1");
        let active_phases = [0.10, 0.20, 0.30, 0.40, 0.50, 0.60];
        let mut series = current_series(&key, active_reset, duration, &active_phases, 80.0);
        let completed = complete_cycle(completed_reset, duration, 80.0);
        let completed_sample_count = completed.len();
        series.samples.extend(completed);
        series.samples.sort_by(sample_order);
        let newer_last_activity = series.last_activity_at;
        fs::write(
            &path,
            serde_json::to_vec_pretty(&Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![series],
            })
            .unwrap(),
        )
        .unwrap();

        let stale_now = completed_reset - duration / 20;
        let results = record_observations_at_path_and_evaluate(
            std::slice::from_ref(&key),
            &[observation(key.clone(), completed_reset, 76.0, duration)],
            stale_now,
            &path,
        )
        .unwrap();
        let (outcome, pace, _) = results[0].as_ref().unwrap();
        assert!(matches!(
            outcome,
            HistoryOutcome::Ready { sampled: false, .. }
        ));
        assert!(pace.is_none());

        let store = read_store(&path);
        assert_eq!(store.series[0].last_activity_at, newer_last_activity);
        assert_eq!(
            store.series[0]
                .samples
                .iter()
                .filter(|sample| {
                    normalize_reset(sample.reset_at, sample.duration_seconds)
                        == normalize_reset(completed_reset, duration)
                })
                .count(),
            completed_sample_count
        );
        assert_eq!(
            store.series[0]
                .samples
                .iter()
                .filter(|sample| is_active_group_sample(active_reset, sample))
                .count(),
            active_phases.len()
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_older_reset_after_newer_commit_preserves_state_and_rejects_observed_duration() {
        let (directory, path) = temp_path("stale-older-reset");
        let now = 18_000_000;
        let old_reset = now + DAY;
        let new_reset = old_reset + 7 * DAY;

        assert_eq!(
            record_at_lock_time(
                &path,
                "acct",
                Some(new_reset),
                10.0,
                now,
                provider(new_reset, 8 * DAY),
                None,
                now,
            ),
            HistoryOutcome::Ready {
                duration_seconds: 8 * DAY,
                source: DurationSource::Provider,
                sampled: true,
            }
        );
        assert_eq!(
            record_at_lock_time(
                &path,
                "acct",
                Some(old_reset),
                20.0,
                now,
                provider(old_reset, DAY),
                None,
                now + 10,
            ),
            HistoryOutcome::Ready {
                duration_seconds: DAY,
                source: DurationSource::Provider,
                sampled: false,
            }
        );
        assert_eq!(
            record_at_lock_time(
                &path,
                "acct",
                Some(old_reset),
                20.0,
                now,
                None,
                None,
                now + 10,
            ),
            HistoryOutcome::LearningDuration
        );

        assert!(!directory
            .join(format!("quota-pace-history-v3.corrupt-{now}.json"))
            .exists());
        let store = read_store(&path);
        assert_eq!(store.series.len(), 1);
        assert_eq!(store.series[0].active_reset_at, Some(new_reset));
        assert_eq!(store.series[0].last_activity_at, now);
        assert_eq!(store.series[0].samples.len(), 1);
        assert_eq!(store.series[0].samples[0].reset_at, new_reset);
        assert_eq!(store.series[0].samples[0].duration_seconds, 8 * DAY);
        assert_eq!(store.series[0].samples[0].sampled_at, now);
        assert!(matches!(
            store.series[0].rollover,
            Some(ObservedState::Watching {
                reset_at,
                consecutive_count: 1,
                ..
            }) if reset_at == new_reset
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn later_known_backward_reset_invalidates_duration_without_sampling() {
        let now = 20_000_000;
        let old_reset = now + 2 * DAY;
        let new_reset = old_reset + 7 * DAY;
        let later = now + HOUR;
        let cases = [
            (
                "provider",
                Some(DurationEvidence::provider(new_reset, 9 * DAY)),
                None,
                Some(DurationEvidence::provider(old_reset, 2 * DAY)),
                None,
                DurationSource::Provider,
            ),
            (
                "contract",
                None,
                Some(DurationEvidence::contract(9 * DAY)),
                None,
                Some(DurationEvidence::contract(2 * DAY)),
                DurationSource::Contract,
            ),
        ];

        for (label, new_provider, new_contract, old_provider, old_contract, old_source) in cases {
            let (directory, path) = temp_path(label);
            assert!(matches!(
                record_at_lock_time(
                    &path,
                    "acct",
                    Some(new_reset),
                    10.0,
                    now,
                    new_provider,
                    new_contract,
                    now,
                ),
                HistoryOutcome::Ready { sampled: true, .. }
            ));
            assert_eq!(
                record_at_lock_time(
                    &path,
                    "acct",
                    Some(old_reset),
                    20.0,
                    later,
                    old_provider,
                    old_contract,
                    later + 10,
                ),
                HistoryOutcome::LearningDuration
            );

            let after_backward = read_store(&path);
            assert_eq!(after_backward.series[0].active_reset_at, None);
            assert_eq!(after_backward.series[0].last_activity_at, later);
            assert!(after_backward.series[0].samples.is_empty());
            assert!(matches!(
                after_backward.series[0].rollover,
                Some(ObservedState::Watching {
                    reset_at,
                    consecutive_count: 1,
                    ..
                }) if reset_at == old_reset
            ));

            let repeat = later + HOUR;
            assert_eq!(
                record_at_lock_time(
                    &path,
                    "acct",
                    Some(old_reset),
                    30.0,
                    repeat,
                    old_provider,
                    old_contract,
                    repeat + 10,
                ),
                HistoryOutcome::Ready {
                    duration_seconds: 2 * DAY,
                    source: old_source,
                    sampled: true,
                }
            );
            let after_known_repeat = read_store(&path);
            assert_eq!(
                after_known_repeat.series[0].active_reset_at,
                Some(old_reset)
            );
            assert_eq!(after_known_repeat.series[0].last_activity_at, repeat);
            assert_eq!(after_known_repeat.series[0].samples.len(), 1);
            assert_eq!(
                after_known_repeat.series[0].samples[0].reset_at,
                normalize_sample_reset(old_reset, 2 * DAY, repeat)
            );
            assert!(matches!(
                after_known_repeat.series[0].rollover,
                Some(ObservedState::Watching {
                    reset_at,
                    consecutive_count: 2,
                    ..
                }) if reset_at == old_reset
            ));

            assert_eq!(
                record_at_lock_time(
                    &path,
                    "acct",
                    Some(old_reset),
                    40.0,
                    repeat + HOUR,
                    None,
                    None,
                    repeat + HOUR + 10,
                ),
                HistoryOutcome::LearningDuration
            );
            let after_repeat = read_store(&path);
            assert_eq!(after_repeat.series[0].active_reset_at, Some(old_reset));
            assert_eq!(after_repeat.series[0].last_activity_at, repeat + HOUR);
            assert_eq!(after_repeat.series[0].samples.len(), 1);
            assert_eq!(
                after_repeat.series[0].samples[0].reset_at,
                normalize_sample_reset(old_reset, 2 * DAY, repeat)
            );
            assert!(matches!(
                after_repeat.series[0].rollover,
                Some(ObservedState::Watching {
                    reset_at,
                    consecutive_count: 2,
                    ..
                }) if reset_at == old_reset
            ));
            assert!(!directory
                .join(format!("quota-pace-history-v3.corrupt-{later}.json"))
                .exists());
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn known_reset_jitter_stays_in_normalized_cycle_and_keeps_partial_history() {
        let (directory, path) = temp_path("known-reset-jitter");
        let now = 1_000_000;
        let duration = DAY;
        let reset = now + duration;
        let jittered_reset = reset - 1;

        assert_eq!(
            record(
                &path,
                "acct",
                Some(reset),
                10.0,
                now,
                provider(reset, duration),
                None,
            ),
            HistoryOutcome::Ready {
                duration_seconds: duration,
                source: DurationSource::Provider,
                sampled: true,
            }
        );
        let before = read_store(&path);
        let before_series = &before.series[0];
        assert_eq!(before_series.samples.len(), 1);
        assert_eq!(
            normalize_reset(before_series.active_reset_at.unwrap(), duration),
            before_series.samples[0].reset_at
        );

        assert_eq!(
            record(
                &path,
                "acct",
                Some(jittered_reset),
                10.5,
                now + 60,
                provider(jittered_reset, duration),
                None,
            ),
            HistoryOutcome::Ready {
                duration_seconds: duration,
                source: DurationSource::Provider,
                sampled: false,
            }
        );
        let after = read_store(&path);
        let after_series = &after.series[0];
        assert_eq!(after_series.samples.len(), 1);
        assert_eq!(after_series.samples[0].used_percent, 10.0);
        assert_eq!(
            normalize_reset(after_series.active_reset_at.unwrap(), duration),
            after_series.samples[0].reset_at
        );
        assert_eq!(
            after_series.samples[0].reset_at,
            normalize_reset(reset, duration)
        );
        fs::remove_dir_all(directory).unwrap();
    }

    fn record_partial_provider_window(
        path: &Path,
        account: &str,
        reset_at: i64,
        duration_seconds: i64,
        start: i64,
        phases: &[f64],
    ) {
        for phase in phases {
            let sampled_at = start + (*phase * duration_seconds as f64) as i64;
            let used = (*phase * 100.0).max(1.0);
            assert!(matches!(
                record(
                    path,
                    account,
                    Some(reset_at),
                    used,
                    sampled_at,
                    provider(reset_at, duration_seconds),
                    None,
                ),
                HistoryOutcome::Ready { sampled: true, .. }
            ));
        }
    }

    fn closed_observed_groups(series: &SeriesState, _now: i64) -> Vec<(i64, Vec<&QuotaSample>)> {
        let active = series.active_reset_at;
        let mut groups: BTreeMap<i64, Vec<&QuotaSample>> = BTreeMap::new();
        for sample in &series.samples {
            if sample.duration_source != DurationSource::Observed {
                continue;
            }
            if active.is_some_and(|reset| is_active_group_sample(reset, sample)) {
                continue;
            }
            groups
                .entry(normalize_reset(sample.reset_at, sample.duration_seconds))
                .or_default()
                .push(sample);
        }
        groups.into_iter().collect()
    }

    #[test]
    fn early_session_reset_restamps_elapsed_window_and_keeps_it_if_complete() {
        let (directory, path) = temp_path("early-session-reset");
        let duration = 5 * HOUR;
        let start = 10_080_000;
        let reset = start + duration;
        let phases = [0.01, 0.08, 0.16, 0.24, 0.32, 0.40];
        record_partial_provider_window(&path, "acct", reset, duration, start, &phases);
        let close_now = start + (0.40 * duration as f64) as i64;
        let new_reset = close_now + duration;
        let results = record_observations_at_path_and_evaluate(
            std::slice::from_ref(&key("acct")),
            &[observation(key("acct"), new_reset, 0.0, duration)],
            close_now,
            &path,
        )
        .unwrap();
        let (_, _, complete_cycles) = results[0].as_ref().unwrap();
        let store = read_store(&path);
        let series = &store.series[0];
        let closed = closed_observed_groups(series, close_now);
        assert_eq!(closed.len(), 1, "old points become one observed cycle");
        let (closed_reset, closed_samples) = &closed[0];
        let closed_duration = closed_samples[0].duration_seconds;
        assert!(
            *closed_reset <= close_now + duration_quantum(closed_duration),
            "closed reset may quantize one duration-quantum past now"
        );
        assert!(
            (closed_duration - (close_now - start)).abs() <= 60,
            "observed duration tracks elapsed time, got {closed_duration}"
        );
        assert!(closed_samples
            .iter()
            .all(|sample| sample.duration_source == DurationSource::Observed));
        let cloned = closed_samples
            .iter()
            .map(|sample| (*sample).clone())
            .collect::<Vec<_>>();
        assert!(
            retention_cycle_descriptor(*closed_reset, &cloned, close_now).is_some()
                || series.samples.iter().any(|sample| {
                    sample.duration_source == DurationSource::Observed
                        && sample.reset_at <= close_now
                })
        );
        assert!(
            *complete_cycles >= 1
                || retention_cycle_descriptor(*closed_reset, &cloned, close_now).is_some()
        );
        assert!(
            series
                .samples
                .iter()
                .any(|sample| sample.used_percent == 0.0
                    && normalize_reset(sample.reset_at, sample.duration_seconds) != *closed_reset),
            "schema-4 zero is the new cycle start, not the old close"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn weekly_goodwill_reset_keeps_a_three_day_closed_cycle() {
        let (directory, path) = temp_path("weekly-goodwill-reset");
        let duration = 7 * DAY;
        let start = 10_080_000;
        let reset = start + duration;
        let phases = [0.01, 0.08, 0.16, 0.24, 0.32, 0.42];
        record_partial_provider_window(&path, "acct", reset, duration, start, &phases);
        let close_now = start + (0.42 * duration as f64) as i64;
        let new_reset = close_now + duration;
        let results = record_observations_at_path_and_evaluate(
            std::slice::from_ref(&key("acct")),
            &[observation(key("acct"), new_reset, 0.0, duration)],
            close_now,
            &path,
        )
        .unwrap();
        let (_, _, complete_cycles) = results[0].as_ref().unwrap();
        let store = read_store(&path);
        let closed = closed_observed_groups(&store.series[0], close_now);
        assert_eq!(closed.len(), 1);
        let closed_duration = closed[0].1[0].duration_seconds;
        assert!(
            (closed_duration - 3 * DAY).abs() < DAY,
            "day-3 goodwill should close near 3d, got {closed_duration}"
        );
        assert!(
            *complete_cycles >= 1,
            "the ~3d window must be retained as a complete cycle"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn missed_zero_still_closes_at_the_new_cycle_start_without_folding_idle_time() {
        let (directory, path) = temp_path("missed-zero-no-idle");
        let duration = 5 * HOUR;
        let start = 10_080_000;
        let reset = start + duration;
        let phases = [0.01, 0.08, 0.16, 0.24, 0.32, 0.40];
        record_partial_provider_window(&path, "acct", reset, duration, start, &phases);
        let last_old = start + (0.40 * duration as f64) as i64;
        let idle = duration / 10;
        let now = last_old + idle;
        let new_reset = last_old + duration;
        record(
            &path,
            "acct",
            Some(new_reset),
            10.0,
            now,
            provider(new_reset, duration),
            None,
        );
        let store = read_store(&path);
        let closed = closed_observed_groups(&store.series[0], now);
        assert_eq!(closed.len(), 1);
        let closed_duration = closed[0].1[0].duration_seconds;
        let elapsed = last_old - start;
        assert!(
            (closed_duration - elapsed).abs() <= 60,
            "idle time in the new window must not lengthen the old one: elapsed={elapsed} got={closed_duration}"
        );
        assert!(
            closed_duration + idle / 2 < now - start,
            "close_at must use the new cycle start, not now"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn upgrade_repair_restamps_before_first_retain_when_another_series_is_emitted() {
        let (directory, path) = temp_path("upgrade-repair-other-series");
        let duration = 5 * HOUR;
        let start = 10_080_000;
        let old_reset = start + duration;
        let last_old = start + (0.40 * duration as f64) as i64;
        let now = last_old;
        let new_reset = now + duration;
        let samples = [0.01, 0.08, 0.16, 0.24, 0.32, 0.40]
            .into_iter()
            .enumerate()
            .map(|(index, phase)| {
                quota_sample(
                    old_reset,
                    duration,
                    phase,
                    10.0 + index as f64,
                    SampleOrigin::LiveV3,
                )
            })
            .collect::<Vec<_>>();
        let mut series = SeriesState::new(&key("acct"), now);
        series.active_reset_at = Some(new_reset);
        series.last_activity_at = now;
        series.rollover = Some(watching_rollover(new_reset, now, now));
        series.samples = samples;
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        let other = key("other");
        let other_reset = now + duration;
        record_observations_at_path_and_evaluate(
            std::slice::from_ref(&other),
            &[observation(other.clone(), other_reset, 10.0, duration)],
            now,
            &path,
        )
        .unwrap();
        let after = read_store(&path);
        let repaired = after
            .series
            .iter()
            .find(|series| series.key() == key("acct"))
            .expect("upgraded series survives first retain");
        let closed = closed_observed_groups(repaired, now);
        assert_eq!(closed.len(), 1);
        assert!(
            !closed[0].1.is_empty(),
            "remaining points are restamped, not deleted"
        );
        let first_snapshot = repaired.samples.clone();

        record_observations_at_path_and_evaluate(
            std::slice::from_ref(&other),
            &[observation(other.clone(), other_reset, 11.0, duration)],
            now,
            &path,
        )
        .unwrap();
        let second = read_store(&path);
        let repaired_again = second
            .series
            .iter()
            .find(|series| series.key() == key("acct"))
            .unwrap();
        assert_eq!(
            repaired_again.samples, first_snapshot,
            "second load is a fixed point"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn upgrade_repair_does_not_invent_a_cycle_when_old_points_are_gone() {
        let (directory, path) = temp_path("upgrade-repair-pruned");
        let duration = 5 * HOUR;
        let start = 10_080_000;
        let now = start + HOUR;
        let new_reset = start + duration;
        let samples = [0.10, 0.20]
            .into_iter()
            .map(|phase| {
                quota_sample(
                    new_reset,
                    duration,
                    phase,
                    phase * 100.0,
                    SampleOrigin::LiveV3,
                )
            })
            .collect::<Vec<_>>();
        let mut series = SeriesState::new(&key("acct"), now);
        series.active_reset_at = Some(new_reset);
        series.last_activity_at = now;
        series.rollover = Some(watching_rollover(new_reset, now, now));
        series.samples = samples.clone();
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
        let other = key("other");
        record_observations_at_path_and_evaluate(
            std::slice::from_ref(&other),
            &[observation(other.clone(), now + duration, 10.0, duration)],
            now,
            &path,
        )
        .unwrap();
        let after = read_store(&path);
        let kept = after
            .series
            .iter()
            .find(|series| series.key() == key("acct"))
            .unwrap();
        assert_eq!(kept.samples.len(), samples.len());
        assert!(kept.samples.iter().all(|sample| {
            sample.duration_source == DurationSource::Provider
                && sample.duration_seconds == duration
        }));
        assert!(closed_observed_groups(kept, now).is_empty());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn floating_unused_zero_does_not_fabricate_a_complete_cycle() {
        let (directory, path) = temp_path("floating-zero-no-cycle");
        let duration = 5 * HOUR;
        let now = 10_080_000;
        let reset = now + duration;
        let results = record_observations_at_path_and_evaluate(
            std::slice::from_ref(&key("acct")),
            &[observation(key("acct"), reset, 0.0, duration)],
            now,
            &path,
        )
        .unwrap();
        let (_, _, complete_cycles) = results[0].as_ref().unwrap();
        assert_eq!(*complete_cycles, 0);
        let store = read_store(&path);
        assert_eq!(store.series[0].samples.len(), 1);
        assert_eq!(store.series[0].samples[0].used_percent, 0.0);
        assert!(closed_observed_groups(&store.series[0], now).is_empty());
        fs::remove_dir_all(directory).unwrap();
    }

    /// Seeds one series whose only group is `values`, one reading every `step`
    /// seconds from `step` after the window's start, and returns its samples.
    fn seed_window(
        path: &Path,
        reset: i64,
        duration: i64,
        step: i64,
        values: &[f64],
    ) -> Vec<QuotaSample> {
        let start = reset - duration;
        let samples = values
            .iter()
            .enumerate()
            .map(|(index, used)| {
                let elapsed = step * (index as i64 + 1);
                quota_sample(
                    reset,
                    duration,
                    elapsed as f64 / duration as f64,
                    *used,
                    SampleOrigin::LiveV3,
                )
            })
            .collect::<Vec<_>>();
        let last = start + step * values.len() as i64;
        let mut series = SeriesState::new(&key("acct"), last);
        series.active_reset_at = Some(reset);
        series.last_activity_at = last;
        series.samples = samples.clone();
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };
        assert!(validate_store_at(&store, last));
        fs::write(path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
        samples
    }

    fn samples_before(path: &Path, limit: i64) -> Vec<QuotaSample> {
        read_store(path).series[0]
            .samples
            .iter()
            .filter(|sample| sample.sampled_at < limit)
            .cloned()
            .collect()
    }

    /// The app was closed when the window ended: the last reading stops at 84%
    /// and the next one comes two days later, from a window that began long
    /// after. That is a gap in the readings, not an irregular reset. Restamping
    /// the old window up to its successor's start recorded a five-hour window
    /// as two days long and thinned its readings to the longer window's buckets.
    #[test]
    fn a_window_that_ended_while_the_app_was_closed_keeps_its_length_and_readings() {
        let (directory, path) = temp_path("ended-while-closed");
        let duration = 5 * HOUR;
        let reset = 10_080_000 + duration;
        let values = (0..36)
            .map(|i| 2.0 + f64::from(i) / 2.0)
            .collect::<Vec<_>>();
        let before = seed_window(&path, reset, duration, 420, &values);
        for elapsed in [0, 10 * 60] {
            let now = reset + 2 * DAY + elapsed;
            let new_reset = reset + 2 * DAY + 4 * HOUR;
            record(
                &path,
                "acct",
                Some(new_reset),
                9.0,
                now,
                provider(new_reset, duration),
                None,
            );
            assert_eq!(samples_before(&path, reset), before);
        }
        fs::remove_dir_all(directory).unwrap();
    }

    /// The same gap on a weekly window that was never used. Restamping kept one
    /// 0% reading, and a one-reading group is not worth a record, so retention
    /// deleted the whole week.
    #[test]
    fn an_unused_week_that_ended_while_the_app_was_closed_is_kept() {
        let (directory, path) = temp_path("unused-week-while-closed");
        let duration = 7 * DAY;
        let reset = 10_080_000 + duration;
        let before = seed_window(&path, reset, duration, 2 * HOUR, &[0.0; 72]);
        let new_reset = reset + duration;
        record(
            &path,
            "acct",
            Some(new_reset),
            0.0,
            reset + DAY,
            provider(new_reset, duration),
            None,
        );
        assert_eq!(samples_before(&path, reset), before);
        fs::remove_dir_all(directory).unwrap();
    }

    /// With no evidence of the successor's length the close falls back to `now`,
    /// which may be days past the end the old window advertised.
    #[test]
    fn an_undatable_handover_does_not_stretch_a_window_past_its_reset() {
        let (directory, path) = temp_path("undatable-after-reset");
        let duration = 5 * HOUR;
        let reset = 10_080_000 + duration;
        let before = seed_window(&path, reset, duration, 900, &[10.0; 12]);
        let now = reset + DAY;
        record(&path, "acct", Some(now + duration), 5.0, now, None, None);
        assert_eq!(samples_before(&path, reset), before);
        fs::remove_dir_all(directory).unwrap();
    }

    /// Direct calls for what the recorded sequences above do not reach: a window
    /// that ran to its end is left alone whatever the clock, a small jitter of
    /// the reset, or missing evidence of the successor's length suggest.
    #[test]
    fn a_finished_window_is_left_alone_whatever_the_clock_or_jitter_says() {
        let duration = 5 * HOUR;
        let reset = 10_080_000 + duration;
        let next = reset + duration;
        for (label, readings, successor_reset, successor_duration, now) in [
            ("stale-clock", 12, next, Some(duration), reset - HOUR),
            ("jitter", 12, next - 120, Some(duration), reset + HOUR),
            ("undatable-stale-clock", 19, next, None, reset - 1_000),
        ] {
            let (directory, path) = temp_path(label);
            let before = seed_window(&path, reset, duration, 900, &vec![10.0; readings]);
            let mut series = read_store(&path).series.remove(0);
            assert!(
                !close_superseded_cycle(
                    &mut series,
                    reset,
                    successor_reset,
                    successor_duration,
                    now,
                ),
                "{label}"
            );
            assert_eq!(series.samples, before, "{label}");
            fs::remove_dir_all(directory).unwrap();
        }
    }

    /// Records have eight places. An unused window is worth one only while no used
    /// window needs it: with the app closed every night, a week of unused windows
    /// would otherwise push out the days that were worked.
    #[test]
    fn unused_windows_do_not_push_used_ones_out_of_the_records() {
        let duration = 5 * HOUR;
        let now = 60 * DAY;
        let mut series = SeriesState::new(&key("acct"), now);
        let resets =
            |days: std::ops::Range<i64>| days.map(|day| now - day * DAY).collect::<Vec<_>>();
        let (unused, used) = (resets(1..11), resets(11..14));
        for (resets, percent) in [(&unused, 0.0), (&used, 30.0)] {
            for reset in resets {
                series.samples.extend((1..13).map(|step| {
                    let phase = f64::from(step) * 0.05;
                    quota_sample(*reset, duration, phase, percent, SampleOrigin::LiveV3)
                }));
            }
        }
        retain_series(&mut series, now);
        let kept = grouped_samples(&series.samples);
        assert_eq!(kept.len(), RETENTION_RECORD_GROUPS);
        let places_left = RETENTION_RECORD_GROUPS - used.len();
        for reset in used.iter().chain(&unused[..places_left]) {
            assert_eq!(kept[&normalize_reset(*reset, duration)].len(), 12);
        }
    }

    #[test]
    fn on_time_complete_group_is_not_restamped() {
        let (directory, path) = temp_path("on-time-complete-no-restamp");
        let duration = 5 * HOUR;
        let old_reset = 10_080_000;
        let samples = complete_cycle(old_reset, duration, 80.0);
        let last_activity = samples
            .iter()
            .map(|sample| sample.sampled_at)
            .max()
            .unwrap();
        let now = old_reset;
        let mut series = SeriesState::new(&key("acct"), last_activity);
        series.active_reset_at = Some(old_reset);
        series.last_activity_at = last_activity;
        series.rollover = Some(watching_rollover(old_reset, last_activity, last_activity));
        series.samples = samples.clone();
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
        let new_reset = old_reset + duration;
        record(
            &path,
            "acct",
            Some(new_reset),
            0.0,
            now,
            provider(new_reset, duration),
            None,
        );
        let after = read_store(&path);
        let historical = after.series[0]
            .samples
            .iter()
            .filter(|sample| {
                normalize_reset(sample.reset_at, sample.duration_seconds)
                    == normalize_reset(old_reset, duration)
            })
            .collect::<Vec<_>>();
        assert_eq!(historical.len(), samples.len());
        assert!(historical.iter().all(|sample| {
            sample.duration_source == DurationSource::Provider
                && sample.duration_seconds == duration
        }));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn eight_minute_pulse_is_still_not_complete_after_early_reset() {
        let (directory, path) = temp_path("eight-minute-pulse");
        let duration = 8 * 60;
        let start = 10_080_000;
        let reset = start + duration;
        record_partial_provider_window(&path, "acct", reset, duration, start, &[0.20, 0.40, 0.60]);
        let close_now = start + (0.60 * duration as f64) as i64;
        let new_reset = close_now + duration;
        let results = record_observations_at_path_and_evaluate(
            std::slice::from_ref(&key("acct")),
            &[observation(key("acct"), new_reset, 0.0, duration)],
            close_now,
            &path,
        )
        .unwrap();
        let (_, _, complete_cycles) = results[0].as_ref().unwrap();
        assert_eq!(*complete_cycles, 0);
        let store = read_store(&path);
        let closed = closed_observed_groups(&store.series[0], close_now);
        if let Some((reset_at, samples)) = closed.first() {
            let cloned = samples
                .iter()
                .map(|sample| (*sample).clone())
                .collect::<Vec<_>>();
            assert!(retention_cycle_descriptor(*reset_at, &cloned, close_now).is_none());
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn later_backward_observation_restarts_learning_after_newer_commit() {
        let (directory, path) = temp_path("later-backward");
        let now = 19_000_000;
        let old_reset = now + 2 * DAY;
        let new_reset = old_reset + 7 * DAY;
        let later = now + HOUR;

        assert!(matches!(
            record_at_lock_time(
                &path,
                "acct",
                Some(new_reset),
                10.0,
                now,
                provider(new_reset, 9 * DAY),
                None,
                now,
            ),
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        assert_eq!(
            record_at_lock_time(
                &path,
                "acct",
                Some(old_reset),
                20.0,
                later,
                None,
                None,
                later + 10,
            ),
            HistoryOutcome::LearningDuration
        );

        let store = read_store(&path);
        assert_eq!(store.series[0].active_reset_at, None);
        assert_eq!(store.series[0].last_activity_at, later);
        assert!(store.series[0].samples.is_empty());
        assert!(matches!(
            store.series[0].rollover,
            Some(ObservedState::Watching {
                reset_at,
                consecutive_count: 1,
                ..
            }) if reset_at == old_reset
        ));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ready_history_requires_matching_active_reset() {
        let now = 15_000_000;
        let reset = now + DAY;
        let confirmed_at = now + 10 * 60;
        for (label, active_reset_at) in [
            ("ready-active-mismatch", Some(reset + 1)),
            ("ready-active-none", None),
        ] {
            let (directory, path) = temp_path(label);
            let store = Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![SeriesState {
                    provider_id: "copilot".into(),
                    account_scope: "acct".into(),
                    window_key: "premium_interactions.v1".into(),
                    active_reset_at,
                    last_activity_at: confirmed_at,
                    rollover: Some(ObservedState::Ready {
                        cycle_started_at: now,
                        reset_at: reset,
                        duration_seconds: DAY,
                        confirmed_at,
                        last_seen_at: confirmed_at,
                    }),
                    samples: Vec::new(),
                }],
            };
            let bytes = serde_json::to_vec_pretty(&store).unwrap();
            fs::write(&path, &bytes).unwrap();

            assert_eq!(
                record(&path, "acct", Some(reset), 10.0, now, None, None),
                HistoryOutcome::LearningDuration
            );
            assert_eq!(
                fs::read(directory.join(format!("quota-pace-history-v3.corrupt-{now}.json")))
                    .unwrap(),
                bytes
            );
            let recovered = read_store(&path);
            assert_eq!(recovered.series[0].active_reset_at, None);
            assert!(recovered.series[0].samples.is_empty());
            assert!(matches!(
                recovered.series[0].rollover,
                Some(ObservedState::Watching {
                    reset_at,
                    consecutive_count: 1,
                    ..
                }) if reset_at == reset
            ));
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn validate_sample_requires_current_cycle_bounds() {
        let reset = 13_000_000;
        let sample = |sampled_at| QuotaSample {
            reset_at: reset,
            duration_seconds: DAY,
            duration_source: DurationSource::Provider,
            used_percent: 10.0,
            sampled_at,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        assert!(validate_sample(&sample(reset - DAY)));
        assert!(validate_sample(&sample(reset - 1)));
        assert!(validate_sample(&sample(reset)));
        assert!(!validate_sample(&sample(reset - DAY - 1)));
        assert!(!validate_sample(&sample(reset + 1)));
    }

    #[test]
    fn invalid_series_key_never_creates_store() {
        let (directory, path) = temp_path("key");
        let invalid = test_key("provider", "", "window.v1");
        let result = record_observation_at_path(
            invalid,
            Some(10_000 + DAY),
            10.0,
            10_000,
            None,
            None,
            &path,
        );
        assert_eq!(result, Err(HistoryError::InvalidSeriesKey));
        assert!(!path.exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn known_observation_does_not_fake_observed_ready() {
        let (directory, path) = temp_path("known-then-observed");
        let now = 11_000_000;
        let reset = now + 5 * HOUR;
        assert!(matches!(
            record(
                &path,
                "acct",
                Some(reset),
                10.0,
                now,
                provider(reset, 5 * HOUR),
                None
            ),
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        assert_eq!(
            record(&path, "acct", Some(reset), 20.0, now + HOUR, None, None),
            HistoryOutcome::LearningDuration
        );
        let store = read_store(&path);
        assert_eq!(store.series[0].samples.len(), 1);
        assert_eq!(store.series[0].samples[0].duration_seconds, 5 * HOUR);
        assert_eq!(store.series[0].active_reset_at, Some(reset));
        assert!(matches!(
            store.series[0].rollover,
            Some(ObservedState::Watching {
                reset_at,
                consecutive_count: 2,
                ..
            }) if reset_at == reset
        ));

        let changed_reset = reset + DAY;
        assert_eq!(
            record(
                &path,
                "acct",
                Some(changed_reset),
                20.0,
                now + HOUR,
                None,
                None,
            ),
            HistoryOutcome::LearningDuration
        );
        assert_eq!(read_store(&path).series[0].active_reset_at, None);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn batch_result_reports_complete_cycles_after_retention() {
        let (directory, path) = temp_path("batch-complete-cycles");
        let now = 8_000_000_000_i64;
        let duration = DAY;
        let current_reset = now + duration;
        let key = test_key("fixture", "scope", "window.v1");
        let mut series = seeded_series(
            &key.provider_id,
            &key.account_scope,
            &key.window_key,
            current_reset,
            duration,
            35,
        );
        series.last_activity_at = now;
        series.rollover = Some(ObservedState::Watching {
            reset_at: current_reset,
            first_seen_at: now,
            last_seen_at: now,
            consecutive_count: 1,
        });
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        let results = record_observations_at_path_and_evaluate(
            std::slice::from_ref(&key),
            &[observation(key.clone(), current_reset, 40.0, duration)],
            now,
            &path,
        )
        .unwrap();
        let (_, _, complete_cycles) = results[0].as_ref().unwrap();
        assert_eq!(*complete_cycles, retention_limits(duration).0);

        let retained = read_store(&path);
        let retained_cycles = historical_cycles(
            &retained.series[0],
            normalize_reset(current_reset, duration),
            now,
        );
        assert_eq!(retained_cycles.len(), *complete_cycles);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn generic_evaluator_has_phase_invariant_expected_and_exact_confidence_gates() {
        let durations = [5 * HOUR, 7 * DAY, 28 * DAY, 29 * DAY, 30 * DAY, 31 * DAY];
        for duration in durations {
            let now = 1_000_000_000;
            let current_reset = now + duration;
            let key = test_key("fixture", "opaque", "quota.v1");
            let expected_cycles = if duration < DAY { 6 } else { 3 };
            let mature_cycles = if duration < DAY { 36 } else { 5 };
            let mut series = seeded_series(
                &key.provider_id,
                &key.account_scope,
                &key.window_key,
                current_reset,
                duration,
                mature_cycles,
            );
            let store = Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![series.clone()],
            };
            let three_store = Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![{
                    series.samples.truncate(expected_cycles * 8);
                    series
                }],
            };
            let expected = evaluate_current(&three_store, &key, current_reset, duration, 45.0, now)
                .unwrap_or_else(|| {
                    panic!("three complete cycles pass expected gate for {duration}")
                });
            assert!(expected.expected_percent.is_finite());
            assert!(expected.run_out_probability.is_none());

            let mature = evaluate_current(&store, &key, current_reset, duration, 45.0, now)
                .expect("five complete cycles pass expected and risk gates");
            assert!(mature
                .run_out_probability
                .is_none_or(|probability| (0.0..=1.0).contains(&probability)));
        }
    }

    #[test]
    fn evaluator_partial_coverage_gap_and_exact_half_tie_are_fail_closed() {
        assert_eq!(weighted_median(&[10.0, 20.0], &[1.0, 1.0]), 10.0);
        let reset = 2_000_000;
        let duration = 7 * DAY;
        let mut samples = complete_cycle(reset, duration, 80.0);
        samples.truncate(5);
        assert!(cycle_profile(reset, &samples, reset + 1).is_none());

        let gapped = [0.01, 0.10, 0.20, 0.30, 0.40, 0.99]
            .into_iter()
            .map(|phase| {
                quota_sample(
                    reset,
                    duration,
                    phase,
                    phase * 80.0 + 1.0,
                    SampleOrigin::LiveV3,
                )
            })
            .collect::<Vec<_>>();
        assert!(cycle_profile(reset, &gapped, reset + 1).is_none());

        let middle_only = [0.30, 0.40, 0.50, 0.60, 0.70, 0.80]
            .into_iter()
            .map(|phase| {
                quota_sample(
                    reset,
                    duration,
                    phase,
                    phase * 80.0 + 1.0,
                    SampleOrigin::LiveV3,
                )
            })
            .collect::<Vec<_>>();
        assert!(cycle_profile(reset, &middle_only, reset + 1).is_none());
    }

    #[test]
    fn a_record_group_cannot_spend_the_cycle_budget() {
        let duration = 7 * DAY;
        let now = 3_000_000_000;
        let current_reset = now + duration;
        // Twelve cycles against a budget of eight, so the budget is saturated.
        // That is the only state where the two budgets differ, and it is where
        // a real store lives: `claude/session.v1` on the store behind #370
        // holds 133 groups against a cap of 128.
        let mut without = seeded_series(
            "provider",
            "scope",
            "window.v1",
            current_reset,
            duration,
            12,
        );
        let mut with = without.clone();

        // Newer than the oldest cycle the budget keeps, so a shared budget
        // would have let it evict that cycle. Substantial — six distinct
        // buckets — and unmodellable, because it stops at phase 0.75 and
        // `cycle_meets_retention_coverage` wants the last reading past 0.90.
        let partial_reset = current_reset - duration * 3 / 2;
        with.samples.extend(
            [0.01, 0.10, 0.25, 0.40, 0.60, 0.75]
                .into_iter()
                .map(|phase| {
                    quota_sample(
                        partial_reset,
                        duration,
                        phase,
                        40.0 * phase + 1.0,
                        SampleOrigin::LiveV3,
                    )
                }),
        );

        retain_series(&mut without, now);
        retain_series(&mut with, now);

        // Control: the record survives. Without this the equality below is
        // satisfied by retention having thrown the record away, which is the
        // behaviour this change exists to stop.
        let partial_group = normalize_reset(partial_reset, duration);
        assert!(
            with.samples.iter().any(|sample| {
                normalize_reset(sample.reset_at, sample.duration_seconds) == partial_group
            }),
            "the record group must survive, or this proves nothing"
        );
        // Control: the cycle budget really is full, so a displacement had
        // somewhere to happen.
        assert_eq!(
            retention_cycles(&without, now).len(),
            RETENTION_MIN_CYCLES,
            "fixture must saturate the cycle budget"
        );
        assert_eq!(
            retention_cycles(&with, now).len(),
            retention_cycles(&without, now).len(),
            "a record must not cost the model a cycle"
        );
    }

    #[test]
    fn retention_keeps_latest_cycle_horizon_and_current_partial_only() {
        let duration = 7 * DAY;
        let now = 3_000_000_000;
        let current_reset = now + duration;
        let mut series = seeded_series(
            "provider",
            "scope",
            "window.v1",
            current_reset,
            duration,
            12,
        );
        let current = complete_cycle(current_reset, duration, 70.0)
            .into_iter()
            .take(2)
            .collect::<Vec<_>>();
        let other_partial = quota_sample(
            current_reset + duration,
            duration,
            0.5,
            35.0,
            SampleOrigin::LiveV3,
        );
        let stale_reset = current_reset - 20 * duration;
        series.samples.extend(current.clone());
        series.samples.push(other_partial.clone());
        series
            .samples
            .extend(complete_cycle(stale_reset, duration, 70.0));
        retain_series(&mut series, now);
        let groups = grouped_samples(&series.samples);
        assert_eq!(groups.len(), RETENTION_MIN_CYCLES + 1);
        assert_eq!(
            series.samples.len(),
            RETENTION_MIN_CYCLES * 8 + current.len()
        );
        assert!(current.iter().all(|sample| series.samples.contains(sample)));
        assert!(!series.samples.contains(&other_partial));
    }

    #[test]
    fn deterministic_series_eviction_uses_activity_then_full_key_order() {
        let now = 4_000_000_000;
        let mut store = Store::default();
        for index in 0..=MAX_SERIES {
            store.series.push(SeriesState {
                provider_id: "provider".into(),
                account_scope: format!("scope-{index:04}"),
                window_key: "window.v1".into(),
                active_reset_at: None,
                last_activity_at: now,
                rollover: None,
                samples: vec![QuotaSample {
                    reset_at: now - DAY,
                    duration_seconds: DAY,
                    duration_source: DurationSource::Provider,
                    used_percent: 10.0,
                    sampled_at: now - DAY,
                    origin: SampleOrigin::LiveV3,
                    plan: None,
                }],
            });
        }
        store.series.sort_by(series_order);
        let active = BTreeSet::from([test_key("provider", "scope-active", "window.v1")]);
        evict_inactive_series(&mut store, &active, now).unwrap();
        assert_eq!(store.series.len(), MAX_SERIES);
        assert!(!store
            .series
            .iter()
            .any(|series| series.account_scope == "scope-0000"));
        assert!(store
            .series
            .iter()
            .any(|series| series.account_scope == format!("scope-{MAX_SERIES:04}")));
    }

    #[test]
    fn active_capacity_overflow_rolls_back_without_replacing_last_valid_store() {
        let (directory, path) = temp_path("capacity-rollback");
        let now = 5_000_000_000;
        let reset = now + DAY;
        let mut store = Store::default();
        for index in 0..MAX_SERIES {
            store.series.push(SeriesState {
                provider_id: "copilot".into(),
                account_scope: format!("active-{index:04}"),
                window_key: "premium_interactions.v1".into(),
                active_reset_at: Some(reset),
                last_activity_at: now,
                rollover: Some(ObservedState::Watching {
                    reset_at: reset,
                    first_seen_at: now,
                    last_seen_at: now,
                    consecutive_count: 1,
                }),
                samples: Vec::new(),
            });
        }
        store.series.sort_by(series_order);
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
        let before = fs::read(&path).unwrap();
        let result = record_observation_at_path(
            key("new-active"),
            Some(reset),
            10.0,
            now,
            provider(reset, DAY),
            None,
            &path,
        );
        assert_eq!(result, Err(HistoryError::StoreCapacity));
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn batch_emitted_existing_without_observation_stays_active() {
        let (directory, path) = temp_path("batch-emitted-active");
        let now = 5_250_000_000_i64;
        let emitted = test_key("provider", "scope-0000", "window.v1");
        let mut store = Store::default();
        for index in 0..=MAX_SERIES {
            store.series.push(batch_series(
                test_key("provider", format!("scope-{index:04}"), "window.v1"),
                now,
                None,
            ));
        }
        store.series.sort_by(series_order);
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        let results = record_observations_at_path_and_evaluate(
            std::slice::from_ref(&emitted),
            &[],
            now,
            &path,
        )
        .unwrap();
        assert!(results.is_empty());
        let retained = read_store(&path);
        assert_eq!(retained.series.len(), MAX_SERIES);
        assert!(retained.series.iter().any(|series| series.key() == emitted));
        assert!(!retained
            .series
            .iter()
            .any(|series| series.account_scope == "scope-0001"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn batch_observation_key_protects_existing_history_without_explicit_emission() {
        let (directory, path) = temp_path("batch-observation-active");
        let now = 5_275_000_000_i64;
        let existing = test_key("provider", "scope-0000", "window.v1");
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![batch_series(existing.clone(), now, None)],
        };
        for index in 1..=MAX_SERIES {
            store.series.push(batch_series(
                test_key("provider", format!("scope-{index:04}"), "window.v1"),
                now,
                None,
            ));
        }
        store.series.sort_by(series_order);
        let before = store
            .series
            .iter()
            .find(|series| series.key() == existing)
            .unwrap()
            .samples
            .clone();
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

        let results = record_observations_at_path_and_evaluate(
            &[],
            &[observation(existing.clone(), now + DAY, 80.0, DAY)],
            now,
            &path,
        )
        .unwrap();
        assert!(results[0].is_ok());

        let retained = read_store(&path);
        let existing = retained
            .series
            .iter()
            .find(|series| series.key() == existing)
            .unwrap();
        assert_eq!(retained.series.len(), MAX_SERIES);
        assert_eq!(existing.samples.len(), before.len() + 1);
        assert!(existing.samples[..before.len()]
            .iter()
            .zip(before.iter())
            .all(|(actual, expected)| actual == expected));
        assert!(!retained
            .series
            .iter()
            .any(|series| series.account_scope == "scope-0001"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_rollover_only_series_releases_capacity_after_fifty_six_days() {
        let now = 5_290_000_000_i64;
        let future_reset = now + 90 * DAY;
        let idle = now - 57 * DAY;
        for (label, candidate) in [("watching", false), ("candidate", true)] {
            let (directory, path) = temp_path(&format!("stale-rollover-{label}"));
            let stale_key = test_key("provider", format!("stale-{label}"), "window.v1");
            let mut store = Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![rollover_only_series(
                    stale_key.clone(),
                    idle,
                    future_reset,
                    candidate,
                )],
            };
            for index in 0..MAX_SERIES - 1 {
                store.series.push(batch_series(
                    test_key("provider", format!("active-{index:04}"), "window.v1"),
                    now,
                    Some(now + DAY),
                ));
            }
            store.series.sort_by(series_order);
            fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();

            let new_key = test_key("provider", format!("new-{label}"), "window.v1");
            let results = record_observations_at_path_and_evaluate(
                &[],
                &[observation(new_key.clone(), now + DAY, 10.0, DAY)],
                now,
                &path,
            )
            .unwrap();
            assert!(results[0].is_ok());
            let retained = read_store(&path);
            assert_eq!(retained.series.len(), MAX_SERIES);
            assert!(!retained
                .series
                .iter()
                .any(|series| series.key() == stale_key));
            assert!(retained.series.iter().any(|series| series.key() == new_key));
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn rollover_only_retention_keeps_fifty_five_day_idle_and_emitted_stale_key_for_poll() {
        let now = 5_300_000_000_i64;
        let future_reset = now + 90 * DAY;
        let (directory, path) = temp_path("rollover-boundary-55d");
        let key = test_key("provider", "boundary-55d", "window.v1");
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![rollover_only_series(
                key.clone(),
                now - 55 * DAY,
                future_reset,
                false,
            )],
        };
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
        record_observations_at_path_and_evaluate(&[], &[], now, &path).unwrap();
        let retained = read_store(&path);
        assert_eq!(retained.series.len(), 1);
        assert!(retained.series[0].rollover.is_some());
        fs::remove_dir_all(directory).unwrap();

        for (label, candidate) in [("watching", false), ("candidate", true)] {
            let (directory, path) = temp_path(&format!("rollover-boundary-{label}"));
            let key = test_key("provider", format!("boundary-{label}"), "window.v1");
            let stale_store = Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![rollover_only_series(
                    key.clone(),
                    now - 57 * DAY,
                    future_reset,
                    candidate,
                )],
            };
            fs::write(&path, serde_json::to_vec_pretty(&stale_store).unwrap()).unwrap();
            record_observations_at_path_and_evaluate(std::slice::from_ref(&key), &[], now, &path)
                .unwrap();
            let protected = read_store(&path);
            assert_eq!(protected.series.len(), 1);
            assert_eq!(protected.series[0].key(), key);
            assert!(protected.series[0].samples.is_empty());
            assert!(protected.series[0].rollover.is_none());
            assert_eq!(protected.series[0].active_reset_at, None);

            record_observations_at_path_and_evaluate(&[], &[], now, &path).unwrap();
            assert!(read_store(&path).series.is_empty());
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn batch_existing_future_active_series_precedes_new_candidate() {
        let (directory, path) = temp_path("batch-existing-active");
        let now = 5_300_000_000_i64;
        let active = test_key("provider", "active", "window.v1");
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![batch_series(active.clone(), now, Some(now + DAY))],
        };
        for index in 0..MAX_SERIES - 1 {
            store.series.push(batch_series(
                test_key("provider", format!("inactive-{index:04}"), "window.v1"),
                now,
                None,
            ));
        }
        store.series.sort_by(series_order);
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
        let new_key = test_key("provider", "new", "window.v1");
        let results = record_observations_at_path_and_evaluate(
            &[],
            &[observation(new_key.clone(), now + DAY, 20.0, DAY)],
            now,
            &path,
        )
        .unwrap();
        assert!(results[0].is_ok());
        let retained = read_store(&path);
        assert_eq!(retained.series.len(), MAX_SERIES);
        assert!(retained.series.iter().any(|series| series.key() == active));
        assert!(retained.series.iter().any(|series| series.key() == new_key));
        assert!(!retained
            .series
            .iter()
            .any(|series| series.account_scope == "inactive-0000"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn batch_new_candidates_admit_by_key_not_input_order() {
        let now = 5_350_000_000_i64;
        let active_keys = (0..MAX_SERIES - 2)
            .map(|index| test_key("provider", format!("active-{index:04}"), "window.v1"))
            .collect::<Vec<_>>();
        let base = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: active_keys
                .iter()
                .cloned()
                .map(|key| batch_series(key, now, Some(now + DAY)))
                .collect(),
        };
        let new_a = test_key("provider", "new-a", "window.v1");
        let new_b = test_key("provider", "new-b", "window.v1");
        let new_c = test_key("provider", "new-c", "window.v1");
        let cases = [
            (
                "batch-admission-reversed",
                vec![
                    observation(new_c.clone(), now + DAY, 30.0, DAY),
                    observation(new_b.clone(), now + DAY, 20.0, DAY),
                    observation(new_a.clone(), now + DAY, 10.0, DAY),
                ],
            ),
            (
                "batch-admission-sorted",
                vec![
                    observation(new_a.clone(), now + DAY, 10.0, DAY),
                    observation(new_b.clone(), now + DAY, 20.0, DAY),
                    observation(new_c.clone(), now + DAY, 30.0, DAY),
                ],
            ),
        ];
        let mut persisted_keys = Vec::new();
        for (label, observations) in cases {
            let (directory, path) = temp_path(label);
            fs::write(&path, serde_json::to_vec_pretty(&base).unwrap()).unwrap();
            let results =
                record_observations_at_path_and_evaluate(&active_keys, &observations, now, &path)
                    .unwrap();
            if observations[0].key == new_c {
                assert!(matches!(&results[0], Err(HistoryError::StoreCapacity)));
                assert!(results[1].is_ok());
                assert!(results[2].is_ok());
            } else {
                assert!(results[0].is_ok());
                assert!(results[1].is_ok());
                assert!(matches!(&results[2], Err(HistoryError::StoreCapacity)));
            }
            let store = read_store(&path);
            assert_eq!(store.series.len(), MAX_SERIES);
            assert!(store.series.iter().any(|series| series.key() == new_a));
            assert!(store.series.iter().any(|series| series.key() == new_b));
            assert!(!store.series.iter().any(|series| series.key() == new_c));
            persisted_keys.push(
                store
                    .series
                    .iter()
                    .map(SeriesState::key)
                    .collect::<Vec<_>>(),
            );
            fs::remove_dir_all(directory).unwrap();
        }
        assert_eq!(persisted_keys[0], persisted_keys[1]);
    }

    #[test]
    fn batch_save_failure_preserves_pre_transaction_bytes() {
        let (directory, path) = temp_path("batch-save-failure");
        let now = 5_400_000_000_i64;
        let existing = batch_series(test_key("provider", "existing", "window.v1"), now, None);
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![existing],
        };
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
        let before = fs::read(&path).unwrap();
        let observations = vec![
            observation(
                test_key("provider", "batch-a", "window.v1"),
                now + DAY,
                10.0,
                DAY,
            ),
            observation(
                test_key("provider", "batch-b", "window.v1"),
                now + DAY,
                20.0,
                DAY,
            ),
        ];
        let result = record_observations_at_path_and_evaluate_with_clock_and_mode_and_save(
            &[],
            &observations,
            now,
            &path,
            StorageMode::Generic,
            || now,
            |_path, _store| Err(io::Error::other("injected batch save failure")),
        );
        assert!(matches!(result, Err(HistoryError::AtomicSave)));
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn batch_duplicate_observation_key_fails_closed_without_mutation() {
        let (directory, path) = temp_path("batch-duplicate");
        let now = 5_450_000_000_i64;
        let store = Store::default();
        fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
        let before = fs::read(&path).unwrap();
        let item = observation(
            test_key("provider", "duplicate", "window.v1"),
            now + DAY,
            10.0,
            DAY,
        );
        let result =
            record_observations_at_path_and_evaluate(&[], &[item.clone(), item], now, &path);
        assert_eq!(result, Err(HistoryError::InvalidSeriesKey));
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn same_phase_bucket_requires_one_point_usage_delta() {
        let now = 5_500_000_000;
        let duration = DAY;
        let reset = now + duration;
        let mut series = SeriesState::new(&key("sample-throttle"), now);
        assert!(add_sample_if_new(
            &mut series,
            reset,
            duration,
            DurationSource::Provider,
            10.0,
            now,
        ));
        assert!(!add_sample_if_new(
            &mut series,
            reset,
            duration,
            DurationSource::Provider,
            10.9,
            now + 60,
        ));
        assert!(add_sample_if_new(
            &mut series,
            reset,
            duration,
            DurationSource::Provider,
            11.0,
            now + 60,
        ));
        assert!(!add_sample_if_new(
            &mut series,
            reset,
            duration,
            DurationSource::Provider,
            11.9,
            now + 60,
        ));
        assert!(add_sample_if_new(
            &mut series,
            reset,
            duration,
            DurationSource::Provider,
            12.0,
            now + 60,
        ));
        assert_eq!(series.samples.len(), 1);
        assert_eq!(series.samples[0].used_percent, 12.0);
    }

    #[test]
    fn codex_v2_migration_is_account_bound_idempotent_and_read_only() {
        let (directory, v3_path) = temp_path("migration");
        let v2_path = directory.join(LEGACY_V2_FILE_NAME);
        let now = 6_000_000_000;
        let duration = 10_080 * 60;
        let reset = now - 2 * duration;
        let sampled = reset - duration / 2;
        let mut legacy = serde_json::json!({
            "schemaVersion": 2,
            "samples": [
                {"accountKey": " acct ", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 40.0, "sampledAt": sampled},
                {"accountKey": "acct", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 30.0, "sampledAt": reset - duration + duration / 10},
                {"accountKey": "acct", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 35.0, "sampledAt": reset - duration + duration / 4},
                {"accountKey": "acct", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 45.0, "sampledAt": reset - duration + duration * 2 / 5},
                {"accountKey": "acct", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 55.0, "sampledAt": reset - duration + duration * 3 / 5},
                {"accountKey": "acct", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 65.0, "sampledAt": reset - duration + duration * 3 / 4},
                {"accountKey": "acct", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 72.0, "sampledAt": reset - duration + duration * 9 / 10},
                {"accountKey": "acct", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 78.0, "sampledAt": reset - duration + duration * 99 / 100},
                {"accountKey": "other", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 90.0, "sampledAt": sampled},
                {"accountKey": "acct@example.com", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 90.0, "sampledAt": sampled},
                {"accountKey": "acct", "resetsAt": reset, "windowMinutes": 300, "usedPercent": 20.0, "sampledAt": sampled},
                {"accountKey": "acct", "resetsAt": reset, "windowMinutes": 10080, "usedPercent": 0.0, "sampledAt": sampled}
            ]
        });
        fs::write(&v2_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
        let v2_before = fs::read(&v2_path).unwrap();
        let v2_mtime = fs::metadata(&v2_path).unwrap().modified().unwrap();

        let live = quota_sample(reset, duration, 0.5, 99.0, SampleOrigin::LiveV3);
        let existing = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: "codex".into(),
                account_scope: "opaque-scope".into(),
                window_key: "main.weekly.v1".into(),
                active_reset_at: None,
                last_activity_at: sampled,
                rollover: None,
                samples: vec![live],
            }],
        };
        fs::write(&v3_path, serde_json::to_vec_pretty(&existing).unwrap()).unwrap();

        let first = migrate_codex_v2_at_paths(
            "acct",
            &HistoryScope::for_test("opaque-scope"),
            now,
            &v2_path,
            &v3_path,
        )
        .unwrap();
        assert_eq!(first.imported_samples, 7);
        assert_eq!(fs::read(&v2_path).unwrap(), v2_before);
        assert_eq!(
            fs::metadata(&v2_path).unwrap().modified().unwrap(),
            v2_mtime
        );
        let migrated = read_store(&v3_path);
        assert_eq!(migrated.series.len(), 1);
        assert_eq!(
            migrated.series[0].last_activity_at,
            reset - duration + duration * 99 / 100
        );
        assert!(migrated.series[0]
            .samples
            .iter()
            .any(|sample| sample.origin == SampleOrigin::LiveV3 && sample.used_percent == 99.0));
        assert!(
            migrated.series[0]
                .samples
                .iter()
                .any(|sample| sample.origin == SampleOrigin::ImportedV2
                    && sample.used_percent == 30.0)
        );

        let bytes_after_first = fs::read(&v3_path).unwrap();
        let second = migrate_codex_v2_at_paths(
            "acct",
            &HistoryScope::for_test("opaque-scope"),
            now,
            &v2_path,
            &v3_path,
        )
        .unwrap();
        assert_eq!(second.imported_samples, 0);
        assert_eq!(fs::read(&v3_path).unwrap(), bytes_after_first);

        legacy["samples"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "accountKey": "acct",
                "resetsAt": reset,
                "windowMinutes": 10080,
                "usedPercent": 50.0,
                "sampledAt": reset - duration + duration * 55 / 100
            }));
        fs::write(&v2_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
        let third = migrate_codex_v2_at_paths(
            "acct",
            &HistoryScope::for_test("opaque-scope"),
            now,
            &v2_path,
            &v3_path,
        )
        .unwrap();
        assert_eq!(third.imported_samples, 1);
        assert_ne!(fs::read(&v3_path).unwrap(), bytes_after_first);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn migration_collision_losers_do_not_advance_activity() {
        let (directory, v3_path) = temp_path("migration-collision-loser");
        let v2_path = directory.join(LEGACY_V2_FILE_NAME);
        let now = 6_500_000_000_i64;
        let duration = 10_080 * 60;
        let reset = now - 2 * duration;
        let live = quota_sample(reset, duration, 0.5, 99.0, SampleOrigin::LiveV3);
        let candidate_sampled_at = live.sampled_at + 60;
        fs::write(
            &v2_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "schemaVersion": 2,
                "samples": [{
                    "accountKey": "acct",
                    "resetsAt": reset,
                    "windowMinutes": 10080,
                    "usedPercent": 20.0,
                    "sampledAt": candidate_sampled_at
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let existing = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: "codex".into(),
                account_scope: "scope".into(),
                window_key: "main.weekly.v1".into(),
                active_reset_at: None,
                last_activity_at: live.sampled_at,
                rollover: None,
                samples: vec![live.clone()],
            }],
        };
        fs::write(&v3_path, serde_json::to_vec_pretty(&existing).unwrap()).unwrap();
        let before = fs::read(&v3_path).unwrap();
        let outcome = migrate_codex_v2_at_paths(
            "acct",
            &HistoryScope::for_test("scope"),
            now,
            &v2_path,
            &v3_path,
        )
        .unwrap();
        assert_eq!(outcome.imported_samples, 0);
        assert_eq!(
            read_store(&v3_path).series[0].last_activity_at,
            live.sampled_at
        );
        assert_eq!(fs::read(&v3_path).unwrap(), before);
        assert!(!directory
            .join(format!("quota-pace-history-v3.corrupt-{now}.json"))
            .exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn migration_stale_caller_uses_post_lock_validation_clock() {
        let (directory, v3_path) = temp_path("migration-stale-caller");
        let v2_path = directory.join(LEGACY_V2_FILE_NAME);
        let committed_now = 7_500_000_000_i64;
        let stale_now = committed_now - 60;
        let duration = 10_080 * 60;
        let reset = committed_now - 2 * duration;
        let imported = complete_cycle(reset, duration, 80.0);
        let legacy_samples = imported
            .iter()
            .map(|sample| {
                serde_json::json!({
                    "accountKey": "acct",
                    "resetsAt": reset,
                    "windowMinutes": 10080,
                    "usedPercent": sample.used_percent,
                    "sampledAt": sample.sampled_at
                })
            })
            .collect::<Vec<_>>();
        fs::write(
            &v2_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "schemaVersion": 2,
                "samples": legacy_samples
            }))
            .unwrap(),
        )
        .unwrap();
        let existing = complete_cycle(reset - duration, duration, 60.0);
        fs::write(
            &v3_path,
            serde_json::to_vec_pretty(&Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![SeriesState {
                    provider_id: "codex".into(),
                    account_scope: "scope".into(),
                    window_key: "main.weekly.v1".into(),
                    active_reset_at: None,
                    last_activity_at: committed_now,
                    rollover: None,
                    samples: existing,
                }],
            })
            .unwrap(),
        )
        .unwrap();

        let outcome = migrate_codex_v2_at_paths_with_clock_and_mode(
            "acct",
            &HistoryScope::for_test("scope"),
            stale_now,
            &v2_path,
            &v3_path,
            StorageMode::Generic,
            || committed_now + 1,
        )
        .unwrap();
        assert_eq!(outcome.imported_samples, 8);
        let store = read_store(&v3_path);
        assert_eq!(store.series.len(), 1);
        assert_eq!(store.series[0].samples.len(), 16);
        assert!(store.series[0]
            .samples
            .iter()
            .any(|sample| sample.origin == SampleOrigin::LiveV3));
        assert!(store.series[0]
            .samples
            .iter()
            .any(|sample| sample.origin == SampleOrigin::ImportedV2));
        assert!(!directory
            .join(format!("quota-pace-history-v3.corrupt-{stale_now}.json"))
            .exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn migration_corrupt_inputs_and_v1_sentinel_are_left_untouched() {
        let (directory, v3_path) = temp_path("migration-corrupt");
        let v2_path = directory.join(LEGACY_V2_FILE_NAME);
        let v1_path = directory.join("codex-weekly-history.json");
        let v1_bytes = b"legacy-v1-sentinel";
        fs::write(&v1_path, v1_bytes).unwrap();
        fs::write(&v2_path, b"not-json").unwrap();
        let v3_before = b"existing-v3-bytes";
        fs::write(&v3_path, v3_before).unwrap();
        let outcome = migrate_codex_v2_at_paths(
            "acct",
            &HistoryScope::for_test("scope"),
            7_000_000_000,
            &v2_path,
            &v3_path,
        )
        .unwrap();
        assert_eq!(outcome.imported_samples, 0);
        assert_eq!(fs::read(&v2_path).unwrap(), b"not-json");
        assert_eq!(fs::read(&v3_path).unwrap(), v3_before);
        assert_eq!(fs::read(&v1_path).unwrap(), v1_bytes);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn corrupt_v3_migration_quarantines_then_rebuilds_atomically() {
        let (directory, v3_path) = temp_path("migration-v3-corrupt");
        let v2_path = directory.join(LEGACY_V2_FILE_NAME);
        let now = 8_000_000_000;
        let reset = now - 2 * 10_080 * 60;
        fs::write(
            &v2_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "schemaVersion": 2,
                "samples": [{
                    "accountKey": "acct",
                    "resetsAt": reset,
                    "windowMinutes": 10080,
                    "usedPercent": 25.0,
                    "sampledAt": reset - 10_080 * 60 / 2
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let corrupt = b"corrupt-v3-evidence";
        fs::write(&v3_path, corrupt).unwrap();
        let outcome = migrate_codex_v2_at_paths(
            "acct",
            &HistoryScope::for_test("scope"),
            now,
            &v2_path,
            &v3_path,
        )
        .unwrap();
        assert_eq!(outcome.imported_samples, 1);
        assert_eq!(
            fs::read(directory.join(format!("quota-pace-history-v3.corrupt-{now}.json"))).unwrap(),
            corrupt
        );
        assert_eq!(read_store(&v3_path).series[0].account_scope, "scope");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn global_sample_cap_evicts_old_completed_cycles_but_protects_current_partial() {
        let now = 9_000_000_000;
        let duration = DAY;
        let cycle_count = MAX_SAMPLES / MAX_SAMPLES_PER_CYCLE + 1;
        let mut samples = Vec::with_capacity(cycle_count * MAX_SAMPLES_PER_CYCLE + 8);
        for offset in 1..=cycle_count {
            samples.extend(complete_cycle(
                now - offset as i64 * duration,
                duration,
                80.0,
            ));
        }
        let current_reset = now + duration;
        let current = complete_cycle(current_reset, duration, 40.0);
        samples.extend(current.clone());
        let series = SeriesState {
            provider_id: "provider".into(),
            account_scope: "scope".into(),
            window_key: "window.v1".into(),
            active_reset_at: Some(current_reset),
            last_activity_at: now,
            rollover: Some(ObservedState::Watching {
                reset_at: current_reset,
                first_seen_at: now,
                last_seen_at: now,
                consecutive_count: 1,
            }),
            samples,
        };
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series],
        };
        evict_old_completed_samples(&mut store, now).unwrap();
        let retained = &store.series[0];
        assert!(retained.samples.len() <= MAX_SAMPLES);
        assert!(current
            .iter()
            .all(|sample| retained.samples.contains(sample)));
        assert!(retained
            .samples
            .iter()
            .any(|sample| sample.reset_at == current[0].reset_at));
    }

    #[test]
    fn global_sample_eviction_tie_uses_series_key_order() {
        let now = 12_000_000_000_i64;
        let duration = DAY;
        let cycles_per_series = MAX_SAMPLES / (2 * 8) + 1;
        let make_series = |provider_id: &str| {
            let mut samples = Vec::with_capacity(cycles_per_series * 8);
            for offset in 1..=cycles_per_series {
                samples.extend(complete_cycle(
                    now - offset as i64 * duration,
                    duration,
                    80.0,
                ));
            }
            SeriesState {
                provider_id: provider_id.into(),
                account_scope: "scope".into(),
                window_key: "window.v1".into(),
                active_reset_at: None,
                last_activity_at: now,
                rollover: None,
                samples,
            }
        };
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![make_series("b"), make_series("a")],
        };
        let oldest_reset = normalize_reset(now - cycles_per_series as i64 * duration, duration);
        let next_oldest_reset =
            normalize_reset(now - (cycles_per_series as i64 - 1) * duration, duration);
        evict_old_completed_samples(&mut store, now).unwrap();
        assert!(
            store
                .series
                .iter()
                .map(|series| series.samples.len())
                .sum::<usize>()
                <= MAX_SAMPLES
        );
        let series_a = store
            .series
            .iter()
            .find(|series| series.provider_id == "a")
            .unwrap();
        let series_b = store
            .series
            .iter()
            .find(|series| series.provider_id == "b")
            .unwrap();
        assert!(!series_a
            .samples
            .iter()
            .any(|sample| normalize_reset(sample.reset_at, duration) == oldest_reset));
        assert!(series_a
            .samples
            .iter()
            .any(|sample| normalize_reset(sample.reset_at, duration) == next_oldest_reset));
        assert!(!series_b
            .samples
            .iter()
            .any(|sample| normalize_reset(sample.reset_at, duration) == oldest_reset));
        assert!(series_b
            .samples
            .iter()
            .any(|sample| normalize_reset(sample.reset_at, duration) == next_oldest_reset));
    }

    #[test]
    fn same_origin_collision_uses_timestamp_usage_then_serialized_tuple() {
        let reset = 11_000_000_000;
        let duration = 7 * DAY;
        let base = quota_sample(reset, duration, 0.5, 50.0, SampleOrigin::ImportedV2);
        let mut later = base.clone();
        later.sampled_at += 1;
        assert_eq!(choose_sample(base.clone(), later.clone()), later);

        let mut higher = base.clone();
        higher.used_percent = 51.0;
        assert_eq!(choose_sample(base.clone(), higher.clone()), higher);

        let mut contract = base.clone();
        contract.duration_source = DurationSource::Contract;
        let expected =
            if serde_json::to_vec(&contract).unwrap() < serde_json::to_vec(&base).unwrap() {
                contract.clone()
            } else {
                base.clone()
            };
        assert_eq!(choose_sample(base, contract), expected);
    }

    #[test]
    fn migration_two_first_runs_merge_without_duplicate_series() {
        let (directory, v3_path) = temp_path("migration-two-process");
        let v2_path = directory.join(LEGACY_V2_FILE_NAME);
        let now = 10_000_000_000_i64;
        let duration = 10_080 * 60;
        let reset = now - 2 * duration;
        let phases = [0.01, 0.10, 0.25, 0.40, 0.60, 0.75, 0.90, 0.99];
        let legacy_samples = phases
            .into_iter()
            .map(|phase| {
                serde_json::json!({
                    "accountKey": "acct",
                    "resetsAt": reset,
                    "windowMinutes": 10080,
                    "usedPercent": phase * 80.0 + 1.0,
                    "sampledAt": reset - duration + (phase * duration as f64) as i64
                })
            })
            .collect::<Vec<_>>();
        fs::write(
            &v2_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "schemaVersion": 2,
                "samples": legacy_samples
            }))
            .unwrap(),
        )
        .unwrap();
        let left_v2 = v2_path.clone();
        let left_v3 = v3_path.clone();
        let right_v2 = v2_path.clone();
        let right_v3 = v3_path.clone();
        let left = std::thread::spawn(move || {
            migrate_codex_v2_at_paths(
                "acct",
                &HistoryScope::for_test("opaque"),
                now,
                &left_v2,
                &left_v3,
            )
            .unwrap()
        });
        let right = std::thread::spawn(move || {
            migrate_codex_v2_at_paths(
                "acct",
                &HistoryScope::for_test("opaque"),
                now,
                &right_v2,
                &right_v3,
            )
            .unwrap()
        });
        let outcomes = [left.join().unwrap(), right.join().unwrap()];
        assert_eq!(
            outcomes
                .iter()
                .map(|outcome| outcome.imported_samples)
                .sum::<usize>(),
            8
        );
        let store = read_store(&v3_path);
        assert_eq!(store.series.len(), 1);
        assert_eq!(store.series[0].samples.len(), 8);
        assert!(store.series[0]
            .samples
            .iter()
            .all(|sample| sample.origin == SampleOrigin::ImportedV2));
        fs::remove_dir_all(directory).unwrap();
    }

    fn line_fit_points(beta: f64, phases: &[f64]) -> Vec<FitPoint> {
        phases
            .iter()
            .enumerate()
            .map(|(index, phase)| FitPoint {
                phase: *phase,
                bucket: index,
                used_percent: beta * phase,
            })
            .collect()
    }

    fn current_series(
        key: &SeriesKey,
        reset_at: i64,
        duration_seconds: i64,
        points: &[f64],
        beta: f64,
    ) -> SeriesState {
        let samples = points
            .iter()
            .map(|phase| {
                quota_sample(
                    reset_at,
                    duration_seconds,
                    *phase,
                    (beta * phase).clamp(0.1, 100.0),
                    SampleOrigin::LiveV3,
                )
            })
            .collect::<Vec<_>>();
        SeriesState {
            provider_id: key.provider_id.clone(),
            account_scope: key.account_scope.clone(),
            window_key: key.window_key.clone(),
            active_reset_at: Some(reset_at),
            last_activity_at: samples
                .iter()
                .map(|sample| sample.sampled_at)
                .max()
                .unwrap_or(reset_at),
            rollover: Some(ObservedState::Watching {
                reset_at,
                first_seen_at: samples
                    .iter()
                    .map(|sample| sample.sampled_at)
                    .min()
                    .unwrap_or(reset_at),
                last_seen_at: samples
                    .iter()
                    .map(|sample| sample.sampled_at)
                    .max()
                    .unwrap_or(reset_at),
                consecutive_count: 1,
            }),
            samples,
        }
    }

    #[test]
    fn fit_kernel_rejects_leakage_and_shares_inclusive_quality_policy() {
        let phases = [0.10, 0.20, 0.30, 0.40, 0.50, 0.60];
        let smooth = line_fit_points(80.0, &phases);
        let partial = fit_partial_current(&smooth).expect("smooth prefix fit");
        assert!(partial.walk_forward_rmse <= EXPECTED_FIT_RMSE_PP);
        assert!(fit_quality(EXPECTED_FIT_RMSE_PP).is_some());
        assert!(fit_quality(EXPECTED_FIT_RMSE_PP + EPSILON).is_some());
        assert!(fit_quality(EXPECTED_FIT_RMSE_PP + 2.0 * EPSILON).is_none());
        assert!(fit_quality(-EPSILON).is_none());
        let mut invalid = smooth.clone();
        invalid[0].used_percent = 0.0;
        assert!(fit_partial_current(&invalid).is_none());

        let mut future_jump = smooth.clone();
        for point in future_jump.iter_mut().skip(3) {
            point.used_percent += 30.0;
        }
        assert!(fit_partial_current(&future_jump)
            .is_none_or(|fit| fit.walk_forward_rmse > EXPECTED_FIT_RMSE_PP));

        let completed = fit_completed_cycles(&[FitCycleInput {
            recency_weight: 1.0,
            points: smooth,
        }])
        .expect("single complete fit");
        assert!(completed.overall_rmse.is_finite());
        assert_eq!(completed.total_weight, 1.0);
        assert!(completed.historical_curve.len() == GRID_POINT_COUNT);
        assert!(completed_blend_weight(1.0, 1.0).is_some_and(|weight| weight <= 0.5));
        assert_eq!(partial_blend_weight(1.0), Some(0.5));
    }

    #[test]
    fn projection_phase_uses_exact_reset_after_normalized_identity_jitter() {
        let duration = DAY;
        let reset_at = 30_000_000_i64 + duration;
        let jittered_reset = reset_at + 120;
        assert_eq!(
            normalize_reset(reset_at, duration),
            normalize_reset(jittered_reset, duration)
        );
        let now = reset_at - duration / 5;
        let key = test_key("fixture", "exact-reset", "window.v1");
        let series = seeded_series(
            &key.provider_id,
            &key.account_scope,
            &key.window_key,
            reset_at,
            duration,
            5,
        );
        let store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![series.clone()],
        };
        let baseline = calculate_target(&store, &key, reset_at, duration, 60.0, now)
            .pace
            .expect("baseline completed projection");
        let jittered = calculate_target(&store, &key, jittered_reset, duration, 60.0, now)
            .pace
            .expect("jittered completed projection");
        assert!((baseline.expected_percent - jittered.expected_percent).abs() > 1e-6);

        let partial = current_series(
            &key,
            reset_at,
            duration,
            &[0.10, 0.20, 0.30, 0.40, 0.50, 0.60],
            80.0,
        );
        let baseline = evaluate_partial_projection(
            &partial,
            normalize_reset(reset_at, duration),
            reset_at,
            duration,
            50.0,
            now,
        )
        .expect("baseline partial projection");
        let jittered = evaluate_partial_projection(
            &partial,
            normalize_reset(jittered_reset, duration),
            jittered_reset,
            duration,
            50.0,
            now,
        )
        .expect("jittered partial projection");
        assert!((baseline.expected_percent - jittered.expected_percent).abs() > 1e-6);
    }

    #[test]
    fn partial_fit_rejects_span_identity_and_duration_contradictions() {
        let duration = DAY;
        let reset_at = 31_000_000_i64 + duration;
        let key = test_key("fixture", "partial-guards", "window.v1");
        let phases = [0.10, 0.12, 0.14, 0.16, 0.18, 0.19];
        let series = current_series(&key, reset_at, duration, &phases, 80.0);
        let normalized = normalize_reset(reset_at, duration);
        let now = reset_at - duration + (0.19 * duration as f64) as i64;
        assert!(
            evaluate_partial_projection(&series, normalized, reset_at, duration, 20.0, now)
                .is_none()
        );

        let mut missing_active = series.clone();
        missing_active.active_reset_at = None;
        assert!(evaluate_partial_projection(
            &missing_active,
            normalized,
            reset_at,
            duration,
            20.0,
            now,
        )
        .is_none());

        let mut mismatched_active = series.clone();
        mismatched_active.active_reset_at = Some(reset_at + duration);
        assert!(evaluate_partial_projection(
            &mismatched_active,
            normalized,
            reset_at,
            duration,
            20.0,
            now,
        )
        .is_none());

        let mut mismatched_duration = series;
        mismatched_duration.samples[0].duration_seconds = 2 * duration;
        assert!(evaluate_partial_projection(
            &mismatched_duration,
            normalized,
            reset_at,
            duration,
            20.0,
            now,
        )
        .is_none());
    }

    #[test]
    fn partial_current_transaction_can_be_available_without_complete_cycles() {
        let (directory, path) = temp_path("partial-fit");
        let duration = DAY;
        let reset_at = 20_000_100 + duration;
        let key = test_key("fixture", "partial-scope", "window.v1");
        let phases = [0.10, 0.20, 0.30, 0.40, 0.50, 0.60, 0.70, 0.80];
        let mut final_result = None;
        for phase in phases {
            let now = reset_at - duration + (phase * duration as f64) as i64;
            let results = record_observations_at_path_and_evaluate(
                std::slice::from_ref(&key),
                &[observation(key.clone(), reset_at, phase * 80.0, duration)],
                now,
                &path,
            )
            .unwrap();
            final_result = Some(results[0].as_ref().unwrap().clone());
        }
        let (_, pace, complete_cycles) = final_result.unwrap();
        assert_eq!(complete_cycles, 0);
        assert!(pace.is_some_and(|pace| {
            pace.run_out_probability.is_none()
                && pace.eta_seconds.is_none() == pace.will_last_to_reset
        }));
        let persisted = read_store(&path);
        assert!(persisted.series[0]
            .samples
            .iter()
            .all(|sample| sample.reset_at == normalize_reset(reset_at, duration)));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn full_transaction_duration_cleanup_persists_and_matches_same_duration_control() {
        let duration = DAY;
        let normalized_reset = normalize_reset(40_000_000_000_i64, duration);
        let reset_at = normalized_reset + 60;
        let now = normalized_reset;
        let key = test_key("fixture", "cleanup-transaction", "window.v1");
        let mut malformed = current_series(
            &key,
            reset_at,
            duration,
            &[0.10, 0.20, 0.30, 0.40, 0.50, 0.60],
            80.0,
        );
        malformed.samples.push(quota_sample(
            reset_at,
            2 * duration,
            0.75,
            60.0,
            SampleOrigin::LiveV3,
        ));
        let control = current_series(
            &key,
            reset_at,
            duration,
            &[0.10, 0.20, 0.30, 0.40, 0.50, 0.60],
            80.0,
        );
        let malformed_directory = temp_path("duration-cleanup-transaction");
        let control_directory = temp_path("duration-cleanup-control");
        fs::write(
            &malformed_directory.1,
            serde_json::to_vec_pretty(&Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![malformed],
            })
            .unwrap(),
        )
        .unwrap();
        fs::write(
            &control_directory.1,
            serde_json::to_vec_pretty(&Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![control],
            })
            .unwrap(),
        )
        .unwrap();
        let malformed_result = record_observations_at_path_and_evaluate(
            std::slice::from_ref(&key),
            &[observation(key.clone(), reset_at, 48.0, duration)],
            now,
            &malformed_directory.1,
        )
        .unwrap();
        let control_result = record_observations_at_path_and_evaluate(
            std::slice::from_ref(&key),
            &[observation(key.clone(), reset_at, 48.0, duration)],
            now,
            &control_directory.1,
        )
        .unwrap();
        let malformed_store = read_store(&malformed_directory.1);
        let control_store = read_store(&control_directory.1);
        assert_eq!(malformed_result, control_result);
        assert_eq!(
            malformed_store.series[0].samples,
            control_store.series[0].samples
        );
        assert!(malformed_store.series[0].samples.iter().all(|sample| {
            !is_active_group_sample(reset_at, sample) || sample.duration_seconds == duration
        }));
        assert!(!malformed_store.series[0].samples.iter().any(|sample| {
            is_active_group_sample(reset_at, sample) && sample.duration_seconds == 2 * duration
        }));
        fs::remove_dir_all(malformed_directory.0).unwrap();
        fs::remove_dir_all(control_directory.0).unwrap();
    }

    #[test]
    fn partial_current_rejects_future_jump_and_enforces_active_duration_cleanup() {
        let (directory, path) = temp_path("partial-fit-leakage");
        let duration = DAY;
        let reset_at = 21_000_000 + duration;
        let key = test_key("fixture", "partial-leak", "window.v1");
        let phases = [0.10, 0.20, 0.30, 0.40, 0.50, 0.60];
        let mut result = None;
        for (index, phase) in phases.into_iter().enumerate() {
            let now = reset_at - duration + (phase * duration as f64) as i64;
            let used = if index < 3 {
                phase * 80.0
            } else {
                phase * 80.0 + 30.0
            };
            result = Some(
                record_observations_at_path_and_evaluate(
                    std::slice::from_ref(&key),
                    &[observation(key.clone(), reset_at, used, duration)],
                    now,
                    &path,
                )
                .unwrap()[0]
                    .as_ref()
                    .unwrap()
                    .clone(),
            );
        }
        assert!(result.unwrap().1.is_none());

        let mut series = read_store(&path).series.remove(0);
        series.samples.push(quota_sample(
            reset_at,
            2 * duration,
            0.75,
            60.0,
            SampleOrigin::LiveV3,
        ));
        let before = series.samples.len();
        let (outcome, mutated) = apply_known_duration(
            &mut series,
            reset_at,
            duration,
            DurationSource::Provider,
            56.0,
            reset_at - duration * 4 / 10,
        );
        assert!(mutated);
        assert!(matches!(outcome, HistoryOutcome::Ready { .. }));
        assert!(series.samples.len() < before);
        assert!(series.samples.iter().all(|sample| {
            !is_active_group_sample(reset_at, sample) || sample.duration_seconds == duration
        }));
        assert!(!series.samples.iter().any(|sample| {
            is_active_group_sample(reset_at, sample) && sample.duration_seconds == 2 * duration
        }));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stale_partial_quality_cannot_rescue_or_pollute_current_transaction() {
        let duration = DAY;
        let current_reset = 42_000_000_000_i64 + duration;
        let now = current_reset - duration * 4 / 10;
        let phases = [0.10, 0.20, 0.30, 0.40, 0.50, 0.60];
        let key = test_key("fixture", "stale-isolation", "window.v1");
        let make_samples = |reset_at: i64, jagged: bool| {
            phases
                .iter()
                .enumerate()
                .map(|(index, phase)| {
                    let used = if jagged && index >= 3 {
                        phase * 80.0 + 30.0
                    } else {
                        phase * 80.0
                    };
                    quota_sample(reset_at, duration, *phase, used, SampleOrigin::LiveV3)
                })
                .collect::<Vec<_>>()
        };
        for (label, stale_jagged, current_jagged, expect_pace) in [
            ("stale-high-current-low", false, true, false),
            ("stale-low-current-high", true, false, true),
        ] {
            let (directory, path) = temp_path(label);
            let stale_reset = current_reset - 2 * duration;
            let mut samples = make_samples(stale_reset, stale_jagged);
            samples.extend(make_samples(current_reset, current_jagged));
            let store = Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![SeriesState {
                    provider_id: key.provider_id.clone(),
                    account_scope: key.account_scope.clone(),
                    window_key: key.window_key.clone(),
                    active_reset_at: Some(current_reset),
                    last_activity_at: now,
                    rollover: Some(ObservedState::Watching {
                        reset_at: current_reset,
                        first_seen_at: now,
                        last_seen_at: now,
                        consecutive_count: 1,
                    }),
                    samples,
                }],
            };
            fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
            let results = record_observations_at_path_and_evaluate(
                std::slice::from_ref(&key),
                &[observation(key.clone(), current_reset, 48.0, duration)],
                now,
                &path,
            )
            .unwrap();
            let (_, pace, complete_cycles) = results[0].as_ref().unwrap();
            assert_eq!(
                *complete_cycles, 0,
                "{label} must not count stale partial history"
            );
            assert_eq!(pace.is_some(), expect_pace, "{label} current-only result");
            let persisted = read_store(&path);
            // The stale group stops at phase 0.60, so `has_end` refuses it and
            // it can never be modelled. It used to be deleted for that, which
            // is how #370 erased a window that had been sampled for days the
            // moment a write outage stopped its tail arriving. It is kept now,
            // and the two assertions above are what prove keeping it is safe:
            // `complete_cycles` is still 0 and the pace verdict is unchanged,
            // so the record persists without reaching the model.
            //
            // The stale group is identified as "not the current one" rather
            // than by recomputing its reset. `normalize_reset(stale_reset,
            // duration)` names a value no stored sample carries, so the
            // assertion this replaces — `!any(reset == that value)` — was
            // comparing against nothing and would have passed whatever
            // retention did with the group.
            let current_group = normalize_reset(current_reset, duration);
            let (current_kept, stale_kept): (Vec<_>, Vec<_>) =
                persisted.series[0].samples.iter().partition(|sample| {
                    normalize_reset(sample.reset_at, sample.duration_seconds) == current_group
                });
            assert_eq!(
                stale_kept.len(),
                phases.len(),
                "{label} must keep the stale partial as a record"
            );
            assert_eq!(
                current_kept.len(),
                phases.len(),
                "{label} control: the current group is present too, so the count \
                 above is a retention result and not a store holding one group"
            );
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn mixed_duration_complete_group_is_retained_but_not_fit_eligible() {
        let duration = DAY;
        let reset_at = 22_000_000 + duration;
        let now = reset_at + 1;
        let mixed = [DAY, 2 * DAY, DAY, 2 * DAY, DAY, 2 * DAY, DAY, 2 * DAY]
            .into_iter()
            .enumerate()
            .map(|(index, duration)| {
                quota_sample(
                    reset_at,
                    duration,
                    [0.01, 0.10, 0.25, 0.40, 0.60, 0.75, 0.90, 0.99][index],
                    80.0 * [0.01, 0.10, 0.25, 0.40, 0.60, 0.75, 0.90, 0.99][index],
                    SampleOrigin::LiveV3,
                )
            })
            .collect::<Vec<_>>();
        assert!(
            retention_cycle_descriptor(normalize_reset(reset_at, duration), &mixed, now).is_some()
        );
        assert!(cycle_profile(normalize_reset(reset_at, duration), &mixed, now).is_none());

        let key = test_key("fixture", "mixed", "window.v1");
        let mut series = SeriesState {
            provider_id: key.provider_id.clone(),
            account_scope: key.account_scope.clone(),
            window_key: key.window_key.clone(),
            active_reset_at: Some(now + duration),
            last_activity_at: now,
            rollover: None,
            samples: mixed.clone(),
        };
        retain_series(&mut series, now);
        assert_eq!(series.samples.len(), mixed.len());
        assert!(historical_cycles(&series, now + duration, now).is_empty());
    }

    #[test]
    fn completed_fit_holdouts_cover_smooth_jagged_and_loco_conflict_cases() {
        let phases = [0.01, 0.10, 0.25, 0.40, 0.60, 0.75, 0.90, 0.99];
        let smooth = line_fit_points(80.0, &phases);
        let single = fit_completed_cycles(&[FitCycleInput {
            recency_weight: 1.0,
            points: smooth.clone(),
        }])
        .expect("single smooth LOBO fit");
        assert!(single.overall_rmse <= EXPECTED_FIT_RMSE_PP);
        assert!(fit_quality(single.overall_rmse).is_some());

        let jagged = phases
            .iter()
            .enumerate()
            .map(|(index, phase)| FitPoint {
                phase: *phase,
                bucket: index,
                used_percent: if index == phases.len() - 1 {
                    100.0
                } else {
                    80.0 * phase
                },
            })
            .collect::<Vec<_>>();
        let jagged_fit = fit_completed_cycles(&[FitCycleInput {
            recency_weight: 1.0,
            points: jagged.clone(),
        }])
        .expect("single jagged fit");
        assert!(interpolate_curve(&jagged_fit.historical_curve, 0.99) > 95.0);
        assert!(jagged_fit.overall_rmse > EXPECTED_FIT_RMSE_PP);
        assert!(fit_quality(jagged_fit.overall_rmse).is_none());

        let agree = fit_completed_cycles(&[
            FitCycleInput {
                recency_weight: 3.0,
                points: smooth.clone(),
            },
            FitCycleInput {
                recency_weight: 1.0,
                points: smooth.clone(),
            },
        ])
        .expect("two agreeing cycles");
        assert!(agree.overall_rmse <= EXPECTED_FIT_RMSE_PP);

        let conflict = fit_completed_cycles(&[
            FitCycleInput {
                recency_weight: 9.0,
                points: line_fit_points(40.0, &phases),
            },
            FitCycleInput {
                recency_weight: 1.0,
                points: line_fit_points(100.0, &phases),
            },
        ])
        .expect("two conflicting cycles");
        assert!(conflict.overall_rmse > EXPECTED_FIT_RMSE_PP);
        assert!(fit_quality(conflict.overall_rmse).is_none());

        let weighted = aggregate_weighted_rms(&[(1.0, 9.0), (100.0, 1.0)]).unwrap();
        let wrong_unweighted = ((1.0_f64 + 100.0) / 2.0).sqrt();
        assert!((weighted - 10.9_f64.sqrt()).abs() < 1e-12);
        assert!(fit_quality(weighted).is_some());
        assert!(fit_quality(wrong_unweighted).is_none());
    }

    #[test]
    fn partial_projection_covers_beta_actual_and_crossing_boundaries() {
        let phases = [0.10, 0.20, 0.30, 0.40, 0.50, 0.60, 0.70, 0.80];
        for beta in [80.0, 100.0, 120.0] {
            let fit =
                fit_partial_current(&line_fit_points(beta, &phases)).expect("linear partial fit");
            assert!((fit.beta - beta).abs() < 1e-9, "beta={beta}");
            assert!(fit.walk_forward_rmse <= EXPECTED_FIT_RMSE_PP, "beta={beta}");
        }

        let duration = DAY;
        let reset_at = 43_000_000_000_i64 + duration;
        let key = test_key("fixture", "partial-boundaries", "window.v1");
        let series = current_series(&key, reset_at, duration, &phases, 80.0);
        let now = reset_at - duration + (0.80 * duration as f64) as i64;
        let normalized = normalize_reset(reset_at, duration);
        let low = evaluate_partial_projection(&series, normalized, reset_at, duration, 20.0, now)
            .expect("low actual projection");
        assert!(low.eta_seconds.is_none());
        assert!(low.will_last_to_reset);

        let high = evaluate_partial_projection(&series, normalized, reset_at, duration, 95.0, now)
            .expect("high actual projection");
        assert_eq!(low.expected_percent, high.expected_percent);
        assert!(low.run_out_probability.is_none());
        assert!(high.run_out_probability.is_none());
        assert!(high.eta_seconds.is_some());
        assert!(!high.will_last_to_reset);
        assert!(high.eta_seconds.unwrap() > 0.0);

        let exhausted =
            evaluate_partial_projection(&series, normalized, reset_at, duration, 100.0, now)
                .expect("exhausted fact override");
        assert_eq!(exhausted.eta_seconds, Some(0.0));
        assert!(!exhausted.will_last_to_reset);
        assert_eq!(exhausted.run_out_probability, Some(1.0));
    }

    #[test]
    fn fit_and_projection_are_exactly_permutation_invariant() {
        let phases = [0.10, 0.20, 0.30, 0.40, 0.50, 0.60, 0.70, 0.80];
        let first = line_fit_points(80.0, &phases);
        let second = line_fit_points(90.0, &phases);
        let ordered = fit_completed_cycles(&[
            FitCycleInput {
                recency_weight: 1.0,
                points: first.clone(),
            },
            FitCycleInput {
                recency_weight: 0.5,
                points: second.clone(),
            },
        ])
        .expect("ordered completed fit");
        let mut reversed_first = first.clone();
        reversed_first.reverse();
        let mut reversed_second = second.clone();
        reversed_second.reverse();
        let permuted = fit_completed_cycles(&[
            FitCycleInput {
                recency_weight: 0.5,
                points: reversed_second,
            },
            FitCycleInput {
                recency_weight: 1.0,
                points: reversed_first,
            },
        ])
        .expect("permuted completed fit");
        assert_eq!(ordered.historical_curve, permuted.historical_curve);
        assert_eq!(ordered.overall_rmse, permuted.overall_rmse);
        assert_eq!(ordered.tail_rmse, permuted.tail_rmse);
        assert_eq!(ordered.tail_cycle_count, permuted.tail_cycle_count);
        assert_eq!(ordered.total_weight, permuted.total_weight);

        let duration = DAY;
        let reset_at = 51_000_000_000_i64 + duration;
        let key = test_key("fixture", "permutation", "window.v1");
        let mut first_series = current_series(&key, reset_at, duration, &phases, 80.0);
        let mut second_series = first_series.clone();
        second_series.samples.reverse();
        let now = reset_at - duration + (0.80 * duration as f64) as i64;
        let ordered_pace = evaluate_partial_projection(
            &first_series,
            normalize_reset(reset_at, duration),
            reset_at,
            duration,
            70.0,
            now,
        )
        .expect("ordered partial projection");
        first_series.samples.reverse();
        let permuted_pace = evaluate_partial_projection(
            &second_series,
            normalize_reset(reset_at, duration),
            reset_at,
            duration,
            70.0,
            now,
        )
        .expect("permuted partial projection");
        assert_eq!(ordered_pace, permuted_pace);
    }

    #[test]
    fn completed_tail_quality_controls_risk_but_exhausted_overrides_it() {
        let duration = 2 * DAY;
        let current_reset = 50_000_000_000_i64 + duration;
        let now = current_reset - duration / 2;
        let phases = [0.10, 0.30, 0.50, 0.70, 0.90];
        let points = line_fit_points(80.0, &phases);
        let cycles = (0..6)
            .map(|index| {
                let reset_at = current_reset - (2 * index as i64 + 1) * duration;
                CycleProfile {
                    reset_at,
                    duration_seconds: duration,
                    cycle_started_at: reset_at - duration,
                    points: points.clone(),
                    curve: reconstruct_fit_curve(&points),
                }
            })
            .collect::<Vec<_>>();
        let weighted = cycles.iter().map(|cycle| (cycle, 1.0)).collect::<Vec<_>>();
        let computed_fit = fit_completed_cycles(
            &cycles
                .iter()
                .map(|cycle| FitCycleInput {
                    recency_weight: 1.0,
                    points: cycle.points.clone(),
                })
                .collect::<Vec<_>>(),
        )
        .expect("computed tail fit");
        assert_eq!(computed_fit.tail_cycle_count, 0);
        let historical_curve = (0..GRID_POINT_COUNT)
            .map(|index| 100.0 * index as f64 / (GRID_POINT_COUNT - 1) as f64)
            .collect::<Vec<_>>();
        let make_fit = |tail_rmse, tail_cycle_count| CompletedFitResult {
            historical_curve: historical_curve.clone(),
            overall_rmse: 0.0,
            tail_rmse,
            tail_cycle_count,
            total_weight: 6.0,
        };
        let insufficient_tail = evaluate_completed_projection(
            &cycles,
            &weighted,
            computed_fit.clone(),
            1.0,
            current_reset,
            duration,
            50.0,
            now,
        )
        .expect("overall fit with insufficient tail");
        assert!(insufficient_tail.run_out_probability.is_none());

        let missing_tail_cycle = evaluate_completed_projection(
            &cycles,
            &weighted,
            make_fit(Some(EXPECTED_FIT_RMSE_PP), 5),
            1.0,
            current_reset,
            duration,
            50.0,
            now,
        )
        .expect("overall fit with one tail-unvalidated cycle");
        assert!(missing_tail_cycle.run_out_probability.is_none());

        let exact_tail = evaluate_completed_projection(
            &cycles,
            &weighted,
            make_fit(Some(EXPECTED_FIT_RMSE_PP), 6),
            1.0,
            current_reset,
            duration,
            50.0,
            now,
        )
        .expect("exact tail threshold");
        assert!(exact_tail.run_out_probability.is_some());

        let over_tail = evaluate_completed_projection(
            &cycles,
            &weighted,
            make_fit(Some(EXPECTED_FIT_RMSE_PP + 2.0 * EPSILON), 6),
            1.0,
            current_reset,
            duration,
            50.0,
            now,
        )
        .expect("over-threshold tail still returns pace");
        assert!(over_tail.run_out_probability.is_none());

        let exhausted = evaluate_completed_projection(
            &cycles,
            &weighted,
            computed_fit,
            1.0,
            current_reset,
            duration,
            100.0,
            now,
        )
        .expect("exhausted fact override");
        assert_eq!(exhausted.run_out_probability, Some(1.0));
        assert_eq!(exhausted.eta_seconds, Some(0.0));
        assert!(!exhausted.will_last_to_reset);
    }

    #[test]
    fn mixed_duration_retention_keeps_slots_bounded_and_the_fit_unchanged() {
        let duration = 5 * HOUR;
        let current_reset = (53_000_000_000_i64 + duration + 899).div_euclid(900) * 900;
        let now = current_reset - 60;
        let key = test_key("fixture", "mixed-retention", "window.v1");
        let phases = (0..PHASE_BUCKET_COUNT)
            .map(|bucket| (bucket as f64 + 0.25) / PHASE_BUCKET_COUNT as f64)
            .collect::<Vec<_>>();
        let make_cycle = |reset_at: i64, mixed: bool| {
            phases
                .iter()
                .enumerate()
                .map(|(bucket, phase)| {
                    let sample_duration = if mixed && bucket % 2 == 0 {
                        2 * duration
                    } else {
                        duration
                    };
                    quota_sample(
                        reset_at,
                        sample_duration,
                        *phase,
                        (*phase * 80.0).max(0.1),
                        SampleOrigin::LiveV3,
                    )
                })
                .collect::<Vec<_>>()
        };
        let build_series = |with_mixed: bool, include_old: bool| {
            let mut samples = Vec::new();
            let first_offset = if include_old { 1 } else { 2 };
            for offset in first_offset..=128 {
                samples.extend(make_cycle(
                    current_reset - offset as i64 * duration,
                    with_mixed && offset == 1,
                ));
            }
            if with_mixed && !include_old {
                samples.extend(make_cycle(current_reset - duration, true));
            }
            samples.extend(make_cycle(current_reset, false));
            SeriesState {
                provider_id: key.provider_id.clone(),
                account_scope: key.account_scope.clone(),
                window_key: key.window_key.clone(),
                active_reset_at: Some(current_reset),
                last_activity_at: now,
                rollover: Some(ObservedState::Watching {
                    reset_at: current_reset,
                    first_seen_at: now,
                    last_seen_at: now,
                    consecutive_count: 1,
                }),
                samples,
            }
        };

        let mut control_series = build_series(false, false);
        let mut mixed_series = build_series(true, false);
        retain_series(&mut control_series, now);
        retain_series(&mut mixed_series, now);
        let control_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![control_series],
        };
        let mixed_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![mixed_series],
        };
        let control = calculate_target(&control_store, &key, current_reset, duration, 79.0, now);
        let mixed = calculate_target(&mixed_store, &key, current_reset, duration, 79.0, now);
        assert_eq!(control.complete_cycles, mixed.complete_cycles);
        assert_eq!(control.pace, mixed.pace);
        assert_eq!(mixed.complete_cycles, 127);
        let mixed_groups = grouped_samples(&mixed_store.series[0].samples);
        let mixed_reset = normalize_reset(current_reset - duration, duration);
        assert!(cycle_profile(mixed_reset, mixed_groups.get(&mixed_reset).unwrap(), now).is_none());

        let mut overfull = build_series(true, true);
        overfull
            .samples
            .extend(make_cycle(current_reset - 129 * duration, false));
        retain_series(&mut overfull, now);
        assert_eq!(
            grouped_samples(&overfull.samples).len(),
            RETENTION_MAX_CYCLES + 1
        );
        assert!(overfull.samples.len() <= (RETENTION_MAX_CYCLES + 1) * PHASE_BUCKET_COUNT);
        assert!(!overfull.samples.iter().any(|sample| {
            normalize_reset(sample.reset_at, duration)
                == normalize_reset(current_reset - 129 * duration, duration)
        }));
        assert!(overfull.samples.iter().any(|sample| {
            normalize_reset(sample.reset_at, duration)
                == normalize_reset(current_reset - duration, duration)
        }));
    }

    #[test]
    fn target_calculation_isolated_from_unrelated_series_contents_and_order() {
        let duration = 5 * HOUR;
        let current_reset = 52_000_000_000_i64 + duration;
        let now = current_reset - duration / 2;
        let target_key = test_key("fixture", "target", "window.v1");
        let target = seeded_series(
            &target_key.provider_id,
            &target_key.account_scope,
            &target_key.window_key,
            current_reset,
            duration,
            5,
        );
        let make_unrelated = |rich: bool| {
            (0..32)
                .map(|index| {
                    let key = test_key("fixture", format!("unrelated-{index:03}"), "window.v1");
                    let samples = if rich {
                        (1..=4)
                            .flat_map(|offset| {
                                complete_cycle(
                                    current_reset - offset as i64 * duration,
                                    duration,
                                    95.0,
                                )
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    SeriesState {
                        provider_id: key.provider_id,
                        account_scope: key.account_scope,
                        window_key: key.window_key,
                        active_reset_at: None,
                        last_activity_at: now,
                        rollover: None,
                        samples,
                    }
                })
                .collect::<Vec<_>>()
        };
        let mut before = make_unrelated(false);
        before.push(target.clone());
        let mut after = vec![target];
        after.extend(make_unrelated(true));
        let before_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: before,
        };
        let after_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: after,
        };
        let before_result = calculate_target(
            &before_store,
            &target_key,
            current_reset,
            duration,
            60.0,
            now,
        );
        let after_result = calculate_target(
            &after_store,
            &target_key,
            current_reset,
            duration,
            60.0,
            now,
        );
        assert_eq!(before_result.complete_cycles, after_result.complete_cycles);
        assert_eq!(before_result.pace, after_result.pace);
        assert!(before_result.pace.is_some());
    }

    #[test]
    fn migration_counts_rejected_legacy_samples() {
        let (directory, v3_path) = temp_path("migration-rejected-sample");
        let v2_path = directory.join(LEGACY_V2_FILE_NAME);
        let now = 6_500_000_000_i64;
        let duration = 10_080 * 60;
        let reset = now - 2 * duration;
        fs::write(
            &v2_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "schemaVersion": 2,
                "samples": [{
                    "accountKey": "acct",
                    "resetsAt": reset,
                    "windowMinutes": 10080,
                    "usedPercent": 150.0,
                    "sampledAt": reset - duration
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let outcome = migrate_codex_v2_at_paths(
            "acct",
            &HistoryScope::for_test("scope"),
            now,
            &v2_path,
            &v3_path,
        )
        .unwrap();
        assert_eq!(outcome.imported_samples, 0);
        assert_eq!(
            outcome.skipped_samples, 1,
            "the rejected legacy sample was not counted as skipped"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cache_read_series_ten_consecutive_calls_parse_once() {
        let (directory, path) = temp_path("cache-ten-reads");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let now = 50_000_000;
        let reset = now + 7 * DAY;
        let key_a = key("acct-a");
        let key_b = key("acct-b");

        // Populate store through a cached write transaction.
        reset_parse_call_count();
        let results = record_observations_at_path_and_evaluate_with_cache(
            &[key_a.clone(), key_b.clone()],
            &[
                observation(key_a.clone(), reset, 12.0, 7 * DAY),
                observation(key_b.clone(), reset, 34.0, 7 * DAY),
            ],
            now,
            &path,
            StorageMode::Generic,
            || now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(results.len(), 2);
        assert!(
            cache.lock().unwrap().is_none(),
            "mutating save must leave cache empty until the next verified disk load"
        );

        // 10 consecutive reads across both keys must parse once on the first read and hit cache for the remaining 9.
        reset_parse_call_count();
        for i in 0..10 {
            let target_key = if i % 2 == 0 { &key_a } else { &key_b };
            let expected = if i % 2 == 0 { 12.0 } else { 34.0 };
            let state = read_series_at_path_with_cache(
                StorageMode::Generic,
                target_key,
                &path,
                now,
                &cache,
                verified_file_fingerprint,
            )
            .unwrap()
            .unwrap();
            assert_eq!(state.samples.len(), 1);
            assert_eq!(state.samples[0].used_percent, expected);
        }
        assert_eq!(
            parse_call_count(),
            1,
            "10 consecutive read_series calls on unchanged file must parse JSON only once"
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cache_hit_clock_rollback_repairs_without_serialize_error_or_overwriting_base() {
        let (directory, path) = temp_path("cache-clock-rollback");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let t1 = 51_000_000;
        let t2 = t1 + 4 * HOUR;
        let reset = t2 + 5 * DAY;
        let target_key = key("clock-rollback");

        let early_sample = QuotaSample {
            reset_at: normalize_sample_reset(reset, 7 * DAY, t1 - HOUR),
            duration_seconds: 7 * DAY,
            duration_source: DurationSource::Provider,
            used_percent: 15.0,
            sampled_at: t1 - HOUR,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        let later_sample = QuotaSample {
            reset_at: normalize_sample_reset(reset, 7 * DAY, t2),
            duration_seconds: 7 * DAY,
            duration_source: DurationSource::Provider,
            used_percent: 25.0,
            sampled_at: t2,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        assert_ne!(sample_key(&early_sample), sample_key(&later_sample));
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: target_key.provider_id.clone(),
                account_scope: target_key.account_scope.clone(),
                window_key: target_key.window_key.clone(),
                active_reset_at: Some(reset),
                last_activity_at: t2,
                rollover: None,
                samples: vec![early_sample.clone(), later_sample.clone()],
            }],
        };
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        // Warm cache at T2 (clock valid).
        reset_parse_call_count();
        let at_t2 = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            t2,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 1);
        assert_eq!(at_t2.samples.len(), 2);
        assert_eq!(at_t2.last_activity_at, t2);

        // Clock rolls back to T1 < T2: cache hit must run repair_store_at without reparsing
        // and without mutating the cached pre-clock-repair base.
        let at_t1 = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            t1,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 1, "clock-rollback read must hit cache");
        assert_eq!(at_t1.samples, vec![early_sample.clone()]);
        assert!(at_t1.last_activity_at <= t1);

        // Reading at T2 again proves the cached pre-clock-repair base was NOT overwritten.
        let at_t2_again = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            t2,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 1);
        assert_eq!(at_t2_again.samples.len(), 2);
        assert_eq!(at_t2_again.last_activity_at, t2);

        // Write transaction at T1 < T2 on cache hit must repair rather than return Serialize.
        let write_results = record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&target_key),
            &[observation(target_key.clone(), reset, 30.0, 7 * DAY)],
            t1,
            &path,
            StorageMode::Generic,
            || t1,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .expect("clock rollback on cached write transaction must repair, not return Serialize");
        assert_eq!(
            parse_call_count(),
            1,
            "write transaction must reuse cached pre-clock-repair store"
        );
        assert!(matches!(
            write_results[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));
        let on_disk = read_store(&path);
        assert!(validate_store_at(&on_disk, t1));
        assert_eq!(on_disk.series[0].samples.len(), 2);
        assert!(on_disk.series[0]
            .samples
            .iter()
            .all(|sample| sample.sampled_at <= t1));

        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cache_hit_preserves_dropped_on_load_for_subsequent_noop_write_back() {
        let (directory, path) = temp_path("cache-dropped-on-load");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let now = 52_000_000;
        let reset = now + 3 * HOUR;
        let duration_seconds = 5 * HOUR;
        let target_key = test_key("claude", "acct", "session.v1");

        let first = quota_sample(reset, duration_seconds, 0.20, 30.0, SampleOrigin::LiveV3);
        let second = QuotaSample {
            sampled_at: first.sampled_at + 10,
            used_percent: 31.0,
            ..first.clone()
        };
        assert_eq!(sample_key(&first), sample_key(&second));
        let raw_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: target_key.provider_id.clone(),
                account_scope: target_key.account_scope.clone(),
                window_key: target_key.window_key.clone(),
                active_reset_at: Some(reset),
                last_activity_at: second.sampled_at,
                rollover: None,
                samples: vec![first, second.clone()],
            }],
        };
        assert!(!validate_store(&raw_store));
        fs::write(&path, serde_json::to_vec_pretty(&raw_store).unwrap()).unwrap();

        // First read parses & caches with `dropped_on_load == true`; second read hits cache.
        reset_parse_call_count();
        reset_save_call_count();
        for _ in 0..2 {
            let state = read_series_at_path_with_cache(
                StorageMode::Generic,
                &target_key,
                &path,
                now,
                &cache,
                verified_file_fingerprint,
            )
            .unwrap()
            .unwrap();
            assert_eq!(state.samples, vec![second.clone()]);
        }
        assert_eq!(parse_call_count(), 1);
        assert_eq!(save_call_count(), 0);

        // No-op write transaction hitting the cached entry must still write back housekeeping.
        with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            now,
            || now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
            |_store, _mutated| Ok(()),
        )
        .unwrap();
        assert_eq!(parse_call_count(), 1);
        assert_eq!(
            save_call_count(),
            1,
            "dropped_on_load from cached read must trigger housekeeping write-back"
        );
        assert_eq!(read_store(&path).series[0].samples, vec![second]);
        assert!(
            cache.lock().unwrap().is_none(),
            "housekeeping write-back must leave cache empty until the next verified disk load"
        );

        // Second no-op write transaction reloads the clean file once, populates cache with
        // `dropped_on_load == false`, and skips saving.
        with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            now,
            || now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
            |_store, _mutated| Ok(()),
        )
        .unwrap();
        assert_eq!(parse_call_count(), 2);
        assert_eq!(
            save_call_count(),
            1,
            "clean post-writeback store must not be rewritten"
        );

        // Third no-op write transaction hits the clean cache with 0 additional parses and 0 saves.
        with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            now,
            || now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
            |_store, _mutated| Ok(()),
        )
        .unwrap();
        assert_eq!(parse_call_count(), 2);
        assert_eq!(save_call_count(), 1);

        fs::remove_dir_all(directory).unwrap();
    }

    /// What the quota polls of a running app do to one history file.
    #[cfg(unix)]
    mod unsaved_changes {
        use super::*;

        struct App {
            directory: PathBuf,
            path: PathBuf,
            cache: Mutex<Option<CachedHistoryStore>>,
            start: i64,
        }

        impl App {
            /// A file with one reading, and a poll's cache not filled yet.
            fn new(name: &str) -> Self {
                let (directory, path) = temp_path(name);
                let app = Self {
                    directory,
                    path,
                    cache: Mutex::new(None),
                    start: 61_000_000,
                };
                app.poll(0, 1.0).unwrap();
                assert_eq!(app.saved(), [1.0], "the first poll makes the file");
                app
            }

            fn key() -> SeriesKey {
                test_key("claude", "acct", "session.v1")
            }

            fn poll_saving(
                &self,
                after: i64,
                used: f64,
                save: impl FnOnce(&Path, &mut Store) -> io::Result<()>,
            ) -> Result<(), HistoryError> {
                let now = self.start + after;
                let reset_at = self.start + 5 * HOUR;
                let batch = ObservationBatchEntry {
                    emitted_active_keys: vec![Self::key()],
                    observations: vec![QuotaObservation {
                        key: Self::key(),
                        reset_at: Some(reset_at),
                        used_percent: used,
                        provider: Some(DurationEvidence::provider(reset_at, 5 * HOUR)),
                        contract: None,
                    }],
                    now,
                };
                record_observation_batches_at_path_and_evaluate_with_wait(
                    &[batch],
                    &self.path,
                    StorageMode::Generic,
                    || now,
                    &self.cache,
                    verified_file_fingerprint,
                    save,
                    Saving::Later,
                )
                .map(|_| ())
            }

            fn poll(&self, after: i64, used: f64) -> Result<(), HistoryError> {
                self.poll_saving(after, used, |path, store| {
                    save_store_atomic_with_mode(StorageMode::Generic, path, store)
                })
            }

            fn quit(&self, after: i64) -> Result<(), HistoryError> {
                self.save_unsaved(|| self.start + after, false)
            }

            fn save_unsaved(
                &self,
                clock: impl Fn() -> i64,
                only_overdue: bool,
            ) -> Result<(), HistoryError> {
                save_unsaved_history_at_path(
                    StorageMode::Generic,
                    &self.path,
                    clock,
                    only_overdue,
                    &self.cache,
                    verified_file_fingerprint,
                )
            }

            /// Another transaction of the app, such as the v2 import.
            fn transaction(
                &self,
                after: i64,
                save: impl FnOnce(&Path, &mut Store) -> io::Result<()>,
                body: impl FnOnce(&mut Store, &mut bool) -> Result<(), HistoryError>,
            ) -> Result<(), HistoryError> {
                with_locked_transaction_with_cache(
                    StorageMode::Generic,
                    &self.path,
                    self.start + after,
                    || self.start + after,
                    &self.cache,
                    verified_file_fingerprint,
                    save,
                    body,
                )
            }

            fn quit_with_a_full_disk(&self, after: i64) -> Result<(), HistoryError> {
                with_locked_transaction_with_cache_and_span(
                    StorageMode::Generic,
                    &self.path,
                    self.start + after,
                    self.start + after,
                    || self.start + after,
                    &self.cache,
                    verified_file_fingerprint,
                    full_disk,
                    Saving::All,
                    |_, _| Ok(()),
                )
            }

            /// How long the oldest change has been waiting.
            fn waited(&self, after: i64) -> Option<i64> {
                let cached = self.cache.lock().unwrap();
                let since = cached.as_ref().and_then(|cached| cached.unsaved_since);
                since.map(|since| self.start + after - since)
            }

            /// The readings in the file.
            fn saved(&self) -> Vec<f64> {
                let store = read_store(&self.path);
                let samples = store.series.iter().flat_map(|series| &series.samples);
                samples.map(|sample| sample.used_percent).collect()
            }

            /// The readings a chart gets.
            fn seen(&self, after: i64) -> Vec<f64> {
                let series = read_series_at_path_with_cache(
                    StorageMode::Generic,
                    &Self::key(),
                    &self.path,
                    self.start + after,
                    &self.cache,
                    verified_file_fingerprint,
                );
                let samples = series.unwrap().unwrap().samples;
                samples.iter().map(|sample| sample.used_percent).collect()
            }
        }

        impl Drop for App {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.directory);
            }
        }

        fn to_disk(path: &Path, store: &mut Store) -> io::Result<()> {
            save_store_atomic_with_mode(StorageMode::Generic, path, store)
        }

        fn no_save(_: &Path, _: &mut Store) -> io::Result<()> {
            panic!("there is nothing to save")
        }

        fn full_disk(_: &Path, _: &mut Store) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::StorageFull))
        }

        #[test]
        fn polls_save_once_in_a_quarter_of_an_hour_and_charts_see_every_reading() {
            const EVERY: i64 = 300;
            let app = App::new("unsaved-interval");
            reset_save_call_count();
            for poll in 1..=12 {
                let reading = 1.0 + poll as f64;
                app.poll(poll * EVERY, reading).unwrap();
                assert_eq!(app.seen(poll * EVERY).last(), Some(&reading));
                let by_the_next_poll = app.waited(poll * EVERY).unwrap_or(0) + EVERY;
                assert!(by_the_next_poll <= 15 * 60, "{by_the_next_poll} s");
            }
            assert_eq!(save_call_count(), 3);
        }

        #[test]
        fn a_poll_without_a_reading_saves_what_has_waited_long_enough() {
            let app = App::new("unsaved-overdue");
            app.poll(600, 2.0).unwrap();
            app.save_unsaved(|| app.start + 900, true).unwrap();
            assert_eq!(app.saved(), [1.0]);
            app.save_unsaved(|| app.start + 1_500, true).unwrap();
            assert_eq!(app.saved(), [1.0, 2.0]);
        }

        /// The v2 import runs at every Codex poll and mostly finds nothing new.
        #[test]
        fn another_transaction_saves_only_if_it_changes_something() {
            let app = App::new("unsaved-import");
            app.poll(600, 2.0).unwrap();
            app.transaction(700, no_save, |_, _| Ok(())).unwrap();
            assert_eq!(app.saved(), [1.0]);
            assert_eq!(app.seen(700), [1.0, 2.0]);
            app.transaction(800, to_disk, |store, mutated| {
                store.series[0].last_activity_at += 1;
                *mutated = true;
                Ok(())
            })
            .unwrap();
            assert_eq!(app.saved(), [1.0, 2.0]);
            assert_eq!(app.waited(800), None);
        }

        #[test]
        fn quitting_saves_what_is_only_in_memory() {
            let app = App::new("unsaved-quit");
            app.poll(600, 2.0).unwrap();
            assert_eq!(app.saved(), [1.0]);
            app.quit(601).unwrap();
            assert_eq!(app.saved(), [1.0, 2.0]);
            // Nothing is left to save.
            reset_save_call_count();
            app.quit(602).unwrap();
            assert_eq!(save_call_count(), 0);
        }

        /// A poll can record while the exit waits for the lock.
        #[test]
        fn quitting_keeps_a_reading_taken_after_it_began() {
            let app = App::new("unsaved-quit-race");
            app.poll(600, 2.0).unwrap();
            let reads = std::cell::Cell::new(0);
            let clock = || app.start + [599, 601][reads.replace(1)];
            app.save_unsaved(clock, false).unwrap();
            assert_eq!(app.saved(), [1.0, 2.0]);
        }

        #[test]
        fn a_poll_that_fails_keeps_the_unsaved_readings_of_earlier_ones() {
            let app = App::new("unsaved-failures");
            app.poll(600, 2.0).unwrap();
            // The disk is full when the quarter hour is over.
            let failed = app.poll_saving(1_500, 3.0, full_disk);
            assert_eq!(failed, Err(HistoryError::AtomicSave));
            assert_eq!(app.saved(), [1.0]);
            assert_eq!(app.seen(1_500), [1.0, 2.0, 3.0]);
            // It still is when the app quits, which is told.
            let failed = app.quit_with_a_full_disk(1_550);
            assert_eq!(failed, Err(HistoryError::AtomicSave));
            // The change itself fails.
            let failed = app.transaction(1_600, no_save, |store, _| {
                store.series.clear();
                Err(HistoryError::StoreCapacity)
            });
            assert_eq!(failed, Err(HistoryError::StoreCapacity));
            assert_eq!(app.seen(1_600), [1.0, 2.0, 3.0]);
            // There is room again.
            app.poll(2_000, 4.0).unwrap();
            assert_eq!(app.saved(), [1.0, 2.0, 3.0, 4.0]);
        }

        #[test]
        fn a_file_that_another_process_wrote_wins() {
            let app = App::new("unsaved-other-process");
            app.poll(600, 2.0).unwrap();
            let mut other = read_store(&app.path);
            other.series[0].samples[0].used_percent = 1.5;
            save_store_atomic_with_mode(StorageMode::Generic, &app.path, &mut other).unwrap();
            assert_eq!(app.seen(700), [1.5]);
            app.quit(701).unwrap();
            assert_eq!(app.saved(), [1.5]);
        }

        /// A clock set back must not stretch the wait.
        #[test]
        fn a_clock_that_went_back_ends_the_wait() {
            let app = App::new("unsaved-clock");
            app.poll(600, 2.0).unwrap();
            app.poll(590, 2.0).unwrap();
            assert_eq!(app.waited(590), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn cache_clears_on_body_err_failed_save_noop_custom_save_and_panic_poison_recovery() {
        let (directory, path) = temp_path("cache-tx-errors-and-poison");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let now = 53_000_000;
        let reset = now + 7 * DAY;
        let target_key = key("tx-safety");

        record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&target_key),
            &[observation(target_key.clone(), reset, 11.0, 7 * DAY)],
            now,
            &path,
            StorageMode::Generic,
            || now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        // Warm cache from disk cleanly.
        *cache.lock().unwrap() = None;
        reset_parse_call_count();
        let initial = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 1);
        assert_eq!(initial.samples[0].used_percent, 11.0);

        // 1) Body mutates store then returns Err -> cache must be cleared, next read reloads disk.
        let body_err: Result<(), HistoryError> = with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            now,
            || now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
            |store, mutated| {
                store.series[0].samples[0].used_percent = 99.0;
                *mutated = true;
                Err(HistoryError::StoreCapacity)
            },
        );
        assert_eq!(body_err, Err(HistoryError::StoreCapacity));
        assert!(cache.lock().unwrap().is_none());
        let after_err = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 2);
        assert_eq!(after_err.samples[0].used_percent, 11.0);

        // 2) Failed save -> cache must be cleared, next read reloads disk.
        let save_err = with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            now,
            || now,
            &cache,
            verified_file_fingerprint,
            |_, _| Err(io::Error::other("injected save failure")),
            |store, mutated| {
                store.series[0].samples[0].used_percent = 88.0;
                *mutated = true;
                Ok(())
            },
        );
        assert_eq!(save_err, Err(HistoryError::AtomicSave));
        assert!(cache.lock().unwrap().is_none());
        let after_save_err = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 3);
        assert_eq!(after_save_err.samples[0].used_percent, 11.0);

        // 3) Custom no-op save hook returning Ok(()) without writing to disk must not poison cache.
        with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            now,
            || now,
            &cache,
            verified_file_fingerprint,
            |_, _| Ok(()),
            |store, mutated| {
                store.series[0].samples[0].used_percent = 77.0;
                *mutated = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(cache.lock().unwrap().is_none());
        let after_noop_save = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 4);
        assert_eq!(after_noop_save.samples[0].used_percent, 11.0);

        // 4) Panic inside transaction poisons mutex; recovery must clear cache, call
        //    `clear_poison()`, reload from disk, and allow subsequent reads to hit cache again.
        let panic_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = with_locked_transaction_with_cache(
                StorageMode::Generic,
                &path,
                now,
                || now,
                &cache,
                verified_file_fingerprint,
                |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
                |store, mutated| -> Result<(), HistoryError> {
                    store.series[0].samples[0].used_percent = 66.0;
                    *mutated = true;
                    panic!("simulated transaction panic");
                },
            );
        }));
        assert!(panic_result.is_err());
        assert!(
            cache.is_poisoned(),
            "panic while holding guard must poison mutex"
        );

        let after_panic = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert!(
            !cache.is_poisoned(),
            "poison recovery must clear_poison() while holding the guard"
        );
        assert_eq!(parse_call_count(), 5);
        assert_eq!(after_panic.samples[0].used_percent, 11.0);

        // Subsequent read after poison recovery must hit the repopulated cache.
        let hit_after_recovery = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            parse_call_count(),
            5,
            "reads after poison recovery must hit the repopulated cache"
        );
        assert_eq!(hit_after_recovery.samples[0].used_percent, 11.0);

        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cache_detects_equal_length_utimensat_overwrite_chmod_and_symlink_replacement() {
        use std::os::unix::fs::{symlink, MetadataExt as _, PermissionsExt as _};

        let (directory, path) = temp_path("cache-security-invalidation");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let now = 54_000_000;
        let reset = now + 7 * DAY;
        let target_key = key("sec-invalidation");

        let make_store = |used_percent: f64| Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: target_key.provider_id.clone(),
                account_scope: target_key.account_scope.clone(),
                window_key: target_key.window_key.clone(),
                active_reset_at: Some(reset),
                last_activity_at: now,
                rollover: None,
                samples: vec![QuotaSample {
                    reset_at: normalize_sample_reset(reset, 7 * DAY, now),
                    duration_seconds: 7 * DAY,
                    duration_source: DurationSource::Provider,
                    used_percent,
                    sampled_at: now,
                    origin: SampleOrigin::LiveV3,
                    plan: None,
                }],
            }],
        };

        let mut store_v1 = make_store(10.0);
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store_v1).unwrap();
        let bytes_v1 = fs::read(&path).unwrap();
        let bytes_v2 = serde_json::to_vec(&make_store(20.0)).unwrap();
        assert_eq!(
            bytes_v1.len(),
            bytes_v2.len(),
            "test fixture requires exact equal-length overwrite"
        );

        reset_parse_call_count();
        let read_v1 = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 1);
        assert_eq!(read_v1.samples[0].used_percent, 10.0);

        // 1) Equal-length in-place overwrite with restored mtime (utimensat): only ctime_ns changes.
        let orig_meta = fs::metadata(&path).unwrap();
        let orig_modified = orig_meta.modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        {
            let mut file = OpenOptions::new().write(true).open(&path).unwrap();
            file.write_all(&bytes_v2).unwrap();
            file.sync_all().unwrap();
            file.set_times(fs::FileTimes::new().set_modified(orig_modified))
                .unwrap();
        }
        let after_overwrite = fs::metadata(&path).unwrap();
        assert_eq!(after_overwrite.dev(), orig_meta.dev());
        assert_eq!(after_overwrite.ino(), orig_meta.ino());
        assert_eq!(after_overwrite.len(), orig_meta.len());
        assert_eq!(after_overwrite.mtime(), orig_meta.mtime());
        assert_eq!(after_overwrite.mtime_nsec(), orig_meta.mtime_nsec());
        assert_ne!(
            (after_overwrite.ctime(), after_overwrite.ctime_nsec()),
            (orig_meta.ctime(), orig_meta.ctime_nsec()),
            "in-place overwrite + utimensat must advance ctime_ns"
        );

        let read_v2 = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            parse_call_count(),
            2,
            "ctime_ns change must invalidate cache on equal-length utimensat overwrite"
        );
        assert_eq!(read_v2.samples[0].used_percent, 20.0);

        // 2) External chmod 0o644 must be tightened back to 0o600 and invalidate the cache,
        //    while subsequent 0o600 reads hit cache without bumping ctime_ns.
        std::thread::sleep(std::time::Duration::from_millis(2));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(unix_mode(&path), 0o644);
        let read_after_chmod = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            unix_mode(&path),
            0o600,
            "0o644 file must be tightened to 0o600"
        );
        assert_eq!(
            parse_call_count(),
            3,
            "chmod 0o644 must invalidate cache and force reload"
        );
        assert_eq!(read_after_chmod.samples[0].used_percent, 20.0);

        let ctime_after_tighten = {
            let meta = fs::metadata(&path).unwrap();
            (meta.ctime(), meta.ctime_nsec())
        };
        std::thread::sleep(std::time::Duration::from_millis(2));
        let read_hit_after_tighten = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        let ctime_after_hit = {
            let meta = fs::metadata(&path).unwrap();
            (meta.ctime(), meta.ctime_nsec())
        };
        assert_eq!(
            ctime_after_hit, ctime_after_tighten,
            "0o600 read must not call fchmod or bump ctime_ns"
        );
        assert_eq!(parse_call_count(), 3);
        assert_eq!(read_hit_after_tighten.samples[0].used_percent, 20.0);

        // 3) Symlink replacement must fail closed and clear the cache.
        let real_copy = directory.join("real-target.json");
        fs::rename(&path, &real_copy).unwrap();
        symlink(&real_copy, &path).unwrap();
        let symlink_err = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        );
        assert_eq!(symlink_err, Err(HistoryError::Read));
        assert!(
            cache.lock().unwrap().is_none(),
            "symlink rejection must clear cached entry"
        );

        // 4) Restoring real file works, then NotFound clears cache.
        fs::remove_file(&path).unwrap();
        fs::rename(&real_copy, &path).unwrap();
        let restored = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 4);
        assert_eq!(restored.samples[0].used_percent, 20.0);

        fs::remove_file(&path).unwrap();
        let missing = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap();
        assert_eq!(missing, None);
        assert!(
            cache.lock().unwrap().is_none(),
            "NotFound must clear cached entry"
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn compact_json_bidirectional_compatibility_and_uncached_fingerprint_none_fallback() {
        let (directory, path) = temp_path("compact-and-uncached-fallback");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let now = 55_000_000;
        let reset = now + 5 * DAY;
        let target_key = key("compact-compat");

        // Write legacy pretty-printed JSON on disk.
        let pretty_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: target_key.provider_id.clone(),
                account_scope: target_key.account_scope.clone(),
                window_key: target_key.window_key.clone(),
                active_reset_at: Some(reset),
                last_activity_at: now - 4 * HOUR,
                rollover: None,
                samples: vec![QuotaSample {
                    reset_at: normalize_sample_reset(reset, 7 * DAY, now - 4 * HOUR),
                    duration_seconds: 7 * DAY,
                    duration_source: DurationSource::Provider,
                    used_percent: 15.0,
                    sampled_at: now - 4 * HOUR,
                    origin: SampleOrigin::LiveV3,
                    plan: None,
                }],
            }],
        };
        let pretty_bytes = serde_json::to_vec_pretty(&pretty_store).unwrap();
        assert!(pretty_bytes.contains(&b'\n'));
        fs::write(&path, &pretty_bytes).unwrap();

        // Reading pretty JSON works cleanly.
        let loaded_pretty = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(loaded_pretty.samples.len(), 1);
        assert_eq!(loaded_pretty.samples[0].used_percent, 15.0);

        // Writing through the engine produces compact JSON (no newlines, smaller than pretty).
        record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&target_key),
            &[observation(target_key.clone(), reset, 30.0, 7 * DAY)],
            now,
            &path,
            StorageMode::Generic,
            || now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        let compact_bytes = fs::read(&path).unwrap();
        assert!(
            !compact_bytes.contains(&b'\n'),
            "written history store must be compact JSON without newlines"
        );
        let reparsed: Store = serde_json::from_slice(&compact_bytes).unwrap();
        let reparsed_pretty = serde_json::to_vec_pretty(&reparsed).unwrap();
        assert!(
            compact_bytes.len() < reparsed_pretty.len(),
            "compact JSON must be strictly smaller than pretty-printed JSON"
        );
        assert_eq!(reparsed.series[0].samples.len(), 2);

        // Directly exercise the shared `fingerprint == None` (uncached fallback, matching
        // `#[cfg(not(unix))]`) control flow for both reads and write transactions.
        let uncached_slot: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        reset_parse_call_count();
        for expected_parses in 1..=3_u64 {
            let state = read_series_at_path_with_cache(
                StorageMode::Generic,
                &target_key,
                &path,
                now,
                &uncached_slot,
                |_, _| None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(state.samples.len(), 2);
            assert_eq!(parse_call_count(), expected_parses);
            assert!(
                uncached_slot.lock().unwrap().is_none(),
                "fingerprint == None path must never populate cache"
            );
        }

        // Write transaction under `fingerprint == None` saves cleanly without populating cache.
        record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&target_key),
            &[observation(target_key.clone(), reset, 45.0, 7 * DAY)],
            now + 4 * HOUR,
            &path,
            StorageMode::Generic,
            || now + 4 * HOUR,
            &uncached_slot,
            |_, _| None,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert!(uncached_slot.lock().unwrap().is_none());
        let after_uncached_write = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now + 4 * HOUR,
            &uncached_slot,
            |_, _| None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(after_uncached_write.samples.len(), 3);
        assert!(uncached_slot.lock().unwrap().is_none());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn process_lock_wiring_reads_and_writes_share_global_cache() {
        let (directory, path) = temp_path("global-process-lock-wiring");
        let now = 56_000_000;
        let reset = now + 7 * DAY;
        let target_key = key("global-wiring");

        let outcome = record_observation_at_path(
            target_key.clone(),
            Some(reset),
            22.0,
            now,
            provider(reset, 7 * DAY),
            None,
            &path,
        )
        .unwrap();
        assert!(matches!(
            outcome,
            HistoryOutcome::Ready { sampled: true, .. }
        ));

        for _ in 0..3 {
            let state = read_series_at_path(&target_key, &path, now)
                .unwrap()
                .unwrap();
            assert_eq!(state.samples.len(), 1);
            assert_eq!(state.samples[0].used_percent, 22.0);
        }

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn streaming_save_matches_to_vec_and_shrink_store_for_cache_reclaims_capacity() {
        let (directory, path) = temp_path("streaming-save-and-shrink");
        let now = 57_000_000;
        let reset = now + 5 * DAY;
        let target_key = key("stream-shrink");
        let mut samples = Vec::with_capacity(64);
        samples.push(quota_sample(
            reset,
            7 * DAY,
            0.25,
            18.0,
            SampleOrigin::LiveV3,
        ));
        let mut series = Vec::with_capacity(32);
        series.push(SeriesState {
            provider_id: target_key.provider_id.clone(),
            account_scope: target_key.account_scope.clone(),
            window_key: target_key.window_key.clone(),
            active_reset_at: Some(reset),
            last_activity_at: samples[0].sampled_at,
            rollover: None,
            samples,
        });
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series,
        };
        assert!(store.series.capacity() >= 32);
        assert!(store.series[0].samples.capacity() >= 64);

        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();
        let disk_bytes = fs::read(&path).unwrap();
        let expected_bytes = serde_json::to_vec(&store).unwrap();
        assert_eq!(
            disk_bytes, expected_bytes,
            "streaming BufWriter save must be byte-identical to serde_json::to_vec"
        );
        assert!(
            disk_bytes
                .windows(11)
                .any(|window| window == b"\"plan\":null"),
            "schema-4 compact JSON must still emit explicit \"plan\":null"
        );

        shrink_store_for_cache(&mut store);
        assert_eq!(store.series.capacity(), store.series.len());
        assert_eq!(
            store.series[0].samples.capacity(),
            store.series[0].samples.len()
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn migration_skips_save_when_retention_undoes_old_v2_import_and_saves_when_effective() {
        let (directory, v3_path) = temp_path("migration-retention-undo-noop");
        let v2_path = directory.join(LEGACY_V2_FILE_NAME);
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let now = 60_000_000_i64;
        let duration = 10_080 * 60;
        let scope = HistoryScope::for_test("codex-scope");
        let codex_key = SeriesKey::new("codex", &scope, "main.weekly.v1");
        let active_reset = now + 3 * DAY;
        let active_sample = QuotaSample {
            reset_at: normalize_sample_reset(active_reset, duration, now - HOUR),
            duration_seconds: duration,
            duration_source: DurationSource::Provider,
            used_percent: 20.0,
            sampled_at: now - HOUR,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        let mut initial_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: codex_key.provider_id.clone(),
                account_scope: codex_key.account_scope.clone(),
                window_key: codex_key.window_key.clone(),
                active_reset_at: Some(active_reset),
                last_activity_at: now - HOUR,
                rollover: None,
                samples: vec![active_sample.clone()],
            }],
        };
        save_store_atomic_with_mode(StorageMode::Generic, &v3_path, &mut initial_store).unwrap();
        // Keep the fixture as v3 on disk to prove a retention-undone v2 import
        // neither saves nor eagerly upgrades v3 -> v4.
        assert_eq!(downgrade_file_to_v3(&v3_path), 1);
        let before_bytes = fs::read(&v3_path).unwrap();

        // 1) 60-day-old weekly sample (> 56-day retention horizon) merges into the existing
        //    Codex series without bumping last_activity_at, then retain_store drops it.
        let expired_reset = normalize_legacy_reset(now - 60 * DAY);
        fs::write(
            &v2_path,
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 2,
                "samples": [{
                    "accountKey": "acct",
                    "resetsAt": expired_reset,
                    "windowMinutes": 10080,
                    "usedPercent": 45.0,
                    "sampledAt": expired_reset - 2 * DAY
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        reset_save_call_count();
        let outcome = migrate_codex_v2_at_paths_with_cache(
            "acct",
            &scope,
            now,
            &v2_path,
            &v3_path,
            StorageMode::Generic,
            || now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap();
        assert_eq!(outcome.imported_samples, 1);
        assert_eq!(
            save_call_count(),
            0,
            "retention undoing the v2 import must skip atomic save"
        );
        assert_eq!(
            fs::read(&v3_path).unwrap(),
            before_bytes,
            "disk bytes (including v3 stamp) must remain untouched"
        );

        // 2) Positive control A: another series trimmed by retention in the same call MUST save.
        let sibling_key = test_key("claude", "other-scope", "session.v1");
        let expired_sibling_reset = now - 70 * DAY;
        let mut store_with_expired_sibling = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![
                SeriesState {
                    provider_id: sibling_key.provider_id.clone(),
                    account_scope: sibling_key.account_scope.clone(),
                    window_key: sibling_key.window_key.clone(),
                    active_reset_at: None,
                    last_activity_at: expired_sibling_reset - HOUR,
                    rollover: None,
                    samples: vec![QuotaSample {
                        reset_at: normalize_sample_reset(
                            expired_sibling_reset,
                            5 * HOUR,
                            expired_sibling_reset - HOUR,
                        ),
                        duration_seconds: 5 * HOUR,
                        duration_source: DurationSource::Provider,
                        used_percent: 12.0,
                        sampled_at: expired_sibling_reset - HOUR,
                        origin: SampleOrigin::LiveV3,
                        plan: None,
                    }],
                },
                SeriesState {
                    provider_id: codex_key.provider_id.clone(),
                    account_scope: codex_key.account_scope.clone(),
                    window_key: codex_key.window_key.clone(),
                    active_reset_at: Some(active_reset),
                    last_activity_at: now - HOUR,
                    rollover: None,
                    samples: vec![active_sample],
                },
            ],
        };
        store_with_expired_sibling.series.sort_by(series_order);
        save_store_atomic_with_mode(
            StorageMode::Generic,
            &v3_path,
            &mut store_with_expired_sibling,
        )
        .unwrap();
        *cache.lock().unwrap() = None;

        reset_save_call_count();
        let outcome = migrate_codex_v2_at_paths_with_cache(
            "acct",
            &scope,
            now,
            &v2_path,
            &v3_path,
            StorageMode::Generic,
            || now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap();
        assert_eq!(outcome.imported_samples, 1);
        assert_eq!(
            save_call_count(),
            1,
            "trimming another series during retention must still trigger atomic save"
        );
        let after_sibling_trim = read_store(&v3_path);
        assert_eq!(after_sibling_trim.series.len(), 1);
        assert_eq!(after_sibling_trim.series[0].key(), codex_key);

        // 3) Positive control B: a recent complete v2 cycle that survives retention MUST save.
        let recent_reset = normalize_legacy_reset(now - 7 * DAY);
        let recent_v2_samples = [0.01, 0.10, 0.25, 0.40, 0.60, 0.75, 0.90, 0.99]
            .into_iter()
            .enumerate()
            .map(|(index, phase)| {
                let sampled_at = recent_reset - duration + (phase * duration as f64) as i64;
                serde_json::json!({
                    "accountKey": "acct",
                    "resetsAt": recent_reset,
                    "windowMinutes": 10080,
                    "usedPercent": (phase * 70.0).max(1.0) + index as f64 * 0.1,
                    "sampledAt": sampled_at
                })
            })
            .collect::<Vec<_>>();
        fs::write(
            &v2_path,
            serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 2,
                "samples": recent_v2_samples
            }))
            .unwrap(),
        )
        .unwrap();

        reset_save_call_count();
        let outcome = migrate_codex_v2_at_paths_with_cache(
            "acct",
            &scope,
            now,
            &v2_path,
            &v3_path,
            StorageMode::Generic,
            || now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap();
        assert_eq!(outcome.imported_samples, 8);
        assert_eq!(
            save_call_count(),
            1,
            "surviving v2 imported samples must trigger atomic save"
        );
        let after_surviving = read_store(&v3_path);
        assert_eq!(after_surviving.series[0].samples.len(), 9);

        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cache_skips_over_capacity_store_without_changing_read_result() {
        let (directory, path) = temp_path("cache-over-capacity-bounds");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let now = 61_000_000_i64;

        // Build a valid, sorted store with MAX_SERIES + 1 series (exceeds cache bound).
        let mut series = Vec::with_capacity(MAX_SERIES + 1);
        for index in 0..=MAX_SERIES {
            let k = test_key("copilot", format!("acct-{index:04}"), "window.v1");
            series.push(SeriesState::new(&k, now - 10));
        }
        series.sort_by(series_order);
        let target_key = series[0].key();
        let mut oversized_series_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series,
        };
        assert!(validate_store_at(&oversized_series_store, now));
        assert!(!store_within_cache_bounds(&oversized_series_store));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut oversized_series_store)
            .unwrap();

        reset_parse_call_count();
        for expected_parses in 1..=2_u64 {
            let state = read_series_at_path_with_cache(
                StorageMode::Generic,
                &target_key,
                &path,
                now,
                &cache,
                verified_file_fingerprint,
            )
            .unwrap()
            .unwrap();
            assert_eq!(state.key(), target_key);
            assert!(
                cache.lock().unwrap().is_none(),
                "over-capacity store must not be retained in the process cache"
            );
            assert_eq!(parse_call_count(), expected_parses);
        }

        // Also check the MAX_SAMPLES bound directly.
        let dummy_sample = QuotaSample {
            reset_at: now + DAY,
            duration_seconds: DAY,
            duration_source: DurationSource::Provider,
            used_percent: 1.0,
            sampled_at: now,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        let oversized_samples_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: target_key.provider_id.clone(),
                account_scope: target_key.account_scope.clone(),
                window_key: target_key.window_key.clone(),
                active_reset_at: None,
                last_activity_at: now,
                rollover: None,
                samples: vec![dummy_sample; MAX_SAMPLES + 1],
            }],
        };
        assert!(!store_within_cache_bounds(&oversized_samples_store));

        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn transaction_sorts_canonically_before_validation_and_repair_for_mixed_duration_group() {
        let (directory, path) = temp_path("sort-before-validate-mixed-duration");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        // R is a multiple of 900 so both 1-day (quantum 300, cap 48) and 7-day
        // (quantum 300, cap 192) normalize R and R - 20 to R.
        const R: i64 = 1_789_933_500;
        let now = R + 60;
        let target_key = test_key("claude", "mixed-cap", "session.v1");

        // 48 one-day samples filling buckets 0..48 at reset_at = R.
        let mut day_samples = Vec::with_capacity(48);
        for bucket in 0..48_i64 {
            let sampled_at = R - DAY + bucket * (DAY / 48) + 600;
            day_samples.push(QuotaSample {
                reset_at: R,
                duration_seconds: DAY,
                duration_source: DurationSource::Provider,
                used_percent: (bucket as f64) + 1.0,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            });
        }
        assert_eq!(
            day_samples
                .iter()
                .map(sample_key)
                .collect::<BTreeSet<_>>()
                .len(),
            48
        );

        // Weekly sample with earlier raw reset_at (R - 20) in bucket >= 48 so its key
        // is unique, yet sorting by `sample_order` puts it before all 48 one-day samples
        // and pushes the 48th one-day sample past its 48-sample cap.
        let weekly_sampled_at = R - 7 * DAY + (7 * DAY * 100 / 192) + 100;
        let weekly_sample = QuotaSample {
            reset_at: R - 20,
            duration_seconds: 7 * DAY,
            duration_source: DurationSource::Observed,
            used_percent: 55.0,
            sampled_at: weekly_sampled_at,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        assert_eq!(
            normalize_reset(weekly_sample.reset_at, weekly_sample.duration_seconds),
            R
        );
        assert!(sample_key(&weekly_sample).1 >= 48);

        // Control: unsorted [48 day, 1 weekly] passes validate_store, while sorted fails.
        let mut unsorted_samples = day_samples.clone();
        unsorted_samples.push(weekly_sample.clone());
        let unsorted_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: target_key.provider_id.clone(),
                account_scope: target_key.account_scope.clone(),
                window_key: target_key.window_key.clone(),
                active_reset_at: None,
                last_activity_at: R,
                rollover: None,
                samples: unsorted_samples,
            }],
        };
        assert!(
            validate_store_at(&unsorted_store, now),
            "control: unsorted mixed-duration group must pass validate_store"
        );
        let mut sorted_control = unsorted_store.clone();
        assert!(sort_store_in_place(&mut sorted_control));
        assert!(
            !validate_store_at(&sorted_control, now),
            "control: canonical sort must expose the cap violation"
        );

        // Seed the valid 48-sample one-day store on disk, then append the weekly sample
        // inside a transaction body.
        let mut initial_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: target_key.provider_id.clone(),
                account_scope: target_key.account_scope.clone(),
                window_key: target_key.window_key.clone(),
                active_reset_at: None,
                last_activity_at: R,
                rollover: None,
                samples: day_samples,
            }],
        };
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut initial_store).unwrap();

        with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            now,
            || now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
            |store, mutated| {
                store.series[0].samples.push(weekly_sample.clone());
                *mutated = true;
                Ok(())
            },
        )
        .expect("sort-before-validate must repair bounded mixed-duration cap violation");

        // Post-save cache stays empty; first read parses once and populates the canonical cache,
        // second read hits cache without reparsing, and warm agrees with cold reload.
        assert!(
            cache.lock().unwrap().is_none(),
            "mutating save must leave cache empty until the next verified disk load"
        );
        let persisted = read_store(&path);
        assert!(
            validate_store_at(&persisted, now),
            "persisted file must already pass validate_store_at before any read-side repair"
        );
        assert_eq!(persisted.series[0].samples.len(), 48);
        reset_parse_call_count();
        let first_read = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 1);
        assert!(validate_series(&first_read));
        assert_eq!(first_read.samples.len(), 48);

        let warm = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            parse_call_count(),
            1,
            "second read must hit populated cache"
        );
        assert_eq!(warm, first_read);

        *cache.lock().unwrap() = None;
        let cold = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &path,
            now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(parse_call_count(), 2);
        assert_eq!(
            warm, cold,
            "cached store must match persisted canonical store"
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn record_observations_skips_save_when_repair_closed_cycles_and_same_second_replay_cancel_out()
    {
        let (directory, path) = temp_path("repair-closed-cycles-replay-cancel");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let duration = 5 * HOUR;
        let now = 62_000_000_i64;
        let active_reset = now + 2 * HOUR;
        let future_reset = active_reset + 2 * HOUR;
        let target_key = test_key("codex", "replay-cancel", "session.v1");

        // 1-point active cycle at `active_reset` + 6-point record group at `future_reset`.
        // `repair_closed_cycles` restamps the 1-point active cycle against the future group,
        // `retain_store` drops that 1-point restamped group (< MIN_COMPLETE_BUCKETS),
        // and the same-second replay re-adds the identical 1-point active sample while
        // `Watching.consecutive_count == 2` stays unchanged.
        let active_sample = QuotaSample {
            reset_at: normalize_sample_reset(active_reset, duration, now),
            duration_seconds: duration,
            duration_source: DurationSource::Provider,
            used_percent: 25.0,
            sampled_at: now,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        let mut samples = vec![active_sample];
        for phase in [0.02, 0.05, 0.08, 0.11, 0.14, 0.17] {
            let sample = quota_sample(
                future_reset,
                duration,
                phase,
                10.0 + phase * 100.0,
                SampleOrigin::LiveV3,
            );
            assert!(sample.sampled_at <= now);
            samples.push(sample);
        }
        samples.sort_by(sample_order);

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: target_key.provider_id.clone(),
                account_scope: target_key.account_scope.clone(),
                window_key: target_key.window_key.clone(),
                active_reset_at: Some(active_reset),
                last_activity_at: now,
                rollover: Some(ObservedState::Watching {
                    reset_at: active_reset,
                    first_seen_at: now - 60,
                    last_seen_at: now,
                    consecutive_count: 2,
                }),
                samples,
            }],
        };
        assert!(validate_store_at(&store, now));
        // Control: repair_closed_cycles truly mutates this fixture before replay cancels it.
        assert!(
            repair_closed_cycles(&mut store.clone(), now),
            "control: fixture must trigger repair_closed_cycles"
        );
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();
        let before_bytes = fs::read(&path).unwrap();

        // Same-second replay: net store state is unchanged -> must not panic shadow assert
        // and must skip atomic save.
        reset_save_call_count();
        let results = record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&target_key),
            &[observation(
                target_key.clone(),
                active_reset,
                25.0,
                duration,
            )],
            now,
            &path,
            StorageMode::Generic,
            || now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(
            save_call_count(),
            0,
            "cancel-out between repair_closed_cycles and same-second replay must skip save"
        );
        assert_eq!(fs::read(&path).unwrap(), before_bytes);

        // Positive control: a different usage value at the same second changes net state and saves.
        reset_save_call_count();
        let updated = record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&target_key),
            &[observation(
                target_key.clone(),
                active_reset,
                40.0,
                duration,
            )],
            now,
            &path,
            StorageMode::Generic,
            || now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(
            save_call_count(),
            1,
            "net-changing observation after repair_closed_cycles must still save"
        );
        let on_disk = read_store(&path);
        assert!(on_disk.series[0]
            .samples
            .iter()
            .any(|sample| sample.used_percent == 40.0));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn loader_only_canonical_repair_save_failure_is_best_effort_unlike_body_mutation() {
        let (directory, path) = temp_path("loader-only-canonical-repair-save-failure");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        const R: i64 = 1_789_933_500;
        let upper_bound = R + 60;
        let observation_now = R + 60;
        let target_key = test_key("claude", "housekeeping-canonical", "session.v1");

        // Build the mixed-duration unsorted group [48 one-day at R, 1 weekly at R - 20]
        // plus last_activity_at > upper_bound so the loader triggers clock repair
        // (`loaded.repaired == true`) while keeping all 49 samples in unsorted order.
        let mut samples = Vec::with_capacity(49);
        for bucket in 0..48_i64 {
            let sampled_at = R - DAY + bucket * (DAY / 48) + 600;
            samples.push(QuotaSample {
                reset_at: R,
                duration_seconds: DAY,
                duration_source: DurationSource::Provider,
                used_percent: (bucket as f64) + 1.0,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            });
        }
        let weekly_sampled_at = R - 7 * DAY + (7 * DAY * 100 / 192) + 100;
        samples.push(QuotaSample {
            reset_at: R - 20,
            duration_seconds: 7 * DAY,
            duration_source: DurationSource::Observed,
            used_percent: 55.0,
            sampled_at: weekly_sampled_at,
            origin: SampleOrigin::LiveV3,
            plan: None,
        });

        let unsorted_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: target_key.provider_id.clone(),
                account_scope: target_key.account_scope.clone(),
                window_key: target_key.window_key.clone(),
                active_reset_at: None,
                last_activity_at: upper_bound + 120,
                rollover: None,
                samples,
            }],
        };
        assert!(validate_store(&unsorted_store));
        assert!(!validate_store_at(&unsorted_store, upper_bound));
        let mut sorted_after_clock =
            repair_store_at(unsorted_store.clone(), upper_bound, observation_now);
        assert!(sort_store_in_place(&mut sorted_after_clock));
        assert!(
            !validate_store_at(&sorted_after_clock, upper_bound),
            "control: canonical sort after clock repair must expose bounded cap violation"
        );
        fs::write(&path, serde_json::to_vec(&unsorted_store).unwrap()).unwrap();

        let failing_save = |_: &Path, _: &mut Store| Err(io::Error::other("disk full"));

        // 1) Loader-only repair (`body_mutated == false`, `loaded.repaired == true`) where
        //    canonical sort triggers `repair_invalid_series` and save fails -> best-effort Ok.
        let housekeeping = with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            observation_now,
            || upper_bound,
            &cache,
            verified_file_fingerprint,
            failing_save,
            |_store, _mutated| Ok(42),
        );
        assert_eq!(
            housekeeping,
            Ok(42),
            "loader-only housekeeping repair (including canonical sort repair) must stay best-effort on save failure"
        );
        assert!(
            cache.lock().unwrap().is_none(),
            "failed housekeeping save must leave cache empty"
        );

        // 2) Contrast: when the body itself mutates the store, save failure must fail closed.
        let body_mutated_result = with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            observation_now,
            || upper_bound,
            &cache,
            verified_file_fingerprint,
            failing_save,
            |store, mutated| {
                store.series[0].active_reset_at = Some(R + DAY);
                *mutated = true;
                Ok(42)
            },
        );
        assert_eq!(
            body_mutated_result,
            Err(HistoryError::AtomicSave),
            "body mutation must return AtomicSave on save failure"
        );
        assert!(cache.lock().unwrap().is_none());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn loader_only_unrepairable_canonical_violation_returns_ok_without_writing_or_caching() {
        let (directory, path) = temp_path("loader-only-unrepairable-canonical");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        const R: i64 = 1_789_933_500;
        let upper_bound = R + 60;
        let observation_now = R + 60;
        let target_key = test_key("claude", "unrepairable-canonical", "session.v1");

        // 48 one-day samples at R + 9 weekly samples at R - 20 (all unique buckets >= 48):
        // unsorted passes `validate_store`, while canonical sort puts all 9 weekly samples
        // first, requiring 9 drops which exceeds `repair_drop_allowance(57) == 8`.
        let mut samples = Vec::with_capacity(57);
        for bucket in 0..48_i64 {
            let sampled_at = R - DAY + bucket * (DAY / 48) + 600;
            samples.push(QuotaSample {
                reset_at: R,
                duration_seconds: DAY,
                duration_source: DurationSource::Provider,
                used_percent: (bucket as f64) + 1.0,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            });
        }
        for offset in 0..9_i64 {
            let bucket = 100 + offset;
            let weekly_sampled_at = R - 7 * DAY + (7 * DAY * bucket / 192) + 100;
            samples.push(QuotaSample {
                reset_at: R - 20,
                duration_seconds: 7 * DAY,
                duration_source: DurationSource::Observed,
                used_percent: 50.0 + offset as f64,
                sampled_at: weekly_sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            });
        }
        assert_eq!(repair_drop_allowance(samples.len()), 8);

        let unsorted_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: target_key.provider_id.clone(),
                account_scope: target_key.account_scope.clone(),
                window_key: target_key.window_key.clone(),
                active_reset_at: None,
                last_activity_at: upper_bound + 120,
                rollover: None,
                samples,
            }],
        };
        assert!(validate_store(&unsorted_store));
        assert!(!validate_store_at(&unsorted_store, upper_bound));
        let mut sorted_after_clock =
            repair_store_at(unsorted_store.clone(), upper_bound, observation_now);
        assert!(sort_store_in_place(&mut sorted_after_clock));
        assert!(
            repair_invalid_series(&mut sorted_after_clock, upper_bound).is_none(),
            "control: 9-sample canonical cap violation must exceed the 8-sample repair allowance"
        );
        let original_bytes = serde_json::to_vec(&unsorted_store).unwrap();
        fs::write(&path, &original_bytes).unwrap();

        // 1) Loader-only (`body_mutated == false`, `loaded.repaired == true`):
        //    must succeed without writing or caching.
        reset_save_call_count();
        let loader_only = with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            observation_now,
            || upper_bound,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
            |_store, _mutated| Ok(99),
        );
        assert_eq!(
            loader_only,
            Ok(99),
            "unrepairable canonicalization on a loader-only no-op must preserve body result"
        );
        assert_eq!(save_call_count(), 0);
        assert!(cache.lock().unwrap().is_none());
        assert_eq!(fs::read(&path).unwrap(), original_bytes);

        // 2) Body mutation (`body_mutated == true`): must still fail closed with Serialize,
        //    0 saves, and cache empty.
        reset_save_call_count();
        let body_mutated_result = with_locked_transaction_with_cache(
            StorageMode::Generic,
            &path,
            observation_now,
            || upper_bound,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
            |store, mutated| {
                store.series[0].active_reset_at = Some(R + DAY);
                *mutated = true;
                Ok(99)
            },
        );
        assert_eq!(body_mutated_result, Err(HistoryError::Serialize));
        assert_eq!(save_call_count(), 0);
        assert!(cache.lock().unwrap().is_none());
        assert_eq!(fs::read(&path).unwrap(), original_bytes);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn post_save_leaves_cache_empty_so_warm_and_cold_match_serde_json_float_roundtrip() {
        let (warm_dir, warm_path) = temp_path("float-roundtrip-warm");
        let (cold_dir, cold_path) = temp_path("float-roundtrip-cold");
        let warm_cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let cold_cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let now = 64_000_000_i64;
        let reset = now + 5 * DAY;
        let target_key = key("float-roundtrip");

        // Without `serde_json/float_roundtrip`, `200.0 / 1300.0 * 100.0` (15.384615384615385)
        // deserializes 1 ULP lower (15.384615384615383), shifting the delta to
        // `213.0 / 1300.0 * 100.0` across the 1.0-point replacement threshold.
        let first_used = 200.0_f64 / 1300.0_f64 * 100.0_f64;
        let second_used = 213.0_f64 / 1300.0_f64 * 100.0_f64;
        let roundtripped_first: f64 =
            serde_json::from_slice(&serde_json::to_vec(&first_used).unwrap()).unwrap();
        assert!(
            (second_used - first_used).abs() < 1.0,
            "control: raw in-memory delta must sit below 1.0"
        );
        assert!(
            (second_used - roundtripped_first).abs() >= 1.0,
            "control: serde_json round-tripped delta must reach >= 1.0"
        );

        let first_results = record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&target_key),
            &[observation(target_key.clone(), reset, first_used, 7 * DAY)],
            now,
            &warm_path,
            StorageMode::Generic,
            || now,
            &warm_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert!(matches!(
            first_results[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));
        assert!(
            warm_cache.lock().unwrap().is_none(),
            "mutating save must leave cache empty so the next load parses disk bytes"
        );

        // Clone the exact persisted bytes to an isolated cold-path store.
        fs::copy(&warm_path, &cold_path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&cold_path, fs::Permissions::from_mode(0o600)).unwrap();
        }

        // Warm `warm_cache` from the verified disk parse before the second poll.
        let warmed = read_series_at_path_with_cache(
            StorageMode::Generic,
            &target_key,
            &warm_path,
            now + 10,
            &warm_cache,
            verified_file_fingerprint,
        )
        .unwrap()
        .unwrap();
        assert_eq!(warmed.samples[0].used_percent, roundtripped_first);
        #[cfg(unix)]
        assert!(warm_cache.lock().unwrap().is_some());

        // Same-bucket second poll on warm cache vs uncached cold load must behave identically.
        let warm_second = record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&target_key),
            &[observation(target_key.clone(), reset, second_used, 7 * DAY)],
            now + 10,
            &warm_path,
            StorageMode::Generic,
            || now + 10,
            &warm_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        let cold_second = record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&target_key),
            &[observation(target_key.clone(), reset, second_used, 7 * DAY)],
            now + 10,
            &cold_path,
            StorageMode::Generic,
            || now + 10,
            &cold_cache,
            |_, _| None,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert_eq!(warm_second, cold_second);
        assert!(matches!(
            warm_second[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));
        assert_eq!(
            read_store(&warm_path).series[0].samples[0].used_percent,
            read_store(&cold_path).series[0].samples[0].used_percent
        );

        fs::remove_dir_all(warm_dir).unwrap();
        fs::remove_dir_all(cold_dir).unwrap();
    }

    #[test]
    fn s1b_1_batch_multi_card_clock_span_creation_upper_bound_and_rollback() {
        let (directory, path) = temp_path("s1b-1-clock-span-and-rollback");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let key_a = test_key("codex", "acct-a", "session.v1");
        let key_b = test_key("claude", "acct-b", "session.v1");

        // 0) Empty batch slice skips transaction completely without touching disk.
        reset_save_call_count();
        reset_parse_call_count();
        let empty = record_observation_batches_at_path_and_evaluate_with_cache(
            &[],
            &path,
            StorageMode::Generic,
            || 1_000_000,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert!(empty.is_empty());
        assert_eq!(save_call_count(), 0);
        assert_eq!(parse_call_count(), 0);
        assert!(!path.exists());

        // 1) Multi-card time span: Card A new series at T=1000, Card B at T=1025,
        //    transaction_clock = 1010 < 1025 -> no Serialize error, 1 atomic save,
        //    Card A gets sampled == true and sampled_at == 1000 (not rejected as stale).
        let t_base = 70_000_000_i64;
        let t_a = t_base + 1_000;
        let t_b = t_base + 1_025;
        let lock_time = t_base + 1_010;
        let reset_a = t_a + 5 * HOUR;
        let reset_b = t_b + 5 * HOUR;

        reset_save_call_count();
        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_a.clone()],
                    observations: vec![observation(key_a.clone(), reset_a, 12.0, 5 * HOUR)],
                    now: t_a,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_b.clone()],
                    observations: vec![observation(key_b.clone(), reset_b, 34.0, 5 * HOUR)],
                    now: t_b,
                },
            ],
            &path,
            StorageMode::Generic,
            || lock_time,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .expect(
            "transaction_clock < max_batch_now must use upper_bound = max_batch_now.max(lock_time)",
        );

        assert_eq!(save_call_count(), 1);
        assert_eq!(results.len(), 2);
        let res_a = results[0].as_ref().expect("card A batch ok");
        let res_b = results[1].as_ref().expect("card B batch ok");
        assert!(matches!(
            res_a[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));
        assert!(matches!(
            res_b[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));
        let on_disk = read_store(&path);
        let series_a = find_target_series(&on_disk, &key_a).unwrap();
        let series_b = find_target_series(&on_disk, &key_b).unwrap();
        assert_eq!(series_a.samples.len(), 1);
        assert_eq!(series_a.samples[0].sampled_at, t_a);
        assert_eq!(series_b.samples.len(), 1);
        assert_eq!(series_b.samples[0].sampled_at, t_b);

        // 2) Disk clock rollback: store on disk sits at T=2000; batch arrives at
        //    T=1000 and T=1025 (lock_time=1010) -> repair_store_at clamps to
        //    min_batch_now (1000), so neither card is rejected as stale.
        let t_future = t_base + 2_000;
        let t_early = t_base + 500;
        let mut rolled_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![
                SeriesState {
                    provider_id: key_a.provider_id.clone(),
                    account_scope: key_a.account_scope.clone(),
                    window_key: key_a.window_key.clone(),
                    active_reset_at: Some(reset_a),
                    last_activity_at: t_future,
                    rollover: None,
                    samples: vec![
                        QuotaSample {
                            reset_at: normalize_sample_reset(reset_a, 5 * HOUR, t_early),
                            duration_seconds: 5 * HOUR,
                            duration_source: DurationSource::Provider,
                            used_percent: 5.0,
                            sampled_at: t_early,
                            origin: SampleOrigin::LiveV3,
                            plan: None,
                        },
                        QuotaSample {
                            reset_at: normalize_sample_reset(reset_a, 5 * HOUR, t_future),
                            duration_seconds: 5 * HOUR,
                            duration_source: DurationSource::Provider,
                            used_percent: 50.0,
                            sampled_at: t_future,
                            origin: SampleOrigin::LiveV3,
                            plan: None,
                        },
                    ],
                },
                SeriesState {
                    provider_id: key_b.provider_id.clone(),
                    account_scope: key_b.account_scope.clone(),
                    window_key: key_b.window_key.clone(),
                    active_reset_at: Some(reset_b),
                    last_activity_at: t_future,
                    rollover: None,
                    samples: vec![QuotaSample {
                        reset_at: normalize_sample_reset(reset_b, 5 * HOUR, t_future),
                        duration_seconds: 5 * HOUR,
                        duration_source: DurationSource::Provider,
                        used_percent: 60.0,
                        sampled_at: t_future,
                        origin: SampleOrigin::LiveV3,
                        plan: None,
                    }],
                },
            ],
        };
        rolled_store.series.sort_by(series_order);
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut rolled_store).unwrap();
        *cache.lock().unwrap() = None;

        reset_save_call_count();
        let rollback_results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_a.clone()],
                    observations: vec![observation(key_a.clone(), reset_a, 20.0, 5 * HOUR)],
                    now: t_a,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_b.clone()],
                    observations: vec![observation(key_b.clone(), reset_b, 40.0, 5 * HOUR)],
                    now: t_b,
                },
            ],
            &path,
            StorageMode::Generic,
            || lock_time,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .expect("clock rollback across multi-card batch must repair cleanly");

        assert_eq!(save_call_count(), 1);
        assert!(matches!(
            rollback_results[0].as_ref().unwrap()[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));
        assert!(matches!(
            rollback_results[1].as_ref().unwrap()[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));
        let repaired = read_store(&path);
        assert!(validate_store_at(&repaired, t_b));
        assert!(find_target_series(&repaired, &key_a)
            .unwrap()
            .samples
            .iter()
            .any(|s| s.sampled_at == t_a && s.used_percent == 20.0));
        assert!(find_target_series(&repaired, &key_b)
            .unwrap()
            .samples
            .iter()
            .any(|s| s.sampled_at == t_b && s.used_percent == 40.0));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn s1b_2_and_6_shared_key_isolation_capacity_and_store_errors() {
        let (directory, path) = temp_path("s1b-2-6-batch-isolation-and-capacity");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let now = 71_000_000_i64;
        let reset = now + 7 * DAY;

        // 1) Multi-profile Cursor cards sharing the SAME SeriesKey + another provider
        //    succeed in one single atomic save.
        let shared_cursor = test_key("cursor", "shared-user", "weekly.v1");
        let claude_key = test_key("claude", "acct-c", "session.v1");
        reset_save_call_count();
        let shared_res = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![shared_cursor.clone()],
                    observations: vec![observation(shared_cursor.clone(), reset, 10.0, 7 * DAY)],
                    now,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![shared_cursor.clone()],
                    observations: vec![observation(shared_cursor.clone(), reset, 25.0, 7 * DAY)],
                    now: now + 20,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![claude_key.clone()],
                    observations: vec![observation(
                        claude_key.clone(),
                        now + 5 * HOUR,
                        15.0,
                        5 * HOUR,
                    )],
                    now: now + 10,
                },
            ],
            &path,
            StorageMode::Generic,
            || now + 20,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(save_call_count(), 1);
        assert!(shared_res.iter().all(Result::is_ok));
        let disk = read_store(&path);
        assert_eq!(disk.series.len(), 2);
        assert_eq!(
            find_target_series(&disk, &shared_cursor)
                .unwrap()
                .samples
                .last()
                .unwrap()
                .used_percent,
            25.0
        );

        // 2) Per-card key validation isolation: invalid key & duplicate key fail ONLY
        //    those cards while the healthy card still records and saves.
        let bad_key = SeriesKey {
            provider_id: "   ".to_string(),
            account_scope: "s".to_string(),
            window_key: "w".to_string(),
        };
        let dup_key = test_key("grok", "acct-g", "billing.weekly.v1");
        let good_key = test_key("kiro", "acct-k", "session.v1");
        reset_save_call_count();
        let isolated = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![bad_key.clone()],
                    observations: vec![observation(bad_key.clone(), reset, 10.0, 7 * DAY)],
                    now: now + 60,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![dup_key.clone(), dup_key.clone()],
                    observations: vec![observation(dup_key.clone(), reset, 20.0, 7 * DAY)],
                    now: now + 60,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![good_key.clone()],
                    observations: vec![observation(
                        good_key.clone(),
                        now + 5 * HOUR,
                        33.0,
                        5 * HOUR,
                    )],
                    now: now + 60,
                },
            ],
            &path,
            StorageMode::Generic,
            || now + 60,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(save_call_count(), 1);
        assert_eq!(isolated[0], Err(HistoryError::InvalidSeriesKey));
        assert_eq!(isolated[1], Err(HistoryError::InvalidSeriesKey));
        assert!(matches!(
            isolated[2].as_ref().unwrap()[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));

        // 2b) All-invalid batch skips transaction completely (0 saves, 0 parses).
        reset_save_call_count();
        reset_parse_call_count();
        let all_bad = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![bad_key.clone()],
                observations: vec![observation(bad_key, reset, 10.0, 7 * DAY)],
                now: now + 120,
            }],
            &path,
            StorageMode::Generic,
            || now + 120,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(all_bad, vec![Err(HistoryError::InvalidSeriesKey)]);
        assert_eq!(save_call_count(), 0);
        assert_eq!(parse_call_count(), 0);

        // 3) MAX_SERIES full with active series: existing key succeeds while new key
        //    gets per-observation Err(StoreCapacity).
        let (cap_dir, cap_path) = temp_path("s1b-2-max-series");
        let cap_cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let mut full_series = Vec::with_capacity(MAX_SERIES);
        for index in 0..MAX_SERIES {
            let k = test_key("copilot", format!("active-{index:04}"), "window.v1");
            full_series.push(SeriesState {
                provider_id: k.provider_id,
                account_scope: k.account_scope,
                window_key: k.window_key,
                active_reset_at: Some(reset),
                last_activity_at: now,
                rollover: None,
                samples: vec![QuotaSample {
                    reset_at: normalize_sample_reset(reset, 7 * DAY, now),
                    duration_seconds: 7 * DAY,
                    duration_source: DurationSource::Provider,
                    used_percent: 10.0,
                    sampled_at: now,
                    origin: SampleOrigin::LiveV3,
                    plan: None,
                }],
            });
        }
        full_series.sort_by(series_order);
        let existing_key = full_series[0].key();
        let overflow_key = test_key("copilot", "brand-new-overflow", "window.v1");
        let mut full_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: full_series,
        };
        save_store_atomic_with_mode(StorageMode::Generic, &cap_path, &mut full_store).unwrap();

        let cap_res = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![existing_key.clone()],
                    observations: vec![observation(existing_key.clone(), reset, 30.0, 7 * DAY)],
                    now: now + 60,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![overflow_key.clone()],
                    observations: vec![observation(overflow_key.clone(), reset, 40.0, 7 * DAY)],
                    now: now + 60,
                },
            ],
            &cap_path,
            StorageMode::Generic,
            || now + 60,
            &cap_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert!(matches!(
            cap_res[0].as_ref().unwrap()[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));
        assert_eq!(
            cap_res[1].as_ref().unwrap()[0],
            Err(HistoryError::StoreCapacity)
        );

        // 4) Failed save returns Err(AtomicSave) and leaves cache empty.
        let save_fail = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![existing_key.clone()],
                observations: vec![observation(existing_key.clone(), reset, 55.0, 7 * DAY)],
                now: now + 120,
            }],
            &cap_path,
            StorageMode::Generic,
            || now + 120,
            &cap_cache,
            verified_file_fingerprint,
            |_, _| Err(io::Error::other("disk full")),
        );
        assert_eq!(save_fail, Err(HistoryError::AtomicSave));
        assert!(cap_cache.lock().unwrap().is_none());

        // 5) SEC-S1b-6: Store-level MAX_SAMPLES exhaustion with zero completed cycles
        //    returns Err(StoreCapacity) and leaves cache empty.
        let (max_s_dir, max_s_path) = temp_path("s1b-6-max-samples-active-only");
        let max_s_cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let duration = 7 * DAY; // 192 buckets per active cycle
        let aligned_reset = normalize_reset(reset, duration);
        let buckets_per_series = phase_bucket_count(duration);
        let full_active_series_count = MAX_SAMPLES / buckets_per_series; // 341 * 192 = 65472
        let remainder = MAX_SAMPLES % buckets_per_series; // 64
        let cycle_start = aligned_reset - duration;
        let sample_for_bucket = |bucket: usize| {
            let sampled_at =
                cycle_start + ((bucket as i64) * duration / buckets_per_series as i64) + 100;
            QuotaSample {
                reset_at: aligned_reset,
                duration_seconds: duration,
                duration_source: DurationSource::Provider,
                used_percent: ((bucket % 90) + 1) as f64,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            }
        };
        let mut active_only_series = Vec::with_capacity(full_active_series_count + 1);
        for index in 0..full_active_series_count {
            let k = test_key("codex", format!("full-{index:04}"), "weekly.v1");
            let samples: Vec<QuotaSample> =
                (0..buckets_per_series).map(sample_for_bucket).collect();
            let last_activity_at = samples.iter().map(|s| s.sampled_at).max().unwrap();
            active_only_series.push(SeriesState {
                provider_id: k.provider_id,
                account_scope: k.account_scope,
                window_key: k.window_key,
                active_reset_at: Some(aligned_reset),
                last_activity_at,
                rollover: None,
                samples,
            });
        }
        let target_partial_key = test_key("codex", "partial-final", "weekly.v1");
        let partial_samples: Vec<QuotaSample> = (0..remainder).map(sample_for_bucket).collect();
        let partial_last = partial_samples.iter().map(|s| s.sampled_at).max().unwrap();
        active_only_series.push(SeriesState {
            provider_id: target_partial_key.provider_id.clone(),
            account_scope: target_partial_key.account_scope.clone(),
            window_key: target_partial_key.window_key.clone(),
            active_reset_at: Some(aligned_reset),
            last_activity_at: partial_last,
            rollover: None,
            samples: partial_samples,
        });
        active_only_series.sort_by(series_order);
        let total_samples: usize = active_only_series.iter().map(|s| s.samples.len()).sum();
        assert_eq!(total_samples, MAX_SAMPLES);
        let max_activity = active_only_series
            .iter()
            .map(|s| s.last_activity_at)
            .max()
            .unwrap();
        let mut max_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: active_only_series,
        };
        assert!(validate_store_at(&max_store, max_activity));
        save_store_atomic_with_mode(StorageMode::Generic, &max_s_path, &mut max_store).unwrap();

        let query_now = max_activity;
        // `query_now` sits in bucket 191 (unused in `target_partial_key`, which has buckets 0..64),
        // pushing total active-only samples to MAX_SAMPLES + 1 with zero evictable completed cycles.
        // At exact `MAX_SAMPLES`, per-card isolation rejects ONLY the growing card (`r4868360166`),
        // and the single-card `record_observations_at_path_and_evaluate` wrapper surfaces
        // `Err(StoreCapacity)` directly.
        let per_card_cap = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![target_partial_key.clone()],
                observations: vec![observation(
                    target_partial_key.clone(),
                    aligned_reset,
                    95.0,
                    duration,
                )],
                now: query_now,
            }],
            &max_s_path,
            StorageMode::Generic,
            || query_now,
            &max_s_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(per_card_cap, vec![Err(HistoryError::StoreCapacity)]);

        // Pre-over-capacity loaded store (`MAX_SAMPLES + 1` active-only samples already on disk)
        // fails the whole transaction with `Err(StoreCapacity)` and leaves cache empty.
        let mut over_cap_store = max_store.clone();
        let extra_sample = sample_for_bucket(remainder);
        let target_series = over_cap_store
            .series
            .iter_mut()
            .find(|s| s.key() == target_partial_key)
            .unwrap();
        target_series.last_activity_at =
            target_series.last_activity_at.max(extra_sample.sampled_at);
        target_series.samples.push(extra_sample);
        assert_eq!(total_store_samples(&over_cap_store), MAX_SAMPLES + 1);
        assert!(validate_store_at(&over_cap_store, query_now));
        save_store_atomic_with_mode(StorageMode::Generic, &max_s_path, &mut over_cap_store)
            .unwrap();
        let store_cap_err = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![target_partial_key.clone()],
                observations: vec![observation(
                    target_partial_key.clone(),
                    aligned_reset,
                    95.0,
                    duration,
                )],
                now: query_now,
            }],
            &max_s_path,
            StorageMode::Generic,
            || query_now,
            &max_s_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        );
        assert_eq!(store_cap_err, Err(HistoryError::StoreCapacity));
        assert!(max_s_cache.lock().unwrap().is_none());

        fs::remove_dir_all(directory).unwrap();
        fs::remove_dir_all(cap_dir).unwrap();
        fs::remove_dir_all(max_s_dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn s1b_3_codex_v2_readonly_open_rejects_symlink_fifo_preserves_mode_and_uncached() {
        use std::os::unix::fs::{symlink, PermissionsExt as _};

        let (directory, v3_path) = temp_path("s1b-3-v2-readonly-security");
        let v2_path = directory.join(LEGACY_V2_FILE_NAME);
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let now = 72_000_000_i64;
        let duration = 10_080 * 60;
        let scope = HistoryScope::for_test("codex-s1b-3");
        let recent_reset = normalize_legacy_reset(now - 7 * DAY);
        let mut v2_samples: Vec<serde_json::Value> = [6_i64, 5, 4, 3, 2, 1]
            .into_iter()
            .enumerate()
            .map(|(idx, offset_days)| {
                serde_json::json!({
                    "accountKey": "acct-1",
                    "resetsAt": recent_reset,
                    "windowMinutes": 10080,
                    "usedPercent": 10.0 + idx as f64 * 10.0,
                    "sampledAt": recent_reset - offset_days * DAY
                })
            })
            .collect();
        v2_samples.push(serde_json::json!({
            "accountKey": "other-acct",
            "resetsAt": recent_reset,
            "windowMinutes": 10080,
            "usedPercent": 22.0,
            "sampledAt": recent_reset - 5 * DAY
        }));
        let v2_payload = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "samples": v2_samples
        }))
        .unwrap();

        // 1) Legacy v2 with mode 0o644 and 0o444 must NOT be chmodded.
        fs::write(&v2_path, &v2_payload).unwrap();
        fs::set_permissions(&v2_path, fs::Permissions::from_mode(0o644)).unwrap();
        let outcome = migrate_codex_v2_at_paths_with_cache(
            "acct-1",
            &scope,
            now,
            &v2_path,
            &v3_path,
            StorageMode::Generic,
            || now,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap();
        assert_eq!(outcome.imported_samples, 6);
        assert_eq!(outcome.skipped_samples, 1);
        assert_eq!(
            unix_mode(&v2_path),
            0o644,
            "v2 mode 0o644 must not be altered"
        );
        assert!(
            cache.lock().unwrap().is_none(),
            "mutating initial migration leaves CachedHistoryStore empty (#617 Round 5)"
        );
        // Clean no-op recheck against the disk-decoded v3 store populates `#617`'s warm store cache.
        let confirm = migrate_codex_v2_at_paths_with_cache(
            "acct-1",
            &scope,
            now + 10,
            &v2_path,
            &v3_path,
            StorageMode::Generic,
            || now + 10,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap();
        assert_eq!(confirm.imported_samples, 0);
        assert_eq!(confirm.skipped_samples, 1);
        assert!(cache.lock().unwrap().is_some());

        fs::set_permissions(&v2_path, fs::Permissions::from_mode(0o444)).unwrap();
        let _ = migrate_codex_v2_at_paths_with_cache(
            "acct-1",
            &scope,
            now + 60,
            &v2_path,
            &v3_path,
            StorageMode::Generic,
            || now + 60,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap();
        assert_eq!(
            unix_mode(&v2_path),
            0o444,
            "v2 mode 0o444 must not be altered"
        );

        // 2) v2 replaced with symlink -> silent fail-closed (0, 0).
        let real_v2 = directory.join("real-v2.json");
        fs::set_permissions(&v2_path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::rename(&v2_path, &real_v2).unwrap();
        symlink(&real_v2, &v2_path).unwrap();
        let sym_outcome = migrate_codex_v2_at_paths_with_cache(
            "acct-1",
            &scope,
            now + 120,
            &v2_path,
            &v3_path,
            StorageMode::Generic,
            || now + 120,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap();
        assert_eq!(
            sym_outcome,
            MigrationOutcome {
                imported_samples: 0,
                skipped_samples: 0,
            }
        );

        // 3) v2 replaced with a FIFO -> returns immediately without blocking.
        fs::remove_file(&v2_path).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(&v2_path)
            .status()
            .expect("mkfifo must be available on Unix");
        assert!(status.success());
        let fifo_start = std::time::Instant::now();
        let fifo_outcome = migrate_codex_v2_at_paths_with_cache(
            "acct-1",
            &scope,
            now + 180,
            &v2_path,
            &v3_path,
            StorageMode::Generic,
            || now + 180,
            &cache,
            verified_file_fingerprint,
        )
        .unwrap();
        assert!(
            fifo_start.elapsed() < std::time::Duration::from_secs(2),
            "FIFO must fail closed immediately without blocking"
        );
        assert_eq!(
            fifo_outcome,
            MigrationOutcome {
                imported_samples: 0,
                skipped_samples: 0,
            }
        );

        // 4) Oversized legacy v2 exceeds bounded read cap -> rejected cleanly.
        fs::remove_file(&v2_path).unwrap();
        fs::rename(&real_v2, &v2_path).unwrap();
        let oversized_err = read_legacy_v2_with_limit(&v2_path, v2_payload.len() - 1).unwrap_err();
        assert_eq!(oversized_err.kind(), io::ErrorKind::InvalidData);

        // 5) Uncached fallback (`fingerprint == None`) preserves idempotent migration parity.
        let uncached: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        for _ in 0..2 {
            let res = migrate_codex_v2_at_paths_with_cache(
                "acct-1",
                &scope,
                now + 240,
                &v2_path,
                &v3_path,
                StorageMode::Generic,
                || now + 240,
                &uncached,
                |_, _| None,
            )
            .unwrap();
            assert_eq!(res.imported_samples, 0);
            assert_eq!(res.skipped_samples, 1);
            assert!(uncached.lock().unwrap().is_none());
        }
        let _ = duration;
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn r4867901142_batch_preserves_rollover_candidate_until_its_own_card_applies() {
        let (directory, path) = temp_path("r4867901142-rollover-candidate-deadline");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let key_a = test_key("kiro", "acct-a", "session.v1");
        let key_b = test_key("claude", "acct-b", "session.v1");
        let old_reset = 76_000_000_i64;
        let duration = 5 * HOUR;
        let new_reset = old_reset + duration;
        let deadline = old_reset + agent_quota_duration::ROLLOVER_GRACE_SECONDS;
        let first_new_seen_at = deadline - 60;

        let seed_candidate_store = |target_path: &Path| {
            let mut store = Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![SeriesState {
                    provider_id: key_a.provider_id.clone(),
                    account_scope: key_a.account_scope.clone(),
                    window_key: key_a.window_key.clone(),
                    active_reset_at: Some(new_reset),
                    last_activity_at: first_new_seen_at,
                    rollover: Some(ObservedState::Candidate {
                        old_reset_at: old_reset,
                        old_seen_at: old_reset - 60,
                        new_reset_at: new_reset,
                        first_new_seen_at,
                    }),
                    samples: Vec::new(),
                }],
            };
            assert!(validate_store_at(&store, deadline));
            save_store_atomic_with_mode(StorageMode::Generic, target_path, &mut store).unwrap();
        };

        // Case 1: Card A arrives right ON its grace deadline `T`, while Card B arrives at `T + 1`.
        // Pre-apply retention MUST NOT expire Card A's Candidate at `max_batch_now = T + 1`.
        seed_candidate_store(&path);
        let obs_a = QuotaObservation {
            key: key_a.clone(),
            reset_at: Some(new_reset),
            used_percent: 15.0,
            provider: None,
            contract: None,
        };
        let obs_b = observation(key_b.clone(), deadline + 1 + 5 * HOUR, 25.0, 5 * HOUR);
        let res = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_a.clone()],
                    observations: vec![obs_a.clone()],
                    now: deadline,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_b.clone()],
                    observations: vec![obs_b],
                    now: deadline + 1,
                },
            ],
            &path,
            StorageMode::Generic,
            || deadline + 1,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(
            res[0].as_ref().unwrap()[0],
            Ok((
                HistoryOutcome::Ready {
                    duration_seconds: duration,
                    source: DurationSource::Observed,
                    sampled: true,
                },
                None,
                0,
            )),
            "Card A at its exact grace deadline must confirm rollover even when Card B is at deadline + 1"
        );
        let persisted = read_store(&path);
        let series_a = find_target_series(&persisted, &key_a).unwrap();
        assert_eq!(series_a.samples.len(), 1);
        assert_eq!(series_a.samples[0].sampled_at, deadline);

        // Case 2 (control): Card A arriving 1s past its OWN grace deadline (`deadline + 1`)
        // MUST expire its candidate and return `LearningDuration`.
        let (ctrl_dir, ctrl_path) = temp_path("r4867901142-own-deadline-expired");
        let ctrl_cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        seed_candidate_store(&ctrl_path);
        let ctrl_res = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![key_a.clone()],
                observations: vec![obs_a],
                now: deadline + 1,
            }],
            &ctrl_path,
            StorageMode::Generic,
            || deadline + 1,
            &ctrl_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(
            ctrl_res[0].as_ref().unwrap()[0],
            Ok((HistoryOutcome::LearningDuration, None, 0)),
            "Card A 1s past its own grace deadline must still expire its candidate"
        );

        fs::remove_dir_all(directory).unwrap();
        fs::remove_dir_all(ctrl_dir).unwrap();
    }

    #[test]
    fn r4867901142_idle_empty_rollover_expires_at_each_cards_own_clock() {
        let key_a = test_key("kiro", "acct-idle-a", "session.v1");
        let key_b = test_key("claude", "acct-idle-b", "session.v1");
        let t0 = 76_000_000_i64;
        let duration = 100 * DAY;
        let reset = t0 + duration;
        let ready = agent_quota_duration::ready_state(reset, t0, duration)
            .expect("100-day Ready rollover is valid");

        let seed_idle_ready_store = |target_path: &Path| {
            let mut store = Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![SeriesState {
                    provider_id: key_a.provider_id.clone(),
                    account_scope: key_a.account_scope.clone(),
                    window_key: key_a.window_key.clone(),
                    active_reset_at: Some(reset),
                    last_activity_at: t0,
                    rollover: Some(ready.clone()),
                    samples: Vec::new(),
                }],
            };
            assert!(validate_store_at(&store, t0));
            save_store_atomic_with_mode(StorageMode::Generic, target_path, &mut store).unwrap();
        };

        let obs_a = QuotaObservation {
            key: key_a.clone(),
            reset_at: Some(reset),
            used_percent: 25.0,
            provider: None,
            contract: None,
        };
        let obs_b = |now_b: i64| QuotaObservation {
            key: key_b.clone(),
            reset_at: Some(now_b + 5 * HOUR),
            used_percent: 10.0,
            provider: None,
            contract: Some(DurationEvidence::contract(5 * HOUR)),
        };

        // 1) Single-card arrival at `T0 + 57 * DAY` (> 56-day RETENTION_MIN_SECONDS):
        //    must expire the idle empty `Ready` rollover before apply and return `LearningDuration`.
        let t_57d = t0 + 57 * DAY;
        let (dir_single, path_single) = temp_path("r4867901142-idle-57d-single");
        let cache_single: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        seed_idle_ready_store(&path_single);
        let single_res = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![key_a.clone()],
                observations: vec![obs_a.clone()],
                now: t_57d,
            }],
            &path_single,
            StorageMode::Generic,
            || t_57d,
            &cache_single,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(
            single_res[0].as_ref().unwrap()[0],
            Ok((HistoryOutcome::LearningDuration, None, 0)),
            "single-card arrival after 56d idle must expire rollover before apply"
        );
        let stored_single = read_series_at_path(&key_a, &path_single, t_57d)
            .unwrap()
            .unwrap();
        assert!(stored_single.samples.is_empty());
        assert!(matches!(
            stored_single.rollover,
            Some(ObservedState::Watching { .. })
        ));

        // 2) Multi-card arrival with Card A at `T0 + 57 * DAY` and Card B at `T0 + 57 * DAY + 1`:
        //    Card A must also expire its 56-day-idle rollover before apply and return `LearningDuration`.
        let (dir_multi, path_multi) = temp_path("r4867901142-idle-57d-multi");
        let cache_multi: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        seed_idle_ready_store(&path_multi);
        let multi_res = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_a.clone()],
                    observations: vec![obs_a.clone()],
                    now: t_57d,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_b.clone()],
                    observations: vec![obs_b(t_57d + 1)],
                    now: t_57d + 1,
                },
            ],
            &path_multi,
            StorageMode::Generic,
            || t_57d + 1,
            &cache_multi,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(
            multi_res[0].as_ref().unwrap()[0],
            Ok((HistoryOutcome::LearningDuration, None, 0)),
            "multi-card arrival after 56d idle must expire Card A's rollover before apply"
        );

        // 3) Boundary case: Card A arrives right at `T0 + 56 * DAY` while Card B arrives
        //    at `T0 + 56 * DAY + 1`. Card A's rollover MUST remain alive (NOT prematurely
        //    expired by Card B's clock) and record its sample as `Ready`.
        let t_56d = t0 + RETENTION_MIN_SECONDS;
        let (dir_bound, path_bound) = temp_path("r4867901142-idle-56d-boundary");
        let cache_bound: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        seed_idle_ready_store(&path_bound);
        let bound_res = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_a.clone()],
                    observations: vec![obs_a],
                    now: t_56d,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_b.clone()],
                    observations: vec![obs_b(t_56d + 1)],
                    now: t_56d + 1,
                },
            ],
            &path_bound,
            StorageMode::Generic,
            || t_56d + 1,
            &cache_bound,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        assert_eq!(
            bound_res[0].as_ref().unwrap()[0],
            Ok((
                HistoryOutcome::Ready {
                    duration_seconds: duration,
                    source: DurationSource::Observed,
                    sampled: true,
                },
                None,
                0,
            )),
            "Card A arriving at exact 56d boundary must keep its Ready rollover even when Card B is at 56d + 1s"
        );
        let stored_bound = read_series_at_path(&key_a, &path_bound, t_56d + 1)
            .unwrap()
            .unwrap();
        assert_eq!(stored_bound.samples.len(), 1);
        assert_eq!(stored_bound.samples[0].sampled_at, t_56d);

        fs::remove_dir_all(dir_single).unwrap();
        fs::remove_dir_all(dir_multi).unwrap();
        fs::remove_dir_all(dir_bound).unwrap();
    }

    #[test]
    fn r4867901162_shared_key_card_evaluates_before_later_card_replaces_bucket() {
        let (directory, path) = temp_path("r4867901162-shared-key-eval-before-overwrite");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let shared_key = test_key("cursor", "shared-user-eval", "weekly.v1");
        let duration = 5 * HOUR; // 18_000s, 48 buckets (375s per bucket)
        let reset = normalize_reset(77_000_000_i64, duration);
        let start = reset - duration;

        // Seed 5 linearly rising partial-current buckets (phases 0.02..0.14).
        let seed_samples: Vec<QuotaSample> = [0.02, 0.05, 0.08, 0.11, 0.14]
            .into_iter()
            .map(|p| {
                let sampled_at = start + (p * duration as f64) as i64;
                QuotaSample {
                    reset_at: reset,
                    duration_seconds: duration,
                    duration_source: DurationSource::Provider,
                    used_percent: 50.0 * p,
                    sampled_at,
                    origin: SampleOrigin::LiveV3,
                    plan: None,
                }
            })
            .collect();
        let last_seed = seed_samples.iter().map(|s| s.sampled_at).max().unwrap();
        let mut initial_store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: shared_key.provider_id.clone(),
                account_scope: shared_key.account_scope.clone(),
                window_key: shared_key.window_key.clone(),
                active_reset_at: Some(reset),
                last_activity_at: last_seed,
                rollover: None,
                samples: seed_samples,
            }],
        };
        assert!(validate_store_at(&initial_store, last_seed));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut initial_store).unwrap();

        // Card 1 adds the 6th usable bucket at phase ~0.17 (T1); Card 2 lands in the
        // SAME phase bucket 10s later (T2 = T1 + 10) with >= 1.0 delta, replacing Card 1's sample.
        let t1 = start + (0.17 * duration as f64) as i64;
        let t2 = t1 + 10;
        assert_eq!(
            phase_bucket(reset, duration, t1),
            phase_bucket(reset, duration, t2),
            "control: Card 1 and Card 2 must fall in the exact same phase bucket"
        );
        let used_1 = 50.0 * 0.17; // 8.5 -> linear fit RMSE = 0
        let used_2 = used_1 + 2.0; // 10.5 -> delta 2.0 >= 1.0 replaces bucket with sampled_at = t2

        reset_save_call_count();
        let res = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![shared_key.clone()],
                    observations: vec![observation(shared_key.clone(), reset, used_1, duration)],
                    now: t1,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![shared_key.clone()],
                    observations: vec![observation(shared_key.clone(), reset, used_2, duration)],
                    now: t2,
                },
            ],
            &path,
            StorageMode::Generic,
            || t2,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert_eq!(save_call_count(), 1);
        let (outcome1, pace1, _) = res[0].as_ref().unwrap()[0].as_ref().unwrap();
        let (outcome2, pace2, _) = res[1].as_ref().unwrap()[0].as_ref().unwrap();
        assert!(matches!(
            outcome1,
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        assert!(matches!(
            outcome2,
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        assert!(
            pace1.is_some(),
            "Card 1 must evaluate with all 6 buckets before Card 2 overwrites its bucket with T2 > T1"
        );
        assert!(pace2.is_some());

        // Persisted store keeps Card 2's sample as the bucket winner.
        let persisted = read_store(&path);
        let series = find_target_series(&persisted, &shared_key).unwrap();
        assert_eq!(series.samples.len(), 6);
        let winning = series.samples.last().unwrap();
        assert_eq!(winning.sampled_at, t2);
        assert_eq!(winning.used_percent, used_2);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn r4868360146_earlier_card_sees_56d_boundary_cycle_before_final_pruning() {
        let (directory, path) = temp_path("r4868360146-56d-boundary-cycle");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let key_a = test_key("kiro", "acct-56d-a", "session.v1");
        let key_b = test_key("claude", "acct-56d-b", "session.v1");
        let duration = 5 * HOUR;
        let t = 80_000_000_i64;
        // Completed cycle right at Card A's exact 56-day retention boundary (`t - 56d`),
        // which falls strictly past Card B's cutoff (`t + 10 - 56d`).
        let boundary_reset = normalize_reset(
            t - RETENTION_MIN_SECONDS + duration_quantum(duration),
            duration,
        );
        let card_a_now = boundary_reset + RETENTION_MIN_SECONDS;
        let card_b_now = card_a_now + 10;
        let mut samples = complete_cycle(boundary_reset, duration, 80.0);
        samples.sort_by(sample_order);
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: key_a.provider_id.clone(),
                account_scope: key_a.account_scope.clone(),
                window_key: key_a.window_key.clone(),
                active_reset_at: None,
                last_activity_at: samples.iter().map(|s| s.sampled_at).max().unwrap(),
                rollover: None,
                samples,
            }],
        };
        assert!(validate_store_at(&store, card_a_now));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_a.clone()],
                    observations: vec![observation(
                        key_a.clone(),
                        card_a_now + 3 * HOUR,
                        25.0,
                        duration,
                    )],
                    now: card_a_now,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_b.clone()],
                    observations: vec![observation(
                        key_b.clone(),
                        card_b_now + 3 * HOUR,
                        15.0,
                        duration,
                    )],
                    now: card_b_now,
                },
            ],
            &path,
            StorageMode::Generic,
            || card_b_now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        let (outcome_a, pace_a, complete_cycles_a) =
            results[0].as_ref().unwrap()[0].as_ref().unwrap();
        assert!(matches!(
            outcome_a,
            HistoryOutcome::Ready { sampled: true, .. }
        ));
        assert_eq!(
            *complete_cycles_a, 1,
            "Card A at T must still see its cycle at T - 56d before final pruning at T + 10s"
        );
        assert!(pace_a.is_some());

        // Final save pruned at `max_batch_now = T + 10s`, so the expired boundary cycle is gone on disk.
        let stored_a = read_series_at_path(&key_a, &path, card_b_now)
            .unwrap()
            .unwrap();
        assert!(
            stored_a
                .samples
                .iter()
                .all(|s| s.reset_at != boundary_reset),
            "final round-wide retention at T + 10s must prune the expired boundary cycle"
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn r4868360153_expired_candidate_prunes_sparse_future_sample_before_reset_check() {
        let (directory, path) = temp_path("r4868360153-expired-candidate-sparse-sample");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let key_a = test_key("kiro", "acct-sparse", "session.v1");
        let duration = 5 * HOUR;
        let old_reset = 81_000_000_i64;
        let new_reset = normalize_reset(old_reset + duration, duration);
        let first_new_seen_at = old_reset + 60;
        let query_now = old_reset + agent_quota_duration::ROLLOVER_GRACE_SECONDS + 1; // +901s

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: key_a.provider_id.clone(),
                account_scope: key_a.account_scope.clone(),
                window_key: key_a.window_key.clone(),
                active_reset_at: Some(new_reset),
                last_activity_at: first_new_seen_at,
                rollover: Some(ObservedState::Candidate {
                    old_reset_at: old_reset,
                    old_seen_at: old_reset - 60,
                    new_reset_at: new_reset,
                    first_new_seen_at,
                }),
                samples: vec![QuotaSample {
                    reset_at: new_reset,
                    duration_seconds: duration,
                    duration_source: DurationSource::Contract,
                    used_percent: 5.0,
                    sampled_at: first_new_seen_at,
                    origin: SampleOrigin::LiveV3,
                    plan: None,
                }],
            }],
        };
        assert!(validate_store_at(&store, query_now));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        // Provider now reports a reset 1 hour earlier than the stale Candidate's `new_reset`
        // with valid contract duration evidence.
        let earlier_reset = new_reset - HOUR;
        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![key_a.clone()],
                observations: vec![observation(key_a.clone(), earlier_reset, 20.0, duration)],
                now: query_now,
            }],
            &path,
            StorageMode::Generic,
            || query_now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert_eq!(
            results[0].as_ref().unwrap()[0],
            Ok((
                HistoryOutcome::Ready {
                    duration_seconds: duration,
                    source: DurationSource::Provider,
                    sampled: true,
                },
                None,
                0,
            )),
            "sparse sample from expired Candidate must be pruned before reset check so earlier reset records"
        );
        let stored = read_series_at_path(&key_a, &path, query_now)
            .unwrap()
            .unwrap();
        assert_eq!(stored.samples.len(), 1);
        assert_eq!(stored.samples[0].sampled_at, query_now);
        assert_eq!(stored.samples[0].used_percent, 20.0);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn r4868360166_max_samples_isolates_growing_card_while_size_neutral_sibling_persists() {
        let (directory, path) = temp_path("r4868360166-max-samples-sibling-isolation");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let duration = 7 * DAY; // 192 buckets per active cycle
        let aligned_reset = normalize_reset(82_000_000_i64, duration);
        let buckets_per_series = phase_bucket_count(duration);
        let full_active_series_count = MAX_SAMPLES / buckets_per_series;
        let remainder = MAX_SAMPLES % buckets_per_series;
        let cycle_start = aligned_reset - duration;
        let sample_for_bucket = |bucket: usize| {
            let sampled_at =
                cycle_start + ((bucket as i64) * duration / buckets_per_series as i64) + 100;
            QuotaSample {
                reset_at: aligned_reset,
                duration_seconds: duration,
                duration_source: DurationSource::Provider,
                used_percent: ((bucket % 80) + 1) as f64,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            }
        };

        let mut series = Vec::with_capacity(full_active_series_count + 1);
        let mut sibling_key = None;
        for index in 0..full_active_series_count {
            let k = test_key("codex", format!("full-sib-{index:04}"), "weekly.v1");
            if index == 0 {
                sibling_key = Some(k.clone());
            }
            let samples: Vec<QuotaSample> =
                (0..buckets_per_series).map(sample_for_bucket).collect();
            let last_activity_at = samples.iter().map(|s| s.sampled_at).max().unwrap();
            series.push(SeriesState {
                provider_id: k.provider_id,
                account_scope: k.account_scope,
                window_key: k.window_key,
                active_reset_at: Some(aligned_reset),
                last_activity_at,
                rollover: None,
                samples,
            });
        }
        let sibling_key = sibling_key.unwrap();
        let growing_key = test_key("codex", "partial-grow", "weekly.v1");
        let partial_samples: Vec<QuotaSample> = (0..remainder).map(sample_for_bucket).collect();
        let partial_last = partial_samples.iter().map(|s| s.sampled_at).max().unwrap();
        series.push(SeriesState {
            provider_id: growing_key.provider_id.clone(),
            account_scope: growing_key.account_scope.clone(),
            window_key: growing_key.window_key.clone(),
            active_reset_at: Some(aligned_reset),
            last_activity_at: partial_last,
            rollover: None,
            samples: partial_samples,
        });
        series.sort_by(series_order);
        assert_eq!(
            series.iter().map(|s| s.samples.len()).sum::<usize>(),
            MAX_SAMPLES
        );
        let max_activity = series.iter().map(|s| s.last_activity_at).max().unwrap();
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series,
        };
        assert!(validate_store_at(&store, max_activity));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        // Card A (`growing_key`) adds unused bucket 191 -> exceeds MAX_SAMPLES, rejected with StoreCapacity.
        // Card B (`sibling_key`) replaces existing bucket 191 with +5.0% delta (size-neutral) -> succeeds & persists!
        let query_now = max_activity + 10;
        let sibling_new_used = ((191 % 80) + 1) as f64 + 5.0;
        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![growing_key.clone()],
                    observations: vec![observation(
                        growing_key.clone(),
                        aligned_reset,
                        95.0,
                        duration,
                    )],
                    now: query_now,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![sibling_key.clone()],
                    observations: vec![observation(
                        sibling_key.clone(),
                        aligned_reset,
                        sibling_new_used,
                        duration,
                    )],
                    now: query_now,
                },
            ],
            &path,
            StorageMode::Generic,
            || query_now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert_eq!(
            results[0],
            Err(HistoryError::StoreCapacity),
            "Card A adding a new bucket at MAX_SAMPLES must fail with StoreCapacity"
        );
        assert!(
            matches!(
                results[1].as_ref().unwrap()[0],
                Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
            ),
            "Card B's size-neutral replacement must succeed in the same batch"
        );

        let persisted_growing = read_series_at_path(&growing_key, &path, query_now)
            .unwrap()
            .unwrap();
        assert_eq!(
            persisted_growing.samples.len(),
            remainder,
            "Card A's rolled-back bucket must not persist"
        );
        let persisted_sibling = read_series_at_path(&sibling_key, &path, query_now)
            .unwrap()
            .unwrap();
        assert_eq!(persisted_sibling.samples.len(), buckets_per_series);
        assert_eq!(
            persisted_sibling.samples.last().unwrap().used_percent,
            sibling_new_used,
            "Card B's size-neutral replacement must persist on disk"
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn r4868360166_store_capacity_rollback_restores_evicted_inactive_series_without_saving() {
        let (directory, path) = temp_path("r4868360166-restore-evicted-inactive-series");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let duration = 7 * DAY; // 192 buckets per cycle
        let buckets_per_series = phase_bucket_count(duration);
        let active_series_count = MAX_SERIES - 1; // 511
        let active_samples_budget = MAX_SAMPLES - 1; // 65_535
        let base_per_series = active_samples_budget / active_series_count; // 128
        let extra_series_count = active_samples_budget % active_series_count; // 127
        assert!(base_per_series + 1 < buckets_per_series);

        let aligned_reset = normalize_reset(83_000_000_i64, duration);
        let cycle_start = aligned_reset - duration;
        let sample_for_bucket = |reset_at: i64, bucket: usize| {
            let start = reset_at - duration;
            let sampled_at = start + ((bucket as i64) * duration / buckets_per_series as i64) + 100;
            QuotaSample {
                reset_at,
                duration_seconds: duration,
                duration_source: DurationSource::Provider,
                used_percent: ((bucket % 80) + 1) as f64,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            }
        };

        // Pick `query_now` in unused bucket 191 of `aligned_reset`, strictly after `inactive_reset + 900`.
        let query_now = cycle_start + ((191_i64) * duration / buckets_per_series as i64) + 100;
        let inactive_reset = normalize_reset(
            query_now - agent_quota_duration::ROLLOVER_GRACE_SECONDS - 3_600,
            duration,
        );
        assert!(inactive_reset < query_now - agent_quota_duration::ROLLOVER_GRACE_SECONDS);

        let mut series = Vec::with_capacity(MAX_SERIES);
        let mut existing_key = None;
        for index in 0..active_series_count {
            let k = test_key("codex", format!("act-511-{index:04}"), "weekly.v1");
            if index == 0 {
                existing_key = Some(k.clone());
            }
            let count = base_per_series + usize::from(index < extra_series_count);
            let samples: Vec<QuotaSample> = (0..count)
                .map(|bucket| sample_for_bucket(aligned_reset, bucket))
                .collect();
            let last_activity_at = samples.iter().map(|s| s.sampled_at).max().unwrap();
            series.push(SeriesState {
                provider_id: k.provider_id,
                account_scope: k.account_scope,
                window_key: k.window_key,
                active_reset_at: Some(aligned_reset),
                last_activity_at,
                rollover: None,
                samples,
            });
        }
        let existing_key = existing_key.unwrap();

        // 1 inactive series `I` holding 1 active-group sample for `inactive_reset < query_now - 900`:
        // survives pre-apply `retain_series`, is inactive (`series_is_active == false`), so Step 2
        // `admit` evicts `I` to make room for `new_key`.
        let inactive_key = test_key("claude", "inactive-victim", "weekly.v1");
        let inactive_sample = sample_for_bucket(inactive_reset, 10);
        let inactive_state = SeriesState {
            provider_id: inactive_key.provider_id.clone(),
            account_scope: inactive_key.account_scope.clone(),
            window_key: inactive_key.window_key.clone(),
            active_reset_at: Some(inactive_reset),
            last_activity_at: inactive_sample.sampled_at,
            rollover: None,
            samples: vec![inactive_sample],
        };
        series.push(inactive_state.clone());
        series.sort_by(series_order);
        assert_eq!(series.len(), MAX_SERIES);
        assert_eq!(
            series.iter().map(|s| s.samples.len()).sum::<usize>(),
            MAX_SAMPLES
        );
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series,
        };
        assert!(validate_store_at(&store, query_now));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        // 2-window card (`new_key` + `existing_key` unused bucket 191):
        // Step 2 evicts `inactive_key` (65_536 -> 65_535), Step 3 adds 2 samples (65_535 -> 65_537 > MAX_SAMPLES),
        // Step 5 fails with `StoreCapacity` and MUST roll back BOTH `card_rollback` AND `inactive_key`
        // so net store is unchanged, `save_call_count() == 0`, and `#[cfg(test)]` `mutated` shadow assert holds.
        let new_key = test_key("kiro", "brand-new-513", "weekly.v1");
        reset_save_call_count();
        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![new_key.clone(), existing_key.clone()],
                observations: vec![
                    observation(new_key.clone(), aligned_reset, 12.0, duration),
                    observation(existing_key.clone(), aligned_reset, 95.0, duration),
                ],
                now: query_now,
            }],
            &path,
            StorageMode::Generic,
            || query_now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert_eq!(
            results,
            vec![Err(HistoryError::StoreCapacity)],
            "2-window card exceeding MAX_SAMPLES after evicting inactive series must return StoreCapacity"
        );
        assert_eq!(
            save_call_count(),
            0,
            "rolled-back single-card StoreCapacity with no other mutations must skip disk save"
        );
        let persisted_inactive = read_series_at_path(&inactive_key, &path, query_now)
            .unwrap()
            .expect("evicted inactive series I must be restored intact on disk");
        assert_eq!(persisted_inactive, inactive_state);
        assert!(
            read_series_at_path(&new_key, &path, query_now)
                .unwrap()
                .is_none(),
            "rolled-back new_key must not exist on disk"
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn body_1603_shared_key_card_enforces_eight_cycle_cap_before_evaluating() {
        let (directory, path) = temp_path("body-1603-shared-key-eight-cycle-cap");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let shared_key = test_key("cursor", "shared-cap-8", "weekly.v1");
        // 6-day nominal duration: `retention_limits(6 * DAY)` is `(8 cycles, 56 days)`,
        // so 8 non-overlapping completed cycles span only 48 days — every one sits
        // strictly inside the 56-day horizon and survives pre-apply retention.
        let duration = 6 * DAY;
        let (cap_cycles, horizon) = retention_limits(duration);
        assert_eq!(cap_cycles, 8);
        assert_eq!(horizon, 56 * DAY);

        let active_start = normalize_reset(90_000_000_i64, duration);
        let current_reset = active_start + duration;
        let mut samples = Vec::new();
        for offset in 0..8_i64 {
            let cycle_reset = active_start - offset * duration;
            samples.extend(complete_cycle(cycle_reset, duration, 70.0));
        }
        // Plus an in-progress active window at `current_reset > card1_now` with 6 readings
        // up to phase 0.42; Card 1's goodwill reset at `card1_now` closes it into a 9th
        // completed cycle, requiring post-apply retention BEFORE `calculate_target`.
        let active_phases = [0.01_f64, 0.08, 0.16, 0.24, 0.32, 0.42];
        for (idx, phase) in active_phases.iter().enumerate() {
            samples.push(quota_sample(
                current_reset,
                duration,
                *phase,
                (50.0 * phase).max(1.0) + idx as f64 * 0.1,
                SampleOrigin::LiveV3,
            ));
        }
        samples.sort_by(sample_order);
        let last_activity = samples.iter().map(|s| s.sampled_at).max().unwrap();
        let card1_now = last_activity + 60;
        let card2_now = card1_now + 30;
        let next_reset = card1_now + duration;
        assert!(current_reset > card1_now);
        assert!(
            active_start - 7 * duration > card1_now - horizon,
            "all 8 prior completed cycles must sit strictly inside the 56-day retention horizon"
        );

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![SeriesState {
                provider_id: shared_key.provider_id.clone(),
                account_scope: shared_key.account_scope.clone(),
                window_key: shared_key.window_key.clone(),
                active_reset_at: Some(current_reset),
                last_activity_at: last_activity,
                rollover: None,
                samples,
            }],
        };
        assert!(validate_store_at(&store, card1_now));

        // Direct control proving post-apply retention is load-bearing (`r4868679133`):
        // pre-apply retention keeps all 8 prior cycles, applying Card 1 closes a 9th
        // modelable cycle, and evaluating BEFORE post-apply retention would report 9.
        let mut control_series = store.series[0].clone();
        retain_series(&mut control_series, card1_now);
        assert_eq!(
            retention_cycles(&control_series, card1_now).len(),
            8,
            "pre-apply retention must keep all 8 prior completed cycles"
        );
        let _ = apply_known_duration(
            &mut control_series,
            next_reset,
            duration,
            DurationSource::Provider,
            0.0,
            card1_now,
        );
        assert_eq!(
            retention_cycles(&control_series, card1_now).len(),
            9,
            "applying Card 1 must close a 9th modelable cycle before post-apply retention"
        );
        let pre_post_retain_calc = calculate_target(
            &Store {
                schema_version: HISTORY_SCHEMA_VERSION,
                series: vec![control_series],
            },
            &shared_key,
            next_reset,
            duration,
            0.0,
            card1_now,
        );
        assert_eq!(
            pre_post_retain_calc.complete_cycles, 9,
            "without post-apply retention, Card 1 would evaluate 9 complete cycles"
        );

        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![shared_key.clone()],
                    observations: vec![observation(shared_key.clone(), next_reset, 0.0, duration)],
                    now: card1_now,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![shared_key.clone()],
                    observations: vec![observation(shared_key.clone(), next_reset, 5.0, duration)],
                    now: card2_now,
                },
            ],
            &path,
            StorageMode::Generic,
            || card2_now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        let (_, _, cycles_1) = results[0].as_ref().unwrap()[0].as_ref().unwrap();
        let (_, _, cycles_2) = results[1].as_ref().unwrap()[0].as_ref().unwrap();
        assert_eq!(
            *cycles_1, cap_cycles,
            "Card 1 on a shared key must evaluate against the 8-cycle cap after post-apply retention, not 9"
        );
        assert_eq!(*cycles_2, cap_cycles);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn r4869061122_oversized_restored_store_recovers_after_candidate_expired_watching_retention() {
        let (directory, path) = temp_path("r4869061122-oversized-expired-watching-recovery");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let duration = 7 * DAY; // 192 buckets per cycle
        let buckets_per_series = phase_bucket_count(duration);
        let aligned_reset = normalize_reset(88_000_000_i64, duration);
        let sample_for_bucket = |reset_at: i64, bucket: usize| {
            let start = reset_at - duration;
            let sampled_at = start + ((bucket as i64) * duration / buckets_per_series as i64) + 100;
            QuotaSample {
                reset_at,
                duration_seconds: duration,
                duration_source: DurationSource::Provider,
                used_percent: ((bucket % 80) + 1) as f64,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            }
        };

        // Build 341 full active series (65,472 samples) + 1 partial active series with 63 samples
        // = 65,535 active samples (`MAX_SAMPLES - 1`), zero completed cycles.
        let full_count = MAX_SAMPLES / buckets_per_series; // 341 * 192 = 65_472
        let partial_count = MAX_SAMPLES - full_count * buckets_per_series - 1; // 63
        let mut series = Vec::with_capacity(full_count + 2);
        for index in 0..full_count {
            let k = test_key("codex", format!("oversized-full-{index:04}"), "weekly.v1");
            let samples: Vec<QuotaSample> = (0..buckets_per_series)
                .map(|b| sample_for_bucket(aligned_reset, b))
                .collect();
            let last_activity_at = samples.iter().map(|s| s.sampled_at).max().unwrap();
            series.push(SeriesState {
                provider_id: k.provider_id,
                account_scope: k.account_scope,
                window_key: k.window_key,
                active_reset_at: Some(aligned_reset),
                last_activity_at,
                rollover: None,
                samples,
            });
        }
        let partial_key = test_key("codex", "oversized-partial", "weekly.v1");
        let partial_samples: Vec<QuotaSample> = (0..partial_count)
            .map(|b| sample_for_bucket(aligned_reset, b))
            .collect();
        let partial_last = partial_samples.iter().map(|s| s.sampled_at).max().unwrap();
        series.push(SeriesState {
            provider_id: partial_key.provider_id,
            account_scope: partial_key.account_scope,
            window_key: partial_key.window_key,
            active_reset_at: Some(aligned_reset),
            last_activity_at: partial_last,
            rollover: None,
            samples: partial_samples,
        });

        // Plus 1 observed candidate series holding 2 sparse samples protected by an expired
        // `Watching` rollover -> total restored samples = 65,535 + 2 = `MAX_SAMPLES + 1`.
        let max_active_ts = series.iter().map(|s| s.last_activity_at).max().unwrap();
        let query_now = max_active_ts + 10;
        let expired_reset = normalize_reset(
            query_now - agent_quota_duration::ROLLOVER_GRACE_SECONDS - 600,
            duration,
        );
        assert!(expired_reset + agent_quota_duration::ROLLOVER_GRACE_SECONDS < query_now);
        let candidate_key = test_key("kiro", "oversized-expired-watching", "weekly.v1");
        let sparse_samples = vec![
            sample_for_bucket(expired_reset, 1),
            sample_for_bucket(expired_reset, 2),
        ];
        let sparse_last = sparse_samples.iter().map(|s| s.sampled_at).max().unwrap();
        series.push(SeriesState {
            provider_id: candidate_key.provider_id.clone(),
            account_scope: candidate_key.account_scope.clone(),
            window_key: candidate_key.window_key.clone(),
            active_reset_at: Some(expired_reset),
            last_activity_at: sparse_last,
            rollover: Some(ObservedState::Watching {
                reset_at: expired_reset,
                first_seen_at: sparse_samples[0].sampled_at,
                last_seen_at: sparse_last,
                consecutive_count: 2,
            }),
            samples: sparse_samples,
        });
        series.sort_by(series_order);
        assert_eq!(
            series.iter().map(|s| s.samples.len()).sum::<usize>(),
            MAX_SAMPLES + 1
        );

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series,
        };
        assert!(validate_store_at(&store, query_now));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        // Batch observes `candidate_key` with a fresh weekly reset: pre-apply candidate
        // retention clears the expired `Watching` rollover + drops its 2 sparse samples
        // (65,537 -> 65,535), then records the fresh sample (65,536 == MAX_SAMPLES)!
        let fresh_reset = query_now + duration / 2;
        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![candidate_key.clone()],
                observations: vec![observation(
                    candidate_key.clone(),
                    fresh_reset,
                    18.0,
                    duration,
                )],
                now: query_now,
            }],
            &path,
            StorageMode::Generic,
            || query_now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert_eq!(
            results[0].as_ref().unwrap()[0],
            Ok((
                HistoryOutcome::Ready {
                    duration_seconds: duration,
                    source: DurationSource::Provider,
                    sampled: true,
                },
                None,
                0,
            )),
            "oversized restored store must recover after candidate expired-Watching retention"
        );
        let persisted = read_series_at_path(&candidate_key, &path, query_now)
            .unwrap()
            .unwrap();
        assert_eq!(persisted.samples.len(), 1);
        assert_eq!(persisted.samples[0].sampled_at, query_now);
        assert_eq!(persisted.samples[0].used_percent, 18.0);
        assert_eq!(total_store_samples(&read_store(&path)), MAX_SAMPLES);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn r4869278080_oversized_restore_does_not_repeat_pre_apply_retention_at_same_clock() {
        let (directory, path) = temp_path("r4869278080-no-double-pre-apply-retention");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let duration_30d = 30 * DAY;
        let duration_7d = 7 * DAY;
        let buckets_7d = phase_bucket_count(duration_7d); // 192
        let t = 92_000_000_i64;

        // Target observed series contains 3 groups (24 samples):
        // 1) Completed 30-day cycle at `T - 200d` (8 samples): dropped by first retention
        //    pass (148-day median horizon of `[30d, 7d]`), freeing 8 samples so total drops
        //    back within `MAX_SAMPLES`.
        // 2) Completed weekly cycle at `T - 60d` (8 samples): survives the first pass's
        //    148-day horizon, and MUST NOT be dropped by a redundant second pre-apply
        //    retention pass (which would see only `[7d]` -> 56-day horizon!).
        // 3) Active 30-day cycle resetting at `T + 600` (8 samples covering `[0.01..0.99]`):
        //    closed into a ~30-day completed cycle when Card 1 arrives at `T` with `T + 30d`,
        //    so post-apply retention again sees `[~30d, 7d]` -> 148-day horizon and keeps BOTH!
        let old_30d_reset = normalize_reset(t - 200 * DAY, duration_30d);
        let mid_7d_reset = normalize_reset(t - 60 * DAY, duration_7d);
        let active_30d_reset = normalize_reset(t + 600, duration_30d);
        assert!(active_30d_reset > t);
        let mut target_samples = complete_cycle(old_30d_reset, duration_30d, 75.0);
        target_samples.extend(complete_cycle(mid_7d_reset, duration_7d, 65.0));
        let active_30d_samples = complete_cycle(active_30d_reset, duration_30d, 70.0);
        assert!(active_30d_samples.iter().all(|s| s.sampled_at < t));
        target_samples.extend(active_30d_samples);
        target_samples.sort_by(sample_order);
        assert_eq!(target_samples.len(), 24);
        let target_last = target_samples.iter().map(|s| s.sampled_at).max().unwrap();
        let target_key = test_key("kiro", "r4869278080-target", "monthly.v1");

        // Fill active filler series so total restored samples = `MAX_SAMPLES + 1` (65,537).
        let filler_budget = MAX_SAMPLES + 1 - target_samples.len(); // 65,513
        let filler_full_count = filler_budget / buckets_7d; // 341 * 192 = 65,472
        let filler_rem = filler_budget % buckets_7d; // 41
        let filler_reset = normalize_reset(t + 600, duration_7d);
        let filler_start = filler_reset - duration_7d;
        let filler_sample = |bucket: usize| {
            let sampled_at =
                filler_start + ((bucket as i64) * duration_7d / buckets_7d as i64) + 100;
            QuotaSample {
                reset_at: filler_reset,
                duration_seconds: duration_7d,
                duration_source: DurationSource::Provider,
                used_percent: ((bucket % 80) + 1) as f64,
                sampled_at: sampled_at.min(t - 10),
                origin: SampleOrigin::LiveV3,
                plan: None,
            }
        };
        let mut series = Vec::with_capacity(filler_full_count + 2);
        for index in 0..filler_full_count {
            let k = test_key("codex", format!("r4869278080-fill-{index:04}"), "weekly.v1");
            // Keep filler samples strictly before `t` and in distinct buckets.
            let samples: Vec<QuotaSample> = (0..buckets_7d)
                .map(|b| {
                    let s = filler_sample(b);
                    QuotaSample {
                        sampled_at: filler_start
                            + ((b as i64) * duration_7d / buckets_7d as i64)
                            + 10,
                        ..s
                    }
                })
                .collect();
            let last_activity_at = samples.iter().map(|s| s.sampled_at).max().unwrap();
            series.push(SeriesState {
                provider_id: k.provider_id,
                account_scope: k.account_scope,
                window_key: k.window_key,
                active_reset_at: Some(filler_reset),
                last_activity_at,
                rollover: None,
                samples,
            });
        }
        let rem_key = test_key("codex", "r4869278080-fill-rem", "weekly.v1");
        let rem_samples: Vec<QuotaSample> = (0..filler_rem)
            .map(|b| {
                let s = filler_sample(b);
                QuotaSample {
                    sampled_at: filler_start + ((b as i64) * duration_7d / buckets_7d as i64) + 10,
                    ..s
                }
            })
            .collect();
        let rem_last = rem_samples.iter().map(|s| s.sampled_at).max().unwrap();
        series.push(SeriesState {
            provider_id: rem_key.provider_id,
            account_scope: rem_key.account_scope,
            window_key: rem_key.window_key,
            active_reset_at: Some(filler_reset),
            last_activity_at: rem_last,
            rollover: None,
            samples: rem_samples,
        });
        series.push(SeriesState {
            provider_id: target_key.provider_id.clone(),
            account_scope: target_key.account_scope.clone(),
            window_key: target_key.window_key.clone(),
            active_reset_at: Some(active_30d_reset),
            last_activity_at: target_last,
            rollover: None,
            samples: target_samples,
        });
        series.sort_by(series_order);
        assert_eq!(
            series.iter().map(|s| s.samples.len()).sum::<usize>(),
            MAX_SAMPLES + 1
        );

        let query_now = series
            .iter()
            .map(|s| s.last_activity_at)
            .max()
            .unwrap()
            .max(t);
        // Ensure `query_now == t` by placing `filler_reset` so all filler samples sit before `t`.
        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series,
        };
        assert_eq!(query_now, t);
        assert!(validate_store_at(&store, t));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        let next_30d_reset = t + duration_30d;
        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![target_key.clone()],
                observations: vec![observation(
                    target_key.clone(),
                    next_30d_reset,
                    0.0,
                    duration_30d,
                )],
                now: t,
            }],
            &path,
            StorageMode::Generic,
            || t,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        let (outcome, _, complete_cycles) = results[0].as_ref().unwrap()[0].as_ref().unwrap();
        assert_eq!(
            *outcome,
            HistoryOutcome::Ready {
                duration_seconds: duration_30d,
                source: DurationSource::Provider,
                sampled: true,
            }
        );
        assert_eq!(
            *complete_cycles, 2,
            "without a redundant second pre-apply retention pass, the T-60d weekly cycle survives alongside the newly closed 30-day cycle"
        );
        let persisted = read_series_at_path(&target_key, &path, t).unwrap().unwrap();
        let groups = grouped_samples(&persisted.samples);
        assert!(
            groups.contains_key(&mid_7d_reset),
            "T - 60d weekly cycle must still be persisted on disk"
        );
        assert!(!groups.contains_key(&old_30d_reset));

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn r4869475594_eviction_invalidates_pre_retained_marker_for_changed_series() {
        let (directory, path) = temp_path("r4869475594-eviction-invalidates-pre-retained");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let duration_30d = 30 * DAY;
        let duration_7d = 7 * DAY;
        let buckets_7d = phase_bucket_count(duration_7d); // 192
        let t = 93_000_000_i64;

        // Same oversized-restore layout as `r4869278080`, EXCEPT the oldest 30-day cycle sits
        // at `T - 100d` (inside the 148-day median horizon, so pre-apply `retain_series` keeps
        // BOTH `T - 100d` and `T - 60d`, leaving `total_samples == MAX_SAMPLES + 1`).
        // Pre-apply `retain_store_tracking_other` evicts `T - 100d` to satisfy `MAX_SAMPLES`
        // without running a second pre-apply retention pass; Card 1 then closes the active
        // 30-day cycle so post-apply retention sees `[~30d, 7d]` (148-day horizon) and keeps
        // BOTH `T - 60d` and the newly closed 30-day cycle (`complete_cycles == 2`), matching
        // standalone `record_observations_at_path_and_evaluate`.
        let old_30d_reset = normalize_reset(t - 100 * DAY, duration_30d);
        let mid_7d_reset = normalize_reset(t - 60 * DAY, duration_7d);
        let active_30d_reset = normalize_reset(t + 600, duration_30d);
        assert!(active_30d_reset > t);
        let mut target_samples = complete_cycle(old_30d_reset, duration_30d, 75.0);
        target_samples.extend(complete_cycle(mid_7d_reset, duration_7d, 65.0));
        let active_30d_samples = complete_cycle(active_30d_reset, duration_30d, 70.0);
        assert!(active_30d_samples.iter().all(|s| s.sampled_at < t));
        target_samples.extend(active_30d_samples);
        target_samples.sort_by(sample_order);
        assert_eq!(target_samples.len(), 24);
        let target_last = target_samples.iter().map(|s| s.sampled_at).max().unwrap();
        let target_key = test_key("kiro", "r4869475594-target", "monthly.v1");

        let filler_budget = MAX_SAMPLES + 1 - target_samples.len(); // 65,513
        let filler_full_count = filler_budget / buckets_7d; // 341 * 192 = 65,472
        let filler_rem = filler_budget % buckets_7d; // 41
        let filler_reset = normalize_reset(t + 600, duration_7d);
        let filler_start = filler_reset - duration_7d;
        let filler_sample = |bucket: usize| {
            let sampled_at =
                filler_start + ((bucket as i64) * duration_7d / buckets_7d as i64) + 10;
            QuotaSample {
                reset_at: filler_reset,
                duration_seconds: duration_7d,
                duration_source: DurationSource::Provider,
                used_percent: ((bucket % 80) + 1) as f64,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            }
        };
        let mut series = Vec::with_capacity(filler_full_count + 2);
        for index in 0..filler_full_count {
            let k = test_key("codex", format!("r4869475594-fill-{index:04}"), "weekly.v1");
            let samples: Vec<QuotaSample> = (0..buckets_7d).map(filler_sample).collect();
            let last_activity_at = samples.iter().map(|s| s.sampled_at).max().unwrap();
            series.push(SeriesState {
                provider_id: k.provider_id,
                account_scope: k.account_scope,
                window_key: k.window_key,
                active_reset_at: Some(filler_reset),
                last_activity_at,
                rollover: None,
                samples,
            });
        }
        let rem_key = test_key("codex", "r4869475594-fill-rem", "weekly.v1");
        let rem_samples: Vec<QuotaSample> = (0..filler_rem).map(filler_sample).collect();
        let rem_last = rem_samples.iter().map(|s| s.sampled_at).max().unwrap();
        series.push(SeriesState {
            provider_id: rem_key.provider_id,
            account_scope: rem_key.account_scope,
            window_key: rem_key.window_key,
            active_reset_at: Some(filler_reset),
            last_activity_at: rem_last,
            rollover: None,
            samples: rem_samples,
        });
        series.push(SeriesState {
            provider_id: target_key.provider_id.clone(),
            account_scope: target_key.account_scope.clone(),
            window_key: target_key.window_key.clone(),
            active_reset_at: Some(active_30d_reset),
            last_activity_at: target_last,
            rollover: None,
            samples: target_samples,
        });
        series.sort_by(series_order);
        assert_eq!(
            series.iter().map(|s| s.samples.len()).sum::<usize>(),
            MAX_SAMPLES + 1
        );

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series,
        };
        assert!(validate_store_at(&store, t));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        let next_30d_reset = t + duration_30d;
        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[ObservationBatchEntry {
                emitted_active_keys: vec![target_key.clone()],
                observations: vec![observation(
                    target_key.clone(),
                    next_30d_reset,
                    0.0,
                    duration_30d,
                )],
                now: t,
            }],
            &path,
            StorageMode::Generic,
            || t,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        let (outcome, _, complete_cycles) = results[0].as_ref().unwrap()[0].as_ref().unwrap();
        assert_eq!(
            *outcome,
            HistoryOutcome::Ready {
                duration_seconds: duration_30d,
                source: DurationSource::Provider,
                sampled: true,
            }
        );
        assert_eq!(
            *complete_cycles, 2,
            "without a separate pre-loop, pre-apply retention runs once (evicting T - 100d), Card 1 closes the active 30d cycle, and T - 60d survives post-apply retention matching standalone record_observations"
        );
        let persisted = read_series_at_path(&target_key, &path, t).unwrap().unwrap();
        let groups = grouped_samples(&persisted.samples);
        assert!(!groups.contains_key(&old_30d_reset));
        assert!(
            groups.contains_key(&mid_7d_reset),
            "T - 60d weekly cycle must survive alongside the newly closed 30-day cycle"
        );

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn r4869678150_batch_reclaims_later_cards_expired_watching_space_before_rejecting_earlier_card()
    {
        let (directory, path) = temp_path("r4869678150-reclaim-later-card-expired-watching");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let duration = 7 * DAY; // 192 buckets per cycle
        let buckets_per_series = phase_bucket_count(duration);
        let aligned_reset = normalize_reset(95_000_000_i64, duration);
        let sample_for_bucket = |reset_at: i64, bucket: usize| {
            let start = reset_at - duration;
            let sampled_at = start + ((bucket as i64) * duration / buckets_per_series as i64) + 100;
            QuotaSample {
                reset_at,
                duration_seconds: duration,
                duration_source: DurationSource::Provider,
                used_percent: ((bucket % 80) + 1) as f64,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            }
        };

        // 341 full active series (65,472) + Card A's partial active series (62 samples,
        // leaving bucket 191 unused) = 65,534 active samples.
        let full_count = MAX_SAMPLES / buckets_per_series; // 341 * 192 = 65_472
        let card_a_count = MAX_SAMPLES - full_count * buckets_per_series - 2; // 62
        let mut series = Vec::with_capacity(full_count + 2);
        for index in 0..full_count {
            let k = test_key("codex", format!("r4869678150-full-{index:04}"), "weekly.v1");
            let samples: Vec<QuotaSample> = (0..buckets_per_series)
                .map(|b| sample_for_bucket(aligned_reset, b))
                .collect();
            let last_activity_at = samples.iter().map(|s| s.sampled_at).max().unwrap();
            series.push(SeriesState {
                provider_id: k.provider_id,
                account_scope: k.account_scope,
                window_key: k.window_key,
                active_reset_at: Some(aligned_reset),
                last_activity_at,
                rollover: None,
                samples,
            });
        }
        let key_a = test_key("codex", "r4869678150-card-a", "weekly.v1");
        let a_samples: Vec<QuotaSample> = (0..card_a_count)
            .map(|b| sample_for_bucket(aligned_reset, b))
            .collect();
        let a_last = a_samples.iter().map(|s| s.sampled_at).max().unwrap();
        series.push(SeriesState {
            provider_id: key_a.provider_id.clone(),
            account_scope: key_a.account_scope.clone(),
            window_key: key_a.window_key.clone(),
            active_reset_at: Some(aligned_reset),
            last_activity_at: a_last,
            rollover: None,
            samples: a_samples,
        });

        // Plus later Card B's series holding 2 sparse samples behind an expired `Watching`
        // rollover -> total samples = 65,534 + 2 = `MAX_SAMPLES` (65,536).
        let max_ts = series.iter().map(|s| s.last_activity_at).max().unwrap();
        let card_a_now = max_ts + 10;
        let card_b_now = card_a_now + 5;
        let expired_reset = normalize_reset(
            card_a_now - agent_quota_duration::ROLLOVER_GRACE_SECONDS - 600,
            duration,
        );
        let key_b = test_key("kiro", "r4869678150-card-b", "weekly.v1");
        let b_sparse = vec![
            sample_for_bucket(expired_reset, 1),
            sample_for_bucket(expired_reset, 2),
        ];
        let b_last = b_sparse.iter().map(|s| s.sampled_at).max().unwrap();
        series.push(SeriesState {
            provider_id: key_b.provider_id.clone(),
            account_scope: key_b.account_scope.clone(),
            window_key: key_b.window_key.clone(),
            active_reset_at: Some(expired_reset),
            last_activity_at: b_last,
            rollover: Some(ObservedState::Watching {
                reset_at: expired_reset,
                first_seen_at: b_sparse[0].sampled_at,
                last_seen_at: b_last,
                consecutive_count: 2,
            }),
            samples: b_sparse,
        });
        series.sort_by(series_order);
        assert_eq!(
            series.iter().map(|s| s.samples.len()).sum::<usize>(),
            MAX_SAMPLES
        );

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series,
        };
        assert!(validate_store_at(&store, card_a_now));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        // Card A adds bucket 191 at `card_a_now`; Card A's pre-apply retention reclaims
        // Card B's 2 expired `Watching` sparse points (65,536 -> 65,534), so BOTH Card A
        // (65,535) and Card B (65,536) succeed!
        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_a.clone()],
                    observations: vec![observation(key_a.clone(), aligned_reset, 95.0, duration)],
                    now: card_a_now,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_b.clone()],
                    observations: vec![observation(
                        key_b.clone(),
                        card_b_now + duration / 2,
                        22.0,
                        duration,
                    )],
                    now: card_b_now,
                },
            ],
            &path,
            StorageMode::Generic,
            || card_b_now,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert!(
            matches!(
                results[0].as_ref().unwrap()[0],
                Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
            ),
            "Card A must succeed after pre-apply retention reclaims Card B's expired Watching points"
        );
        assert!(
            matches!(
                results[1].as_ref().unwrap()[0],
                Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
            ),
            "Card B must also succeed in the same batch"
        );
        assert_eq!(total_store_samples(&read_store(&path)), MAX_SAMPLES);

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn r4869678157_batch_uses_each_cards_own_clock_for_max_series_admission() {
        let (directory, path) = temp_path("r4869678157-max-series-per-card-clock");
        let cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let duration = 5 * HOUR;
        let t = 96_000_000_i64;

        // Fill `MAX_SERIES` (512):
        // - 510 active series (`active_reset_at = Some(t + duration)`)
        // - 1 existing Card B series (`key_b`)
        // - 1 non-batch series `deadline_key` holding completed history whose rollover/active
        //   grace deadline is exact `T` (still active at Card A's `T`, inactive at Card B's `T + 1`).
        let active_reset = t + duration / 2;
        let mut series = Vec::with_capacity(MAX_SERIES);
        for index in 0..(MAX_SERIES - 2) {
            let k = test_key("codex", format!("r4869678157-act-{index:04}"), "session.v1");
            let s = quota_sample(active_reset, duration, 0.25, 20.0, SampleOrigin::LiveV3);
            series.push(SeriesState {
                provider_id: k.provider_id,
                account_scope: k.account_scope,
                window_key: k.window_key,
                active_reset_at: Some(active_reset),
                last_activity_at: s.sampled_at,
                rollover: None,
                samples: vec![s],
            });
        }
        let key_b = test_key("claude", "r4869678157-card-b", "session.v1");
        let b_seed = quota_sample(active_reset, duration, 0.25, 15.0, SampleOrigin::LiveV3);
        series.push(SeriesState {
            provider_id: key_b.provider_id.clone(),
            account_scope: key_b.account_scope.clone(),
            window_key: key_b.window_key.clone(),
            active_reset_at: Some(active_reset),
            last_activity_at: b_seed.sampled_at,
            rollover: None,
            samples: vec![b_seed],
        });

        let deadline_reset = t - agent_quota_duration::ROLLOVER_GRACE_SECONDS;
        let deadline_key = test_key("kiro", "r4869678157-grace-deadline", "session.v1");
        let mut deadline_samples = complete_cycle(
            normalize_reset(deadline_reset - duration, duration),
            duration,
            60.0,
        );
        deadline_samples.sort_by(sample_order);
        let deadline_last = deadline_samples.iter().map(|s| s.sampled_at).max().unwrap();
        let deadline_series = SeriesState {
            provider_id: deadline_key.provider_id.clone(),
            account_scope: deadline_key.account_scope.clone(),
            window_key: deadline_key.window_key.clone(),
            active_reset_at: Some(deadline_reset),
            last_activity_at: deadline_last,
            rollover: Some(ObservedState::Watching {
                reset_at: deadline_reset,
                first_seen_at: deadline_last,
                last_seen_at: deadline_last,
                consecutive_count: 1,
            }),
            samples: deadline_samples.clone(),
        };
        let mut probe_deadline = deadline_series.clone();
        retain_series(&mut probe_deadline, t);
        assert!(
            probe_deadline.rollover.is_some()
                && probe_deadline.active_reset_at == Some(deadline_reset),
            "at exact grace deadline T, retain_series must keep deadline_key active"
        );
        retain_series(&mut probe_deadline, t + 1);
        assert!(
            probe_deadline.rollover.is_none()
                && probe_deadline.active_reset_at.is_none()
                && probe_deadline.samples == deadline_samples,
            "at T + 1, retain_series must clear deadline_key's stale rollover and active_reset_at while keeping its completed samples"
        );
        series.push(deadline_series);
        series.sort_by(series_order);
        assert_eq!(series.len(), MAX_SERIES);

        let mut store = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series,
        };
        assert!(validate_store_at(&store, t));
        save_store_atomic_with_mode(StorageMode::Generic, &path, &mut store).unwrap();

        // Card A (`T`) requests a new 513th key; Card B (`T + 1`) updates existing `key_b`.
        // At Card A's clock `T`, `deadline_key` is STILL active (`deadline_reset == T - 900`),
        // so Card A MUST get `StoreCapacity` and NOT evict `deadline_key`, while Card B succeeds!
        let key_a_new = test_key("cursor", "r4869678157-new-513", "session.v1");
        let results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_a_new.clone()],
                    observations: vec![observation(
                        key_a_new.clone(),
                        active_reset,
                        10.0,
                        duration,
                    )],
                    now: t,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_b.clone()],
                    observations: vec![observation(key_b.clone(), active_reset, 35.0, duration)],
                    now: t + 1,
                },
            ],
            &path,
            StorageMode::Generic,
            || t + 1,
            &cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert_eq!(
            results[0].as_ref().unwrap()[0],
            Err(HistoryError::StoreCapacity),
            "Card A at T must see deadline_key as still active and receive StoreCapacity"
        );
        assert!(
            matches!(
                results[1].as_ref().unwrap()[0],
                Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
            ),
            "Card B updating its existing key at T + 1 must succeed"
        );
        let persisted_deadline = read_series_at_path(&deadline_key, &path, t + 1)
            .unwrap()
            .expect("deadline_key completed history must NOT be evicted");
        assert_eq!(persisted_deadline.samples, deadline_samples);
        assert!(persisted_deadline.rollover.is_none());
        assert!(persisted_deadline.active_reset_at.is_none());
        assert!(read_series_at_path(&key_a_new, &path, t + 1)
            .unwrap()
            .is_none());

        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn f1_same_now_batch_prunes_emptied_series_before_next_card_max_series_admission() {
        let (batch_dir, batch_path) = temp_path("f1-same-now-batch-prune-before-admit");
        let (standalone_dir, standalone_path) = temp_path("f1-same-now-standalone-parity");
        let batch_cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let standalone_cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);

        let duration = 7 * DAY;
        let buckets = phase_bucket_count(duration); // 192
        let t = 96_000_000_i64;
        let active_reset = normalize_reset(t + 600, duration);
        let active_start = active_reset - duration;

        let active_sample = |bucket: usize| {
            let sampled_at = active_start + ((bucket as i64) * duration / buckets as i64) + 10;
            QuotaSample {
                reset_at: active_reset,
                duration_seconds: duration,
                duration_source: DurationSource::Provider,
                used_percent: ((bucket % 70) + 1) as f64,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            }
        };

        let key_a = test_key("cursor", "f1-a", "weekly.v1");
        let key_x = test_key("cursor", "f1-x-emptied", "weekly.v1");
        let key_y = test_key("cursor", "f1-y-older-survivor", "weekly.v1");
        let key_b_new = test_key("cursor", "f1-b-new", "weekly.v1");

        // Series A holds 100 active buckets (buckets 0..100), leaving the current bucket at `t` free.
        let samples_a: Vec<QuotaSample> = (0..100).map(active_sample).collect();
        let last_a = samples_a.iter().map(|s| s.sampled_at).max().unwrap();

        // Series X: inactive (`last_activity_at = t - 10`, MORE recent than Y), holding the
        // OLDEST completed cycle (`t - 40d`) so `evict_old_completed_samples` empties X first.
        let reset_x = normalize_reset(t - 40 * DAY, duration);
        let samples_x = complete_cycle(reset_x, duration, 55.0);

        // Series Y: OLDER inactive (`last_activity_at = t - 1000`), holding a newer completed
        // cycle (`t - 20d`). If X were not pruned immediately after Card 1 empties it, Card 2's
        // `admit_observation_keys` would evict Y instead of reusing X's slot.
        let reset_y = normalize_reset(t - 20 * DAY, duration);
        let samples_y = complete_cycle(reset_y, duration, 65.0);

        let remaining_series = MAX_SERIES - 3; // 509 filler series
        let remaining_samples = MAX_SAMPLES - samples_a.len() - samples_x.len() - samples_y.len();
        let per_filler = remaining_samples / remaining_series;
        let extra_fillers = remaining_samples % remaining_series;
        assert!(per_filler < buckets);

        let mut series = Vec::with_capacity(MAX_SERIES);
        for index in 0..remaining_series {
            let count = per_filler + usize::from(index < extra_fillers);
            let k = test_key("codex", format!("f1-fill-{index:04}"), "weekly.v1");
            let samples: Vec<QuotaSample> = (0..count).map(active_sample).collect();
            let last_activity_at = samples.iter().map(|s| s.sampled_at).max().unwrap();
            series.push(SeriesState {
                provider_id: k.provider_id,
                account_scope: k.account_scope,
                window_key: k.window_key,
                active_reset_at: Some(active_reset),
                last_activity_at,
                rollover: None,
                samples,
            });
        }
        series.push(SeriesState {
            provider_id: key_a.provider_id.clone(),
            account_scope: key_a.account_scope.clone(),
            window_key: key_a.window_key.clone(),
            active_reset_at: Some(active_reset),
            last_activity_at: last_a,
            rollover: None,
            samples: samples_a,
        });
        series.push(SeriesState {
            provider_id: key_x.provider_id.clone(),
            account_scope: key_x.account_scope.clone(),
            window_key: key_x.window_key.clone(),
            active_reset_at: None,
            last_activity_at: t - 10,
            rollover: None,
            samples: samples_x,
        });
        series.push(SeriesState {
            provider_id: key_y.provider_id.clone(),
            account_scope: key_y.account_scope.clone(),
            window_key: key_y.window_key.clone(),
            active_reset_at: None,
            last_activity_at: t - 1000,
            rollover: None,
            samples: samples_y.clone(),
        });
        series.sort_by(series_order);
        assert_eq!(series.len(), MAX_SERIES);
        assert_eq!(
            series.iter().map(|s| s.samples.len()).sum::<usize>(),
            MAX_SAMPLES
        );

        let mut store_batch = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series,
        };
        assert!(validate_store_at(&store_batch, t));
        let mut store_standalone = store_batch.clone();
        save_store_atomic_with_mode(StorageMode::Generic, &batch_path, &mut store_batch).unwrap();
        save_store_atomic_with_mode(
            StorageMode::Generic,
            &standalone_path,
            &mut store_standalone,
        )
        .unwrap();

        let card1_obs = vec![observation(key_a.clone(), active_reset, 82.0, duration)];
        let card2_obs = vec![observation(key_b_new.clone(), active_reset, 15.0, duration)];

        let batch_results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_a.clone()],
                    observations: card1_obs.clone(),
                    now: t,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_b_new.clone()],
                    observations: card2_obs.clone(),
                    now: t,
                },
            ],
            &batch_path,
            StorageMode::Generic,
            || t,
            &batch_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        let standalone_1 = record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&key_a),
            &card1_obs,
            t,
            &standalone_path,
            StorageMode::Generic,
            || t,
            &standalone_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        let standalone_2 = record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&key_b_new),
            &card2_obs,
            t,
            &standalone_path,
            StorageMode::Generic,
            || t,
            &standalone_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert_eq!(batch_results[0].as_ref().unwrap(), &standalone_1);
        assert_eq!(batch_results[1].as_ref().unwrap(), &standalone_2);
        assert!(matches!(
            batch_results[1].as_ref().unwrap()[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));
        assert!(
            read_series_at_path(&key_x, &batch_path, t)
                .unwrap()
                .is_none(),
            "emptied series X must be pruned before Card 2 admission"
        );
        let persisted_y = read_series_at_path(&key_y, &batch_path, t)
            .unwrap()
            .expect("older inactive series Y must survive when X freed a slot");
        assert_eq!(persisted_y.samples, samples_y);
        assert!(
            read_series_at_path(&key_b_new, &batch_path, t)
                .unwrap()
                .is_some(),
            "new key B must be admitted into X's freed slot"
        );
        assert_eq!(
            load_store(&batch_path, t).unwrap().store,
            load_store(&standalone_path, t).unwrap().store,
            "batched store must match two sequential standalone transactions bit-for-bit"
        );

        fs::remove_dir_all(batch_dir).unwrap();
        fs::remove_dir_all(standalone_dir).unwrap();
    }

    #[test]
    fn f2_store_capacity_rollback_restores_pre_step1_state_with_zero_disk_writes() {
        let duration = 7 * DAY;
        let buckets = phase_bucket_count(duration); // 192
        let t = 97_000_000_i64;
        let active_reset = normalize_reset(t + 600, duration);
        let active_start = active_reset - duration;

        let active_sample = |bucket: usize| {
            let sampled_at = active_start + ((bucket as i64) * duration / buckets as i64) + 10;
            QuotaSample {
                reset_at: active_reset,
                duration_seconds: duration,
                duration_source: DurationSource::Provider,
                used_percent: ((bucket % 70) + 1) as f64,
                sampled_at,
                origin: SampleOrigin::LiveV3,
                plan: None,
            }
        };

        let build_cap_store =
            |boundary_reset: i64, key_boundary: &SeriesKey, card_b_keys: &[SeriesKey]| {
                // 8-sample complete cycle so `key_boundary` genuinely survives retention
                // while `boundary_reset >= now - RETENTION_MIN_SECONDS` and is pruned
                // strictly once `now` crosses the 56-day horizon.
                let boundary_samples = complete_cycle(boundary_reset, duration, 55.0);
                let boundary_last = boundary_samples.iter().map(|s| s.sampled_at).max().unwrap();
                let per_card_b = 100usize;
                let filler_budget =
                    MAX_SAMPLES - boundary_samples.len() - card_b_keys.len() * per_card_b;
                let filler_full = filler_budget / buckets;
                let filler_rem = filler_budget % buckets;
                let mut series = Vec::with_capacity(filler_full + card_b_keys.len() + 2);
                for index in 0..filler_full {
                    let k = test_key("codex", format!("f2-fill-{index:04}"), "weekly.v1");
                    let samples: Vec<QuotaSample> = (0..buckets).map(active_sample).collect();
                    let last_activity_at = samples.iter().map(|s| s.sampled_at).max().unwrap();
                    series.push(SeriesState {
                        provider_id: k.provider_id,
                        account_scope: k.account_scope,
                        window_key: k.window_key,
                        active_reset_at: Some(active_reset),
                        last_activity_at,
                        rollover: None,
                        samples,
                    });
                }
                if filler_rem > 0 {
                    let k = test_key("codex", "f2-fill-rem", "weekly.v1");
                    let samples: Vec<QuotaSample> = (0..filler_rem).map(active_sample).collect();
                    let last_activity_at = samples.iter().map(|s| s.sampled_at).max().unwrap();
                    series.push(SeriesState {
                        provider_id: k.provider_id,
                        account_scope: k.account_scope,
                        window_key: k.window_key,
                        active_reset_at: Some(active_reset),
                        last_activity_at,
                        rollover: None,
                        samples,
                    });
                }
                series.push(SeriesState {
                    provider_id: key_boundary.provider_id.clone(),
                    account_scope: key_boundary.account_scope.clone(),
                    window_key: key_boundary.window_key.clone(),
                    active_reset_at: None,
                    last_activity_at: boundary_last,
                    rollover: None,
                    samples: boundary_samples,
                });
                for k in card_b_keys {
                    let samples: Vec<QuotaSample> = (0..per_card_b).map(active_sample).collect();
                    let last_c = samples.iter().map(|s| s.sampled_at).max().unwrap();
                    series.push(SeriesState {
                        provider_id: k.provider_id.clone(),
                        account_scope: k.account_scope.clone(),
                        window_key: k.window_key.clone(),
                        active_reset_at: Some(active_reset),
                        last_activity_at: last_c,
                        rollover: None,
                        samples,
                    });
                }
                series.sort_by(series_order);
                assert_eq!(
                    series.iter().map(|s| s.samples.len()).sum::<usize>(),
                    MAX_SAMPLES
                );
                let store = Store {
                    schema_version: HISTORY_SCHEMA_VERSION,
                    series,
                };
                assert!(validate_store_at(&store, t));
                store
            };

        // (a) Standalone single-card: Step 1 prunes an expired 8-sample cycle
        //     (65,536 -> 65,528), Step 3 adds 9 active samples (65,537 -> StoreCapacity)
        //     -> must roll back pre-Step-1 state with 0 disk saves and byte-identical file!
        let (dir_a, path_a) = temp_path("f2-standalone-rollback");
        let cache_a: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let key_exp = test_key("kiro", "f2-expired", "weekly.v1");
        let keys_a: Vec<SeriesKey> = (0..9)
            .map(|i| test_key("kiro", format!("f2-a-{i}"), "weekly.v1"))
            .collect();
        let expired_reset = normalize_reset(t - 60 * DAY, duration);
        let mut store_a = build_cap_store(expired_reset, &key_exp, &keys_a);
        save_store_atomic_with_mode(StorageMode::Generic, &path_a, &mut store_a).unwrap();
        let before_bytes_a = fs::read(&path_a).unwrap();

        let obs_a: Vec<QuotaObservation> = keys_a
            .iter()
            .enumerate()
            .map(|(i, k)| observation(k.clone(), active_reset, 70.0 + i as f64, duration))
            .collect();
        reset_save_call_count();
        let err_a = record_observations_at_path_and_evaluate_with_cache(
            &keys_a,
            &obs_a,
            t,
            &path_a,
            StorageMode::Generic,
            || t,
            &cache_a,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        );
        assert_eq!(err_a, Err(HistoryError::StoreCapacity));
        assert_eq!(
            save_call_count(),
            0,
            "single-card StoreCapacity rollback must perform zero disk writes"
        );
        assert_eq!(
            fs::read(&path_a).unwrap(),
            before_bytes_a,
            "Step 1 pruning must not leak to disk when Step 4 rolls back"
        );

        // (b) Multi-card `[Card A @ t_b (size-neutral succeeds), Card B @ t_b + 10 (Step 1
        //     prunes 8-sample boundary cycle at t_b + 10, Step 3 adds 9 active samples, Step 4
        //     hits StoreCapacity)]` -> Card A persists, Card B fails with StoreCapacity, and
        //     `key_boundary` survives intact on disk!
        let (dir_b, path_b) = temp_path("f2-multicard-rollback");
        let cache_b: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let key_boundary = test_key("kiro", "f2-boundary", "weekly.v1");
        let keys_b: Vec<SeriesKey> = (0..9)
            .map(|i| test_key("kiro", format!("f2-b-{i}"), "weekly.v1"))
            .collect();
        // Aligned to 300s quantum so `boundary_reset == t_b - RETENTION_MIN_SECONDS` survives at
        // `t_b` and is strictly `< (t_b + 10) - RETENTION_MIN_SECONDS` at `t_b + 10`.
        let t_b = (t / 300) * 300;
        let boundary_reset = t_b - RETENTION_MIN_SECONDS;
        assert_eq!(normalize_reset(boundary_reset, duration), boundary_reset);
        let mut store_b = build_cap_store(boundary_reset, &key_boundary, &keys_b);
        let key_card_a = test_key("codex", "f2-fill-0000", "weekly.v1");
        save_store_atomic_with_mode(StorageMode::Generic, &path_b, &mut store_b).unwrap();

        let obs_b: Vec<QuotaObservation> = keys_b
            .iter()
            .enumerate()
            .map(|(i, k)| observation(k.clone(), active_reset, 70.0 + i as f64, duration))
            .collect();
        let results_b = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![key_card_a.clone()],
                    observations: vec![observation(
                        key_card_a.clone(),
                        active_reset,
                        99.0,
                        duration,
                    )],
                    now: t_b,
                },
                ObservationBatchEntry {
                    emitted_active_keys: keys_b.clone(),
                    observations: obs_b,
                    now: t_b + 10,
                },
            ],
            &path_b,
            StorageMode::Generic,
            || t_b + 10,
            &cache_b,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert!(matches!(
            results_b[0].as_ref().unwrap()[0],
            Ok((HistoryOutcome::Ready { sampled: true, .. }, _, _))
        ));
        assert_eq!(results_b[1], Err(HistoryError::StoreCapacity));
        let persisted_boundary = read_series_at_path(&key_boundary, &path_b, t_b)
            .unwrap()
            .expect("Card B's Step 1 pruning at t + 10 must not leak to disk after rollback");
        assert_eq!(persisted_boundary.samples.len(), 8);
        assert!(persisted_boundary
            .samples
            .iter()
            .all(|s| s.reset_at == boundary_reset));
        let persisted_card_a = read_series_at_path(&key_card_a, &path_b, t_b)
            .unwrap()
            .unwrap();
        assert!(
            persisted_card_a
                .samples
                .iter()
                .any(|s| s.sampled_at == t_b && (s.used_percent - 99.0).abs() < EPSILON),
            "Card A's size-neutral update must persist"
        );

        fs::remove_dir_all(dir_a).unwrap();
        fs::remove_dir_all(dir_b).unwrap();
    }

    #[test]
    fn f3_later_card_repairs_closed_cycles_blocked_at_earlier_card_now() {
        let (batch_dir, batch_path) = temp_path("f3-batch-repair-later-now");
        let (standalone_dir, standalone_path) = temp_path("f3-standalone-repair-later-now");
        let batch_cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);
        let standalone_cache: Mutex<Option<CachedHistoryStore>> = Mutex::new(None);

        // Construct a valid series with an unclosed superseded group where
        // `inferred_new_start == None` and `sampled_at == advertised_start == t_a`:
        // - At `t_a`: `close_at = t_a`, `observed_duration = 0` (`!valid_duration(0)`),
        //   so `repair_series_closed_cycles_with_hook(..., t_a)` returns `false`.
        // - At `t_b = t_a + 600`: `close_at = t_b`, `observed_duration = 600`
        //   (`valid_duration(600)`), so `repair_series_closed_cycles_with_hook(..., t_b)`
        //   returns `true` and restamps the sample to `duration_seconds = 600`,
        //   `DurationSource::Observed`.
        // Because per-card execution never suppresses repair with a `repaired_keys`
        // memoization set, later cards at larger clocks always re-evaluate repair and
        // match sequential standalone `record_observations_at_path_and_evaluate` calls.
        let duration = 3600_i64;
        let t_base = 98_000_100_i64;
        let advertised_start = (t_base / 300) * 300;
        let t_a = advertised_start;
        let t_b = advertised_start + 600;
        let old_reset = advertised_start + duration;
        assert_eq!(normalize_reset(old_reset, duration), old_reset);
        let successor_reset = old_reset + 2 * duration;

        let target_key = test_key("claude", "f3-superseded", "session.v1");
        let sibling_a_key = test_key("codex", "f3-card-a", "session.v1");
        let old_sample = QuotaSample {
            reset_at: old_reset,
            duration_seconds: duration,
            duration_source: DurationSource::Provider,
            used_percent: 33.0,
            sampled_at: advertised_start,
            origin: SampleOrigin::LiveV3,
            plan: None,
        };
        let target_series = SeriesState {
            provider_id: target_key.provider_id.clone(),
            account_scope: target_key.account_scope.clone(),
            window_key: target_key.window_key.clone(),
            active_reset_at: Some(successor_reset),
            last_activity_at: advertised_start,
            rollover: None,
            samples: vec![old_sample],
        };
        assert!(validate_series(&target_series));

        // 1) Directly verify that `repair_series_closed_cycles_with_hook` is
        //    clock-dependent: blocked (`false`) at `t_a`, repairs (`true`) at `t_b`.
        let mut probe_series = target_series.clone();
        assert!(
            !repair_series_closed_cycles_with_hook(&mut probe_series, t_a, &mut |_| {}),
            "repair must be blocked at t_a when observed_duration == 0"
        );
        assert!(
            repair_series_closed_cycles_with_hook(&mut probe_series, t_b, &mut |_| {}),
            "repair must succeed at t_b = t_a + 600 once observed_duration == 600"
        );
        assert_eq!(probe_series.samples.len(), 1);
        assert_eq!(probe_series.samples[0].duration_seconds, 600);
        assert_eq!(
            probe_series.samples[0].duration_source,
            DurationSource::Observed
        );

        // 2) Non-vacuous end-to-end batch `[Card A @ t_a2, Card B @ t_b2]`:
        //    seed `target_key` with 6 distinct-bucket samples (`>= MIN_COMPLETE_BUCKETS`)
        //    in `old_reset` (`active_reset_at = Some(old_reset)`). Card A at `t_a2`
        //    runs Step 1 (`repair_series_closed_cycles_with_hook` returns `false`, all
        //    6 `Provider` samples survive untouched); Card B at `t_b2 = advertised_start + 600`
        //    observes a superseding rollover on `target_key` (`duration = 7200`,
        //    `reset_at = t_b2 + 7200`), restamping all 6 old samples to
        //    `duration_seconds == 600`, `DurationSource::Observed`, surviving retention
        //    and matching two sequential standalone calls bit-for-bit.
        let t_a2 = advertised_start + 5 * 75 + 10;
        let t_b2 = advertised_start + 600;
        let successor_duration = 2 * duration; // 7200s -> cycle_started_at == t_b2 <= t_b2
        let batch_successor_reset = t_b2 + successor_duration;
        let six_samples: Vec<QuotaSample> = (0..6)
            .map(|i| QuotaSample {
                reset_at: old_reset,
                duration_seconds: duration,
                duration_source: DurationSource::Provider,
                used_percent: 10.0 + i as f64 * 5.0,
                sampled_at: advertised_start + i * 75 + 10,
                origin: SampleOrigin::LiveV3,
                plan: None,
            })
            .collect();
        let batch_target_series = SeriesState {
            provider_id: target_key.provider_id.clone(),
            account_scope: target_key.account_scope.clone(),
            window_key: target_key.window_key.clone(),
            active_reset_at: Some(old_reset),
            last_activity_at: t_a2,
            rollover: None,
            samples: six_samples,
        };
        let mut store_batch = Store {
            schema_version: HISTORY_SCHEMA_VERSION,
            series: vec![batch_target_series],
        };
        assert!(validate_store_at(&store_batch, t_a2));
        let mut store_standalone = store_batch.clone();
        save_store_atomic_with_mode(StorageMode::Generic, &batch_path, &mut store_batch).unwrap();
        save_store_atomic_with_mode(
            StorageMode::Generic,
            &standalone_path,
            &mut store_standalone,
        )
        .unwrap();

        let obs_a = vec![observation(
            sibling_a_key.clone(),
            t_a2 + duration,
            10.0,
            duration,
        )];
        let obs_b = vec![observation(
            target_key.clone(),
            batch_successor_reset,
            5.0,
            successor_duration,
        )];

        let standalone_a = record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&sibling_a_key),
            &obs_a,
            t_a2,
            &standalone_path,
            StorageMode::Generic,
            || t_a2,
            &standalone_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();
        let after_standalone_a = read_series_at_path(&target_key, &standalone_path, t_a2)
            .unwrap()
            .expect("target_series must survive Card A untouched");
        assert_eq!(after_standalone_a.samples.len(), 6);
        assert!(after_standalone_a.samples.iter().all(|s| {
            s.duration_seconds == duration && s.duration_source == DurationSource::Provider
        }));

        let standalone_b = record_observations_at_path_and_evaluate_with_cache(
            std::slice::from_ref(&target_key),
            &obs_b,
            t_b2,
            &standalone_path,
            StorageMode::Generic,
            || t_b2,
            &standalone_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        let batch_results = record_observation_batches_at_path_and_evaluate_with_cache(
            &[
                ObservationBatchEntry {
                    emitted_active_keys: vec![sibling_a_key.clone()],
                    observations: obs_a,
                    now: t_a2,
                },
                ObservationBatchEntry {
                    emitted_active_keys: vec![target_key.clone()],
                    observations: obs_b,
                    now: t_b2,
                },
            ],
            &batch_path,
            StorageMode::Generic,
            || t_b2,
            &batch_cache,
            verified_file_fingerprint,
            |p, s| save_store_atomic_with_mode(StorageMode::Generic, p, s),
        )
        .unwrap();

        assert_eq!(batch_results[0].as_ref().unwrap(), &standalone_a);
        assert_eq!(batch_results[1].as_ref().unwrap(), &standalone_b);
        let repaired = read_series_at_path(&target_key, &batch_path, t_b2)
            .unwrap()
            .expect("target_series must survive batch");
        let observed_restamped: Vec<&QuotaSample> = repaired
            .samples
            .iter()
            .filter(|s| s.duration_source == DurationSource::Observed)
            .collect();
        assert_eq!(
            observed_restamped.len(),
            6,
            "all 6 superseded samples must survive and be restamped to DurationSource::Observed"
        );
        assert!(
            observed_restamped.iter().all(|s| s.duration_seconds == 600),
            "restamped superseded samples must carry observed duration_seconds == 600"
        );
        assert_eq!(
            load_store(&batch_path, t_b2).unwrap().store,
            load_store(&standalone_path, t_b2).unwrap().store,
            "batched repair across advancing card clocks must match sequential standalone calls"
        );

        fs::remove_dir_all(batch_dir).unwrap();
        fs::remove_dir_all(standalone_dir).unwrap();
    }
}
