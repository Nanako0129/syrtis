use crate::agent_account_scope::{
    self, AccountScope, AccountScopeError, AuthoritativeIdKind, HistoryScope, RefreshCheckpoint,
    RefreshScopeTransaction,
};
use crate::agent_antigravity;
use crate::agent_copilot;
use crate::agent_cursor;
use crate::agent_factory;
use crate::agent_grok;
use crate::agent_grokbot;
use crate::agent_kiro;
use crate::agent_opencode_go;
use crate::agent_perplexity;
use crate::agent_quota_duration::{DurationEvidence, DurationSource, DurationUnavailableReason};
use crate::agent_quota_history::{
    BatchEntryResult, BatchObservationResult, HistoricalPace, HistoryError, HistoryOutcome,
    ObservationBatchEntry, QuotaObservation, SeriesKey,
};
use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use hyper_util::client::legacy::connect::dns::{
    GaiResolver as HyperGaiResolver, Name as HyperDnsName,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{LazyLock, Mutex};
use tower_service::Service;

const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CODEX_REFRESH_URL: &str = "https://auth.openai.com/oauth/token";
const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_ACCESS_TOKEN_REFRESH_WINDOW_MINUTES: i64 = 5;
const CODEX_TOKEN_REFRESH_INTERVAL_DAYS: i64 = 8;
const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
// The live subscription plan; the usage payload carries none.
const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
const CLAUDE_REFRESH_URL: &str = "https://platform.claude.com/v1/oauth/token";
const CLAUDE_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CLAUDE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
// Minimal-request endpoint whose response headers carry the unified rate-limit
// windows. Used as a fallback for inference-only `claude setup-token` tokens,
// which get HTTP 403 on the oauth/usage endpoint (it requires user:profile).
const CLAUDE_MESSAGES_URL: &str = "https://api.anthropic.com/v1/messages";
// Cheapest model for the header probe. Alias (not a dated snapshot) so it
// outlives model retirements.
const CLAUDE_PROBE_MODEL: &str = "claude-haiku-4-5";
// Keychain generic-password service holding a RAW setup-token (`sk-ant-oat01-…`),
// the launch-method-independent way to hand Syrtis a token for the limits card:
//   security add-generic-password -a "$USER" -s tokenbar-claude-oauth-token -w "<token>"
const CLAUDE_RAW_TOKEN_KEYCHAIN_SERVICE: &str = "tokenbar-claude-oauth-token";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentUsagePayload {
    generated_at: String,
    /// Monotonic order assigned by the Rust publication gate, not by wall time
    /// or provider completion order.
    publication_generation: u64,
    agents: Vec<AgentUsageSnapshot>,
    /// Subscription-type providers opencode is authenticated against (its
    /// credential store's `type: "oauth"` entries), e.g. ["Codex", "Copilot"].
    /// Surfaced so the user can see which agent subscriptions opencode also
    /// draws on.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    opencode_subscriptions: Vec<String>,
}

impl AgentUsagePayload {
    /// Series identities this publication actually verified, for the quota
    /// curve binding table.
    ///
    /// A trusted `account_scope` alone is not enough. A provider that failed
    /// keeps serving its last-good windows alongside `error` (see the wire
    /// contract in `Sources/CTB/include/ctb.h`), and a degraded transport is
    /// reported through `transport_diagnostic` — in both cases the windows here
    /// may predate this publication, so binding them would let the curve claim
    /// an identity this run never confirmed. This mirrors the same three
    /// conditions the last-good cache uses to decide a snapshot is trustworthy
    /// (`cacheable` in `resolve_provider_outcome`).
    ///
    /// Each key is paired with the account that published it — `None` for the
    /// primary. Two accounts of one client serve the same window keys, so the
    /// binding table needs the account to tell their series apart; without it
    /// the survivor is whichever was inserted last and `tb_quota_curve` answers
    /// with the other account's curve under a generation that validates.
    pub(crate) fn quota_curve_series(&self) -> Vec<(Option<String>, SeriesKey)> {
        self.agents
            .iter()
            .filter(|snapshot| snapshot.error.is_none() && snapshot.transport_diagnostic.is_none())
            // Trust is still decided by `account_scope` — it is the verified
            // identity, and its absence is what suppresses history for an
            // unverified snapshot. The key itself must come from
            // `history_scope`, because that is the identity durable history is
            // stored under; binding on the account scope would look up a series
            // the recorder never writes and the curve would silently find
            // nothing for every provider without an authoritative ID.
            .filter(|snapshot| snapshot.account_scope.is_ok())
            .filter_map(|snapshot| {
                snapshot
                    .history_scope
                    .as_ref()
                    .ok()
                    .map(|scope| (snapshot, scope.clone()))
            })
            .flat_map(|(snapshot, history_scope)| {
                snapshot.windows.iter().filter_map(move |window| {
                    window.window_key.as_ref().map(|window_key| {
                        (
                            snapshot.account_key.clone(),
                            SeriesKey::new(
                                snapshot.client_id.as_str(),
                                &history_scope,
                                window_key.clone(),
                            ),
                        )
                    })
                })
            })
            .collect()
    }
}

/// A quota provider's client id (#324). In a non-test build the only values
/// are the ten provider variants (`Test` exists under `cfg(test)` only), and
/// `usable_success` must match each one. `run` hands each fetch its table
/// entry's id to pass to `apply_provider_outcome`, which stamps it on a
/// successful snapshot. Serialized as the plain string; the wire is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProviderId {
    Codex,
    Claude,
    Antigravity,
    Copilot,
    Cursor,
    Grok,
    GrokBot,
    Kiro,
    OpenCode,
    /// The Factory subscription quota, published on the existing `droid` tab.
    Droid,
    Perplexity,
    /// Fixture ids for tests that need a client outside the table.
    #[cfg(test)]
    Test(&'static str),
}

impl ProviderId {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::Copilot => "copilot",
            Self::Cursor => "cursor",
            Self::Grok => "grok",
            Self::GrokBot => "grok-bot",
            Self::Kiro => "kiro",
            Self::OpenCode => "opencode",
            Self::Droid => "droid",
            Self::Perplexity => "perplexity",
            #[cfg(test)]
            Self::Test(id) => id,
        }
    }
}

impl Serialize for ProviderId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentUsageSnapshot {
    /// Whatever a fetch writes here is replaced by the id the caller passed to
    /// `apply_provider_outcome` on success; error cards are built with that id,
    /// and a transient fallback replays a cached snapshot that was stamped when
    /// it was stored.
    client_id: ProviderId,
    /// Which account of `client_id` this card is. `None` is the primary, and
    /// is omitted from the wire entirely, so a payload with no extra account
    /// configured is byte-identical to one from before this field existed.
    ///
    /// For an extra Claude account the value is its `CLAUDE_CONFIG_DIR` — the
    /// same string its durable history is keyed on. For a captured Antigravity
    /// account it is `hex(SHA-256("antigravity-account\0" + sub))`, which is
    /// also its keychain account and the `OpaqueId` of its scopes; the raw
    /// Google `sub` never reaches the wire. It is a separate field rather than an
    /// encoding inside `client_id` because `ClientRegistry.parseIdSet`,
    /// `style(_:)`, `quotaExcludedClients()` and `QuotaResolver` all compare
    /// client ids for equality, and an encoded id would silently match none of
    /// them without any of them reporting it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) account_key: Option<String>,
    source: String,
    updated_at: String,
    identity: Option<AgentIdentity>,
    #[serde(skip)]
    pub(crate) account_scope: Result<AccountScope, AccountScopeError>,
    /// Identity for the durable pace history only. Distinct from `account_scope`
    /// on purpose: the cache binding and the plan label must fragment when the
    /// credential rotates, and a weeks-long series must not.
    #[serde(skip)]
    pub(crate) history_scope: Result<HistoryScope, AccountScopeError>,
    windows: Vec<UsageWindow>,
    credits: Option<CreditsSnapshot>,
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transport_diagnostic: Option<SafeTransportDiagnostic>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary_fallback: Option<SafeQuotaSummaryFallback>,
    /// The Antigravity primary on the agy route only: the modification date
    /// of agy's login item read just before `agy /usage` ran (the same
    /// attributes-only marker automatic capture watches; not a secret). Swift
    /// merges this card with a captured account only when its marker equals
    /// the one that account was confirmed under, so a card fetched before an
    /// agy sign-in change is never labelled as the account signed in after.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) agy_login_marker: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TransportCategory {
    Timeout,
    Dns,
    Tls,
    ConnectionRefused,
    ConnectionReset,
    Connect,
    Request,
    ResponseBody,
    RateLimited,
    ServerError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum QuotaSummaryFallbackReason {
    Forbidden,
    RejectedStatus,
    InvalidJson,
    NonOkCode,
    EmptyGroups,
    BuildFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SafeQuotaSummaryFallback {
    pub(crate) reason: QuotaSummaryFallbackReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) status: Option<u16>,
    pub(crate) has_project: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SafeTransportDiagnostic {
    category: TransportCategory,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    os_code: Option<i32>,
}

impl SafeTransportDiagnostic {
    pub(crate) fn from_facts(facts: TransportErrorFacts) -> Self {
        let category = if facts.is_timeout {
            TransportCategory::Timeout
        } else {
            match facts.raw_os_code {
                Some(61 | 111 | 10061) => TransportCategory::ConnectionRefused,
                Some(54 | 104 | 10054) => TransportCategory::ConnectionReset,
                _ if facts.is_dns => TransportCategory::Dns,
                _ if facts.is_tls => TransportCategory::Tls,
                _ if facts.is_connect => TransportCategory::Connect,
                _ if facts.phase == TransportPhase::ResponseBody => TransportCategory::ResponseBody,
                _ => TransportCategory::Request,
            }
        };
        Self {
            category,
            status: None,
            os_code: facts.raw_os_code,
        }
    }

    /// For a request made by another program, which reports only the kind of
    /// failure.
    pub(crate) fn of(category: TransportCategory) -> Self {
        Self {
            category,
            status: None,
            os_code: None,
        }
    }

    pub(crate) fn rate_limited(status: u16) -> Self {
        Self {
            category: TransportCategory::RateLimited,
            status: (100..=599).contains(&status).then_some(status),
            os_code: None,
        }
    }

    pub(crate) fn server_error(status: u16) -> Self {
        Self {
            category: TransportCategory::ServerError,
            status: (100..=599).contains(&status).then_some(status),
            os_code: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransportPhase {
    Request,
    ResponseBody,
}

#[derive(Debug)]
struct DnsResolutionError {
    source: Box<dyn std::error::Error + Send + Sync>,
}

impl DnsResolutionError {
    fn new(source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(source),
        }
    }
}

impl std::fmt::Display for DnsResolutionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("DNS resolution failed")
    }
}

impl std::error::Error for DnsResolutionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

#[derive(Debug, Clone, Copy)]
struct TypedGaiResolver;

impl reqwest::dns::Resolve for TypedGaiResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let parsed_name = name.as_str().parse::<HyperDnsName>();
        Box::pin(async move {
            let parsed_name = parsed_name.map_err(|source| {
                Box::new(DnsResolutionError::new(source))
                    as Box<dyn std::error::Error + Send + Sync>
            })?;
            let addresses = HyperGaiResolver::new()
                .call(parsed_name)
                .await
                .map_err(|source| {
                    Box::new(DnsResolutionError::new(source))
                        as Box<dyn std::error::Error + Send + Sync>
                })?;
            Ok(Box::new(addresses) as reqwest::dns::Addrs)
        })
    }
}

pub(crate) fn provider_http_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().dns_resolver(TypedGaiResolver)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TransportErrorFacts {
    is_timeout: bool,
    is_connect: bool,
    is_dns: bool,
    is_tls: bool,
    phase: TransportPhase,
    raw_os_code: Option<i32>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct TransportSourceFacts {
    is_dns: bool,
    is_tls: bool,
    raw_os_code: Option<i32>,
}

fn transport_source_facts(error: &(dyn std::error::Error + 'static)) -> TransportSourceFacts {
    let mut sources = vec![error];
    let mut facts = TransportSourceFacts::default();
    while let Some(current) = sources.pop() {
        if let Some(io_error) = current.downcast_ref::<std::io::Error>() {
            if facts.raw_os_code.is_none() {
                facts.raw_os_code = io_error.raw_os_error();
            }
            if let Some(inner) = io_error.get_ref() {
                sources.push(inner);
            }
        }
        facts.is_dns |= current.downcast_ref::<DnsResolutionError>().is_some();
        facts.is_tls |= current.downcast_ref::<rustls::Error>().is_some();
        if let Some(source) = current.source() {
            sources.push(source);
        }
    }
    facts
}

impl TransportErrorFacts {
    pub(crate) fn from_reqwest(error: &reqwest::Error, phase: TransportPhase) -> Self {
        let source_facts = transport_source_facts(error);
        Self {
            is_timeout: error.is_timeout(),
            is_connect: error.is_connect(),
            is_dns: source_facts.is_dns,
            is_tls: source_facts.is_tls,
            phase,
            raw_os_code: source_facts.raw_os_code,
        }
    }

    #[cfg(test)]
    pub(crate) fn synthetic(
        is_timeout: bool,
        is_connect: bool,
        phase: TransportPhase,
        raw_os_code: Option<i32>,
    ) -> Self {
        Self {
            is_timeout,
            is_connect,
            is_dns: false,
            is_tls: false,
            phase,
            raw_os_code,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderCacheBinding {
    primary: AccountScope,
    corroborating: Option<AccountScope>,
}

impl ProviderCacheBinding {
    pub(crate) fn new(primary: AccountScope, corroborating: Option<AccountScope>) -> Self {
        Self {
            primary,
            corroborating,
        }
    }

    pub(crate) fn primary(primary: AccountScope) -> Self {
        Self::new(primary, None)
    }
}

pub(crate) async fn request_after_verified_binding<B, T, E, F, Future>(
    binding: Result<B, E>,
    request: F,
) -> Result<T, E>
where
    F: FnOnce(B) -> Future,
    Future: std::future::Future<Output = Result<T, E>>,
{
    request(binding?).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefreshTargetError {
    TargetMissing,
    TargetChanged,
    TargetMalformed,
    TargetUnverified,
    Persistence,
}

impl RefreshTargetError {
    pub(crate) fn is_persistence(self) -> bool {
        matches!(self, Self::Persistence)
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ProviderFetchFailure {
    Transient {
        display: String,
        attempt_binding: Option<ProviderCacheBinding>,
        transport_diagnostic: SafeTransportDiagnostic,
    },
    Terminal {
        display: String,
    },
}

impl ProviderFetchFailure {
    pub(crate) fn transient(
        display: impl Into<String>,
        attempt_binding: Option<ProviderCacheBinding>,
        transport_diagnostic: SafeTransportDiagnostic,
    ) -> Self {
        Self::Transient {
            display: display.into(),
            attempt_binding,
            transport_diagnostic,
        }
    }

    pub(crate) fn terminal(display: impl Into<String>) -> Self {
        Self::Terminal {
            display: display.into(),
        }
    }

    pub(crate) fn from_send_error(
        display: impl Into<String>,
        attempt_binding: Option<ProviderCacheBinding>,
        error: &reqwest::Error,
    ) -> Self {
        if error.is_builder() {
            return Self::terminal(display);
        }
        Self::transient(
            display,
            attempt_binding,
            SafeTransportDiagnostic::from_facts(TransportErrorFacts::from_reqwest(
                error,
                TransportPhase::Request,
            )),
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ProviderFetchOutcome {
    Absent,
    Success {
        snapshot: AgentUsageSnapshot,
        cache_binding: Option<ProviderCacheBinding>,
    },
    Failure(ProviderFetchFailure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResponseReadFailure {
    Transient(SafeTransportDiagnostic),
    Terminal(u16),
}

pub(crate) async fn read_response_body<F, Future>(
    status: u16,
    allow_forbidden_body: bool,
    read: F,
) -> Result<String, ResponseReadFailure>
where
    F: FnOnce() -> Future,
    Future: std::future::Future<Output = Result<String, TransportErrorFacts>>,
{
    if status == 429 {
        return Err(ResponseReadFailure::Transient(
            SafeTransportDiagnostic::rate_limited(status),
        ));
    }
    if (500..=599).contains(&status) {
        return Err(ResponseReadFailure::Transient(
            SafeTransportDiagnostic::server_error(status),
        ));
    }
    let may_read = (200..=299).contains(&status) || (allow_forbidden_body && status == 403);
    if !may_read {
        return Err(ResponseReadFailure::Terminal(status));
    }
    match read().await {
        Ok(body) => Ok(body),
        Err(_) if status == 403 => Err(ResponseReadFailure::Terminal(status)),
        Err(facts) => Err(ResponseReadFailure::Transient(
            SafeTransportDiagnostic::from_facts(facts),
        )),
    }
}

#[derive(Debug, Clone)]
struct LastGoodEntry {
    binding: ProviderCacheBinding,
    snapshot: AgentUsageSnapshot,
}

/// One account's slot in a per-client cache.
///
/// `None` is the primary account, which is every account that exists today —
/// the dimension is here so a second Claude account cannot land in the
/// primary's slot when one arrives. Keyed on `client_id` alone, the second
/// account would overwrite the primary's entry on every refresh, and the
/// primary would then have no last-good to fall back to the next time its own
/// fetch failed. That is not a value being wrong; it is one account's state
/// stored under another's name, which nothing downstream can detect.
type AccountSlot = (String, Option<String>);

fn account_slot(client_id: ProviderId, account: Option<&str>) -> AccountSlot {
    (
        client_id.as_str().to_string(),
        account_key_component(account).map(str::to_string),
    )
}

#[derive(Debug, Default)]
struct ProviderLastGoodCache {
    entries: HashMap<AccountSlot, LastGoodEntry>,
    /// Monotonic purge revision per extra Claude `config_dir`, bumped every
    /// time `purge_claude_accounts` removes that directory. In-flight fetches
    /// captured before a purge carry the older revision and must not restore
    /// the purged slot in Phase 3 (`r4867901186`).
    claude_purge_revisions: HashMap<String, u64>,
}

impl ProviderLastGoodCache {
    fn clean_for(
        &self,
        slot: &AccountSlot,
        binding: &ProviderCacheBinding,
    ) -> Option<AgentUsageSnapshot> {
        self.entries
            .get(slot)
            .filter(|entry| &entry.binding == binding)
            .map(|entry| entry.snapshot.clone())
    }

    fn replace(
        &mut self,
        slot: &AccountSlot,
        binding: ProviderCacheBinding,
        mut snapshot: AgentUsageSnapshot,
    ) {
        snapshot.error = None;
        snapshot.transport_diagnostic = None;
        snapshot.summary_fallback = None;
        self.entries
            .insert(slot.clone(), LastGoodEntry { binding, snapshot });
    }

    fn clear(&mut self, slot: &AccountSlot) {
        self.entries.remove(slot);
    }

    fn claude_purge_revision(&self, config_dir: &str) -> u64 {
        self.claude_purge_revisions
            .get(config_dir)
            .copied()
            .unwrap_or(0)
    }

    fn bump_claude_purge_revision(&mut self, config_dir: &str) {
        let revision = self
            .claude_purge_revisions
            .entry(config_dir.to_string())
            .or_insert(0);
        *revision = revision.saturating_add(1);
    }

    fn is_stale_after_claude_purge(
        &self,
        slot: &AccountSlot,
        captured_purge_revision: Option<u64>,
    ) -> bool {
        matches!(
            (slot.0.as_str(), slot.1.as_deref(), captured_purge_revision),
            ("claude", Some(dir), Some(captured)) if self.claude_purge_revision(dir) != captured
        )
    }
}

static PROVIDER_LAST_GOOD: LazyLock<Mutex<ProviderLastGoodCache>> =
    LazyLock::new(|| Mutex::new(ProviderLastGoodCache::default()));

/// Drop the last-good card of each extra Claude account `config_dirs` names,
/// so a folder removed and added back does not show the old account's data
/// as its last good reading (MA-35). The per-account rate-limit gate
/// (`CLAUDE_USAGE_GATES`) is kept on purpose: removing and re-adding a folder
/// must not skip a cooldown Anthropic asked for.
pub(crate) fn purge_claude_accounts(config_dirs: &[String]) {
    purge_claude_accounts_in(&PROVIDER_LAST_GOOD, config_dirs);
}

fn purge_claude_accounts_in(cache: &Mutex<ProviderLastGoodCache>, config_dirs: &[String]) {
    let mut cache = lock_last_good(cache);
    for dir in config_dirs {
        cache.clear(&account_slot(ProviderId::Claude, Some(dir)));
        cache.bump_claude_purge_revision(dir);
    }
}

/// Test seam for the setter's purge: seed or read an extra Claude account's
/// last-good slot in the process cache.
#[cfg(test)]
pub(crate) fn seed_claude_last_good_for_test(dir: &str) {
    let scope = AccountScope::for_test(dir);
    lock_last_good(&PROVIDER_LAST_GOOD).replace(
        &account_slot(ProviderId::Claude, Some(dir)),
        ProviderCacheBinding::primary(scope),
        empty_error_snapshot(
            ProviderId::Claude,
            Some(dir),
            "oauth",
            Utc::now(),
            String::new(),
            None,
        ),
    );
}

#[cfg(test)]
pub(crate) fn has_claude_last_good_for_test(dir: &str) -> bool {
    lock_last_good(&PROVIDER_LAST_GOOD)
        .entries
        .contains_key(&account_slot(ProviderId::Claude, Some(dir)))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentIdentity {
    pub(crate) email: Option<String>,
    pub(crate) plan: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoricalPacePayload {
    pub(crate) expected_used_percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) eta_seconds: Option<f64>,
    pub(crate) will_last_to_reset: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) run_out_probability: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum PaceState {
    LearningDuration,
    LearningHistory,
    Available,
    Unavailable,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PaceStatusPayload {
    state: PaceState,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_seconds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_source: Option<DurationSource>,
    complete_cycles: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UsageWindow {
    card_id: String,
    label: String,
    used_percent: f64,
    remaining_percent: f64,
    resets_at: Option<String>,
    reset_text: Option<String>,
    /// Legacy compatibility only. Wire serialization derives this from
    /// `duration_seconds`; provider adapters must never use this as identity.
    window_minutes: Option<i64>,
    window_key: Option<String>,
    duration_seconds: Option<i64>,
    duration_source: Option<DurationSource>,
    provider_duration: Option<DurationEvidence>,
    contract_duration: Option<DurationEvidence>,
    pace_status: PaceStatusPayload,
    historical_pace: Option<HistoricalPacePayload>,
    /// The model this window's allowance is scoped to, as the provider's own
    /// display-name slug — `fable` for a "Fable only" weekly limit.
    ///
    /// Set ONLY where the provider declares a scope (`limits[].scope.model`),
    /// never inferred from a label. "Designs" and "Daily Routines" are windows
    /// with a narrow scope that is not a MODEL, and a flat `seven_day_opus`
    /// field says nothing about scope at all — guessing from those is how a
    /// filter starts excluding usage the allowance actually counts.
    ///
    /// The display name rather than `scope.model.id` for the reason the card id
    /// uses it: the live payload reports `id: null` while the field exists.
    model_scope: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreditsSnapshot {
    remaining: Option<f64>,
    unlimited: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageWindowWire<'a> {
    card_id: &'a str,
    label: &'a str,
    used_percent: f64,
    remaining_percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    resets_at: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reset_text: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_minutes: Option<i64>,
    pace_status: &'a PaceStatusPayload,
    #[serde(skip_serializing_if = "Option::is_none")]
    historical_pace: Option<&'a HistoricalPacePayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_scope: Option<&'a str>,
}

impl Serialize for UsageWindow {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.validate_wire().map_err(serde::ser::Error::custom)?;
        UsageWindowWire {
            card_id: &self.card_id,
            label: &self.label,
            used_percent: self.used_percent,
            remaining_percent: self.remaining_percent,
            resets_at: self.resets_at.as_deref(),
            reset_text: self.reset_text.as_deref(),
            window_minutes: self.duration_seconds.map(|seconds| seconds / 60),
            pace_status: &self.pace_status,
            historical_pace: self.historical_pace.as_ref(),
            model_scope: self.model_scope.as_deref(),
        }
        .serialize(serializer)
    }
}

impl UsageWindow {
    /// A full allowance with no reset time: nothing was used, or nothing was
    /// measured.
    pub(crate) fn is_untouched_without_reset(&self) -> bool {
        self.remaining_percent == 100.0 && self.resets_at.is_none()
    }

    /// Build a window from an absolute used-percent (0..100), with an optional
    /// legacy duration hint. The hint is retained only for existing tests and
    /// converted to exact seconds before any wire serialization.
    pub(crate) fn from_used_percent(
        label: String,
        used_percent: f64,
        resets_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
        window_minutes: Option<i64>,
    ) -> Self {
        let used = used_percent.clamp(0.0, 100.0);
        let remaining = (100.0 - used).clamp(0.0, 100.0);
        let duration_seconds = window_minutes
            .filter(|minutes| *minutes > 0)
            .and_then(|minutes| minutes.checked_mul(60));
        let mut window = UsageWindow {
            card_id: "row.unassigned.v1".to_string(),
            label,
            used_percent: used,
            remaining_percent: remaining,
            resets_at: resets_at.map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true)),
            reset_text: resets_at.map(|d| reset_text(d, now)),
            window_minutes,
            window_key: None,
            duration_seconds,
            duration_source: duration_seconds.map(|_| DurationSource::Contract),
            provider_duration: None,
            contract_duration: duration_seconds.map(DurationEvidence::contract),
            pace_status: PaceStatusPayload {
                state: PaceState::Unavailable,
                window_key: None,
                duration_seconds: None,
                duration_source: None,
                complete_cycles: 0,
                reason: Some("windowIdentity".to_string()),
            },
            historical_pace: None,
            // Absent by default and attached only by the adapter that has a
            // provider-declared scope. A window nobody scoped must read as
            // "not scoped", never as "scoped to nothing".
            model_scope: None,
        };
        window.refresh_initial_pace_status();
        window
    }

    /// Preserve the raw provider reading until identity is attached so the
    /// generic adapter can classify invalid evidence. `with_identity` then
    /// restores finite display percentages before any wire serialization.
    pub(crate) fn from_provider_used_percent(
        label: String,
        used_percent: f64,
        resets_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Self {
        let mut window = Self::from_used_percent(label, used_percent, resets_at, now, None);
        window.used_percent = used_percent;
        window.remaining_percent = 100.0 - used_percent;
        window
    }

    pub(crate) fn from_provider_fraction(
        label: String,
        remaining_fraction: f64,
        resets_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Self {
        Self::from_provider_used_percent(label, (1.0 - remaining_fraction) * 100.0, resets_at, now)
    }

    pub(crate) fn try_from_provider_used_percent(
        label: String,
        used_percent: f64,
        resets_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        (used_percent.is_finite() && (0.0..=100.0).contains(&used_percent))
            .then(|| Self::from_provider_used_percent(label, used_percent, resets_at, now))
    }

    pub(crate) fn try_from_provider_fraction(
        label: String,
        remaining_fraction: f64,
        resets_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        (remaining_fraction.is_finite() && (0.0..=1.0).contains(&remaining_fraction))
            .then(|| Self::from_provider_fraction(label, remaining_fraction, resets_at, now))
    }

    /// Attach provider-semantic presentation and history identity plus the
    /// frozen provider/contract duration evidence.
    /// Attach the provider-declared model scope. Separate from `with_identity`
    /// because identity is emitted for every window and scope only for the few
    /// the provider narrows — folding it in would make every call site state a
    /// scope it does not have.
    pub(crate) fn with_model_scope(mut self, slug: impl Into<String>) -> Self {
        let slug = slug.into();
        if !slug.is_empty() {
            self.model_scope = Some(slug);
        }
        self
    }

    pub(crate) fn with_identity(
        mut self,
        card_id: impl Into<String>,
        window_key: Option<String>,
        provider_duration: Option<DurationEvidence>,
        contract_duration: Option<DurationEvidence>,
    ) -> Self {
        let invalid_reading =
            !self.used_percent.is_finite() || !(0.0..=100.0).contains(&self.used_percent);
        if invalid_reading {
            self.used_percent = if self.used_percent.is_finite() {
                self.used_percent.clamp(0.0, 100.0)
            } else {
                0.0
            };
            self.remaining_percent = 100.0 - self.used_percent;
        }
        self.card_id = card_id.into();
        self.window_key = window_key;
        self.provider_duration = provider_duration;
        self.contract_duration = contract_duration;
        self.duration_seconds = self
            .provider_duration
            .or(self.contract_duration)
            .map(|evidence| evidence.duration_seconds)
            .filter(|duration| *duration > 0);
        self.duration_source = if self.provider_duration.is_some() {
            Some(DurationSource::Provider)
        } else if self.contract_duration.is_some() {
            Some(DurationSource::Contract)
        } else {
            None
        };
        self.window_minutes = self.duration_seconds.map(|seconds| seconds / 60);
        self.refresh_initial_pace_status();
        if invalid_reading && self.window_key.is_some() {
            self.unavailable("invalidEvidence");
        }
        self
    }

    fn refresh_initial_pace_status(&mut self) {
        if self.window_key.is_none() {
            self.duration_seconds = None;
            self.duration_source = None;
            self.window_minutes = None;
            self.pace_status = PaceStatusPayload {
                state: PaceState::Unavailable,
                window_key: None,
                duration_seconds: None,
                duration_source: None,
                complete_cycles: 0,
                reason: Some("windowIdentity".to_string()),
            };
            self.historical_pace = None;
            return;
        }
        if self.resets_at.is_none() {
            self.duration_seconds = None;
            self.duration_source = None;
            self.window_minutes = None;
            self.pace_status = PaceStatusPayload {
                state: PaceState::Unavailable,
                window_key: self.window_key.clone(),
                duration_seconds: None,
                duration_source: None,
                complete_cycles: 0,
                reason: Some("missingReset".to_string()),
            };
            self.historical_pace = None;
            return;
        }
        let state = if self.duration_seconds.is_some() {
            PaceState::LearningHistory
        } else {
            PaceState::LearningDuration
        };
        self.pace_status = PaceStatusPayload {
            state,
            window_key: self.window_key.clone(),
            duration_seconds: self.duration_seconds,
            duration_source: self.duration_source,
            complete_cycles: 0,
            reason: None,
        };
        self.historical_pace = None;
    }

    pub(crate) fn unavailable(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        self.duration_seconds = None;
        self.duration_source = None;
        self.window_minutes = None;
        self.historical_pace = None;
        self.pace_status = PaceStatusPayload {
            state: PaceState::Unavailable,
            window_key: self.window_key.clone(),
            duration_seconds: None,
            duration_source: None,
            complete_cycles: 0,
            reason: Some(reason),
        };
    }

    fn validate_wire(&self) -> Result<(), String> {
        if self.card_id.trim().is_empty() {
            return Err("pace cardId must be non-empty".to_string());
        }
        if self.window_key != self.pace_status.window_key {
            return Err("pace windowKey internal and nested values differ".to_string());
        }
        if self.duration_seconds != self.pace_status.duration_seconds {
            return Err("pace durationSeconds internal and nested values differ".to_string());
        }
        if self.duration_source != self.pace_status.duration_source {
            return Err("pace durationSource internal and nested values differ".to_string());
        }
        if self.window_minutes != self.duration_seconds.map(|seconds| seconds / 60) {
            return Err("pace windowMinutes must derive from durationSeconds".to_string());
        }
        if self.duration_seconds.is_none()
            && self.duration_source.is_some()
            && !(self.pace_status.state == PaceState::LearningDuration
                && self.duration_source == Some(DurationSource::Observed))
        {
            return Err("pace durationSource requires a duration".to_string());
        }
        if let Some(window_key) = self.pace_status.window_key.as_deref() {
            if window_key.trim().is_empty() {
                return Err("pace windowKey must be non-empty".to_string());
            }
        }
        let identity_unavailable = self.pace_status.state == PaceState::Unavailable
            && self.pace_status.reason.as_deref() == Some("windowIdentity");
        if self.pace_status.window_key.is_none() != identity_unavailable {
            return Err("pace windowKey identity invariant failed".to_string());
        }
        if let Some(duration) = self.pace_status.duration_seconds {
            if duration <= 0 {
                return Err("pace durationSeconds must be positive".to_string());
            }
            if self.pace_status.duration_source.is_none() {
                return Err("pace durationSource is required with durationSeconds".to_string());
            }
        }
        match self.pace_status.state {
            PaceState::Available => {
                if self.pace_status.duration_seconds.is_none() || self.historical_pace.is_none() {
                    return Err("available pace requires duration and historicalPace".to_string());
                }
            }
            PaceState::LearningHistory => {
                if self.pace_status.duration_seconds.is_none() || self.historical_pace.is_some() {
                    return Err("learningHistory pace invariant failed".to_string());
                }
            }
            PaceState::LearningDuration => {
                if self.pace_status.duration_seconds.is_some() || self.historical_pace.is_some() {
                    return Err("learningDuration pace invariant failed".to_string());
                }
            }
            PaceState::Unavailable => {
                if self.historical_pace.is_some() || self.pace_status.reason.as_deref().is_none() {
                    return Err("unavailable pace invariant failed".to_string());
                }
            }
        }
        if let Some(historical) = &self.historical_pace {
            if !historical.expected_used_percent.is_finite()
                || !(0.0..=100.0).contains(&historical.expected_used_percent)
                || historical
                    .eta_seconds
                    .is_some_and(|eta| !eta.is_finite() || eta < 0.0)
                || historical.run_out_probability.is_some_and(|probability| {
                    !probability.is_finite() || !(0.0..=1.0).contains(&probability)
                })
                || (historical.eta_seconds.is_none() != historical.will_last_to_reset)
            {
                return Err("historicalPace contains contradictory values".to_string());
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn label_for_test(&self) -> &str {
        &self.label
    }

    #[cfg(test)]
    pub(crate) fn duration_seconds_for_test(&self) -> Option<i64> {
        self.duration_seconds
    }

    #[cfg(test)]
    pub(crate) fn remaining_for_test(&self) -> f64 {
        self.remaining_percent
    }

    #[cfg(test)]
    pub(crate) fn resets_at_for_test(&self) -> Option<&str> {
        self.resets_at.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn window_minutes_for_test(&self) -> Option<i64> {
        self.duration_seconds.map(|seconds| seconds / 60)
    }

    #[cfg(test)]
    pub(crate) fn pace_window_key_for_test(&self) -> Option<&str> {
        self.pace_status.window_key.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn card_id_for_test(&self) -> &str {
        &self.card_id
    }

}

#[derive(Debug, Clone)]
struct CredentialSlot {
    semantic_source: &'static str,
    canonical_location: String,
}

#[derive(Debug, Clone)]
struct ResolvedClaudeToken {
    access_token: String,
    scope_slot: CredentialSlot,
}

#[derive(Debug, Clone)]
struct CodexCredentials {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    account_id: Option<String>,
    last_refresh: Option<DateTime<Utc>>,
    auth_path: PathBuf,
    raw_json: Value,
    scope_slot: CredentialSlot,
}

#[derive(Debug)]
struct CodexCredentialWriteReceipt {
    path: PathBuf,
    previous_root: Value,
    persisted_root: Value,
}

impl CodexCredentials {
    fn scope_marker(&self) -> &[u8] {
        self.refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .unwrap_or_else(|| self.access_token.trim())
            .as_bytes()
    }
}

#[derive(Debug, Clone)]
struct ClaudeCredentials {
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<DateTime<Utc>>,
    scopes: Vec<String>,
    rate_limit_tier: Option<String>,
    subscription_type: Option<String>,
    /// Where the credentials were read from, so a rotated token can be written
    /// back to the same place (the Claude CLI shares this store).
    source: ClaudeCredentialSource,
    /// Full credentials JSON captured at reload. The target object is the
    /// optimistic write guard; top-level siblings are merged from the current
    /// store at save time.
    raw_root: Option<Value>,
    /// Exact Keychain account whose item was read at refresh reload. A later
    /// write-back may validate this identity, but must never retarget it.
    keychain_account: Option<String>,
    scope_slot: CredentialSlot,
}

impl ClaudeCredentials {
    fn scope_marker(&self) -> Option<&[u8]> {
        match self.source {
            ClaudeCredentialSource::Keychain | ClaudeCredentialSource::File => self
                .refresh_token
                .as_deref()
                .filter(|token| !token.is_empty())
                .map(str::as_bytes),
            ClaudeCredentialSource::Environment => Some(self.access_token.as_bytes()),
        }
    }

    fn resolve_account_scope(&self) -> Result<AccountScope, AccountScopeError> {
        let marker = self
            .scope_marker()
            .ok_or(AccountScopeError::NoTrustedEvidence)?;
        agent_account_scope::resolve_credential(
            "claude",
            self.scope_slot.semantic_source,
            &self.scope_slot.canonical_location,
            marker,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeCredentialSource {
    Keychain,
    File,
    /// Token injected via env var — read-only, has no refresh token.
    Environment,
}

#[derive(Debug)]
enum ClaudeLoginResolution {
    Absent,
    ExplicitLogout,
    Ready(ClaudeCredentials),
    /// Fail closed with this card text. Built only from static literals and a
    /// `security` exit code, never from credential bytes or error Display.
    Terminal(String),
}

#[derive(Debug, Deserialize)]
struct ClaudeCredentialsRoot {
    #[serde(default, rename = "claudeAiOauth")]
    claude_ai_oauth: Option<ClaudeCredentialsOauth>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeCredentialsOauth {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_at: Option<f64>,
    scopes: Option<Vec<String>>,
    rate_limit_tier: Option<String>,
    subscription_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CodexUsageResponse {
    #[serde(default)]
    plan_type: Option<String>,
    #[serde(default)]
    rate_limit: Option<CodexRateLimit>,
    #[serde(default)]
    additional_rate_limits: Option<Vec<CodexAdditionalRateLimit>>,
    #[serde(default)]
    credits: Option<CodexCredits>,
}

#[derive(Debug, Deserialize)]
struct CodexRateLimit {
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    primary_window: Option<CodexWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    secondary_window: Option<CodexWindow>,
}

#[derive(Debug, Clone, Deserialize)]
struct CodexWindow {
    used_percent: f64,
    reset_at: i64,
    limit_window_seconds: i64,
}

#[derive(Debug, Deserialize)]
struct CodexAdditionalRateLimit {
    #[serde(default)]
    limit_name: Option<String>,
    #[serde(default)]
    metered_feature: Option<String>,
    #[serde(default)]
    rate_limit: Option<CodexRateLimit>,
}

#[derive(Debug, Deserialize)]
struct CodexCredits {
    #[serde(default)]
    unlimited: bool,
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    balance: Option<f64>,
}

fn finite_codex_balance(credits: Option<&CodexCredits>) -> Option<f64> {
    credits
        .and_then(|credits| credits.balance)
        .filter(|balance| balance.is_finite())
}

#[derive(Debug, Deserialize, Default)]
struct ClaudeUsageResponse {
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    five_hour: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    seven_day: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    seven_day_oauth_apps: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    seven_day_opus: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    seven_day_sonnet: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    seven_day_design: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    seven_day_claude_design: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    claude_design: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    design: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    seven_day_omelette: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    omelette: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    omelette_promotional: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    seven_day_routines: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    seven_day_claude_routines: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    claude_routines: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    routines: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    routine: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    seven_day_cowork: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    cowork: Option<ClaudeWindow>,
    #[serde(default, deserialize_with = "deserialize_optional_claude_limits")]
    limits: Option<Vec<ClaudeLimitEntry>>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    extra_usage: Option<ClaudeExtraUsage>,
}

#[derive(Debug, Clone, Deserialize)]
struct ClaudeWindow {
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    utilization: Option<f64>,
    #[serde(default)]
    resets_at: Option<String>,
}

impl ClaudeWindow {
    fn has_valid_utilization(&self) -> bool {
        self.utilization
            .is_some_and(|used| used.is_finite() && (0.0..=100.0).contains(&used))
    }
}

#[derive(Debug, Deserialize)]
struct ClaudeLimitEntry {
    #[serde(default, deserialize_with = "deserialize_optional_non_empty_string")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_non_empty_string")]
    group: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    percent: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_optional_non_empty_string")]
    resets_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    scope: Option<ClaudeLimitScope>,
}

#[derive(Debug, Deserialize)]
struct ClaudeLimitScope {
    #[serde(default, deserialize_with = "deserialize_optional_raw")]
    model: Option<ClaudeLimitModel>,
}

#[derive(Debug, Deserialize)]
struct ClaudeLimitModel {
    #[serde(default, deserialize_with = "deserialize_optional_non_empty_string")]
    id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_non_empty_string")]
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClaudeExtraUsage {
    #[serde(default)]
    is_enabled: bool,
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    monthly_limit: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    used_credits: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_optional_f64")]
    utilization: Option<f64>,
    #[serde(default)]
    currency: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClaudeProfileResponse {
    #[serde(default)]
    organization: Option<ClaudeProfileOrganization>,
}

#[derive(Debug, Deserialize)]
struct ClaudeProfileOrganization {
    #[serde(default)]
    organization_type: Option<String>,
    #[serde(default)]
    rate_limit_tier: Option<String>,
}

/// `(fetched_at, account_scope, plan)` — keyed on the verified account scope, not
/// the access token: the scope survives a token refresh (which happens far more
/// often than a plan change) while still refusing to serve another account's plan.
//
// ponytail: a rotation the Claude CLI performs itself fragments the scope by
// design (an external marker replacement is indistinguishable from an account
// switch), so the retained plan is dropped and a profile failure in that same
// window shows the stale Keychain label for up to the TTL — the behavior that
// predates this cache. Fixing it needs an account identity stable across
// external rotations, and the only authoritative source for one is the endpoint
// that just failed.
type ClaudeProfileCacheEntry = (DateTime<Utc>, Option<String>);
/// Keyed by account scope, one entry per account.
///
/// A single slot compared against the caller's account was correct while one
/// account existed. With two, alternating polls miss on every lookup: the
/// hour-long TTL never applies, `/api/oauth/profile` is called on every poll
/// instead of hourly against an endpoint this file already treats as
/// rate-limit-sensitive, and the `last_known` fallback never survives long
/// enough to be used, so a failed lookup drops to the stale credential
/// snapshot instead of the last live answer.
///
/// It never returned the wrong account's plan — a mismatch failed to a
/// refetch — so this is not a correctness fix. It is here because the second
/// account is what breaks it, and a change that adds the second account owns
/// what the second account breaks.
static CLAUDE_PROFILE_CACHE: LazyLock<Mutex<HashMap<String, ClaudeProfileCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// A subscription changes far more slowly than the 60s/300s quota polls.
const CLAUDE_PROFILE_TTL_SECS: i64 = 3600;
/// Short next to the 30s usage timeout: a slow profile endpoint costs a stale
/// plan label, never a delayed quota payload.
const CLAUDE_PROFILE_TIMEOUT_SECS: u64 = 5;

#[derive(Debug, Deserialize)]
struct ClaudeRefreshResponse {
    access_token: String,
    #[serde(default, deserialize_with = "deserialize_optional_non_empty_string")]
    refresh_token: Option<String>,
    expires_in: i64,
}

fn empty_error_snapshot(
    client_id: ProviderId,
    account: Option<&str>,
    source: &str,
    now: DateTime<Utc>,
    display: String,
    transport_diagnostic: Option<SafeTransportDiagnostic>,
) -> AgentUsageSnapshot {
    AgentUsageSnapshot {
        agy_login_marker: None,
        // An error card still belongs to the account that produced it: two
        // accounts of one client are only distinguishable downstream by this
        // field, so an error attributed to the primary would replace its card.
        account_key: account.map(str::to_string),
        client_id,
        source: source.to_string(),
        updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
        identity: None,
        account_scope: Err(AccountScopeError::NoTrustedEvidence),
        history_scope: Err(AccountScopeError::NoTrustedEvidence),
        windows: Vec::new(),
        credits: None,
        error: Some(display),
        transport_diagnostic,
        summary_fallback: None,
    }
}

fn usable_success(snapshot: &AgentUsageSnapshot) -> bool {
    match snapshot.client_id {
        ProviderId::Codex => {
            !snapshot.windows.is_empty()
                || snapshot
                    .credits
                    .as_ref()
                    .and_then(|credits| credits.remaining)
                    .is_some_and(f64::is_finite)
        }
        // Grok's own CLI (2.x) names one period, which can be a month.
        ProviderId::Grok if snapshot.source == "cli" => !snapshot.windows.is_empty(),
        ProviderId::Grok => snapshot
            .windows
            .iter()
            .any(|window| window.card_id == agent_grok::WEEKLY_WINDOW_KEY),
        // Grok Bot is stricter than the rest: a response can carry windows
        // while omitting the weekly meter, and only that meter is the card.
        ProviderId::GrokBot => snapshot
            .windows
            .iter()
            .any(|window| window.card_id == agent_grokbot::WEEKLY_WINDOW_KEY),
        // Cursor: weekly/merged uses `weekly.v1`; old Free/monthly uses `cycle.v1`.
        ProviderId::Cursor => snapshot.windows.iter().any(|window| {
            window.card_id == agent_cursor::WEEKLY_WINDOW_KEY
                || window.card_id == agent_cursor::CYCLE_WINDOW_KEY
        }),
        // "kiro" and "opencode" carry the Kiro and OpenCode Go subscription
        // quotas; like the others their success is a non-empty window set, so a
        // later transient failure keeps the last-good card instead of a bare error.
        ProviderId::Claude
        | ProviderId::Copilot
        | ProviderId::Antigravity
        | ProviderId::Kiro
        | ProviderId::OpenCode
        | ProviderId::Droid => !snapshot.windows.is_empty(),
        // The balance alone is a card: an account can have no weekly allowance.
        ProviderId::Perplexity => !snapshot.windows.is_empty() || snapshot.credits.is_some(),
        #[cfg(test)]
        ProviderId::Test(_) => false,
    }
}

fn lock_last_good(
    cache: &Mutex<ProviderLastGoodCache>,
) -> std::sync::MutexGuard<'_, ProviderLastGoodCache> {
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
fn apply_provider_outcome_with<F>(
    cache: &Mutex<ProviderLastGoodCache>,
    client_id: ProviderId,
    account: Option<&str>,
    failure_source: &str,
    now: DateTime<Utc>,
    outcome: ProviderFetchOutcome,
    mut enrich: F,
) -> Option<AgentUsageSnapshot>
where
    F: FnMut(&mut AgentUsageSnapshot),
{
    let prepared = prepare_pending_outcome(
        client_id,
        account.map(str::to_string),
        failure_source,
        now,
        outcome,
        None,
        |snapshot| enrich(snapshot),
    );
    publish_prepared_outcome(cache, prepared, |_, ()| {})
}

/// Takes no `now`: it reads the clock itself, and the outcome it is handed is
/// proof the response has already arrived.
///
/// Every caller used to capture `Utc::now()` on its first line and hold it
/// across the request, so the timestamp the pace evidence was validated
/// against was older than the response BY CONSTRUCTION — by the round-trip
/// time. That is fatal for a window a provider reports as not yet started:
/// Codex answers a window with no usage with `reset_at = <its now> +
/// limit_window_seconds`, so the cycle's start IS the instant the response was
/// built, and `valid_evidence`'s `cycle_started_at <= now` compares it against
/// a clock reading from before the request. Measured on live data 2026-09-08:
/// start `1788848567` against `now = 1788848566`, one second apart, which
/// rejected the provider's duration and left `UsageWindow::unavailable` to
/// clear `duration_seconds`, `duration_source` and `window_minutes` — no pace,
/// no length, and a window Swift could no longer place at all (#296).
///
/// The comparison is at one-second granularity, so the old ordering failed
/// only when the round trip crossed a second boundary; the same window was
/// accepted minutes earlier and rejected later, which is why it read as the
/// provider being inconsistent rather than as a bug here.
///
/// The parameter is gone rather than moved below the `await` at each caller,
/// so a pre-request timestamp cannot be handed back in.
/// `apply_provider_outcome_with` still takes one, because a test needs to
/// state the instant it is asserting about.
#[cfg(test)]
#[allow(dead_code)]
fn apply_provider_outcome(
    client_id: ProviderId,
    account: Option<&str>,
    failure_source: &str,
    outcome: ProviderFetchOutcome,
) -> Option<AgentUsageSnapshot> {
    let now = Utc::now();
    apply_provider_outcome_with(
        &PROVIDER_LAST_GOOD,
        client_id,
        account,
        failure_source,
        now,
        outcome,
        |snapshot| enrich_snapshot(snapshot, now.timestamp()),
    )
}

/// One fetched provider outcome waiting for the shared three-phase enrichment
/// and last-good publication pipeline (`SEC-S1b-5`).
///
/// Production code constructs this ONLY through [`PendingOutcome::new`] (which
/// reads `Utc::now()` itself after the fetch completes) or
/// [`PendingOutcome::with_captured_now`] (for Cursor, GrokBot, and captured/bound
/// Antigravity callers that capture `Utc::now()` once strictly after `.await` so
/// the snapshot's `updated_at` and history observation share one instant; `#296`,
/// `r4867901195`). A pre-request timestamp is never handed in.
struct PendingOutcome {
    client_id: ProviderId,
    account: Option<String>,
    failure_source: &'static str,
    now: DateTime<Utc>,
    outcome: ProviderFetchOutcome,
    purge_revision: Option<u64>,
}

impl PendingOutcome {
    /// Captures `Utc::now()` internally once the fetch has already returned
    /// (#296). Production callers never pass an external timestamp.
    fn new(
        client_id: ProviderId,
        account: Option<String>,
        failure_source: &'static str,
        outcome: ProviderFetchOutcome,
    ) -> Self {
        Self::with_captured_now(client_id, account, failure_source, Utc::now(), outcome)
    }

    /// Private constructor for callers that already captured `now = Utc::now()`
    /// strictly AFTER the fetch `.await` completed and must stamp the exact
    /// same instant on both the snapshot (`updated_at`) and the history
    /// observation (`#296`, `r4867901195`).
    fn with_captured_now(
        client_id: ProviderId,
        account: Option<String>,
        failure_source: &'static str,
        now: DateTime<Utc>,
        outcome: ProviderFetchOutcome,
    ) -> Self {
        Self {
            client_id,
            account,
            failure_source,
            now,
            outcome,
            purge_revision: None,
        }
    }

    fn with_purge_revision(mut self, revision: u64) -> Self {
        self.purge_revision = Some(revision);
        self
    }

    #[cfg(test)]
    fn with_now(
        client_id: ProviderId,
        account: Option<String>,
        failure_source: &'static str,
        now: DateTime<Utc>,
        outcome: ProviderFetchOutcome,
    ) -> Self {
        Self::with_captured_now(client_id, account, failure_source, now, outcome)
    }
}

/// One provider's fetch, adapted to the shape `run` flattens: every outcome the
/// provider wants to publish, in order, and nothing when it has none.
///
/// Not `Send`: the Claude fetch runs its extra accounts on a `LocalSet`. That
/// costs nothing here, because `tb_agent_usage` drives `run` with
/// `RUNTIME.block_on` on the calling thread, exactly as it drove the
/// `tokio::join!` this replaced.
type ProviderFetch = Pin<Box<dyn Future<Output = Vec<PendingOutcome>>>>;

pub(crate) struct QuotaProvider {
    /// The `client_id` this provider's snapshots carry. `run` passes it to
    /// `fetch`, which hands it to [`PendingOutcome::new`], and Phase 1 stamps
    /// it on every successful snapshot before any key construction or
    /// `usable_success` check.
    pub(crate) id: ProviderId,
    /// Receives its own entry's `id` and must pass it to `PendingOutcome::new`.
    fetch: fn(ProviderId) -> ProviderFetch,
}

fn provider_fetch<F>(future: F) -> ProviderFetch
where
    F: Future<Output = Vec<PendingOutcome>> + 'static,
{
    Box::pin(future)
}

/// Every quota provider, in the order its cards appear. This is the one place a
/// provider is registered: `run` fetches from it, `tb_quota_provider_ids`
/// hands its ids to Swift (which derives its transport-log allowlist from
/// them), and the consistency tests walk it, so a provider added here and
/// missed elsewhere fails a named test instead of shipping a silent gap (#324).
pub(crate) const QUOTA_PROVIDERS: &[QuotaProvider] = &[
    QuotaProvider {
        id: ProviderId::Codex,
        fetch: |id| provider_fetch(async move { vec![fetch_codex(id).await] }),
    },
    // The primary first, then any extra config directories. With none
    // configured this is the single Claude card it has always been.
    QuotaProvider {
        id: ProviderId::Claude,
        fetch: |id| provider_fetch(fetch_claude_accounts(id)),
    },
    // The primary first, then any captured accounts. With none registered
    // this is the single Antigravity card it has always been.
    QuotaProvider {
        id: ProviderId::Antigravity,
        fetch: |id| provider_fetch(fetch_antigravity_accounts(id)),
    },
    // Copilot only appears when signed in (via opencode).
    QuotaProvider {
        id: ProviderId::Copilot,
        fetch: |id| provider_fetch(async move { vec![fetch_copilot(id).await] }),
    },
    // Cursor only appears while the Cursor quota switch is on
    // (`tb_set_cursor_quota`, default off) and a Cursor IDE login exists
    // (default and/or sync-registered profiles). Separate from usage sync
    // and Grok Bot sand.
    QuotaProvider {
        id: ProviderId::Cursor,
        fetch: |id| provider_fetch(fetch_cursor_accounts(id)),
    },
    // Grok only appears when ~/.grok/auth.json has credentials.
    QuotaProvider {
        id: ProviderId::Grok,
        fetch: |id| provider_fetch(async move { vec![fetch_grok(id).await] }),
    },
    // Grok Bot only appears when a desktop or Cursor login exists.
    QuotaProvider {
        id: ProviderId::GrokBot,
        fetch: |id| provider_fetch(async move { vec![fetch_grokbot(id).await] }),
    },
    // Kiro only appears when signed in (kiro-cli store or Kiro IDE token file).
    QuotaProvider {
        id: ProviderId::Kiro,
        fetch: |id| provider_fetch(async move { vec![fetch_kiro(id).await] }),
    },
    // OpenCode Go only appears when opencode's credential store holds an "opencode-go" api key.
    QuotaProvider {
        id: ProviderId::OpenCode,
        fetch: |id| provider_fetch(async move { vec![fetch_opencode_go(id).await] }),
    },
    // Droid only appears when the login Keychain holds a Factory API key under
    // `agent_factory::KEYCHAIN_SERVICE` / `KEYCHAIN_ACCOUNT`.
    QuotaProvider {
        id: ProviderId::Droid,
        fetch: |id| provider_fetch(async move { vec![fetch_droid(id).await] }),
    },
    // Perplexity only appears when its CLI is installed.
    QuotaProvider {
        id: ProviderId::Perplexity,
        fetch: |id| provider_fetch(async move { vec![fetch_perplexity(id).await] }),
    },
];

/// Run every fetch concurrently and concatenate the results in the order the
/// fetches were given, whatever order they finish in. `join_all` polls all of
/// them on every wake, as the `tokio::join!` this replaced did.
async fn fetch_in_order<T>(fetches: Vec<Pin<Box<dyn Future<Output = Vec<T>>>>>) -> Vec<T> {
    futures_util::future::join_all(fetches)
        .await
        .into_iter()
        .flatten()
        .collect()
}

enum PreparedPendingOutcome<'a, E> {
    Absent {
        slot: AccountSlot,
        purge_revision: Option<u64>,
    },
    RejectedAccountScope {
        slot: AccountSlot,
        purge_revision: Option<u64>,
        snapshot: AgentUsageSnapshot,
    },
    Success {
        slot: AccountSlot,
        purge_revision: Option<u64>,
        snapshot: AgentUsageSnapshot,
        cache_binding: Option<ProviderCacheBinding>,
        enrichment: E,
    },
    Terminal {
        slot: AccountSlot,
        purge_revision: Option<u64>,
        snapshot: AgentUsageSnapshot,
    },
    Transient {
        slot: AccountSlot,
        purge_revision: Option<u64>,
        client_id: ProviderId,
        account: Option<String>,
        failure_source: &'a str,
        now: DateTime<Utc>,
        display: String,
        attempt_binding: Option<ProviderCacheBinding>,
        transport_diagnostic: SafeTransportDiagnostic,
    },
}

/// Phase 1 (lock-free) preparation shared by both the production batched
/// finalizer and test single-outcome harnesses: stamps the table's `client_id`,
/// rejects untrusted `account_scope`, and runs caller-supplied enrichment prep.
fn prepare_pending_outcome<'a, E>(
    client_id: ProviderId,
    account: Option<String>,
    failure_source: &'a str,
    now: DateTime<Utc>,
    outcome: ProviderFetchOutcome,
    purge_revision: Option<u64>,
    prepare_enrichment: impl FnOnce(&mut AgentUsageSnapshot) -> E,
) -> PreparedPendingOutcome<'a, E> {
    let slot = account_slot(client_id, account.as_deref());
    match outcome {
        ProviderFetchOutcome::Absent => PreparedPendingOutcome::Absent {
            slot,
            purge_revision,
        },
        ProviderFetchOutcome::Success {
            mut snapshot,
            cache_binding,
        } => {
            // Stamp the table entry's id FIRST, before any scope check,
            // `SeriesKey` construction, or `usable_success` check.
            snapshot.client_id = client_id;
            match snapshot.account_scope.as_ref() {
                Ok(_) | Err(AccountScopeError::NoTrustedEvidence) => {}
                Err(_) => {
                    let source = snapshot.source.clone();
                    let snapshot = empty_error_snapshot(
                        client_id,
                        account.as_deref(),
                        &source,
                        now,
                        format!(
                            "{} account identity could not be verified.",
                            clean_plan(client_id.as_str())
                        ),
                        None,
                    );
                    return PreparedPendingOutcome::RejectedAccountScope {
                        slot,
                        purge_revision,
                        snapshot,
                    };
                }
            }
            let enrichment = prepare_enrichment(&mut snapshot);
            PreparedPendingOutcome::Success {
                slot,
                purge_revision,
                snapshot,
                cache_binding,
                enrichment,
            }
        }
        ProviderFetchOutcome::Failure(ProviderFetchFailure::Terminal { display }) => {
            let snapshot = empty_error_snapshot(
                client_id,
                account.as_deref(),
                failure_source,
                now,
                display,
                None,
            );
            PreparedPendingOutcome::Terminal {
                slot,
                purge_revision,
                snapshot,
            }
        }
        ProviderFetchOutcome::Failure(ProviderFetchFailure::Transient {
            display,
            attempt_binding,
            transport_diagnostic,
        }) => PreparedPendingOutcome::Transient {
            slot,
            purge_revision,
            client_id,
            account,
            failure_source,
            now,
            display,
            attempt_binding,
            transport_diagnostic,
        },
    }
}

/// Phase 3 (`PROVIDER_LAST_GOOD` lock only) publication shared by both the
/// production batched finalizer and test single-outcome harnesses.
fn publish_prepared_outcome<E>(
    cache: &Mutex<ProviderLastGoodCache>,
    item: PreparedPendingOutcome<'_, E>,
    finish_enrichment: impl FnOnce(&mut AgentUsageSnapshot, E),
) -> Option<AgentUsageSnapshot> {
    match item {
        PreparedPendingOutcome::Absent {
            slot,
            purge_revision,
        } => {
            let mut guard = lock_last_good(cache);
            if !guard.is_stale_after_claude_purge(&slot, purge_revision) {
                guard.clear(&slot);
            }
            None
        }
        PreparedPendingOutcome::RejectedAccountScope {
            slot,
            purge_revision,
            snapshot,
        } => {
            let mut guard = lock_last_good(cache);
            if !guard.is_stale_after_claude_purge(&slot, purge_revision) {
                guard.clear(&slot);
            }
            Some(snapshot)
        }
        PreparedPendingOutcome::Success {
            slot,
            purge_revision,
            mut snapshot,
            cache_binding,
            enrichment,
        } => {
            finish_enrichment(&mut snapshot, enrichment);
            let cacheable = snapshot.account_scope.is_ok()
                && snapshot.error.is_none()
                && snapshot.transport_diagnostic.is_none()
                && usable_success(&snapshot);
            {
                let mut guard = lock_last_good(cache);
                if !guard.is_stale_after_claude_purge(&slot, purge_revision) {
                    match (cacheable, cache_binding) {
                        (true, Some(binding)) => {
                            guard.replace(&slot, binding, snapshot.clone());
                        }
                        _ => guard.clear(&slot),
                    }
                }
            }
            Some(snapshot)
        }
        PreparedPendingOutcome::Terminal {
            slot,
            purge_revision,
            snapshot,
        } => {
            let mut guard = lock_last_good(cache);
            if !guard.is_stale_after_claude_purge(&slot, purge_revision) {
                guard.clear(&slot);
            }
            Some(snapshot)
        }
        PreparedPendingOutcome::Transient {
            slot,
            purge_revision,
            client_id,
            account,
            failure_source,
            now,
            display,
            attempt_binding,
            transport_diagnostic,
        } => {
            let fallback = {
                let mut guard = lock_last_good(cache);
                if guard.is_stale_after_claude_purge(&slot, purge_revision) {
                    None
                } else {
                    let fallback = attempt_binding
                        .as_ref()
                        .and_then(|binding| guard.clean_for(&slot, binding));
                    if fallback.is_none() {
                        guard.clear(&slot);
                    }
                    fallback
                }
            };
            let snapshot = match fallback {
                Some(mut snapshot) => {
                    snapshot.account_scope = Err(AccountScopeError::NoTrustedEvidence);
                    snapshot.error = Some(display);
                    snapshot.transport_diagnostic = Some(transport_diagnostic);
                    snapshot.summary_fallback = None;
                    snapshot
                }
                None => empty_error_snapshot(
                    client_id,
                    account.as_deref(),
                    failure_source,
                    now,
                    display,
                    Some(transport_diagnostic),
                ),
            };
            Some(snapshot)
        }
    }
}

/// Strict three-phase finalization (`SEC-S1b-5`):
/// - Phase 1 (lock-free): stamp `client_id`, reject untrusted `account_scope`,
///   dedupe windows, check `account_scope` before `history_scope`, and collect
///   all participating cards' `ObservationBatchEntry` items (preserving cards
///   with `active_keys` and empty `observations`).
/// - Phase 2 (history lock only): execute one batched transaction via
///   `record_batches` and release `HISTORY_PROCESS_LOCK` completely before
///   Phase 3 begins.
/// - Phase 3 (`PROVIDER_LAST_GOOD` lock only): apply per-card or store-level
///   results in deterministic table order and update `PROVIDER_LAST_GOOD` for
///   every outcome (`Absent`, `Terminal`, `Transient`, rejected scope, and
///   all `Success` cards including non-participating ones). The two locks are
///   never held simultaneously.
fn finalize_pending_outcomes_with<F>(
    cache: &Mutex<ProviderLastGoodCache>,
    pending: Vec<PendingOutcome>,
    mut record_batches: F,
) -> Vec<AgentUsageSnapshot>
where
    F: FnMut(&[ObservationBatchEntry]) -> Result<Vec<BatchEntryResult>, HistoryError>,
{
    // Phase 1: lock-free preparation.
    let mut prepared_outcomes = Vec::with_capacity(pending.len());
    let mut batches: Vec<ObservationBatchEntry> = Vec::new();
    for item in pending {
        let now_ts = item.now.timestamp();
        prepared_outcomes.push(prepare_pending_outcome(
            item.client_id,
            item.account,
            item.failure_source,
            item.now,
            item.outcome,
            item.purge_revision,
            |snapshot| {
                prepare_snapshot_enrichment(snapshot, now_ts).map(|prepared| {
                    let batch_index = batches.len();
                    batches.push(ObservationBatchEntry {
                        emitted_active_keys: prepared.active_keys,
                        observations: prepared.observations,
                        now: now_ts,
                    });
                    (batch_index, prepared.mapped_indices)
                })
            },
        ));
    }

    // Phase 2: single locked history transaction (no `PROVIDER_LAST_GOOD` held).
    let mut per_batch_results: Result<Vec<Option<BatchEntryResult>>, HistoryError> =
        if batches.is_empty() {
            Ok(Vec::new())
        } else {
            record_batches(&batches).map(|results| results.into_iter().map(Some).collect())
        };

    // Phase 3: apply results in table order and update `PROVIDER_LAST_GOOD`
    // (no `HISTORY_PROCESS_LOCK` held).
    let mut snapshots = Vec::with_capacity(prepared_outcomes.len());
    for item in prepared_outcomes {
        if let Some(snapshot) = publish_prepared_outcome(cache, item, |snapshot, enrichment| {
            if let Some((batch_index, mapped_indices)) = enrichment {
                let card_result = match &mut per_batch_results {
                    Ok(slots) => slots
                        .get_mut(batch_index)
                        .and_then(Option::take)
                        .unwrap_or(Err(HistoryError::Serialize)),
                    Err(store_error) => Err(*store_error),
                };
                apply_snapshot_enrichment_result(snapshot, mapped_indices, card_result);
            }
        }) {
            snapshots.push(snapshot);
        }
    }
    snapshots
}

/// Fetch every entry of `providers`, handing each fetch its own entry's id,
/// then finalize all outcomes through the single-transaction three-phase path.
async fn fetch_table(providers: &[QuotaProvider]) -> Vec<AgentUsageSnapshot> {
    let snapshots = fetch_table_with(
        &PROVIDER_LAST_GOOD,
        providers,
        crate::agent_quota_history::record_observation_batches_and_evaluate,
    )
    .await;
    // Kept for the next try if it fails.
    let _ = crate::agent_quota_history::save_overdue_history();
    snapshots
}

async fn fetch_table_with<F>(
    cache: &Mutex<ProviderLastGoodCache>,
    providers: &[QuotaProvider],
    record_batches: F,
) -> Vec<AgentUsageSnapshot>
where
    F: FnMut(&[ObservationBatchEntry]) -> Result<Vec<BatchEntryResult>, HistoryError>,
{
    let pending = fetch_in_order(providers.iter().map(|p| (p.fetch)(p.id)).collect()).await;
    finalize_pending_outcomes_with(cache, pending, record_batches)
}

pub async fn run(publication_generation: u64) -> AgentUsagePayload {
    let generated_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let agents = fetch_table(QUOTA_PROVIDERS).await;
    AgentUsagePayload {
        generated_at,
        publication_generation,
        agents,
        opencode_subscriptions: crate::opencode_integrations::detect_subscriptions(),
    }
}

fn pending_grokbot_outcome(
    id: ProviderId,
    result: Result<Option<agent_grokbot::GrokBotData>, ProviderFetchFailure>,
    now: DateTime<Utc>,
) -> PendingOutcome {
    let outcome = grokbot_outcome(result, now);
    let failure_source = grokbot_failure_source(&outcome);
    PendingOutcome::with_captured_now(id, None, failure_source, now, outcome)
}

async fn fetch_grokbot(id: ProviderId) -> PendingOutcome {
    // After the fetch, not before it: `agent_grokbot::fetch` can sit behind a
    // Keychain authorization prompt for up to 25s, and this instant becomes
    // both the snapshot's `updated_at` and its history observation timestamp
    // (`#296`, `r4867901195`).
    let result = agent_grokbot::fetch().await;
    pending_grokbot_outcome(id, result, Utc::now())
}

fn pending_cursor_outcome(
    id: ProviderId,
    (account, result): agent_cursor::CursorAccount,
    now: DateTime<Utc>,
) -> PendingOutcome {
    let outcome = cursor_outcome(result, account.clone(), now);
    let failure_source = cursor_failure_source(&outcome);
    PendingOutcome::with_captured_now(id, account, failure_source, now, outcome)
}

async fn fetch_cursor_accounts(id: ProviderId) -> Vec<PendingOutcome> {
    let accounts = agent_cursor::fetch_all().await;
    let now = Utc::now();
    accounts
        .into_iter()
        .map(|account| pending_cursor_outcome(id, account, now))
        .collect()
}

/// One Cursor account's card. The account key comes with the result, so a
/// failed fetch stays on its own row (and its own last-good slot) rather
/// than landing on the primary's.
#[cfg(test)]
fn cursor_snapshot(
    cache: &Mutex<ProviderLastGoodCache>,
    id: ProviderId,
    (account, result): agent_cursor::CursorAccount,
    now: DateTime<Utc>,
) -> Option<AgentUsageSnapshot> {
    let outcome = cursor_outcome(result, account.clone(), now);
    let failure_source = cursor_failure_source(&outcome);
    apply_provider_outcome_with(
        cache,
        id,
        account.as_deref(),
        failure_source,
        now,
        outcome,
        |snapshot| enrich_snapshot(snapshot, now.timestamp()),
    )
}

fn cursor_failure_source(outcome: &ProviderFetchOutcome) -> &'static str {
    match outcome {
        ProviderFetchOutcome::Failure(ProviderFetchFailure::Terminal { display })
            if display == agent_cursor::NEEDS_KEY_MESSAGE =>
        {
            "cursor-needs-key"
        }
        _ => "oauth",
    }
}

fn cursor_outcome(
    result: Result<agent_cursor::CursorAccountData, ProviderFetchFailure>,
    account_key: Option<String>,
    now: DateTime<Utc>,
) -> ProviderFetchOutcome {
    match result {
        Ok(data) => ProviderFetchOutcome::Success {
            cache_binding: data.cache_binding,
            snapshot: AgentUsageSnapshot {
                agy_login_marker: None,
                account_key,
                client_id: ProviderId::Cursor,
                source: "oauth".to_string(),
                updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                identity: data.identity,
                account_scope: data.account_scope,
                history_scope: data.history_scope,
                windows: data.windows,
                credits: None,
                error: None,
                transport_diagnostic: None,
                summary_fallback: None,
            },
        },
        Err(failure) => ProviderFetchOutcome::Failure(failure),
    }
}

/// Which `source` a failed Grok Bot fetch publishes under. Everything is
/// `"oauth"` except the one failure that is not a malfunction: a desktop login
/// exists and works, but the user has not agreed to let us read the Keychain
/// for it yet. `empty_error_snapshot` copies this straight into the snapshot's
/// `source`, and Swift checks that marker *before* it checks `error`, so this
/// is what keeps a declined prompt from rendering as a red error badge.
fn grokbot_failure_source(outcome: &ProviderFetchOutcome) -> &'static str {
    let ProviderFetchOutcome::Failure(ProviderFetchFailure::Terminal { display }) = outcome else {
        return "oauth";
    };
    if display == agent_grokbot::GROK_BOT_KEYCHAIN_CONSENT_REQUIRED {
        return "keychain-consent";
    }
    // The grant was given but did not produce access: the user pressed Deny,
    // or left the dialog unanswered past the 25s bound. Distinct from
    // `keychain-consent` because the app has to do something different — it
    // reverts the stored answer, so the next poll does not reopen the dialog.
    // Without that, clicking Allow and then denying at the OS level would
    // reinstate exactly the every-60s prompting this feature exists to stop.
    #[cfg(target_os = "macos")]
    if display == crate::macos_safe_storage::KEYCHAIN_ACCESS_DENIED {
        return "keychain-denied";
    }
    "oauth"
}

fn grokbot_outcome(
    result: Result<Option<agent_grokbot::GrokBotData>, ProviderFetchFailure>,
    now: DateTime<Utc>,
) -> ProviderFetchOutcome {
    match result {
        Ok(Some(data)) => ProviderFetchOutcome::Success {
            cache_binding: data.cache_binding,
            snapshot: AgentUsageSnapshot {
                agy_login_marker: None,
                account_key: None,
                client_id: ProviderId::GrokBot, // replaced by apply_provider_outcome
                source: "oauth".to_string(),
                updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                identity: data.identity,
                account_scope: data.account_scope,
                history_scope: data.history_scope,
                windows: data.windows,
                credits: None,
                error: None,
                transport_diagnostic: None,
                summary_fallback: None,
            },
        },
        Ok(None) => ProviderFetchOutcome::Absent,
        Err(failure) => ProviderFetchOutcome::Failure(failure),
    }
}

async fn fetch_grok(id: ProviderId) -> PendingOutcome {
    let now = Utc::now();
    let outcome = match agent_grok::fetch(now).await {
        Ok(Some(data)) => ProviderFetchOutcome::Success {
            cache_binding: data.cache_binding,
            snapshot: AgentUsageSnapshot {
                agy_login_marker: None,
                account_key: None,
                client_id: id,
                source: data.source.to_string(),
                updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                identity: data.identity,
                account_scope: data.account_scope,
                history_scope: data.history_scope.unwrap_or_else(|| {
                    agent_account_scope::resolve_history_scope("grok", None)
                }),
                windows: data.windows,
                credits: None,
                error: None,
                transport_diagnostic: None,
                summary_fallback: None,
            },
        },
        Ok(None) => ProviderFetchOutcome::Absent,
        Err(failure) => ProviderFetchOutcome::Failure(failure),
    };
    PendingOutcome::new(id, None, "oauth", outcome)
}

async fn fetch_kiro(id: ProviderId) -> PendingOutcome {
    let now = Utc::now();
    let outcome = match crate::kiro_integrations::kiro_credential(now).await {
        crate::kiro_integrations::KiroCredentialLoad::Absent => ProviderFetchOutcome::Absent,
        crate::kiro_integrations::KiroCredentialLoad::Terminal(display) => {
            ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display))
        }
        crate::kiro_integrations::KiroCredentialLoad::Present(credential) => {
            match agent_kiro::fetch(credential).await {
                Ok(data) => ProviderFetchOutcome::Success {
                    cache_binding: Some(data.cache_binding),
                    snapshot: AgentUsageSnapshot {
                        agy_login_marker: None,
                        account_key: None,
                        client_id: id,
                        source: "oauth".to_string(),
                        updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                        identity: data.identity,
                        account_scope: data.account_scope,
                        // Kiro has no authoritative owner ID in what Syrtis fetches.
                        history_scope: agent_account_scope::resolve_history_scope("kiro", None),
                        windows: data.windows,
                        credits: None,
                        error: None,
                        transport_diagnostic: None,
                        summary_fallback: None,
                    },
                },
                Err(failure) => ProviderFetchOutcome::Failure(failure),
            }
        }
    };
    PendingOutcome::new(id, None, "oauth", outcome)
}

async fn fetch_copilot(id: ProviderId) -> PendingOutcome {
    let now = Utc::now();
    let outcome = match crate::opencode_integrations::github_copilot_credential() {
        crate::opencode_integrations::GitHubCopilotCredentialLoad::Absent => {
            ProviderFetchOutcome::Absent
        }
        crate::opencode_integrations::GitHubCopilotCredentialLoad::Terminal(display) => {
            ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display))
        }
        crate::opencode_integrations::GitHubCopilotCredentialLoad::Present(credential) => {
            match agent_copilot::fetch(now, credential).await {
                Ok(data) => ProviderFetchOutcome::Success {
                    cache_binding: Some(data.cache_binding),
                    snapshot: AgentUsageSnapshot {
                        agy_login_marker: None,
                        account_key: None,
                        client_id: id,
                        source: "oauth".to_string(),
                        updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                        identity: data.identity,
                        account_scope: data.account_scope,
                        // Copilot has no authoritative owner ID either.
                        history_scope: agent_account_scope::resolve_history_scope("copilot", None),
                        windows: data.windows,
                        credits: None,
                        error: None,
                        transport_diagnostic: None,
                        summary_fallback: None,
                    },
                },
                Err(failure) => ProviderFetchOutcome::Failure(failure),
            }
        }
    };
    PendingOutcome::new(id, None, "oauth", outcome)
}

async fn fetch_opencode_go(id: ProviderId) -> PendingOutcome {
    let now = Utc::now();
    let outcome = match crate::opencode_integrations::opencode_go_credential() {
        crate::opencode_integrations::OpenCodeGoCredentialLoad::Absent => {
            ProviderFetchOutcome::Absent
        }
        crate::opencode_integrations::OpenCodeGoCredentialLoad::Terminal(display) => {
            ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display))
        }
        crate::opencode_integrations::OpenCodeGoCredentialLoad::Present(credential) => {
            match agent_opencode_go::fetch(credential).await {
                Ok(data) => ProviderFetchOutcome::Success {
                    cache_binding: Some(data.cache_binding),
                    snapshot: AgentUsageSnapshot {
                        agy_login_marker: None,
                        account_key: None,
                        // The Go subscription quota attaches to the existing
                        // `opencode` client tab, mirroring how the Copilot quota
                        // (also fetched via opencode auth) feeds the `copilot`
                        // tab rather than a separate one.
                        client_id: id,
                        source: "api".to_string(),
                        updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                        identity: data.identity,
                        account_scope: data.account_scope,
                        // OpenCode Go has no authoritative owner ID in what Syrtis fetches.
                        history_scope: agent_account_scope::resolve_history_scope("opencode", None),
                        windows: data.windows,
                        credits: None,
                        error: None,
                        transport_diagnostic: None,
                        summary_fallback: None,
                    },
                },
                Err(failure) => ProviderFetchOutcome::Failure(failure),
            }
        }
    };
    PendingOutcome::new(id, None, "api", outcome)
}

async fn fetch_droid(id: ProviderId) -> PendingOutcome {
    let now = Utc::now();
    let outcome = match agent_factory::factory_credential().await {
        agent_factory::FactoryCredentialLoad::Absent => ProviderFetchOutcome::Absent,
        agent_factory::FactoryCredentialLoad::Terminal(display) => {
            ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display))
        }
        agent_factory::FactoryCredentialLoad::Present(credential) => {
            match agent_factory::fetch(credential).await {
                Ok(data) => ProviderFetchOutcome::Success {
                    cache_binding: Some(data.cache_binding),
                    snapshot: AgentUsageSnapshot {
                        agy_login_marker: None,
                        account_key: None,
                        // Factory's quota attaches to the existing `droid` usage
                        // tab, the way OpenCode Go attaches to `opencode`.
                        client_id: id,
                        source: "api".to_string(),
                        updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                        identity: data.identity,
                        account_scope: data.account_scope,
                        // The billing response carries no authoritative owner ID.
                        history_scope: agent_account_scope::resolve_history_scope("factory", None),
                        windows: data.windows,
                        credits: None,
                        error: None,
                        transport_diagnostic: None,
                        summary_fallback: None,
                    },
                },
                Err(failure) => ProviderFetchOutcome::Failure(failure),
            }
        }
    };
    PendingOutcome::new(id, None, "api", outcome)
}

async fn fetch_perplexity(id: ProviderId) -> PendingOutcome {
    perplexity_pending(id, agent_perplexity::load().await)
}

fn perplexity_pending(id: ProviderId, load: agent_perplexity::PerplexityLoad) -> PendingOutcome {
    let now = Utc::now();
    let outcome = match load {
        agent_perplexity::PerplexityLoad::Absent => ProviderFetchOutcome::Absent,
        agent_perplexity::PerplexityLoad::Failed(failure) => ProviderFetchOutcome::Failure(failure),
        agent_perplexity::PerplexityLoad::Ready(data) => ProviderFetchOutcome::Success {
            cache_binding: data.cache_binding,
            snapshot: AgentUsageSnapshot {
                agy_login_marker: None,
                account_key: None,
                client_id: id,
                source: "cli".to_string(),
                updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                identity: data.identity,
                account_scope: data.account_scope,
                history_scope: data.history_scope,
                windows: data.windows,
                credits: data.credits.map(|remaining| CreditsSnapshot {
                    remaining: Some(remaining),
                    unlimited: false,
                }),
                error: None,
                transport_diagnostic: None,
                summary_fallback: None,
            },
        },
    };
    let source = agent_perplexity::failure_source(&outcome);
    PendingOutcome::with_captured_now(id, None, source, now, outcome)
}

async fn fetch_antigravity(
    id: ProviderId,
    bound: Option<agent_antigravity::BoundOAuth>,
) -> PendingOutcome {
    let now = Utc::now();
    let outcome = primary_antigravity_outcome(id, agent_antigravity::fetch(now, bound).await, now);
    let source = required_card_source(&outcome, agent_antigravity::ANTIGRAVITY_UNCONFIGURED_ERROR);
    PendingOutcome::new(id, None, source, outcome)
}

/// The primary route's result as an outcome. Only the primary carries the
/// route's `agy_login_marker`; a captured card
/// (`captured_antigravity_outcome`) carries none.
fn primary_antigravity_outcome(
    id: ProviderId,
    result: Result<agent_antigravity::Fetched, ProviderFetchFailure>,
    now: DateTime<Utc>,
) -> ProviderFetchOutcome {
    match result {
        Ok(fetched) => ProviderFetchOutcome::Success {
            cache_binding: fetched.cache_binding,
            snapshot: AgentUsageSnapshot {
                agy_login_marker: fetched.agy_login_marker,
                account_key: None,
                client_id: id,
                source: fetched.source,
                updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                identity: fetched.identity,
                account_scope: fetched.account_scope,
                history_scope: fetched.history_scope,
                windows: fetched.windows,
                credits: None,
                error: None,
                transport_diagnostic: None,
                summary_fallback: fetched.summary_fallback,
            },
        },
        Err(failure) => ProviderFetchOutcome::Failure(failure),
    }
}

/// Every Antigravity card: the primary route, then one card per captured
/// account (`agent_antigravity::captured_accounts`), keyed by its hashed key.
/// With none registered this is the single `fetch_antigravity` call it was
/// before. Bounded and ordered like `fetch_claude_accounts`.
///
/// Plan E: the host's binding is read here ONCE (S3a) and passed down. When
/// it names a registered captured account and agy's live marker equals it
/// (conditions 1-3; the marker is read only then), that account is fetched
/// first and the primary is told whose login agy has.
async fn fetch_antigravity_accounts(id: ProviderId) -> Vec<PendingOutcome> {
    let accounts = agent_antigravity::captured_accounts();
    fetch_antigravity_accounts_with(
        id,
        accounts,
        agent_antigravity::captured_accounts_allowed(),
        agent_antigravity::antigravity_binding,
        agent_antigravity::live_agy_marker,
        move |offer| Box::pin(fetch_antigravity(id, offer)),
        move |account| Box::pin(fetch_antigravity_captured(id, account)),
        move |account, marker_pre| Box::pin(fetch_antigravity_bound(id, account, marker_pre)),
        move |account| {
            PendingOutcome::new(
                id,
                Some(account.key),
                "oauth",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                    agent_antigravity::CAPTURED_ACCOUNTS_DISABLED_ERROR,
                )),
            )
        },
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn fetch_antigravity_accounts_with<
    C,
    Binding,
    Marker,
    MarkerFuture,
    Primary,
    Each,
    Bound,
    DisabledCard,
>(
    _id: ProviderId,
    accounts: Vec<agent_antigravity::CapturedAccount>,
    captured_allowed: bool,
    read_binding: Binding,
    live_marker: Marker,
    primary: Primary,
    each: Each,
    bound_each: Bound,
    disabled_card: DisabledCard,
) -> Vec<C>
where
    C: 'static,
    Binding: FnOnce() -> Option<agent_antigravity::AntigravityBinding>,
    Marker: FnOnce() -> MarkerFuture,
    MarkerFuture: Future<Output = Option<String>>,
    Primary: FnOnce(Option<agent_antigravity::BoundOAuth>) -> CardFuture<C>,
    Each: Fn(agent_antigravity::CapturedAccount) -> CardFuture<C>,
    Bound: FnOnce(agent_antigravity::CapturedAccount, String) -> BoundCardFuture<C>,
    DisabledCard: Fn(agent_antigravity::CapturedAccount) -> C,
{
    if accounts.is_empty() {
        return vec![primary(None).await];
    }
    if !captured_allowed {
        // Keep each registered captured account visible as a paused error card
        // explaining why polling is off, without reading keychain/network or
        // consulting agy's login marker.
        let mut snapshots = vec![primary(None).await];
        snapshots.extend(accounts.into_iter().map(disabled_card));
        return snapshots;
    }
    // The primary never takes the bound account's quota; agy's own result needs
    // to know whose it is (`BoundIdentity`).
    let bound =
        agent_antigravity::bound_account(read_binding().as_ref(), &accounts, live_marker).await;
    antigravity_accounts_with(primary, accounts, each, bound, bound_each).await
}

type CardFuture<C> = Pin<Box<dyn Future<Output = C>>>;
#[cfg(test)]
type SnapshotFuture = CardFuture<AgentUsageSnapshot>;
type BoundCardFuture<C> = Pin<Box<dyn Future<Output = (C, Option<agent_antigravity::BoundOAuth>)>>>;

async fn antigravity_accounts_with<C, Primary, Each, Bound>(
    primary: Primary,
    accounts: Vec<agent_antigravity::CapturedAccount>,
    each: Each,
    bound: Option<(agent_antigravity::CapturedAccount, String)>,
    bound_each: Bound,
) -> Vec<C>
where
    C: 'static,
    Primary: FnOnce(Option<agent_antigravity::BoundOAuth>) -> CardFuture<C>,
    Each: Fn(agent_antigravity::CapturedAccount) -> CardFuture<C>,
    Bound: FnOnce(agent_antigravity::CapturedAccount, String) -> BoundCardFuture<C>,
{
    let Some((bound_account, marker_pre)) = bound else {
        let mut work = vec![primary(None)];
        work.extend(accounts.into_iter().map(each));
        return join_local_ordered(work).await;
    };
    // Only the primary waits for the bound account (its decision needs that
    // raw result); the other captured accounts run alongside. The bound
    // account is fetched once and keeps its own card in registry position.
    let position = accounts
        .iter()
        .position(|account| account.key == bound_account.key)
        .unwrap_or(accounts.len());
    let others: Vec<CardFuture<C>> = accounts
        .into_iter()
        .filter(|account| account.key != bound_account.key)
        .map(each)
        .collect();
    let chain = async move {
        let (bound_card, offer) = bound_each(bound_account, marker_pre).await;
        (bound_card, primary(offer).await)
    };
    let ((bound_card, primary_card), rest) = tokio::join!(chain, join_local_ordered(others));
    let mut snapshots = vec![primary_card];
    snapshots.extend(rest);
    snapshots.insert((1 + position).min(snapshots.len()), bound_card);
    snapshots
}

async fn fetch_antigravity_captured(
    id: ProviderId,
    account: agent_antigravity::CapturedAccount,
) -> PendingOutcome {
    let result = agent_antigravity::fetch_captured(&account.key, &account.label, Utc::now()).await;
    let now = Utc::now();
    PendingOutcome::with_captured_now(
        id,
        Some(account.key.clone()),
        "oauth",
        now,
        captured_antigravity_outcome(id, &account.key, result, now),
    )
}

/// The bound account: its outcome exactly as `fetch_antigravity_captured` makes
/// it, plus what the primary is told about it, taken from the same raw result.
async fn fetch_antigravity_bound(
    id: ProviderId,
    account: agent_antigravity::CapturedAccount,
    marker_pre: String,
) -> (PendingOutcome, Option<agent_antigravity::BoundOAuth>) {
    let result = agent_antigravity::fetch_captured(&account.key, &account.label, Utc::now()).await;
    let now = Utc::now();
    let offer = Some(agent_antigravity::BoundOAuth::from_raw(account.key.clone(), marker_pre, &result));
    let pending = PendingOutcome::with_captured_now(
        id,
        Some(account.key.clone()),
        "oauth",
        now,
        captured_antigravity_outcome(id, &account.key, result, now),
    );
    (pending, offer)
}

/// Condition 4: the RAW result decides the offer, before
/// `apply_provider_outcome_with` can turn a failure into a last-good stand-in.
#[cfg(test)]
fn captured_card_and_offer<F>(
    cache: &Mutex<ProviderLastGoodCache>,
    id: ProviderId,
    account: &agent_antigravity::CapturedAccount,
    marker_pre: String,
    result: Result<agent_antigravity::Fetched, ProviderFetchFailure>,
    now: DateTime<Utc>,
    enrich: F,
) -> (AgentUsageSnapshot, Option<agent_antigravity::BoundOAuth>)
where
    F: FnMut(&mut AgentUsageSnapshot),
{
    let offer = Some(agent_antigravity::BoundOAuth::from_raw(account.key.clone(), marker_pre, &result));
    let card = apply_provider_outcome_with(
        cache,
        id,
        Some(&account.key),
        "oauth",
        now,
        captured_antigravity_outcome(id, &account.key, result, now),
        enrich,
    )
    .expect("a captured Antigravity account always produces a card");
    (card, offer)
}

/// A captured account's fetch as an outcome. Never `Absent` and never the
/// unconfigured marker: a registered account that fails is an error card for
/// that account alone.
fn captured_antigravity_outcome(
    id: ProviderId,
    key: &str,
    result: Result<agent_antigravity::Fetched, ProviderFetchFailure>,
    now: DateTime<Utc>,
) -> ProviderFetchOutcome {
    match result {
        Ok(fetched) => ProviderFetchOutcome::Success {
            cache_binding: fetched.cache_binding,
            snapshot: AgentUsageSnapshot {
                agy_login_marker: None,
                account_key: Some(key.to_string()),
                client_id: id,
                source: fetched.source,
                updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                identity: fetched.identity,
                account_scope: fetched.account_scope,
                history_scope: fetched.history_scope,
                windows: fetched.windows,
                credits: None,
                error: None,
                transport_diagnostic: None,
                summary_fallback: fetched.summary_fallback,
            },
        },
        Err(failure) => ProviderFetchOutcome::Failure(failure),
    }
}

async fn fetch_codex(id: ProviderId) -> PendingOutcome {
    let outcome = fetch_codex_inner().await;
    let source = required_card_source(&outcome, CODEX_UNCONFIGURED_ERROR);
    PendingOutcome::new(id, None, source, outcome)
}

/// The `source` a required provider card reports for a failed fetch.
///
/// Codex, Claude and Antigravity always contribute a card whether or not the
/// user has them — only the optional providers' adapters in `QUOTA_PROVIDERS`
/// return nothing when no login exists. So for these three, "a card is present" says nothing about whether
/// anything is configured, and the payload has to carry the difference: the Swift
/// side reads `isSetupPlaceholder`, and through it `configuredClientIds`, to
/// decide which quota sources earn a tab. Reporting `oauth` for a card that has
/// never had a credential gave every install an Antigravity tab and a Codex tab
/// from v1.18.0, when tab navigation started including quota-only providers
/// (#345).
///
/// Claude reaches the same verdict structurally, through `ClaudeLoginResolution`.
/// Codex and Antigravity each conclude "nothing is configured" at exactly one
/// place, so each pairs its own message with this decision rather than growing a
/// variant on the shared failure type that every other provider would carry.
/// A transient failure is never `unconfigured`: it means the credential could not
/// be reached, not that it is absent.
fn required_card_source(outcome: &ProviderFetchOutcome, unconfigured: &str) -> &'static str {
    match outcome {
        ProviderFetchOutcome::Failure(ProviderFetchFailure::Terminal { display })
            if display == unconfigured =>
        {
            "unconfigured"
        }
        _ => "oauth",
    }
}

/// Claude's `/api/oauth/usage` rate-limits aggressively. The gate stores only
/// the cooldown deadline and the exact opaque binding that triggered it; display
/// snapshots live exclusively in the provider last-good cache.
#[derive(Debug, Default)]
struct ClaudeUsageGate {
    blocked_until: Option<DateTime<Utc>>,
    binding: Option<ProviderCacheBinding>,
}

impl ClaudeUsageGate {
    fn blocked_until_for(
        &mut self,
        binding: &ProviderCacheBinding,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        if self.binding.as_ref() != Some(binding) {
            self.blocked_until = None;
            self.binding = None;
            return None;
        }
        match self.blocked_until {
            Some(until) if until > now => Some(until),
            Some(_) => {
                self.blocked_until = None;
                self.binding = None;
                None
            }
            None => None,
        }
    }

    fn record_rate_limit(
        &mut self,
        binding: ProviderCacheBinding,
        retry_after: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) {
        self.blocked_until = Some(
            retry_after
                .filter(|until| *until > now)
                .unwrap_or_else(|| now + chrono::Duration::minutes(5)),
        );
        self.binding = Some(binding);
    }

    fn clear(&mut self) {
        self.blocked_until = None;
        self.binding = None;
    }
}

/// One cooldown per account (`None` = the primary), not one per process.
///
/// The gate keys on the cache binding, and two accounts never share one. With
/// a single slot, each account's poll would find the other's binding, clear it
/// and proceed — so the account that was rate limited would send a request on
/// every poll instead of waiting out its cooldown, against an endpoint whose
/// aggressive rate limiting is the reason this gate exists. That is the same
/// single-slot collision `PROVIDER_LAST_GOOD` and `QUOTA_CURVE_BINDINGS` were
/// given an account dimension for.
static CLAUDE_USAGE_GATES: LazyLock<Mutex<HashMap<Option<String>, ClaudeUsageGate>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Run `body` against one account's gate, creating it on first use.
fn with_gate<T>(account: Option<&str>, body: impl FnOnce(&mut ClaudeUsageGate) -> T) -> T {
    let mut gates = CLAUDE_USAGE_GATES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    body(gates.entry(account.map(str::to_string)).or_default())
}

fn claude_gate_failure(
    binding: ProviderCacheBinding,
    blocked_until: DateTime<Utc>,
    now: DateTime<Utc>,
) -> ProviderFetchFailure {
    let wait_secs = (blocked_until - now).num_seconds().max(0);
    ProviderFetchFailure::transient(
        format!(
            "Claude OAuth usage endpoint is rate limited. Retrying automatically in ~{wait_secs}s."
        ),
        Some(binding),
        SafeTransportDiagnostic::rate_limited(429),
    )
}

fn parse_retry_after(value: Option<&reqwest::header::HeaderValue>) -> Option<DateTime<Utc>> {
    let raw = value?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(seconds) = raw.parse::<i64>() {
        return (seconds >= 0).then(|| Utc::now() + chrono::Duration::seconds(seconds));
    }
    DateTime::parse_from_rfc2822(raw)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

async fn fetch_claude(id: ProviderId) -> PendingOutcome {
    let (failure_source, outcome) = fetch_claude_inner().await;
    PendingOutcome::new(id, None, failure_source, outcome)
}

/// Every Claude card this publication carries: the primary config directory,
/// then one per configured `CLAUDE_CONFIG_DIR`-isolated account.
///
/// With no extra directory configured the registry is empty, the loop body
/// never runs, and this is the single `fetch_claude()` call it was before.
async fn fetch_claude_accounts(id: ProviderId) -> Vec<PendingOutcome> {
    let config_dirs = crate::claude_config_dirs::snapshot();
    if config_dirs.is_empty() {
        return vec![fetch_claude(id).await];
    }
    // Concurrent, not sequential. An earlier version ran these in a loop and
    // justified it as "one extra account costs one more round trip on a 60s
    // poll", which measures the wrong thing: each request owns a 30-second
    // timeout, and the provider-wide join in `run` cannot return until
    // this function does, so a slow Claude account holds back the already
    // finished Codex, Copilot, Grok and Antigravity cards for as long as it
    // takes — and Settings sets no limit on how many accounts there are, so
    // the delay grows linearly with a number the user chooses.
    //
    // Bounded rather than fully parallel: N accounts firing at once is N
    // simultaneous requests to one provider, which is how a refresh turns into
    // a rate-limit. Four is above any realistic account count, so the bound
    // costs nothing in practice and exists for the case that is not realistic.
    let mut work: Vec<Pin<Box<dyn Future<Output = PendingOutcome>>>> =
        vec![Box::pin(fetch_claude(id))];
    let captured_revisions: Vec<(String, u64)> = {
        let guard = lock_last_good(&PROVIDER_LAST_GOOD);
        config_dirs
            .into_iter()
            .map(|config_dir| {
                let rev = guard.claude_purge_revision(&config_dir);
                (config_dir, rev)
            })
            .collect()
    };
    // Re-check the configured directory set AFTER reading purge revisions so a
    // directory removed between `snapshot()` and `claude_purge_revision()`
    // cannot be fetched under the already-bumped post-purge revision.
    let still_configured = crate::claude_config_dirs::snapshot();
    for (config_dir, captured_purge_revision) in captured_revisions {
        if !still_configured.contains(&config_dir) {
            continue;
        }
        work.push(Box::pin(async move {
            fetch_claude_extra_account(id, &config_dir, captured_purge_revision).await
        }));
    }
    join_local_ordered(work).await
}

/// Run every future concurrently, at most `MAX_ACCOUNT_FETCHES_IN_FLIGHT` at a
/// time, and return the results in the order the futures were given rather than
/// the order they finished.
///
/// Both halves of that sentence are load-bearing. **Ordered**, because the
/// caller's order is the order the cards are laid out in and completion order
/// is whichever account's provider answered first — a reordering nothing would
/// report. **Bounded**, because N accounts firing at once is N simultaneous
/// requests to one provider, which is how a refresh becomes a rate-limit.
///
/// `spawn_local` inside a `LocalSet` rather than `JoinSet::spawn`: a provider
/// fetch holds non-`Send` state across its awaits, so moving one between
/// threads does not compile. Nothing here wants a second thread anyway — the
/// work is entirely network wait.
const MAX_ACCOUNT_FETCHES_IN_FLIGHT: usize = 4;

async fn join_local_ordered<T: 'static>(
    futures: Vec<Pin<Box<dyn Future<Output = T>>>>,
) -> Vec<T> {
    tokio::task::LocalSet::new()
        .run_until(async move {
            let mut slots: Vec<Option<T>> = (0..futures.len()).map(|_| None).collect();
            let mut tasks = tokio::task::JoinSet::new();
            let mut pending = futures.into_iter().enumerate();
            let mut queued = 0usize;
            loop {
                while queued < MAX_ACCOUNT_FETCHES_IN_FLIGHT {
                    let Some((index, future)) = pending.next() else { break };
                    tasks.spawn_local(async move { (index, future.await) });
                    queued += 1;
                }
                let Some(joined) = tasks.join_next().await else { break };
                queued -= 1;
                // A panicking fetch drops that one result rather than taking
                // the whole publication down. Every real provider failure
                // already arrives as a `ProviderFetchOutcome`, so reaching this
                // arm is a bug rather than a provider being unreachable.
                if let Ok((index, value)) = joined {
                    slots[index] = Some(value);
                }
            }
            slots.into_iter().flatten().collect()
        })
        .await
}

async fn fetch_claude_extra_account(
    id: ProviderId,
    config_dir: &str,
    captured_purge_revision: u64,
) -> PendingOutcome {
    let (failure_source, outcome) = fetch_claude_extra_inner(config_dir).await;
    PendingOutcome::new(id, Some(config_dir.to_string()), failure_source, outcome)
        .with_purge_revision(captured_purge_revision)
}

async fn fetch_claude_extra_inner(config_dir: &str) -> (&'static str, ProviderFetchOutcome) {
    let credentials = match load_claude_config_dir_credentials(config_dir) {
        Ok(credentials) => credentials,
        Err(display) => {
            return (
                "oauth",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display)),
            );
        }
    };
    let verified = claude_cache_binding(&credentials).map_err(|_| {
        ProviderFetchFailure::terminal("Claude account identity could not be verified.")
    });
    let config_dir = config_dir.to_string();
    request_after_verified_binding(verified, |binding| async move {
        Ok(fetch_claude_oauth_usage(credentials, binding, Some(config_dir)).await)
    })
    .await
    .unwrap_or_else(|failure| ("oauth", ProviderFetchOutcome::Failure(failure)))
}

/// Load one isolated config directory's stored `/login` credentials, from the
/// Keychain item that directory selects and from nothing else.
///
/// The fallback chain `fetch_claude_inner` walks — `CLAUDE_CODE_OAUTH_TOKEN`
/// from the environment or a login shell, the `TOKENBAR_*` overrides, the
/// hardcoded `~/.claude/.credentials.json`, the fixed-service setup-token item
/// — is the primary account's in every case. Reaching for any of it here would
/// put the primary's numbers on this account's card, which is why a missing
/// item is an error rather than a fall-through.
fn load_claude_config_dir_credentials(config_dir: &str) -> Result<ClaudeCredentials, String> {
    load_claude_config_dir_credentials_with(config_dir, load_claude_credentials_from_keychain_for)
}

fn load_claude_config_dir_credentials_with<L>(
    config_dir: &str,
    load: L,
) -> Result<ClaudeCredentials, String>
where
    L: FnOnce(Option<&str>) -> Result<Option<String>, String>,
{
    let raw = load(Some(config_dir))?.ok_or_else(|| CLAUDE_EXTRA_UNCONFIGURED_ERROR.to_string())?;
    match resolve_stored_claude_login(&raw, ClaudeCredentialSource::Keychain) {
        ClaudeLoginResolution::Ready(mut credentials) => {
            // `claude_login_scope_slot` names the primary directory's fixed
            // service for every Keychain credential. Re-point it at the item
            // this one actually came from: the credential lineage and the
            // durable-history gate both read this slot, and both would
            // otherwise be told this is the primary's credential.
            credentials.scope_slot = CredentialSlot {
                semantic_source: CLAUDE_CONFIG_DIR_KEYCHAIN_SOURCE,
                canonical_location: claude_keychain_service(Some(config_dir)),
            };
            Ok(credentials)
        }
        ClaudeLoginResolution::Absent | ClaudeLoginResolution::ExplicitLogout => {
            Err(CLAUDE_EXTRA_UNCONFIGURED_ERROR.to_string())
        }
        ClaudeLoginResolution::Terminal(display) => Err(display),
    }
}

async fn fetch_codex_inner() -> ProviderFetchOutcome {
    let loaded = match load_codex_credentials() {
        Ok(credentials) => credentials,
        Err(display) => {
            return ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display));
        }
    };
    let verified = if codex_credentials_needs_refresh(&loaded.access_token, loaded.last_refresh) {
        refresh_codex_credentials(&loaded.auth_path).await
    } else {
        resolve_codex_cache_binding(&loaded)
            .map(|binding| (loaded, binding))
            .map_err(|_| {
                ProviderFetchFailure::terminal("Codex account identity could not be verified.")
            })
    };
    let (credentials, cache_binding, response) =
        match request_after_verified_binding(verified, |(credentials, cache_binding)| async move {
            let client = provider_http_client_builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .map_err(|_| {
                    ProviderFetchFailure::terminal("Codex usage client could not be created.")
                })?;
            let request_account_id = credentials
                .account_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());
            let mut request = client
                .get(CODEX_USAGE_URL)
                .bearer_auth(&credentials.access_token)
                .header(reqwest::header::ACCEPT, "application/json")
                .header(reqwest::header::USER_AGENT, "TokenBar");
            if let Some(account_id) = request_account_id {
                request = request.header("ChatGPT-Account-Id", account_id);
            }
            let response = request.send().await.map_err(|error| {
                ProviderFetchFailure::from_send_error(
                    "Codex usage request failed. Retrying automatically.",
                    Some(cache_binding.clone()),
                    &error,
                )
            })?;
            Ok((credentials, cache_binding, response))
        })
        .await
        {
            Ok(verified) => verified,
            Err(failure) => return ProviderFetchOutcome::Failure(failure),
        };
    let request_account_id = credentials
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let status = response.status().as_u16();
    let body = match read_response_body(status, false, || async {
        response.text().await.map_err(|error| {
            TransportErrorFacts::from_reqwest(&error, TransportPhase::ResponseBody)
        })
    })
    .await
    {
        Ok(body) => body,
        Err(ResponseReadFailure::Transient(diagnostic)) => {
            return ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                "Codex usage request failed. Retrying automatically.",
                Some(cache_binding),
                diagnostic,
            ));
        }
        Err(ResponseReadFailure::Terminal(401 | 403)) => {
            return ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                "Codex OAuth token expired or invalid. Run `codex` to log in again.",
            ));
        }
        Err(ResponseReadFailure::Terminal(status)) => {
            return ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(format!(
                "Codex usage API rejected the request (status {status})."
            )));
        }
    };

    let mut usage: CodexUsageResponse = match serde_json::from_str(&body) {
        Ok(usage) => usage,
        Err(_) => {
            return ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                "Codex usage response could not be decoded.",
            ));
        }
    };
    let now = Utc::now();
    let account_scope = cache_binding
        .corroborating
        .clone()
        .unwrap_or_else(|| cache_binding.primary.clone());
    let identity = Some(AgentIdentity {
        email: credentials.id_token.as_deref().and_then(jwt_email),
        plan: usage.plan_type.as_deref().map(clean_plan).or_else(|| {
            credentials
                .id_token
                .as_deref()
                .and_then(jwt_plan)
                .map(clean_plan)
        }),
    });
    let windows = codex_windows(
        usage.rate_limit.as_ref(),
        usage.additional_rate_limits.as_deref(),
        now,
    );
    let finite_balance = finite_codex_balance(usage.credits.as_ref());
    if let Some(credits) = usage.credits.as_mut() {
        credits.balance = finite_balance;
    }
    if windows.is_empty() && finite_balance.is_none() {
        return ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
            "Codex usage API returned no usable quota data.",
        ));
    }

    let history_scope = codex_history_scope(&credentials);

    if let (Some(request_account_id), Ok(history_scope)) =
        (request_account_id, history_scope.as_ref())
    {
        // The importer keys on the same history scope as the live path. Keying
        // it on the account scope would let imported v2 samples land in a series
        // the live path never touches again, the moment the two diverge.
        let _ = crate::agent_quota_history::migrate_codex_v2(
            request_account_id,
            history_scope,
            now.timestamp(),
        );
    }

    ProviderFetchOutcome::Success {
        snapshot: AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Codex, // replaced by apply_provider_outcome
            source: "oauth".to_string(),
            updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
            identity,
            account_scope: Ok(account_scope),
            history_scope,
            windows,
            credits: usage.credits.map(|credits| CreditsSnapshot {
                remaining: credits.balance,
                unlimited: credits.unlimited,
            }),
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        },
        cache_binding: Some(cache_binding),
    }
}

/// Claude's durable history identity.
///
/// The primary config directory resolves through the per-installation lineage
/// constant — Claude's usage payload carries no owner ID on any route it
/// serves, so there is nothing authoritative to key on. That is unchanged from
/// before this seam existed, and it is what keeps every existing series
/// addressable.
///
/// An account isolated with `CLAUDE_CONFIG_DIR` passes that directory's
/// absolute path and resolves through the authoritative branch instead, so two
/// accounts on one installation keep two series — the same outcome Codex
/// already gets from `ChatGPT-Account-Id`.
///
/// **Why the directory path is admissible where other local state is not.**
/// `agent_antigravity.rs` refuses `google_accounts.active` because it is
/// unrelated local state that the credential fetching those quotas never
/// authenticated. The config directory is not that: it *selects* the
/// credential, because the Keychain service read for it is
/// `Claude Code-credentials-<sha256(dir)[:8]>`. The identity and the credential
/// come from the same choice.
///
/// That binding holds only for the Keychain route. `fetch_claude_inner` has
/// four other credential sources — an OAuth token from the environment or a
/// login shell, the `TOKENBAR_*` overrides, the hardcoded
/// `~/.claude/.credentials.json`, and a fixed-service Keychain item — and none
/// of them is chosen by the directory. A future caller that passes a directory
/// while the credential came from one of those would be recording someone
/// else's numbers under this directory's name. `claude_account_identity_with`
/// is the one caller, and it refuses outright in that case rather than falling
/// back to `None` — falling back would merge the samples into the primary's
/// series instead.
/// The identifier is the SHA-256 of the directory, not the directory. The
/// shared `resolve_authoritative_with` trims an `OpaqueId` before hashing it,
/// which would map `/x/dir ` and `/x/dir` to one scope — two accounts sharing
/// one series, the contamination this whole path exists to prevent. Hex has no
/// whitespace, so the shared trim is a no-op on it, and the digest is injective
/// on the exact bytes.
///
/// The trim is not removed there instead, because Codex and Antigravity resolve
/// through the same function against history that already exists on disk, and
/// changing a durable derivation for them would orphan it with no error, no
/// corrupt file and nothing to point at — a far worse outcome than the one
/// being fixed. Claude's extra accounts have no history yet: they arrive with
/// this branch.
fn claude_history_scope_with<R>(
    config_dir: Option<&str>,
    resolve: R,
) -> Result<HistoryScope, AccountScopeError>
where
    R: FnOnce(&str, Option<(AuthoritativeIdKind, &str)>) -> Result<HistoryScope, AccountScopeError>,
{
    let digest = account_key_component(config_dir).map(|dir| sha256_hex(dir.to_string()));
    resolve(
        "claude",
        digest
            .as_deref()
            .map(|digest| (AuthoritativeIdKind::OpaqueId, digest)),
    )
}

/// The one place an account argument becomes "which account is this": `None`
/// or empty is the primary, and anything else is used **byte for byte**.
///
/// One function rather than the rule restated at each site. It was written
/// three times — the Keychain service, the durable history scope, and the
/// account key that reaches the wire — and each copy trimmed. Trimming looks
/// harmless at every one of them and is not: Swift sends `standardizingPath`'s
/// output, which keeps surrounding whitespace, so for a directory whose name
/// really ends in a space the three derivations would each address a directory
/// that does not exist while the scanner read the one that does. Fixing the
/// registry's own normalization first and leaving these was exactly that
/// failure — a correction that changed nothing, because the value it corrected
/// was trimmed again one call later.
///
/// Emptiness is still the primary's marker, and it is checked without trimming
/// so that a whitespace-only string is not silently promoted to "primary". No
/// such string can arrive: `claude_config_dirs::normalize` refuses anything
/// that is not an absolute path, and whitespace is not.
pub(crate) fn account_key_component(account: Option<&str>) -> Option<&str> {
    account.filter(|value| !value.is_empty())
}

/// `semantic_source` for a credential read out of the Keychain item a config
/// directory selects (`Claude Code-credentials-<sha256(dir)[..8]>`).
///
/// It is deliberately not `claude-login-keychain`: that value belongs to the
/// primary directory's fixed-service item, and the two must stay
/// distinguishable both in the credential-lineage store and at the one place
/// that decides whether this account may write durable history.
const CLAUDE_CONFIG_DIR_KEYCHAIN_SOURCE: &str = "claude-config-dir-keychain";

/// Who a Claude snapshot belongs to, and what it is allowed to record.
///
/// Both fields are decided in one place because they must agree: an account
/// that publishes an `accountKey` and a history scope belonging to different
/// accounts is exactly the silent cross-attribution this milestone exists to
/// prevent, and nothing downstream can detect it.
#[derive(Debug, Clone)]
struct ClaudeAccountIdentity {
    /// `None` for the primary directory; the config directory's absolute path
    /// otherwise. Goes on the wire as `accountKey`.
    account_key: Option<String>,
    /// The durable pace-history identity, or `Err` when this account must not
    /// record any. `Err` is not a degraded form of `Ok`: it is refusal.
    history_scope: Result<HistoryScope, AccountScopeError>,
}

fn claude_account_identity(
    config_dir: Option<&str>,
    credentials: &ClaudeCredentials,
) -> ClaudeAccountIdentity {
    claude_account_identity_with(
        config_dir,
        credentials,
        agent_account_scope::resolve_history_scope,
    )
}

/// The single enforcement point for both fail-closed rules.
///
/// **Credential source.** A directory is admissible as a durable identity only
/// because it selects the Keychain item the credential was read from. When the
/// credential came from anywhere else — an OAuth token from the environment or
/// a login shell, a `TOKENBAR_*`/`TOKCAT_*`/`CODEXBAR_*` override, the
/// hardcoded `~/.claude/.credentials.json`, or the fixed-service setup-token
/// item — the directory names an account that did not produce these numbers,
/// and recording them under it stores someone else's usage under this
/// account's name. It has to be decided here: the source travels on
/// `ClaudeCredentials.scope_slot.semantic_source` and is not a field of
/// `AgentUsageSnapshot`, so by the time `enrich_snapshot` writes, it is gone.
///
/// **Resolution failure.** When the scope cannot be resolved there is no
/// fallback to take. Passing `None` instead would resolve to the primary's
/// lineage constant and merge this account's samples into the primary's
/// series, which nothing migrates, reconciles or separates afterwards.
///
/// Refusing is not the same as hiding: the card is still published with its
/// windows, and only the durable samples are withheld (`enrich_snapshot`
/// marks the pace unavailable for an unresolved history scope).
fn claude_account_identity_with<R>(
    config_dir: Option<&str>,
    credentials: &ClaudeCredentials,
    resolve: R,
) -> ClaudeAccountIdentity
where
    R: FnOnce(&str, Option<(AuthoritativeIdKind, &str)>) -> Result<HistoryScope, AccountScopeError>,
{
    let Some(dir) = account_key_component(config_dir) else {
        // The primary account. Its argument is `None` and stays `None`: that
        // value addresses every series already on disk.
        return ClaudeAccountIdentity {
            account_key: None,
            history_scope: claude_history_scope_with(None, resolve),
        };
    };
    let history_scope = if credentials.scope_slot.semantic_source == CLAUDE_CONFIG_DIR_KEYCHAIN_SOURCE
    {
        claude_history_scope_with(Some(dir), resolve)
    } else {
        Err(AccountScopeError::NoTrustedEvidence)
    };
    ClaudeAccountIdentity {
        account_key: Some(dir.to_string()),
        history_scope,
    }
}

/// Codex is one of the two routes with an authoritative owner ID today. Its
/// history scope must consume the same `ChatGPT-Account-Id` the cache binding
/// corroborates on, so two accounts on one installation keep two series.
fn codex_history_scope(credentials: &CodexCredentials) -> Result<HistoryScope, AccountScopeError> {
    codex_history_scope_with(credentials, agent_account_scope::resolve_history_scope)
}

fn codex_history_scope_with<R>(
    credentials: &CodexCredentials,
    resolve: R,
) -> Result<HistoryScope, AccountScopeError>
where
    R: FnOnce(&str, Option<(AuthoritativeIdKind, &str)>) -> Result<HistoryScope, AccountScopeError>,
{
    resolve(
        "codex",
        credentials
            .account_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|account_id| (AuthoritativeIdKind::OpaqueId, account_id)),
    )
}

fn resolve_codex_cache_binding(
    credentials: &CodexCredentials,
) -> Result<ProviderCacheBinding, AccountScopeError> {
    let primary = agent_account_scope::resolve_credential(
        "codex",
        credentials.scope_slot.semantic_source,
        &credentials.scope_slot.canonical_location,
        credentials.scope_marker(),
    )?;
    let corroborating = credentials
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|account_id| {
            agent_account_scope::resolve_authoritative(
                "codex",
                AuthoritativeIdKind::OpaqueId,
                account_id,
            )
        })
        .transpose()?;
    Ok(ProviderCacheBinding::new(primary, corroborating))
}

fn claude_cache_binding(
    credentials: &ClaudeCredentials,
) -> Result<ProviderCacheBinding, AccountScopeError> {
    credentials
        .resolve_account_scope()
        .map(ProviderCacheBinding::primary)
}

fn clear_claude_gate_for_login_resolution(
    login: &ClaudeLoginResolution,
    gate: &mut ClaudeUsageGate,
) {
    if matches!(
        login,
        ClaudeLoginResolution::Absent | ClaudeLoginResolution::ExplicitLogout
    ) {
        gate.clear();
    }
}

async fn fetch_claude_inner() -> (&'static str, ProviderFetchOutcome) {
    if let Some(token) = resolve_claude_code_oauth_token().await {
        return fetch_claude_setup_token(token).await;
    }

    let login = load_claude_login_credentials();
    with_gate(None, |gate| {
        clear_claude_gate_for_login_resolution(&login, gate)
    });
    fetch_claude_login_or_setup_with(
        login,
        |credentials| async move {
            let verified = claude_cache_binding(&credentials).map_err(|_| {
                ProviderFetchFailure::terminal("Claude account identity could not be verified.")
            });
            request_after_verified_binding(verified, |binding| async move {
                // The primary config directory. None of the credential sources
                // this function resolves is selected by a directory, so this is
                // the only correct argument — see `claude_account_identity_with`.
                Ok(fetch_claude_oauth_usage(credentials, binding, None).await)
            })
            .await
            .unwrap_or_else(|failure| ("oauth", ProviderFetchOutcome::Failure(failure)))
        },
        resolve_claude_keychain_token,
        fetch_claude_setup_token,
    )
    .await
}

async fn fetch_claude_setup_token(
    token: ResolvedClaudeToken,
) -> (&'static str, ProviderFetchOutcome) {
    let credentials = claude_credentials_from_access_token(token);
    let verified = claude_cache_binding(&credentials).map_err(|_| {
        ProviderFetchFailure::terminal("Claude setup-token account identity could not be verified.")
    });
    let outcome = request_after_verified_binding(verified, |binding| async move {
        // Setup tokens are never selected by a config directory: they come from
        // the environment, a login shell, or the fixed-service Keychain item.
        let identity = claude_account_identity(None, &credentials);
        Ok(claude_header_snapshot(
            &credentials,
            &identity,
            Utc::now(),
            Ok(binding.primary.clone()),
            Some(binding),
        )
        .await)
    })
    .await
    .unwrap_or_else(ProviderFetchOutcome::Failure);
    ("setup-token", outcome)
}

async fn fetch_claude_login_or_setup_with<Login, LoginFuture, LoadSetup, Setup, SetupFuture>(
    login: ClaudeLoginResolution,
    request_login: Login,
    load_setup: LoadSetup,
    request_setup: Setup,
) -> (&'static str, ProviderFetchOutcome)
where
    Login: FnOnce(ClaudeCredentials) -> LoginFuture,
    LoginFuture: std::future::Future<Output = (&'static str, ProviderFetchOutcome)>,
    LoadSetup: FnOnce() -> Result<Option<ResolvedClaudeToken>, String>,
    Setup: FnOnce(ResolvedClaudeToken) -> SetupFuture,
    SetupFuture: std::future::Future<Output = (&'static str, ProviderFetchOutcome)>,
{
    match login {
        ClaudeLoginResolution::Ready(credentials) => request_login(credentials).await,
        ClaudeLoginResolution::Terminal(display) => (
            "oauth",
            ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display)),
        ),
        ClaudeLoginResolution::Absent | ClaudeLoginResolution::ExplicitLogout => {
            match load_setup() {
                Ok(Some(token)) => request_setup(token).await,
                Ok(None) => (
                    "unconfigured",
                    ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                        CLAUDE_UNCONFIGURED_ERROR,
                    )),
                ),
                Err(display) => (
                    "setup-token",
                    ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display)),
                ),
            }
        }
    }
}

/// `config_dir` is `None` for the primary directory and the account's own
/// absolute path for a `CLAUDE_CONFIG_DIR`-isolated one. It selects the gate
/// slot, the wire `accountKey`, and the durable history identity.
async fn fetch_claude_oauth_usage(
    credentials: ClaudeCredentials,
    pre_binding: ProviderCacheBinding,
    config_dir: Option<String>,
) -> (&'static str, ProviderFetchOutcome) {
    let gate_dir = config_dir.clone();
    let header_dir = config_dir.clone();
    fetch_claude_login_usage_with(
        credentials,
        pre_binding,
        Utc::now(),
        move |binding, now| {
            with_gate(gate_dir.as_deref(), |gate| {
                gate.blocked_until_for(binding, now)
            })
        },
        |credentials| async move {
            // Reload, target validation and write-back all follow the Keychain
            // item `claude_keychain_service_of` names, so an isolated account
            // rotates its own item and never touches the primary's.
            refresh_claude_credentials(&credentials).await
        },
        move |credentials, account_scope, cache_binding| async move {
            let identity = claude_account_identity(header_dir.as_deref(), &credentials);
            claude_header_snapshot(
                &credentials,
                &identity,
                Utc::now(),
                Ok(account_scope),
                cache_binding,
            )
            .await
        },
        move |credentials, account_scope, cache_binding, gate_binding| async move {
            let identity = claude_account_identity(config_dir.as_deref(), &credentials);
            fetch_claude_oauth_usage_request(
                &credentials,
                &identity,
                account_scope,
                cache_binding,
                gate_binding,
            )
            .await
        },
    )
    .await
}

async fn fetch_claude_login_usage_with<
    Gate,
    Refresh,
    RefreshFuture,
    Header,
    HeaderFuture,
    Oauth,
    OauthFuture,
>(
    credentials: ClaudeCredentials,
    pre_binding: ProviderCacheBinding,
    now: DateTime<Utc>,
    blocked_until_for: Gate,
    refresh: Refresh,
    header: Header,
    oauth: Oauth,
) -> (&'static str, ProviderFetchOutcome)
where
    Gate: FnOnce(&ProviderCacheBinding, DateTime<Utc>) -> Option<DateTime<Utc>>,
    Refresh: FnOnce(ClaudeCredentials) -> RefreshFuture,
    RefreshFuture: std::future::Future<
        Output = Result<
            (
                ClaudeCredentials,
                AccountScope,
                Option<ProviderCacheBinding>,
            ),
            ProviderFetchFailure,
        >,
    >,
    Header: FnOnce(ClaudeCredentials, AccountScope, Option<ProviderCacheBinding>) -> HeaderFuture,
    HeaderFuture: std::future::Future<Output = ProviderFetchOutcome>,
    Oauth: FnOnce(
        ClaudeCredentials,
        AccountScope,
        Option<ProviderCacheBinding>,
        ProviderCacheBinding,
    ) -> OauthFuture,
    OauthFuture: std::future::Future<Output = (&'static str, ProviderFetchOutcome)>,
{
    let header_route = !credentials.scopes.is_empty()
        && !credentials
            .scopes
            .iter()
            .any(|scope| scope == "user:profile");
    if !header_route {
        if let Some(blocked_until) = blocked_until_for(&pre_binding, now) {
            return (
                "oauth",
                ProviderFetchOutcome::Failure(claude_gate_failure(pre_binding, blocked_until, now)),
            );
        }
    }

    let (credentials, account_scope, cache_binding) = if claude_credentials_expired(&credentials) {
        match refresh(credentials).await {
            Ok(refreshed) => refreshed,
            Err(failure) => return ("oauth", ProviderFetchOutcome::Failure(failure)),
        }
    } else {
        let account_scope = pre_binding.primary.clone();
        (credentials, account_scope, Some(pre_binding))
    };

    if header_route {
        return (
            "setup-token",
            header(credentials, account_scope, cache_binding).await,
        );
    }

    let gate_binding = ProviderCacheBinding::primary(account_scope.clone());
    oauth(credentials, account_scope, cache_binding, gate_binding).await
}

async fn fetch_claude_oauth_usage_request(
    credentials: &ClaudeCredentials,
    identity: &ClaudeAccountIdentity,
    account_scope: AccountScope,
    cache_binding: Option<ProviderCacheBinding>,
    gate_binding: ProviderCacheBinding,
) -> (&'static str, ProviderFetchOutcome) {
    let client = match provider_http_client_builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
    {
        Ok(client) => client,
        Err(_) => {
            return (
                "oauth",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                    "Claude usage client could not be created.",
                )),
            );
        }
    };

    let response = match client
        .get(CLAUDE_USAGE_URL)
        .bearer_auth(&credentials.access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::USER_AGENT, claude_user_agent())
        .header("anthropic-beta", "oauth-2025-04-20")
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return (
                "oauth",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::from_send_error(
                    "Claude usage request failed. Retrying automatically.",
                    cache_binding,
                    &error,
                )),
            );
        }
    };
    let status = response.status().as_u16();
    let retry_after = (status == 429)
        .then(|| parse_retry_after(response.headers().get(reqwest::header::RETRY_AFTER)))
        .flatten();
    let body = match read_response_body(status, true, || async {
        response.text().await.map_err(|error| {
            TransportErrorFacts::from_reqwest(&error, TransportPhase::ResponseBody)
        })
    })
    .await
    {
        Ok(body) => body,
        Err(ResponseReadFailure::Transient(diagnostic)) => {
            if status == 429 {
                with_gate(identity.account_key.as_deref(), |gate| {
                    gate.record_rate_limit(gate_binding, retry_after, Utc::now())
                });
            }
            return (
                "oauth",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                    "Claude usage request failed. Retrying automatically.",
                    cache_binding,
                    diagnostic,
                )),
            );
        }
        Err(ResponseReadFailure::Terminal(401)) => {
            return (
                "oauth",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                    "Claude OAuth token expired or invalid. Run `claude` to re-authenticate.",
                )),
            );
        }
        Err(ResponseReadFailure::Terminal(403)) => {
            return (
                "oauth",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                    "Claude OAuth usage was denied. Run `claude logout && claude login` to grant user:profile.",
                )),
            );
        }
        Err(ResponseReadFailure::Terminal(status)) => {
            return (
                "oauth",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(format!(
                    "Claude usage API rejected the request (status {status})."
                ))),
            );
        }
    };

    if status == 403 {
        if body.contains("user:profile") {
            return (
                "setup-token",
                claude_header_snapshot(
                    credentials,
                    identity,
                    Utc::now(),
                    Ok(account_scope),
                    cache_binding,
                )
                .await,
            );
        }
        return (
            "oauth",
            ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                "Claude OAuth usage was denied. Run `claude logout && claude login` to grant user:profile.",
            )),
        );
    }

    let usage: ClaudeUsageResponse = match serde_json::from_str(&body) {
        Ok(usage) => usage,
        Err(_) => {
            return (
                "oauth",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                    "Claude usage response could not be decoded.",
                )),
            );
        }
    };
    let now = Utc::now();
    let windows = claude_windows(&usage, now);
    if windows.is_empty() {
        return (
            "oauth",
            ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                "Claude usage API returned no usable quota windows.",
            )),
        );
    }
    with_gate(identity.account_key.as_deref(), ClaudeUsageGate::clear);

    (
        "oauth",
        ProviderFetchOutcome::Success {
            snapshot: AgentUsageSnapshot {
                agy_login_marker: None,
                account_key: identity.account_key.clone(),
                client_id: ProviderId::Claude, // replaced by apply_provider_outcome
                source: "oauth".to_string(),
                updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                identity: Some(AgentIdentity {
                    email: None,
                    plan: claude_live_plan(&client, credentials, &account_scope)
                        .await
                        .or_else(|| {
                            first_non_empty([
                                credentials.subscription_type.as_deref(),
                                credentials.rate_limit_tier.as_deref(),
                            ])
                            .map(clean_plan)
                        }),
                }),
                account_scope: Ok(account_scope),
                history_scope: identity.history_scope.clone(),
                windows,
                credits: claude_credits(usage.extra_usage.as_ref()),
                error: None,
                transport_diagnostic: None,
                summary_fallback: None,
            },
            cache_binding,
        },
    )
}

/// Live plan label from `/api/oauth/profile`.
///
/// The Keychain's `subscriptionType` is a snapshot written at login: upgrading a
/// subscription never rewrites it, so it keeps claiming Pro on a Max account.
/// The usage JSON carries no plan at all, and the profile endpoint is the only
/// live source. It needs `user:profile`, which the caller already proved by
/// getting a usable usage response. Failures fall back to the stored snapshot.
///
/// This is optional enrichment on a path every provider's snapshot waits for, so
/// it is bounded well inside the usage request's own 30s timeout and its result
/// is cached even when it fails — an unreachable endpoint must not re-cost a
/// request on every 60s/300s poll, nor stretch the expired-token path (refresh +
/// usage, ~60s) any further.
async fn claude_live_plan(
    client: &reqwest::Client,
    credentials: &ClaudeCredentials,
    account: &AccountScope,
) -> Option<String> {
    let now = Utc::now();
    let last_known = match claude_cached_plan(now, account) {
        Ok(fresh) => return fresh,
        Err(stale) => stale,
    };

    let completed = tokio::time::timeout(
        std::time::Duration::from_secs(CLAUDE_PROFILE_TIMEOUT_SECS),
        claude_profile_request(client, &credentials.access_token),
    )
    .await
    .ok()
    .flatten();
    let plan = claude_plan_or_last_known(completed, last_known);

    CLAUDE_PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(account.as_str().to_string(), (now, plan.clone()));
    plan
}

/// `completed` is `None` when the lookup timed out or failed, and `Some` when the
/// endpoint answered — including an answer that names no plan. Only the former
/// reuses `last_known`: resurrecting it for a live empty answer would re-stamp an
/// obsolete label with a fresh timestamp on every poll instead of letting the
/// caller fall back to the credential snapshot.
fn claude_plan_or_last_known(
    completed: Option<Option<String>>,
    last_known: Option<String>,
) -> Option<String> {
    match completed {
        Some(live) => live,
        None => last_known,
    }
}

/// `Ok` is a fresh hit to use as-is; `Err` carries the last known live plan for
/// this account (if any), which a failed request falls back on before the caller
/// drops to the stale Keychain snapshot.
fn claude_cached_plan(
    now: DateTime<Utc>,
    account: &AccountScope,
) -> Result<Option<String>, Option<String>> {
    let guard = CLAUDE_PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match guard.get(account.as_str()) {
        Some((fetched_at, plan)) => {
            if (now - *fetched_at).num_seconds() < CLAUDE_PROFILE_TTL_SECS {
                Ok(plan.clone())
            } else {
                Err(plan.clone())
            }
        }
        None => Err(None),
    }
}

/// `None` is a failed lookup; `Some(None)` is a live answer that names no plan.
/// The caller must not treat the second as the first.
async fn claude_profile_request(
    client: &reqwest::Client,
    access_token: &str,
) -> Option<Option<String>> {
    let response = client
        .get(CLAUDE_PROFILE_URL)
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::USER_AGENT, claude_user_agent())
        .header("anthropic-beta", "oauth-2025-04-20")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let profile: ClaudeProfileResponse = response.json().await.ok()?;
    Some(profile.organization.as_ref().and_then(claude_profile_plan))
}

/// `claude_max` + `default_claude_max_5x` -> `Max`; `claude_pro` -> `Pro`.
/// The multiplier only exists on the rate-limit tier, so it is appended when the
/// tier ends in one. Anthropic sells the two Max plans as Max and Ultra now, but
/// the profile still reports `claude_max` + `..._5x` and `..._20x`, so those exact
/// pairs are shown under the names of the plans.
fn claude_profile_plan(org: &ClaudeProfileOrganization) -> Option<String> {
    let kind = org
        .organization_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let base = clean_plan(kind.strip_prefix("claude_").unwrap_or(kind));
    let multiplier = org
        .rate_limit_tier
        .as_deref()
        .and_then(|tier| tier.rsplit('_').next())
        .filter(|part| {
            part.len() > 1
                && part.ends_with('x')
                && part[..part.len() - 1].chars().all(|c| c.is_ascii_digit())
        });
    Some(match multiplier {
        Some("20x") if kind == "claude_max" => "Ultra".to_string(),
        Some("5x") if kind == "claude_max" => base,
        Some(multiplier) => format!("{base} {multiplier}"),
        None => base,
    })
}

/// Fallback for inference-only tokens (`claude setup-token`): the oauth/usage
/// endpoint requires `user:profile`, but a minimal `/v1/messages` request the
/// token *can* make returns `anthropic-ratelimit-unified-*` headers carrying the
/// same Session/Weekly windows. Reads headers on 200 AND 429 (an over-limit
/// token still returns them). Does NOT arm the oauth/usage rate-limit gate.
/// Cache for the header-probe windows. The probe is a real `/v1/messages`
/// inference (it spends the very budget it measures), so reuse the result across
/// the frequent quota polls (60s popover / 300s tray) instead of probing on
/// every refresh. Keyed on the token so a changed token re-probes.
/// `(fetched_at, token, windows)` — the token keys the entry so a changed token
/// re-probes rather than serving another account's cached windows.
type ClaudeHeaderCacheEntry = (DateTime<Utc>, String, Vec<UsageWindow>);
static CLAUDE_HEADER_CACHE: Mutex<Option<ClaudeHeaderCacheEntry>> = Mutex::new(None);
const CLAUDE_HEADER_TTL_SECS: i64 = 300;

/// Refresh the relative `reset_text` on cached header windows so a 300s-cached
/// probe doesn't show a frozen countdown. Returns None if any window's reset has
/// already passed — the cache is then stale, so the caller re-probes for fresh
/// utilization instead of serving post-reset numbers.
fn refresh_cached_windows(windows: &[UsageWindow], now: DateTime<Utc>) -> Option<Vec<UsageWindow>> {
    let mut refreshed = Vec::with_capacity(windows.len());
    for window in windows {
        let mut window = window.clone();
        if let Some(reset) = window.resets_at.as_deref().and_then(parse_datetime) {
            if now >= reset {
                return None;
            }
            window.reset_text = Some(reset_text(reset, now));
        }
        refreshed.push(window);
    }
    Some(refreshed)
}

async fn fetch_claude_via_headers(
    access_token: &str,
    attempt_binding: Option<ProviderCacheBinding>,
) -> Result<Vec<UsageWindow>, ProviderFetchFailure> {
    {
        let now = Utc::now();
        let guard = CLAUDE_HEADER_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((fetched_at, token, windows)) = guard.as_ref() {
            if token == access_token && (now - *fetched_at).num_seconds() < CLAUDE_HEADER_TTL_SECS {
                if let Some(refreshed) = refresh_cached_windows(windows, now) {
                    return Ok(refreshed);
                }
            }
        }
    }

    let client = provider_http_client_builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|_| {
            ProviderFetchFailure::terminal("Claude header-probe client could not be created.")
        })?;

    let response = client
        .post(CLAUDE_MESSAGES_URL)
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::USER_AGENT, claude_user_agent())
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "oauth-2025-04-20")
        .json(&serde_json::json!({
            "model": CLAUDE_PROBE_MODEL,
            "max_tokens": 1,
            "messages": [{ "role": "user", "content": "hi" }],
        }))
        .send()
        .await
        .map_err(|error| {
            ProviderFetchFailure::from_send_error(
                "Claude header probe failed. Retrying automatically.",
                attempt_binding.clone(),
                &error,
            )
        })?;

    let status = response.status().as_u16();
    let windows = parse_unified_ratelimit_windows(response.headers(), Utc::now());
    if (200..=299).contains(&status) || status == 429 {
        if windows.is_empty() {
            if status == 429 {
                return Err(ProviderFetchFailure::transient(
                    "Claude header probe is rate limited. Retrying automatically.",
                    attempt_binding,
                    SafeTransportDiagnostic::rate_limited(status),
                ));
            }
            return Err(ProviderFetchFailure::terminal(
                "Claude header probe returned no usable rate-limit headers.",
            ));
        }
        let mut guard = CLAUDE_HEADER_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some((Utc::now(), access_token.to_string(), windows.clone()));
        return Ok(windows);
    }
    if (500..=599).contains(&status) {
        return Err(ProviderFetchFailure::transient(
            "Claude header probe failed. Retrying automatically.",
            attempt_binding,
            SafeTransportDiagnostic::server_error(status),
        ));
    }
    Err(ProviderFetchFailure::terminal(
        if matches!(status, 401 | 403) {
            "Claude setup-token expired or lacks access.".to_string()
        } else {
            format!("Claude header probe rejected the request (status {status}).")
        },
    ))
}

async fn claude_header_snapshot(
    credentials: &ClaudeCredentials,
    identity: &ClaudeAccountIdentity,
    now: DateTime<Utc>,
    account_scope: Result<AccountScope, AccountScopeError>,
    cache_binding: Option<ProviderCacheBinding>,
) -> ProviderFetchOutcome {
    let windows =
        match fetch_claude_via_headers(&credentials.access_token, cache_binding.clone()).await {
            Ok(windows) => windows,
            Err(failure) => return ProviderFetchOutcome::Failure(failure),
        };
    ProviderFetchOutcome::Success {
        snapshot: AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: identity.account_key.clone(),
            client_id: ProviderId::Claude, // replaced by apply_provider_outcome
            source: "setup-token".to_string(),
            updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
            identity: Some(AgentIdentity {
                email: None,
                plan: first_non_empty([
                    credentials.subscription_type.as_deref(),
                    credentials.rate_limit_tier.as_deref(),
                ])
                .map(clean_plan),
            }),
            account_scope,
            history_scope: identity.history_scope.clone(),
            windows,
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        },
        cache_binding,
    }
}

fn load_codex_credentials() -> Result<CodexCredentials, String> {
    load_codex_credentials_from(&codex_home().join("auth.json"))
}

fn load_codex_credentials_from(auth_path: &Path) -> Result<CodexCredentials, String> {
    // Only an absent file means "not set up". `read_to_string` also fails for a
    // permission problem, a directory at this path, or invalid UTF-8, and every
    // one of those belongs to a configured account whose credential is broken:
    // mapping them to the marker would hand them `source: "unconfigured"`, which
    // takes the card out of tab navigation and tells the user to log in again
    // (#345).
    let raw = fs::read_to_string(auth_path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            CODEX_UNCONFIGURED_ERROR.to_string()
        } else {
            CODEX_CREDENTIALS_UNREADABLE_ERROR.to_string()
        }
    })?;
    let raw_json: Value =
        serde_json::from_str(&raw).map_err(|e| format!("decode Codex auth.json: {}", e))?;

    if raw_json
        .get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .is_some_and(|key| !key.trim().is_empty())
    {
        return Err(
            "Codex is using API-key auth; OAuth usage limits require `codex login`.".to_string(),
        );
    }

    let tokens = raw_json
        .get("tokens")
        .and_then(Value::as_object)
        .ok_or_else(|| "Codex auth.json exists but contains no OAuth tokens.".to_string())?;
    let access_token = string_key(tokens, "access_token", "accessToken")
        .ok_or_else(|| "Codex auth.json has no access token.".to_string())?;
    let refresh_token = string_key(tokens, "refresh_token", "refreshToken");
    let id_token = string_key(tokens, "id_token", "idToken");
    let account_id = string_key(tokens, "account_id", "accountId");
    let last_refresh = raw_json
        .get("last_refresh")
        .and_then(Value::as_str)
        .and_then(parse_datetime);

    Ok(CodexCredentials {
        access_token,
        refresh_token,
        id_token,
        account_id,
        last_refresh,
        auth_path: auth_path.to_path_buf(),
        raw_json,
        scope_slot: CredentialSlot {
            semantic_source: "codex-auth-json",
            canonical_location: agent_account_scope::canonical_file_location(
                auth_path,
                Some("tokens"),
            )
            .map_err(|_| "Codex auth location cannot be scoped safely.".to_string())?,
        },
    })
}

/// Marker error for "no Claude credential is configured at all" (as opposed to a
/// credential that exists but failed). `fetch_claude` turns this into a snapshot
/// with `source == "unconfigured"`, so the UI shows a setup prompt rather than a
/// red error.
const CLAUDE_UNCONFIGURED_ERROR: &str = "Claude OAuth credentials not found. Run `claude` to authenticate, or set CLAUDE_CODE_OAUTH_TOKEN / add a `tokenbar-claude-oauth-token` Keychain item to use a setup-token.";
/// The Codex sibling of `CLAUDE_UNCONFIGURED_ERROR`: there is no `auth.json` to
/// read at all. Paired with `source == "unconfigured"` by
/// `required_card_source`; see that function for why the distinction has to
/// reach the payload rather than staying a message.
const CODEX_UNCONFIGURED_ERROR: &str = "Codex auth.json not found. Run `codex` to log in.";
/// `auth.json` exists but could not be read. Deliberately not the marker above:
/// `required_card_source` leaves this at `oauth`, so the card keeps its tab and
/// shows the failure instead of claiming the user never logged in.
const CODEX_CREDENTIALS_UNREADABLE_ERROR: &str = "Codex auth.json could not be read.";
const CLAUDE_CREDENTIALS_LOAD_ERROR: &str = "Claude credentials could not be loaded.";
const CLAUDE_CREDENTIALS_LOAD_PREFIX: &str = "Claude credentials could not be loaded: ";
// Terminal reasons (#225). Each keeps the sentence above as its prefix so
// existing reports still match; none may carry credential bytes.
const CLAUDE_KEYCHAIN_SPAWN_ERROR: &str =
    "Claude credentials could not be loaded: the Keychain could not be queried.";
/// `security` killed by a signal: `ExitStatus::code()` has no number to show.
const CLAUDE_KEYCHAIN_SIGNAL_ERROR: &str =
    "Claude credentials could not be loaded: Keychain read failed (security was stopped by a signal).";
const CLAUDE_KEYCHAIN_NOT_TEXT_ERROR: &str =
    "Claude credentials could not be loaded: the Keychain item is not text.";
const CLAUDE_KEYCHAIN_EMPTY_ERROR: &str =
    "Claude credentials could not be loaded: the Keychain item is empty.";
const CLAUDE_CREDENTIALS_FILE_UNREADABLE_ERROR: &str =
    "Claude credentials could not be loaded: ~/.claude/.credentials.json could not be read.";
const CLAUDE_STORED_LOGIN_MALFORMED_ERROR: &str =
    "Claude credentials could not be loaded: the stored login is malformed.";
const CLAUDE_STORED_LOGIN_NO_ACCESS_TOKEN_ERROR: &str =
    "Claude credentials could not be loaded: the stored login has no access token.";
const CLAUDE_SETUP_KEYCHAIN_SPAWN_ERROR: &str =
    "The Syrtis setup-token Keychain item could not be read: the Keychain could not be queried.";
const CLAUDE_SETUP_KEYCHAIN_SIGNAL_ERROR: &str =
    "The Syrtis setup-token Keychain item could not be read (security was stopped by a signal).";
const CLAUDE_SETUP_KEYCHAIN_NOT_TEXT_ERROR: &str =
    "The Syrtis setup-token Keychain item is not text.";
const CLAUDE_SETUP_KEYCHAIN_EMPTY_ERROR: &str = "The Syrtis setup-token Keychain item is empty.";
/// An extra config directory is configured but its Keychain item holds no
/// usable login. Distinct from the primary's unconfigured message: there is no
/// setup-token fallback for an isolated account, and naming one would send the
/// user to a credential that belongs to the other account.
const CLAUDE_EXTRA_UNCONFIGURED_ERROR: &str = "No Claude login found for this config directory. Run `claude` with CLAUDE_CONFIG_DIR set to it.";

/// Full-login credentials: structured `claudeAiOauth` blobs (Keychain
/// `Claude Code-credentials`, then `~/.claude/.credentials.json`) plus the
/// Syrtis env override. Only a genuinely missing higher-priority store falls
/// through; the explicit #26 logout shape stops full-login precedence.
fn load_claude_login_credentials() -> ClaudeLoginResolution {
    match load_claude_credentials_from_environment() {
        Ok(Some(credentials)) => return ClaudeLoginResolution::Ready(credentials),
        Ok(None) => {}
        Err(_) => {
            return ClaudeLoginResolution::Terminal(CLAUDE_CREDENTIALS_LOAD_ERROR.to_string())
        }
    }
    load_stored_claude_login_with(
        load_claude_credentials_from_keychain,
        || match fs::read_to_string(claude_credentials_path()) {
            Ok(raw) => Ok(Some(raw)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(CLAUDE_CREDENTIALS_FILE_UNREADABLE_ERROR.to_string()),
        },
    )
}

fn load_stored_claude_login_with<LoadKeychain, LoadFile>(
    load_keychain: LoadKeychain,
    load_file: LoadFile,
) -> ClaudeLoginResolution
where
    LoadKeychain: FnOnce() -> Result<Option<String>, String>,
    LoadFile: FnOnce() -> Result<Option<String>, String>,
{
    match load_keychain() {
        Ok(Some(raw)) => {
            return resolve_stored_claude_login(&raw, ClaudeCredentialSource::Keychain);
        }
        Ok(None) => {}
        Err(display) => return ClaudeLoginResolution::Terminal(display),
    }
    match load_file() {
        Ok(Some(raw)) => resolve_stored_claude_login(&raw, ClaudeCredentialSource::File),
        Ok(None) => ClaudeLoginResolution::Absent,
        Err(display) => ClaudeLoginResolution::Terminal(display),
    }
}

fn resolve_stored_claude_login(raw: &str, source: ClaudeCredentialSource) -> ClaudeLoginResolution {
    let raw_root: Value = match serde_json::from_str(raw) {
        Ok(root) => root,
        Err(_) => {
            return ClaudeLoginResolution::Terminal(CLAUDE_STORED_LOGIN_MALFORMED_ERROR.to_string())
        }
    };
    // A store with no `claudeAiOauth` at all carries no Claude login (e.g. an
    // mcpOAuth-only Keychain item, issue #219). That is absence, not a malformed
    // or unreadable credential, so it must not fail closed. `null` is folded in
    // to match `ClaudeCredentialsRoot`'s own semantics, which cannot tell a null
    // from a missing key.
    if matches!(raw_root.get("claudeAiOauth"), None | Some(Value::Null)) {
        return ClaudeLoginResolution::Absent;
    }
    let explicitly_logged_out = raw_root
        .get("claudeAiOauth")
        .and_then(Value::as_object)
        .is_some_and(claude_oauth_is_explicit_logout);
    if explicitly_logged_out {
        return ClaudeLoginResolution::ExplicitLogout;
    }
    match parse_claude_credentials_data(raw, source) {
        Ok(credentials) => ClaudeLoginResolution::Ready(credentials),
        Err(display) => ClaudeLoginResolution::Terminal(display),
    }
}

/// `CLAUDE_CODE_OAUTH_TOKEN` as Claude Code itself resolves it: this process's
/// own environment (covers `launchctl setenv` / terminal launch), then a
/// login-shell harvest of the user's `~/.zshrc` (so a plain export a
/// Finder-launched GUI app never inherits is still found). Per Claude Code's
/// auth precedence this outranks a stored subscription `/login`.
async fn resolve_claude_code_oauth_token() -> Option<ResolvedClaudeToken> {
    if let Some(access_token) = claude_direct_env_token() {
        return Some(ResolvedClaudeToken {
            access_token,
            scope_slot: CredentialSlot {
                semantic_source: "claude-code-environment",
                canonical_location: "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
            },
        });
    }
    harvest_shell_env_token()
        .await
        .map(|access_token| ResolvedClaudeToken {
            access_token,
            scope_slot: CredentialSlot {
                semantic_source: "claude-code-login-shell",
                canonical_location: "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
            },
        })
}

/// The `tokenbar-claude-oauth-token` Keychain item (a Syrtis-specific setup
/// token). A last-resort fallback, below the stored `/login`.
fn resolve_claude_keychain_token() -> Result<Option<ResolvedClaudeToken>, String> {
    load_claude_raw_token_from_keychain().map(|token| {
        token.map(|access_token| ResolvedClaudeToken {
            access_token,
            scope_slot: CredentialSlot {
                semantic_source: "claude-setup-keychain",
                canonical_location: CLAUDE_RAW_TOKEN_KEYCHAIN_SERVICE.to_string(),
            },
        })
    })
}

fn load_claude_credentials_from_environment() -> Result<Option<ClaudeCredentials>, String> {
    let token = [
        "TOKENBAR_CLAUDE_OAUTH_TOKEN",
        "TOKCAT_CLAUDE_OAUTH_TOKEN",
        "CODEXBAR_CLAUDE_OAUTH_TOKEN",
    ]
    .into_iter()
    .find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(|value| (name, value))
    });
    let Some((source_name, access_token)) = token else {
        return Ok(None);
    };
    let scopes = std::env::var("TOKENBAR_CLAUDE_OAUTH_SCOPES")
        .or_else(|_| std::env::var("TOKCAT_CLAUDE_OAUTH_SCOPES"))
        .or_else(|_| std::env::var("CODEXBAR_CLAUDE_OAUTH_SCOPES"))
        .unwrap_or_default()
        .split([',', ' '])
        .map(str::trim)
        .filter(|scope| !scope.is_empty())
        .map(str::to_string)
        .collect();
    Ok(Some(ClaudeCredentials {
        access_token,
        refresh_token: None,
        expires_at: None,
        scopes,
        rate_limit_tier: None,
        subscription_type: None,
        source: ClaudeCredentialSource::Environment,
        raw_root: None,
        keychain_account: None,
        scope_slot: CredentialSlot {
            semantic_source: "claude-environment",
            canonical_location: source_name.to_string(),
        },
    }))
}

fn parse_claude_credentials_data(
    raw: &str,
    source: ClaudeCredentialSource,
) -> Result<ClaudeCredentials, String> {
    // Never the serde error's Display: invalid-type errors quote the offending
    // value, which here is credential content, and this string reaches the card.
    let raw_root: Value =
        serde_json::from_str(raw).map_err(|_| CLAUDE_STORED_LOGIN_MALFORMED_ERROR.to_string())?;
    let root: ClaudeCredentialsRoot =
        serde_json::from_str(raw).map_err(|_| CLAUDE_STORED_LOGIN_MALFORMED_ERROR.to_string())?;
    let oauth = root
        .claude_ai_oauth
        .ok_or_else(|| "Claude OAuth credentials are missing claudeAiOauth.".to_string())?;
    let access_token = oauth
        .access_token
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
        .ok_or_else(|| CLAUDE_STORED_LOGIN_NO_ACCESS_TOKEN_ERROR.to_string())?;
    let expires_at = oauth
        .expires_at
        .and_then(|millis| Utc.timestamp_millis_opt(millis as i64).single());
    Ok(ClaudeCredentials {
        access_token,
        refresh_token: oauth
            .refresh_token
            .map(|token| token.trim().to_string())
            .filter(|token| !token.is_empty()),
        expires_at,
        scopes: oauth.scopes.unwrap_or_default(),
        rate_limit_tier: oauth.rate_limit_tier,
        subscription_type: oauth.subscription_type,
        source,
        raw_root: Some(raw_root),
        keychain_account: None,
        scope_slot: claude_login_scope_slot(source)?,
    })
}

fn claude_login_scope_slot(source: ClaudeCredentialSource) -> Result<CredentialSlot, String> {
    match source {
        ClaudeCredentialSource::Keychain => Ok(CredentialSlot {
            semantic_source: "claude-login-keychain",
            canonical_location: CLAUDE_KEYCHAIN_SERVICE.to_string(),
        }),
        ClaudeCredentialSource::File => Ok(CredentialSlot {
            semantic_source: "claude-login-file",
            canonical_location: agent_account_scope::canonical_file_location(
                &claude_credentials_path(),
                Some("claudeAiOauth"),
            )
            .map_err(|_| {
                "Claude credentials could not be loaded: the credential location cannot be scoped safely."
                    .to_string()
            })?,
        }),
        ClaudeCredentialSource::Environment => {
            Err("environment credentials require an explicit account-scope slot".to_string())
        }
    }
}

/// `security find-generic-password -w` prints the whole value as lowercase hex
/// (issue #226, e.g. an item holding "café") when any byte is outside printable
/// ASCII 0x20..=0x7E. Accept only a rendering that rule could have produced:
/// even length, all [0-9a-f], decoding to UTF-8 with a non-printable byte.
/// Anything else is text already and is left alone (None).
fn decode_security_hex_output(text: &str) -> Option<String> {
    if !text.len().is_multiple_of(2)
        || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let bytes = (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    if bytes.iter().all(|b| (0x20..=0x7E).contains(b)) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Post-spawn half of `load_claude_credentials_from_keychain_item`. `exit` is
/// `ExitStatus::code()` (None = killed by a signal); 44 is item-not-found.
fn claude_keychain_item_output(
    exit: Option<i32>,
    stdout: Vec<u8>,
) -> Result<Option<String>, String> {
    match exit {
        Some(0) => {}
        Some(44) => return Ok(None),
        Some(code) => {
            let reason = format!("Keychain read failed (security exit {code}).");
            return Err(format!("{CLAUDE_CREDENTIALS_LOAD_PREFIX}{reason}"));
        }
        None => return Err(CLAUDE_KEYCHAIN_SIGNAL_ERROR.to_string()),
    }
    let raw = String::from_utf8(stdout).map_err(|_| CLAUDE_KEYCHAIN_NOT_TEXT_ERROR.to_string())?;
    let raw = raw.trim_matches(['\r', '\n']);
    let raw = decode_security_hex_output(raw).unwrap_or_else(|| raw.to_string());
    if raw.trim().is_empty() {
        return Err(CLAUDE_KEYCHAIN_EMPTY_ERROR.to_string());
    }
    Ok(Some(raw))
}

/// Post-spawn half of `load_claude_raw_token_from_keychain`.
fn claude_raw_token_output(exit: Option<i32>, stdout: Vec<u8>) -> Result<Option<String>, String> {
    match exit {
        Some(0) => {}
        Some(44) => return Ok(None),
        Some(code) => {
            return Err(format!(
                "The Syrtis setup-token Keychain item could not be read (security exit {code})."
            ))
        }
        None => return Err(CLAUDE_SETUP_KEYCHAIN_SIGNAL_ERROR.to_string()),
    }
    let raw =
        String::from_utf8(stdout).map_err(|_| CLAUDE_SETUP_KEYCHAIN_NOT_TEXT_ERROR.to_string())?;
    let raw = raw.trim();
    // A hex rendering hides the stored whitespace from the first trim.
    let raw = decode_security_hex_output(raw)
        .map_or_else(|| raw.to_string(), |decoded| decoded.trim().to_string());
    if raw.is_empty() {
        return Err(CLAUDE_SETUP_KEYCHAIN_EMPTY_ERROR.to_string());
    }
    Ok(Some(raw))
}

/// Keychain service holding the credentials for one `CLAUDE_CONFIG_DIR`.
///
/// Claude Code derives this itself — the primary directory uses the bare
/// service name, and every other directory gets the first eight hex digits of
/// the SHA-256 of its absolute path appended. Verified against a live item:
/// `sha256("/Users/nanako/.claude-work")[..8]` is `7d296157`, which is the
/// service the real entry carries.
///
/// This derivation is also what makes the directory admissible as a durable
/// identity (`claude_history_scope`): the directory does not merely sit
/// alongside the credential, it selects which one is read.
fn claude_keychain_service(config_dir: Option<&str>) -> String {
    match account_key_component(config_dir) {
        None => CLAUDE_KEYCHAIN_SERVICE.to_string(),
        Some(dir) => format!(
            "{CLAUDE_KEYCHAIN_SERVICE}-{}",
            &sha256_hex(dir.to_string())[..8]
        ),
    }
}

/// The Keychain item a Keychain-sourced credential was read from and must be
/// written back to. An isolated config directory's credential carries its
/// hashed service in the scope slot (`load_claude_config_dir_credentials_with`
/// re-points it); every other Keychain credential is the primary's.
fn claude_keychain_service_of(credentials: &ClaudeCredentials) -> &str {
    if credentials.scope_slot.semantic_source == CLAUDE_CONFIG_DIR_KEYCHAIN_SOURCE {
        &credentials.scope_slot.canonical_location
    } else {
        CLAUDE_KEYCHAIN_SERVICE
    }
}

fn load_claude_credentials_from_keychain() -> Result<Option<String>, String> {
    load_claude_credentials_from_keychain_for(None)
}

/// Read one config directory's credentials. `None` is the primary directory.
fn load_claude_credentials_from_keychain_for(
    config_dir: Option<&str>,
) -> Result<Option<String>, String> {
    load_claude_credentials_from_keychain_item(&claude_keychain_service(config_dir), None)
}

#[cfg(target_os = "macos")]
fn load_claude_credentials_from_keychain_item(
    service: &str,
    account: Option<&str>,
) -> Result<Option<String>, String> {
    let mut command = std::process::Command::new("/usr/bin/security");
    command.args(["find-generic-password", "-s", service]);
    if let Some(account) = account {
        command.args(["-a", account]);
    }
    let output = command
        .arg("-w")
        .output()
        .map_err(|_| CLAUDE_KEYCHAIN_SPAWN_ERROR.to_string())?;
    claude_keychain_item_output(output.status.code(), output.stdout)
}

// Call sites pass the keychain service on every platform; the stub must take
// the same arguments or tb_core_ffi does not compile off macOS.
#[cfg(not(target_os = "macos"))]
fn load_claude_credentials_from_keychain_item(
    _service: &str,
    _account: Option<&str>,
) -> Result<Option<String>, String> {
    Ok(None)
}

/// Build credentials from a bare access token (no refresh/expiry/scope metadata).
/// Setup-token delivery paths use these credentials only for the header probe.
fn claude_credentials_from_access_token(token: ResolvedClaudeToken) -> ClaudeCredentials {
    ClaudeCredentials {
        access_token: token.access_token,
        refresh_token: None,
        expires_at: None,
        scopes: Vec::new(),
        rate_limit_tier: None,
        subscription_type: None,
        // A bare setup-token has no refresh token and no backing store to write
        // to, so treat it as read-only and never enter the refresh transaction.
        source: ClaudeCredentialSource::Environment,
        raw_root: None,
        keychain_account: None,
        scope_slot: token.scope_slot,
    }
}

/// C — `CLAUDE_CODE_OAUTH_TOKEN` from this process's own environment (covers
/// `launchctl setenv` and terminal-launched runs).
fn claude_direct_env_token() -> Option<String> {
    claude_token_from_lookup(|key| std::env::var(key).ok())
}

fn claude_token_from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Option<String> {
    lookup("CLAUDE_CODE_OAUTH_TOKEN")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Cache for the shell-harvested token — harvesting spawns a full interactive
/// login shell, so we do it at most once per TTL rather than per poll.
static CLAUDE_HARVEST_CACHE: Mutex<Option<(DateTime<Utc>, Option<String>)>> = Mutex::new(None);
// A found token rarely changes → cache it for an hour. Because the harvest now
// runs for every user (to mirror Claude Code's CLAUDE_CODE_OAUTH_TOKEN-before-
// /login precedence), a miss is also cached for a while so we don't re-spawn a
// login shell on every poll; a freshly-added `~/.zshrc` export is picked up
// within this window, or immediately on app restart (which clears the cache).
const CLAUDE_HARVEST_TTL_SECS: i64 = 3600;
const CLAUDE_HARVEST_NEGATIVE_TTL_SECS: i64 = 1800;

/// D — harvest `CLAUDE_CODE_OAUTH_TOKEN` from the user's login shell, so a plain
/// `~/.zshrc` export is picked up even though a Finder/login-item GUI app does
/// not inherit shell environments. Cached; returns None on timeout/miss so the
/// keychain fallback can still fire.
async fn harvest_shell_env_token() -> Option<String> {
    // Scope the guard so it is dropped before the `.await` below (never hold a
    // std Mutex across an await). Recover a poisoned lock (like `lock_gate`) so a
    // stray panic can't permanently disable the cache and reintroduce a per-poll
    // shell spawn.
    {
        let guard = CLAUDE_HARVEST_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((fetched_at, token)) = guard.as_ref() {
            let ttl = if token.is_some() {
                CLAUDE_HARVEST_TTL_SECS
            } else {
                CLAUDE_HARVEST_NEGATIVE_TTL_SECS
            };
            if (Utc::now() - *fetched_at).num_seconds() < ttl {
                return token.clone();
            }
        }
    }
    let token = harvest_shell_env_token_uncached().await;
    {
        let mut guard = CLAUDE_HARVEST_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some((Utc::now(), token.clone()));
    }
    token
}

#[cfg(target_os = "macos")]
async fn harvest_shell_env_token_uncached() -> Option<String> {
    // Interactive (-i) so ~/.zshrc is sourced (login -l alone runs ~/.zprofile
    // only). Null-delimited markers isolate the value from any rc stdout chatter;
    // rc noise (p10k/gitstatus warnings) goes to stderr, which we discard.
    let shell = detect_login_shell();
    let script = "printf '\\0__TB_OAT_S__\\0%s\\0__TB_OAT_E__\\0' \"$CLAUDE_CODE_OAUTH_TOKEN\"";
    let future = tokio::process::Command::new(&shell)
        .args(["-l", "-i", "-c", script])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // On the 5s timeout the future is dropped; kill the child so a hanging rc
        // (e.g. a blocking prompt) doesn't leave an orphaned login shell running.
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(std::time::Duration::from_secs(5), future)
        .await
        .ok()?
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let start_marker = "\0__TB_OAT_S__\0";
    let end_marker = "\0__TB_OAT_E__\0";
    let start = stdout.find(start_marker)? + start_marker.len();
    let rest = &stdout[start..];
    let end = rest.find(end_marker)?;
    let token = rest[..end].trim().to_string();
    (!token.is_empty()).then_some(token)
}

#[cfg(not(target_os = "macos"))]
async fn harvest_shell_env_token_uncached() -> Option<String> {
    None
}

/// Resolve the user's login shell for the harvest. `$SHELL` is usually unset for
/// a launchd-spawned GUI app, so fall back to Directory Services.
#[cfg(target_os = "macos")]
pub(crate) fn detect_login_shell() -> String {
    if let Ok(shell) = std::env::var("SHELL") {
        let shell = shell.trim();
        if !shell.is_empty() {
            return shell.to_string();
        }
    }
    if let Some(user) = current_username() {
        if let Ok(output) = std::process::Command::new("/usr/bin/dscl")
            .args([".", "-read", &format!("/Users/{}", user), "UserShell"])
            .output()
        {
            if output.status.success() {
                if let Ok(text) = String::from_utf8(output.stdout) {
                    // "UserShell: /bin/zsh"
                    if let Some(path) = text.split_whitespace().nth(1) {
                        if !path.is_empty() {
                            return path.to_string();
                        }
                    }
                }
            }
        }
    }
    "/bin/zsh".to_string()
}

#[cfg(target_os = "macos")]
fn current_username() -> Option<String> {
    if let Ok(user) = std::env::var("USER") {
        let user = user.trim();
        if !user.is_empty() {
            return Some(user.to_string());
        }
    }
    let output = std::process::Command::new("/usr/bin/id")
        .arg("-un")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let user = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!user.is_empty()).then_some(user)
}

/// B — a RAW setup-token stored in the `tokenbar-claude-oauth-token` Keychain
/// service. Works regardless of launch method (unlike the env var), which is why
/// it's the reliable fallback for a Finder/login-item GUI app.
#[cfg(target_os = "macos")]
fn load_claude_raw_token_from_keychain() -> Result<Option<String>, String> {
    let output = std::process::Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            CLAUDE_RAW_TOKEN_KEYCHAIN_SERVICE,
            "-w",
        ])
        .output()
        .map_err(|_| CLAUDE_SETUP_KEYCHAIN_SPAWN_ERROR.to_string())?;
    claude_raw_token_output(output.status.code(), output.stdout)
}

#[cfg(not(target_os = "macos"))]
fn load_claude_raw_token_from_keychain() -> Result<Option<String>, String> {
    Ok(None)
}

async fn refresh_codex_credentials(
    auth_path: &Path,
) -> Result<(CodexCredentials, ProviderCacheBinding), ProviderFetchFailure> {
    let refresh = agent_account_scope::begin_refresh("codex").map_err(|_| {
        ProviderFetchFailure::terminal("Codex credential refresh lock is unavailable.")
    })?;
    refresh_codex_credentials_with(
        auth_path,
        &refresh,
        request_codex_refresh,
        save_codex_credentials,
        |_| Ok(()),
    )
    .await
}

async fn request_codex_refresh(
    refresh_token: String,
    attempt_binding: ProviderCacheBinding,
) -> Result<Value, ProviderFetchFailure> {
    let client = provider_http_client_builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|_| {
            ProviderFetchFailure::terminal("Codex refresh client could not be created.")
        })?;
    let body = serde_json::json!({
        "client_id": CODEX_CLIENT_ID,
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "scope": "openid profile email"
    });
    let response = client
        .post(CODEX_REFRESH_URL)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|error| {
            ProviderFetchFailure::from_send_error(
                "Codex token refresh failed. Retrying automatically.",
                Some(attempt_binding.clone()),
                &error,
            )
        })?;
    let status = response.status().as_u16();
    let body = read_response_body(status, false, || async {
        response.text().await.map_err(|error| {
            TransportErrorFacts::from_reqwest(&error, TransportPhase::ResponseBody)
        })
    })
    .await
    .map_err(|failure| match failure {
        ResponseReadFailure::Transient(diagnostic) => ProviderFetchFailure::transient(
            "Codex token refresh failed. Retrying automatically.",
            Some(attempt_binding),
            diagnostic,
        ),
        ResponseReadFailure::Terminal(_) => ProviderFetchFailure::terminal(
            "Codex OAuth refresh failed. Run `codex` to log in again.",
        ),
    })?;
    serde_json::from_str(&body).map_err(|_| {
        ProviderFetchFailure::terminal("Codex OAuth refresh response could not be decoded.")
    })
}

fn resolve_codex_cache_binding_with<R: RefreshScopeTransaction + ?Sized>(
    credentials: &CodexCredentials,
    refresh: &R,
) -> Result<ProviderCacheBinding, AccountScopeError> {
    let primary = refresh.resolve_current(
        credentials.scope_slot.semantic_source,
        &credentials.scope_slot.canonical_location,
        credentials.scope_marker(),
    )?;
    let corroborating = credentials
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|account_id| {
            agent_account_scope::resolve_authoritative(
                "codex",
                AuthoritativeIdKind::OpaqueId,
                account_id,
            )
        })
        .transpose()?;
    Ok(ProviderCacheBinding::new(primary, corroborating))
}

async fn refresh_codex_credentials_with<R, Request, RequestFuture, Save, Checkpoint>(
    auth_path: &Path,
    refresh: &R,
    request: Request,
    save: Save,
    mut checkpoint: Checkpoint,
) -> Result<(CodexCredentials, ProviderCacheBinding), ProviderFetchFailure>
where
    R: RefreshScopeTransaction + ?Sized,
    Request: FnOnce(String, ProviderCacheBinding) -> RequestFuture,
    RequestFuture: std::future::Future<Output = Result<Value, ProviderFetchFailure>>,
    Save: FnOnce(&CodexCredentials) -> Result<CodexCredentialWriteReceipt, String>,
    Checkpoint: FnMut(RefreshCheckpoint) -> Result<(), ProviderFetchFailure>,
{
    let credentials =
        load_codex_credentials_from(auth_path).map_err(ProviderFetchFailure::terminal)?;
    checkpoint(RefreshCheckpoint::Reloaded)?;
    let pre_binding = resolve_codex_cache_binding_with(&credentials, refresh).map_err(|_| {
        ProviderFetchFailure::terminal("Codex account identity could not be verified.")
    })?;
    if !codex_credentials_needs_refresh(&credentials.access_token, credentials.last_refresh) {
        return Ok((credentials, pre_binding));
    }

    let refresh_token = credentials
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| ProviderFetchFailure::terminal("Codex auth.json has no refresh token."))?
        .to_string();
    let old_marker = credentials.scope_marker().to_vec();
    let json = request(refresh_token, pre_binding.clone()).await?;
    checkpoint(RefreshCheckpoint::NetworkReturned)?;

    let response = json.as_object().ok_or_else(|| {
        ProviderFetchFailure::terminal("Codex OAuth refresh response was not a JSON object.")
    })?;
    let access_token = string_key(response, "access_token", "accessToken").ok_or_else(|| {
        ProviderFetchFailure::terminal(
            "Codex OAuth refresh response contained no usable access token.",
        )
    })?;
    let refreshed = CodexCredentials {
        access_token,
        refresh_token: string_key(response, "refresh_token", "refreshToken")
            .or(credentials.refresh_token),
        id_token: string_key(response, "id_token", "idToken").or(credentials.id_token),
        account_id: credentials.account_id,
        last_refresh: Some(Utc::now()),
        auth_path: credentials.auth_path,
        raw_json: credentials.raw_json,
        scope_slot: credentials.scope_slot,
    };
    let write_receipt = save(&refreshed).map_err(|_| {
        ProviderFetchFailure::terminal("Codex refreshed credentials could not be saved.")
    })?;
    checkpoint(RefreshCheckpoint::CredentialsPersisted)?;
    let post_primary = match refresh.transfer(
        refreshed.scope_slot.semantic_source,
        &refreshed.scope_slot.canonical_location,
        &old_marker,
        refreshed.scope_marker(),
    ) {
        Ok(account_scope) => account_scope,
        Err(_) => {
            let _ = rollback_codex_credentials_if_unchanged(&write_receipt);
            return Err(ProviderFetchFailure::terminal(
                "Codex credential lineage could not be preserved.",
            ));
        }
    };
    checkpoint(RefreshCheckpoint::MetadataHandled)?;
    // The account ID is unchanged by refresh and was already verified in the
    // pre-request binding. Reuse it instead of performing a second fallible
    // metadata resolution after credentials and lineage are durable.
    let post_binding = ProviderCacheBinding::new(post_primary, pre_binding.corroborating);
    Ok((refreshed, post_binding))
}

async fn refresh_claude_credentials(
    original: &ClaudeCredentials,
) -> Result<
    (
        ClaudeCredentials,
        AccountScope,
        Option<ProviderCacheBinding>,
    ),
    ProviderFetchFailure,
> {
    with_claude_refresh_gate(async {
        let refresh = agent_account_scope::begin_refresh("claude").map_err(|_| {
            ProviderFetchFailure::terminal("Claude credential refresh lock is unavailable.")
        })?;
        refresh_claude_credentials_with(
            original,
            &refresh,
            reload_claude_credentials,
            request_claude_refresh,
            validate_claude_refresh_target,
            save_claude_credentials,
            |_| Ok(()),
        )
        .await
    })
    .await
}

/// Every Claude account of one publication runs on the same `LocalSet`
/// thread (`fetch_claude_accounts` → `join_local_ordered`), and
/// `begin_refresh("claude")` holds a blocking `std::sync::Mutex` across the
/// refresh request. A second expired account reaching that lock would block
/// the only thread while the first awaits its response, and the publication
/// would never return. Waiting here yields instead.
static CLAUDE_REFRESH_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn with_claude_refresh_gate<F: Future>(refresh: F) -> F::Output {
    let _gate = CLAUDE_REFRESH_GATE.lock().await;
    refresh.await
}

async fn request_claude_refresh(
    refresh_token: String,
    attempt_binding: ProviderCacheBinding,
) -> Result<ClaudeRefreshResponse, ProviderFetchFailure> {
    request_claude_refresh_at(CLAUDE_REFRESH_URL, refresh_token, attempt_binding).await
}

/// No redirects: the default policy would send the refresh token again to
/// whatever `Location` a 307 or 308 names.
async fn request_claude_refresh_at(
    url: &str,
    refresh_token: String,
    attempt_binding: ProviderCacheBinding,
) -> Result<ClaudeRefreshResponse, ProviderFetchFailure> {
    let client = provider_http_client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|_| {
            ProviderFetchFailure::terminal("Claude refresh client could not be created.")
        })?;
    let response = client
        .post(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(form_urlencoded(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh_token),
            ("client_id", CLAUDE_CLIENT_ID),
        ]))
        .send()
        .await
        .map_err(|error| {
            ProviderFetchFailure::from_send_error(
                "Claude OAuth refresh failed. Retrying automatically.",
                Some(attempt_binding.clone()),
                &error,
            )
        })?;
    let status = response.status().as_u16();
    let body = read_response_body(status, false, || async {
        response.text().await.map_err(|error| {
            TransportErrorFacts::from_reqwest(&error, TransportPhase::ResponseBody)
        })
    })
    .await
    .map_err(|failure| match failure {
        ResponseReadFailure::Transient(diagnostic) => ProviderFetchFailure::transient(
            "Claude OAuth refresh failed. Retrying automatically.",
            Some(attempt_binding),
            diagnostic,
        ),
        ResponseReadFailure::Terminal(_) => ProviderFetchFailure::terminal(
            "Claude OAuth refresh failed. Run `claude` to re-authenticate.",
        ),
    })?;
    serde_json::from_str(&body).map_err(|_| {
        ProviderFetchFailure::terminal("Claude OAuth refresh response could not be decoded.")
    })
}

async fn refresh_claude_credentials_with<
    R,
    Reload,
    Request,
    RequestFuture,
    Preflight,
    Save,
    Checkpoint,
>(
    original: &ClaudeCredentials,
    refresh: &R,
    reload: Reload,
    request: Request,
    preflight: Preflight,
    save: Save,
    mut checkpoint: Checkpoint,
) -> Result<
    (
        ClaudeCredentials,
        AccountScope,
        Option<ProviderCacheBinding>,
    ),
    ProviderFetchFailure,
>
where
    R: RefreshScopeTransaction + ?Sized,
    Reload: FnOnce(&ClaudeCredentials) -> Result<ClaudeCredentials, String>,
    Request: FnOnce(String, ProviderCacheBinding) -> RequestFuture,
    RequestFuture:
        std::future::Future<Output = Result<ClaudeRefreshResponse, ProviderFetchFailure>>,
    Preflight: FnOnce(&ClaudeCredentials) -> Result<(), RefreshTargetError>,
    Save: FnOnce(&ClaudeCredentials) -> Result<(), RefreshTargetError>,
    Checkpoint: FnMut(RefreshCheckpoint) -> Result<(), ProviderFetchFailure>,
{
    let credentials = reload(original).map_err(ProviderFetchFailure::terminal)?;
    checkpoint(RefreshCheckpoint::Reloaded)?;
    let marker = credentials.scope_marker().ok_or_else(|| {
        ProviderFetchFailure::terminal("Claude credential has no trusted account marker.")
    })?;
    let pre_scope = refresh
        .resolve_current(
            credentials.scope_slot.semantic_source,
            &credentials.scope_slot.canonical_location,
            marker,
        )
        .map_err(|_| {
            ProviderFetchFailure::terminal("Claude account identity could not be verified.")
        })?;
    let pre_binding = ProviderCacheBinding::primary(pre_scope.clone());
    if !claude_credentials_expired(&credentials) {
        return Ok((credentials, pre_scope, Some(pre_binding)));
    }

    let refresh_token = credentials
        .refresh_token
        .as_deref()
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            ProviderFetchFailure::terminal(
                "Claude OAuth token is expired and has no refresh token. Run `claude`.",
            )
        })?
        .to_string();
    let old_marker = refresh_token.as_bytes().to_vec();
    let token_response = request(refresh_token, pre_binding).await?;
    checkpoint(RefreshCheckpoint::NetworkReturned)?;
    let access_token = token_response.access_token.trim();
    if access_token.is_empty() {
        return Err(ProviderFetchFailure::terminal(
            "Claude OAuth refresh response has no access token.",
        ));
    }
    let refreshed = ClaudeCredentials {
        access_token: access_token.to_string(),
        refresh_token: token_response
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string)
            .or_else(|| credentials.refresh_token.clone()),
        expires_at: Some(Utc::now() + chrono::Duration::seconds(token_response.expires_in)),
        scopes: credentials.scopes.clone(),
        rate_limit_tier: credentials.rate_limit_tier.clone(),
        subscription_type: credentials.subscription_type.clone(),
        source: credentials.source,
        raw_root: credentials.raw_root.clone(),
        keychain_account: credentials.keychain_account.clone(),
        scope_slot: credentials.scope_slot.clone(),
    };
    let new_marker = refreshed.scope_marker().ok_or_else(|| {
        ProviderFetchFailure::terminal("Claude refreshed credential has no trusted marker.")
    })?;
    preflight(&credentials).map_err(claude_refresh_target_failure)?;
    let scope = refresh
        .transfer(
            refreshed.scope_slot.semantic_source,
            &refreshed.scope_slot.canonical_location,
            &old_marker,
            new_marker,
        )
        .map_err(|_| {
            ProviderFetchFailure::terminal("Claude credential lineage could not be preserved.")
        })?;
    checkpoint(RefreshCheckpoint::MetadataHandled)?;
    let save_result = save(&refreshed);
    checkpoint(RefreshCheckpoint::CredentialsPersisted)?;
    let cache_binding = match save_result {
        Ok(()) => Some(ProviderCacheBinding::primary(
            refresh
                .resolve_current(
                    refreshed.scope_slot.semantic_source,
                    &refreshed.scope_slot.canonical_location,
                    new_marker,
                )
                .map_err(|_| {
                    ProviderFetchFailure::terminal(
                        "Claude account identity could not be verified after refresh.",
                    )
                })?,
        )),
        Err(error) if error.is_persistence() => None,
        Err(error) => return Err(claude_refresh_target_failure(error)),
    };
    Ok((refreshed, scope, cache_binding))
}

fn reload_claude_credentials(original: &ClaudeCredentials) -> Result<ClaudeCredentials, String> {
    match original.source {
        ClaudeCredentialSource::Keychain => reload_claude_keychain_credentials_with(
            original,
            claude_keychain_account,
            |service, account| load_claude_credentials_from_keychain_item(service, Some(account)),
        ),
        ClaudeCredentialSource::File => {
            let raw = fs::read_to_string(claude_credentials_path())
                .map_err(|e| format!("reload Claude credentials file: {e}"))?;
            parse_claude_credentials_data(&raw, ClaudeCredentialSource::File)
        }
        ClaudeCredentialSource::Environment => {
            Err("Claude environment credentials cannot be refreshed in place.".to_string())
        }
    }
}

/// Reload a Keychain credential from the exact item it came from. An isolated
/// config directory's item is not the primary's, and reading the primary's
/// here would rotate it under this account's identity.
fn reload_claude_keychain_credentials_with<Account, Item>(
    original: &ClaudeCredentials,
    account_of: Account,
    item: Item,
) -> Result<ClaudeCredentials, String>
where
    Account: FnOnce(&str) -> Option<String>,
    Item: FnOnce(&str, &str) -> Result<Option<String>, String>,
{
    let service = claude_keychain_service_of(original);
    let account = account_of(service).ok_or_else(|| {
        "Claude Keychain account could not be captured during refresh.".to_string()
    })?;
    let raw = item(service, &account)?
        .ok_or_else(|| "Claude Keychain credentials disappeared during refresh.".to_string())?;
    let mut credentials = parse_claude_credentials_data(&raw, ClaudeCredentialSource::Keychain)?;
    credentials.keychain_account = Some(account);
    // `parse_claude_credentials_data` names the primary's slot; an isolated
    // directory's credential keeps its own so lineage and write-back stay on
    // this item.
    if original.scope_slot.semantic_source == CLAUDE_CONFIG_DIR_KEYCHAIN_SOURCE {
        credentials.scope_slot = original.scope_slot.clone();
    }
    Ok(credentials)
}

fn claude_refresh_target_failure(error: RefreshTargetError) -> ProviderFetchFailure {
    let display = match error {
        RefreshTargetError::TargetMissing => "Claude credential target disappeared during refresh.",
        RefreshTargetError::TargetChanged => "Claude credential target changed during refresh.",
        RefreshTargetError::TargetMalformed => {
            "Claude credential target became malformed during refresh."
        }
        RefreshTargetError::TargetUnverified => {
            "Claude credential target could not be verified during refresh."
        }
        RefreshTargetError::Persistence => "Claude refreshed credential could not be persisted.",
    };
    ProviderFetchFailure::terminal(display)
}

fn validate_claude_refresh_target(
    credentials: &ClaudeCredentials,
) -> Result<(), RefreshTargetError> {
    match credentials.source {
        ClaudeCredentialSource::Keychain => validate_claude_keychain_target(credentials),
        ClaudeCredentialSource::File => {
            validate_claude_credentials_file(credentials, &claude_credentials_path())
        }
        ClaudeCredentialSource::Environment => Err(RefreshTargetError::TargetUnverified),
    }
}

/// Merge the rotated access/refresh tokens back into the credentials store they
/// came from, preserving every other field the Claude CLI wrote.
fn save_claude_credentials(credentials: &ClaudeCredentials) -> Result<(), RefreshTargetError> {
    match credentials.source {
        ClaudeCredentialSource::Keychain => save_claude_credentials_to_keychain(credentials),
        ClaudeCredentialSource::File => {
            save_claude_credentials_to_file(credentials, &claude_credentials_path())
        }
        ClaudeCredentialSource::Environment => Err(RefreshTargetError::TargetUnverified),
    }
}

fn read_claude_credentials_target(path: &Path) -> Result<String, RefreshTargetError> {
    let bytes = fs::read(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            RefreshTargetError::TargetMissing
        } else {
            RefreshTargetError::TargetUnverified
        }
    })?;
    String::from_utf8(bytes).map_err(|_| RefreshTargetError::TargetMalformed)
}

fn validate_claude_credentials_file(
    credentials: &ClaudeCredentials,
    path: &Path,
) -> Result<(), RefreshTargetError> {
    let current_raw = read_claude_credentials_target(path)?;
    claude_current_target_root(credentials, &current_raw).map(|_| ())
}

fn save_claude_credentials_to_file(
    credentials: &ClaudeCredentials,
    path: &Path,
) -> Result<(), RefreshTargetError> {
    save_claude_credentials_to_file_with(credentials, path, atomic_write)
}

fn save_claude_credentials_to_file_with<Write>(
    credentials: &ClaudeCredentials,
    path: &Path,
    write: Write,
) -> Result<(), RefreshTargetError>
where
    Write: FnOnce(&Path, &str) -> Result<(), String>,
{
    let current_raw = read_claude_credentials_target(path)?;
    let data = merge_claude_credentials_json(credentials, &current_raw)?;
    write(path, &data).map_err(|_| RefreshTargetError::Persistence)
}

/// Replace `path` atomically: write a sibling temp file, then rename over the
/// target. A crash or partial write leaves the original credentials intact
/// rather than a truncated file that would break both Syrtis and the Claude
/// CLI (the rename is atomic within one filesystem).
fn atomic_write(path: &Path, data: &str) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| {
        format!(
            "credentials path {} has no parent directory",
            path.display()
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| format!("create {}: {}", parent.display(), e))?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("credentials");
    // Per-write-unique temp name (pid + a monotonic seq). The O_EXCL open below
    // must never collide with an orphan a crashed earlier write left at a fixed
    // path, or every later write-back in this long-lived process would fail with
    // AlreadyExists and silently stop persisting rotated tokens.
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(".{}.tmp.{}.{}", file_name, std::process::id(), seq));

    // Stage into the temp, fsync it, then atomically replace the target. Create with
    // O_EXCL + 0600 up front: the mode-at-creation closes the umask-default
    // window a write-then-chmod leaves the secret readable in, and O_EXCL
    // refuses to follow a symlink pre-seeded at the temp path.
    let staged = (|| -> Result<(), String> {
        use std::io::Write as _;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|e| format!("create {}: {}", tmp.display(), e))?;
        file.write_all(data.as_bytes())
            .map_err(|e| format!("write {}: {}", tmp.display(), e))?;
        // Flush data to disk before the rename so a power loss can't leave the
        // renamed file pointing at never-written blocks — the crash-safety this
        // function's doc-comment promises.
        file.sync_all()
            .map_err(|e| format!("sync {}: {}", tmp.display(), e))
    })();
    // Any failure after the temp exists removes it, so a transient write error
    // can't strand an orphan that wedges the next write.
    if let Err(error) = staged {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = tokscale_core::fs_atomic::replace_file(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("replace {}: {}", path.display(), error));
    }
    // Persist the rename itself so it survives a power loss right afterward.
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn claude_oauth_is_explicit_logout(oauth: &serde_json::Map<String, Value>) -> bool {
    oauth.contains_key("refreshToken")
        && match oauth.get("accessToken") {
            None | Some(Value::Null) => true,
            Some(Value::String(token)) => token.trim().is_empty(),
            _ => false,
        }
}

fn claude_current_target_root(
    credentials: &ClaudeCredentials,
    current_raw: &str,
) -> Result<Value, RefreshTargetError> {
    let current_root: Value =
        serde_json::from_str(current_raw).map_err(|_| RefreshTargetError::TargetMalformed)?;
    let current_object = current_root
        .as_object()
        .ok_or(RefreshTargetError::TargetMalformed)?;
    let current_oauth = match current_object.get("claudeAiOauth") {
        None | Some(Value::Null) => return Err(RefreshTargetError::TargetMissing),
        Some(Value::Object(oauth)) => oauth,
        Some(_) => return Err(RefreshTargetError::TargetMalformed),
    };
    if claude_oauth_is_explicit_logout(current_oauth) {
        return Err(RefreshTargetError::TargetMissing);
    }
    let parsed: ClaudeCredentialsOauth =
        serde_json::from_value(Value::Object(current_oauth.clone()))
            .map_err(|_| RefreshTargetError::TargetMalformed)?;
    let access_valid = parsed
        .access_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty());
    let refresh_valid = parsed
        .refresh_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty());
    if !access_valid || !refresh_valid {
        return Err(RefreshTargetError::TargetMalformed);
    }
    let expected_oauth = credentials
        .raw_root
        .as_ref()
        .and_then(|root| root.get("claudeAiOauth"))
        .and_then(Value::as_object)
        .ok_or(RefreshTargetError::TargetUnverified)?;
    if current_oauth != expected_oauth {
        return Err(RefreshTargetError::TargetChanged);
    }
    Ok(current_root)
}

fn encode_refreshed_claude_root(
    credentials: &ClaudeCredentials,
    mut current_root: Value,
) -> Result<String, RefreshTargetError> {
    let oauth = current_root
        .get_mut("claudeAiOauth")
        .and_then(Value::as_object_mut)
        .ok_or(RefreshTargetError::TargetMalformed)?;
    oauth.insert(
        "accessToken".to_string(),
        Value::String(credentials.access_token.clone()),
    );
    if let Some(refresh) = &credentials.refresh_token {
        oauth.insert("refreshToken".to_string(), Value::String(refresh.clone()));
    }
    if let Some(expires_at) = credentials.expires_at {
        oauth.insert(
            "expiresAt".to_string(),
            Value::Number(expires_at.timestamp_millis().into()),
        );
    }
    serde_json::to_string(&current_root).map_err(|_| RefreshTargetError::Persistence)
}

/// Merge rotated tokens into the current credentials JSON only when the
/// `claudeAiOauth` object still matches the one captured at refresh reload.
/// Top-level siblings come from `current_raw`, so unrelated concurrent writes
/// survive. Pure so both file and Keychain decisions are fixture-testable.
fn merge_claude_credentials_json(
    credentials: &ClaudeCredentials,
    current_raw: &str,
) -> Result<String, RefreshTargetError> {
    let current_root = claude_current_target_root(credentials, current_raw)?;
    encode_refreshed_claude_root(credentials, current_root)
}

fn claude_keychain_target<'a>(
    credentials: &'a ClaudeCredentials,
    current_account: Result<Option<&str>, ()>,
    current_raw: Result<Option<&str>, ()>,
) -> Result<(&'a str, Value), RefreshTargetError> {
    let captured_account = credentials
        .keychain_account
        .as_deref()
        .ok_or(RefreshTargetError::TargetUnverified)?;
    let current_raw = current_raw
        .map_err(|_| RefreshTargetError::TargetUnverified)?
        .ok_or(RefreshTargetError::TargetMissing)?;
    let current_root = claude_current_target_root(credentials, current_raw)?;
    let current_account = current_account
        .map_err(|_| RefreshTargetError::TargetUnverified)?
        .ok_or(RefreshTargetError::TargetUnverified)?;
    if current_account != captured_account {
        return Err(RefreshTargetError::TargetChanged);
    }
    Ok((captured_account, current_root))
}

fn claude_keychain_target_with<'a, Account, Item>(
    credentials: &'a ClaudeCredentials,
    current_account: Account,
    current_item: Item,
) -> Result<(&'a str, Value), RefreshTargetError>
where
    Account: FnOnce() -> Result<Option<String>, ()>,
    Item: FnOnce(&str) -> Result<Option<String>, ()>,
{
    let captured_account = credentials
        .keychain_account
        .as_deref()
        .ok_or(RefreshTargetError::TargetUnverified)?;
    // Read the exact captured item first so its disappearance remains
    // TargetMissing even when the account query can no longer find any item.
    let current_raw = current_item(captured_account);
    let current_account = current_account();
    claude_keychain_target(
        credentials,
        current_account
            .as_ref()
            .map(|value| value.as_deref())
            .map_err(|_| ()),
        current_raw
            .as_ref()
            .map(|value| value.as_deref())
            .map_err(|_| ()),
    )
}

fn validate_claude_keychain_target(
    credentials: &ClaudeCredentials,
) -> Result<(), RefreshTargetError> {
    let service = claude_keychain_service_of(credentials);
    claude_keychain_target_with(
        credentials,
        || Ok(claude_keychain_account(service)),
        |captured_account| {
            load_claude_credentials_from_keychain_item(service, Some(captured_account))
                .map_err(|_| ())
        },
    )
    .map(|_| ())
}

fn prepare_claude_keychain_write_with<'a, Account, Item>(
    credentials: &'a ClaudeCredentials,
    current_account: Account,
    current_item: Item,
) -> Result<(&'a str, String), RefreshTargetError>
where
    Account: FnOnce() -> Result<Option<String>, ()>,
    Item: FnOnce(&str) -> Result<Option<String>, ()>,
{
    let (captured_account, current_root) =
        claude_keychain_target_with(credentials, current_account, current_item)?;
    let data = encode_refreshed_claude_root(credentials, current_root)?;
    Ok((captured_account, data))
}

#[cfg(target_os = "macos")]
fn save_claude_credentials_to_keychain(
    credentials: &ClaudeCredentials,
) -> Result<(), RefreshTargetError> {
    let service = claude_keychain_service_of(credentials);
    let (account, data) = prepare_claude_keychain_write_with(
        credentials,
        || Ok(claude_keychain_account(service)),
        |captured_account| {
            load_claude_credentials_from_keychain_item(service, Some(captured_account))
                .map_err(|_| ())
        },
    )?;

    // NOTE: security(1) has no compare-and-swap operation. The exact-item read,
    // account guard, and target comparison close the network-wait race and the
    // write always stays pinned to the captured account. A same-item mutation
    // between this check and `-U` remains the existing CLI platform limitation.
    // `-w <data>` also puts the JSON on argv briefly; the item is already
    // same-user-readable while the Keychain is unlocked. Move to SecItem only if
    // either platform assumption changes.
    let status = std::process::Command::new("/usr/bin/security")
        .args([
            "add-generic-password",
            "-U",
            "-s",
            service,
            "-a",
            account,
            "-w",
            &data,
        ])
        .status()
        .map_err(|_| RefreshTargetError::Persistence)?;
    if !status.success() {
        return Err(RefreshTargetError::Persistence);
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn save_claude_credentials_to_keychain(
    _credentials: &ClaudeCredentials,
) -> Result<(), RefreshTargetError> {
    Err(RefreshTargetError::TargetUnverified)
}

/// Read the account name `service`'s Claude Keychain item is stored under so
/// the write-back updates that same item instead of creating a duplicate.
#[cfg(target_os = "macos")]
fn claude_keychain_account(service: &str) -> Option<String> {
    let output = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // Attribute line looks like: `    "acct"<blob>="alice"`
    for line in text.lines() {
        let line = line.trim_start();
        if let Some(rest) = line.strip_prefix("\"acct\"") {
            if let Some(eq) = rest.find('=') {
                let value = rest[eq + 1..].trim();
                // security renders a non-printable acct as `0x<hex>  "ascii"`;
                // the string-scrape can't recover the real bytes, so treat it as
                // unresolved (fail closed) rather than returning a corrupt
                // account that `add-generic-password -U` would spawn a duplicate
                // "Claude Code-credentials" item under.
                if value.starts_with("0x") {
                    return None;
                }
                let value = value.trim_matches('"');
                if !value.is_empty() && value != "<NULL>" {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn claude_keychain_account(_service: &str) -> Option<String> {
    None
}

fn save_codex_credentials(
    credentials: &CodexCredentials,
) -> Result<CodexCredentialWriteReceipt, String> {
    let expected_tokens = credentials
        .raw_json
        .get("tokens")
        .ok_or_else(|| "Codex tokens missing from the loaded credentials.".to_string())?;
    let mut raw = load_codex_credentials_from(&credentials.auth_path)
        .map_err(|e| format!("reload Codex auth.json before saving: {}", e))?
        .raw_json;
    let current_tokens = raw
        .get("tokens")
        .ok_or_else(|| "Codex tokens disappeared before saving.".to_string())?;
    if current_tokens != expected_tokens {
        return Err("Codex tokens changed during refresh.".to_string());
    }
    let previous_root = raw.clone();
    let tokens = raw
        .get_mut("tokens")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "Codex tokens are not an object while saving.".to_string())?;

    tokens.insert(
        "access_token".to_string(),
        Value::String(credentials.access_token.clone()),
    );
    if let Some(refresh_token) = &credentials.refresh_token {
        tokens.insert(
            "refresh_token".to_string(),
            Value::String(refresh_token.clone()),
        );
    }
    if let Some(id_token) = &credentials.id_token {
        tokens.insert("id_token".to_string(), Value::String(id_token.clone()));
    }
    if let Some(account_id) = &credentials.account_id {
        tokens.insert("account_id".to_string(), Value::String(account_id.clone()));
    }
    raw["last_refresh"] = Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true));
    let data =
        serde_json::to_string_pretty(&raw).map_err(|e| format!("encode Codex auth.json: {}", e))?;
    atomic_write(&credentials.auth_path, &data)
        .map_err(|e| format!("save Codex auth.json: {}", e))?;
    Ok(CodexCredentialWriteReceipt {
        path: credentials.auth_path.clone(),
        previous_root,
        persisted_root: raw,
    })
}

/// Restore the pre-refresh Codex root only while this refresh still owns the
/// exact root it persisted. External Codex writers do not share Syrtis's
/// refresh lock, so the compare-to-rename interval remains a known residual
/// window rather than a filesystem compare-and-swap.
fn rollback_codex_credentials_if_unchanged(
    receipt: &CodexCredentialWriteReceipt,
) -> Result<bool, String> {
    let current_raw = fs::read_to_string(&receipt.path)
        .map_err(|e| format!("read Codex auth.json before rollback: {}", e))?;
    let current_root: Value = serde_json::from_str(&current_raw)
        .map_err(|e| format!("decode Codex auth.json before rollback: {}", e))?;
    if current_root != receipt.persisted_root {
        return Ok(false);
    }
    let previous_data = serde_json::to_string_pretty(&receipt.previous_root)
        .map_err(|e| format!("encode Codex auth.json rollback: {}", e))?;
    atomic_write(&receipt.path, &previous_data)
        .map_err(|e| format!("rollback Codex auth.json: {}", e))?;
    Ok(true)
}

#[allow(dead_code)]
fn enrich_snapshot(snapshot: &mut AgentUsageSnapshot, now: i64) {
    enrich_snapshot_with(snapshot, now, |active_keys, observations, now| {
        crate::agent_quota_history::record_observations_and_evaluate(active_keys, observations, now)
    });
}

/// The pace reason for a verified account whose history scope did not resolve.
/// See the guard in `prepare_snapshot_enrichment`.
fn history_scope_unavailable_reason(error: &AccountScopeError) -> &'static str {
    match error {
        AccountScopeError::NoTrustedEvidence | AccountScopeError::InvalidEvidence => {
            "accountScope"
        }
        _ => "history",
    }
}

struct PreparedSnapshotEnrichment {
    active_keys: Vec<SeriesKey>,
    observations: Vec<QuotaObservation>,
    mapped_indices: Vec<usize>,
}

fn prepare_snapshot_enrichment(
    snapshot: &mut AgentUsageSnapshot,
    now: i64,
) -> Option<PreparedSnapshotEnrichment> {
    let mut card_ids = HashSet::new();
    let mut window_keys = HashSet::new();
    snapshot.windows.retain(|window| {
        let card_is_unique = !card_ids.contains(&window.card_id);
        let key_is_unique = window
            .window_key
            .as_ref()
            .is_none_or(|window_key| !window_keys.contains(window_key));
        if !card_is_unique || !key_is_unique {
            return false;
        }
        card_ids.insert(window.card_id.clone());
        if let Some(window_key) = window.window_key.as_ref() {
            window_keys.insert(window_key.clone());
        }
        true
    });

    // Retained from before the history-identity split, and deliberately still
    // keyed on `account_scope`: this is the sole suppressor of durable history
    // for an identity that was never verified. `history_scope` resolves whenever
    // the installation key is readable, so re-keying this guard on it would
    // start recording per-account history for an unverified identity.
    let Ok(_account_scope) = snapshot.account_scope.as_ref() else {
        for window in &mut snapshot.windows {
            if window.window_key.is_some() {
                window.unavailable("accountScope");
            }
        }
        return None;
    };
    // A verified account can still have no history identity, for two reasons
    // that Swift must tell apart. `NoTrustedEvidence` / `InvalidEvidence` are
    // set on purpose and are permanent (a Grok Bot token with no subject; the
    // extra-Claude-account refusal in the account identity code is defensive
    // and not reached today): nothing is ever recorded, so it stays
    // `accountScope`, which Swift reads
    // as "nothing recorded" (`PaceStatus.historyKey`). Anything else is a
    // storage failure resolving the installation key; the series may already
    // hold cycles, so it is `history`, as a failed record is, and Swift keeps
    // reading it and treats the throw as a failure.
    let history_scope = match snapshot.history_scope.as_ref() {
        Ok(history_scope) => history_scope,
        Err(error) => {
            let reason = history_scope_unavailable_reason(error);
            for window in &mut snapshot.windows {
                if window.window_key.is_some() {
                    window.unavailable(reason);
                }
            }
            return None;
        }
    };
    let mut active_keys = Vec::new();
    let mut observations = Vec::new();
    let mut mapped_indices = Vec::new();

    for (index, window) in snapshot.windows.iter_mut().enumerate() {
        let Some(window_key) = window.window_key.as_deref() else {
            // The provider already classified this card as windowIdentity.
            continue;
        };
        let key = SeriesKey::new(snapshot.client_id.as_str(), history_scope, window_key);
        active_keys.push(key.clone());
        if matches!(window.pace_status.state, PaceState::Unavailable) {
            // Emission protects existing history from capacity eviction, but
            // missing reset and other typed early rejects never record a sample.
            continue;
        }
        let Some(reset_at) = window
            .resets_at
            .as_deref()
            .and_then(parse_datetime)
            .map(|reset| reset.timestamp())
        else {
            window.unavailable("invalidEvidence");
            continue;
        };
        if reset_at <= now
            || !window.used_percent.is_finite()
            || !(0.0..=100.0).contains(&window.used_percent)
        {
            window.unavailable("invalidEvidence");
            continue;
        }
        observations.push(QuotaObservation {
            key,
            reset_at: Some(reset_at),
            used_percent: window.used_percent,
            provider: window.provider_duration,
            contract: window.contract_duration,
        });
        mapped_indices.push(index);
    }

    if active_keys.is_empty() {
        return None;
    }

    Some(PreparedSnapshotEnrichment {
        active_keys,
        observations,
        mapped_indices,
    })
}

fn apply_snapshot_enrichment_result(
    snapshot: &mut AgentUsageSnapshot,
    mapped_indices: Vec<usize>,
    result: Result<Vec<BatchObservationResult>, HistoryError>,
) {
    let results = match result {
        Ok(results) if results.len() == mapped_indices.len() => results,
        Ok(_) => {
            for index in mapped_indices {
                snapshot.windows[index].unavailable("history");
            }
            return;
        }
        Err(error) => {
            let reason = if error == HistoryError::StoreCapacity {
                "storeCapacity"
            } else {
                "history"
            };
            for index in mapped_indices {
                snapshot.windows[index].unavailable(reason);
            }
            return;
        }
    };

    for (index, result) in mapped_indices.into_iter().zip(results) {
        let window = &mut snapshot.windows[index];
        match result {
            Ok((
                HistoryOutcome::Ready {
                    duration_seconds,
                    source,
                    ..
                },
                historical,
                complete_cycles,
            )) => {
                window.duration_seconds = Some(duration_seconds);
                window.duration_source = Some(source);
                window.window_minutes = Some(duration_seconds / 60);
                match historical {
                    Some(pace) if historical_pace_is_coherent(&pace) => {
                        window.pace_status = PaceStatusPayload {
                            state: PaceState::Available,
                            window_key: window.window_key.clone(),
                            duration_seconds: Some(duration_seconds),
                            duration_source: Some(source),
                            complete_cycles,
                            reason: None,
                        };
                        window.historical_pace = Some(historical_pace_payload(pace));
                    }
                    Some(_) => {
                        window.unavailable("history");
                    }
                    None => {
                        window.pace_status = PaceStatusPayload {
                            state: PaceState::LearningHistory,
                            window_key: window.window_key.clone(),
                            duration_seconds: Some(duration_seconds),
                            duration_source: Some(source),
                            complete_cycles,
                            reason: None,
                        };
                        window.historical_pace = None;
                    }
                }
            }
            Ok((HistoryOutcome::LearningDuration, None, _)) => {
                window.duration_seconds = None;
                window.duration_source = Some(DurationSource::Observed);
                window.window_minutes = None;
                window.pace_status = PaceStatusPayload {
                    state: PaceState::LearningDuration,
                    window_key: window.window_key.clone(),
                    duration_seconds: None,
                    duration_source: Some(DurationSource::Observed),
                    complete_cycles: 0,
                    reason: None,
                };
                window.historical_pace = None;
            }
            Ok((HistoryOutcome::Unavailable(reason), _, _)) => {
                window.unavailable(duration_unavailable_reason(reason));
            }
            Err(error) => {
                window.unavailable(if error == HistoryError::StoreCapacity {
                    "storeCapacity"
                } else {
                    "history"
                });
            }
            Ok((HistoryOutcome::LearningDuration, Some(_), _)) => {
                window.unavailable("history");
            }
        }
    }
}

#[allow(dead_code)]
pub(crate) fn enrich_snapshot_with<F>(snapshot: &mut AgentUsageSnapshot, now: i64, mut record: F)
where
    F: FnMut(
        &[SeriesKey],
        &[QuotaObservation],
        i64,
    ) -> Result<Vec<BatchObservationResult>, HistoryError>,
{
    let Some(prepared) = prepare_snapshot_enrichment(snapshot, now) else {
        return;
    };
    let result = record(&prepared.active_keys, &prepared.observations, now);
    apply_snapshot_enrichment_result(snapshot, prepared.mapped_indices, result);
}

fn duration_unavailable_reason(reason: DurationUnavailableReason) -> &'static str {
    match reason {
        DurationUnavailableReason::MissingReset => "missingReset",
        DurationUnavailableReason::InvalidEvidence => "invalidEvidence",
    }
}

fn historical_pace_is_coherent(pace: &HistoricalPace) -> bool {
    pace.expected_percent.is_finite()
        && (0.0..=100.0).contains(&pace.expected_percent)
        && pace
            .eta_seconds
            .is_none_or(|eta| eta.is_finite() && eta >= 0.0)
        && pace
            .run_out_probability
            .is_none_or(|probability| probability.is_finite() && (0.0..=1.0).contains(&probability))
        && (pace.eta_seconds.is_none() == pace.will_last_to_reset)
}

fn historical_pace_payload(pace: HistoricalPace) -> HistoricalPacePayload {
    HistoricalPacePayload {
        expected_used_percent: pace.expected_percent,
        eta_seconds: pace.eta_seconds,
        will_last_to_reset: pace.will_last_to_reset,
        run_out_probability: pace.run_out_probability,
    }
}

fn codex_windows(
    rate_limit: Option<&CodexRateLimit>,
    additional_rate_limits: Option<&[CodexAdditionalRateLimit]>,
    now: DateTime<Utc>,
) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    let mut emitted_card_ids = HashSet::new();
    if let Some(rate_limit) = rate_limit {
        let mut main = [
            ("primary", rate_limit.primary_window.clone()),
            ("secondary", rate_limit.secondary_window.clone()),
        ];
        main.sort_by_key(|(_, window)| {
            window
                .as_ref()
                .map_or(2, |window| match window.limit_window_seconds {
                    18_000 => 0,
                    604_800 => 1,
                    _ => 2,
                })
        });
        for (slot, window) in main
            .into_iter()
            .filter_map(|(slot, window)| window.map(|window| (slot, window)))
        {
            let semantic = match window.limit_window_seconds {
                18_000 => Some(("Session", "main.session.v1")),
                604_800 => Some(("Weekly", "main.weekly.v1")),
                _ => None,
            };
            let (label, window_key) = semantic.unwrap_or(("Unknown", ""));
            let card_id = if window_key.is_empty() {
                format!("row.main.{slot}.v1")
            } else {
                window_key.to_string()
            };
            let Some(mapped) = map_window_with_identity(
                label,
                window,
                now,
                card_id.clone(),
                (!window_key.is_empty()).then(|| window_key.to_string()),
            ) else {
                continue;
            };
            if !emitted_card_ids.insert(card_id) {
                continue;
            }
            windows.push(mapped);
        }
    }

    let mut anonymous_slots = HashSet::new();
    for extra in additional_rate_limits.unwrap_or(&[]) {
        let source = additional_limit_source(extra);
        let digest = source.map(sha256_hex);
        let Some(rate_limit) = extra.rate_limit.as_ref() else {
            continue;
        };
        for (slot, window) in [
            ("primary", rate_limit.primary_window.clone()),
            ("secondary", rate_limit.secondary_window.clone()),
        ]
        .into_iter()
        .filter_map(|(slot, window)| window.map(|window| (slot, window)))
        {
            let Some(digest) = digest.as_deref() else {
                let Some(mapped) = map_window_with_identity(
                    "Unknown",
                    window,
                    now,
                    format!("row.additional.unknown.{slot}.v1"),
                    None,
                ) else {
                    continue;
                };
                if anonymous_slots.insert(slot) {
                    windows.push(mapped);
                }
                continue;
            };
            let label = additional_limit_label(extra);
            let window_key = format!("additional.{digest}.{slot}.v1");
            let Some(mapped) = map_window_with_identity(
                &label,
                window,
                now,
                window_key.clone(),
                Some(window_key.clone()),
            ) else {
                continue;
            };
            if !emitted_card_ids.insert(window_key) {
                continue;
            }
            windows.push(mapped);
        }
    }
    windows
}

fn claude_windows(usage: &ClaudeUsageResponse, now: DateTime<Utc>) -> Vec<UsageWindow> {
    let mut windows = Vec::new();
    push_claude_window(
        &mut windows,
        "Session",
        "session.v1",
        DurationEvidence::contract(300 * 60),
        usage.five_hour.as_ref(),
        now,
    );
    push_claude_window(
        &mut windows,
        "Weekly",
        "weekly.v1",
        DurationEvidence::contract(7 * 24 * 60 * 60),
        usage.seven_day.as_ref(),
        now,
    );
    push_claude_window(
        &mut windows,
        "OAuth Apps",
        "oauth_apps.weekly.v1",
        DurationEvidence::contract(7 * 24 * 60 * 60),
        usage.seven_day_oauth_apps.as_ref(),
        now,
    );
    push_claude_window(
        &mut windows,
        "Sonnet",
        "sonnet.weekly.v1",
        DurationEvidence::contract(7 * 24 * 60 * 60),
        usage.seven_day_sonnet.as_ref(),
        now,
    );
    push_claude_window(
        &mut windows,
        "Opus",
        "opus.weekly.v1",
        DurationEvidence::contract(7 * 24 * 60 * 60),
        usage.seven_day_opus.as_ref(),
        now,
    );
    push_claude_window(
        &mut windows,
        "Designs",
        "design.weekly.v1",
        DurationEvidence::contract(7 * 24 * 60 * 60),
        usage.design_window(),
        now,
    );
    push_claude_window(
        &mut windows,
        "Daily Routines",
        "routines.weekly.v1",
        DurationEvidence::contract(7 * 24 * 60 * 60),
        usage.routines_window(),
        now,
    );
    append_claude_scoped_windows(&mut windows, usage.limits.as_deref(), now);
    if let Some(extra) = claude_extra_usage_window(usage.extra_usage.as_ref()) {
        windows.push(extra);
    }
    windows
}

impl ClaudeUsageResponse {
    fn design_window(&self) -> Option<&ClaudeWindow> {
        [
            self.seven_day_design.as_ref(),
            self.seven_day_claude_design.as_ref(),
            self.claude_design.as_ref(),
            self.design.as_ref(),
            self.seven_day_omelette.as_ref(),
            self.omelette.as_ref(),
            self.omelette_promotional.as_ref(),
        ]
        .into_iter()
        .flatten()
        .find(|window| window.has_valid_utilization())
    }

    fn routines_window(&self) -> Option<&ClaudeWindow> {
        [
            self.seven_day_routines.as_ref(),
            self.seven_day_claude_routines.as_ref(),
            self.claude_routines.as_ref(),
            self.routines.as_ref(),
            self.routine.as_ref(),
            self.seven_day_cowork.as_ref(),
            self.cowork.as_ref(),
        ]
        .into_iter()
        .flatten()
        .find(|window| window.has_valid_utilization())
    }
}

fn push_claude_window(
    windows: &mut Vec<UsageWindow>,
    label: &str,
    window_key: &str,
    contract_duration: DurationEvidence,
    window: Option<&ClaudeWindow>,
    now: DateTime<Utc>,
) {
    if let Some(mapped) = window
        .and_then(|window| map_claude_window(label, window_key, contract_duration, window, now))
    {
        windows.push(mapped);
    }
}

fn map_claude_window(
    label: &str,
    window_key: &str,
    contract_duration: DurationEvidence,
    window: &ClaudeWindow,
    now: DateTime<Utc>,
) -> Option<UsageWindow> {
    let used = window.utilization?;
    let resets_at = window.resets_at.as_deref().and_then(parse_datetime);
    UsageWindow::try_from_provider_used_percent(label.to_string(), used, resets_at, now).map(
        |window| {
            window.with_identity(
                window_key,
                Some(window_key.to_string()),
                None,
                Some(contract_duration),
            )
        },
    )
}

fn append_claude_scoped_windows(
    windows: &mut Vec<UsageWindow>,
    limits: Option<&[ClaudeLimitEntry]>,
    now: DateTime<Utc>,
) {
    // Flat labels are the provider's human model names; compare them with the
    // scoped display name rather than the id slug, which may include a
    // namespace or version.
    let flat_model_slugs = windows
        .iter()
        .map(|window| claude_slug(&window.label))
        .collect::<HashSet<_>>();
    let mut emitted_slugs = HashSet::new();
    for entry in limits.unwrap_or(&[]) {
        // Do not filter on `is_active`: live enforceable limits can report false.
        if entry.group.as_deref() != Some("weekly")
            || entry.kind.as_deref() != Some("weekly_scoped")
        {
            continue;
        }
        let Some(percent) = entry
            .percent
            .filter(|percent| percent.is_finite() && (0.0..=100.0).contains(percent))
        else {
            continue;
        };
        let Some(model) = entry.scope.as_ref().and_then(|scope| scope.model.as_ref()) else {
            continue;
        };
        let Some(display_name) = model
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|display_name| !display_name.is_empty())
        else {
            continue;
        };
        let display_name_slug = claude_slug(display_name);
        let model_id_slug = model
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(claude_slug);
        if model_id_slug
            .as_deref()
            .is_some_and(claude_is_all_models_slug)
            || claude_is_all_models_slug(&display_name_slug)
        {
            continue;
        }
        if flat_model_slugs.contains(&display_name_slug) {
            continue;
        }
        // Identity comes from the display name, never the model id, even though
        // the id looks like the more stable choice. The live payload reports
        // `scope.model.id: null` while the field exists, so Anthropic populating
        // it later would silently move this window's `card_id` and window key —
        // dropping the user's persisted gauge selection (Swift matches
        // `clientId|cardId` exactly) and restarting its quota-history series —
        // with no visible change to the label. A display-name rename is the only
        // way identity moves now, and that one is at least visible to the user.
        if display_name_slug.is_empty() {
            continue;
        }
        let slug = display_name_slug;
        if !emitted_slugs.insert(slug.clone()) {
            continue;
        }
        // A scoped entry that succeeds a legacy flat field inherits that
        // field's semantic key and label. Anthropic moving a quota out of
        // `seven_day_*` and into `limits[]` is the migration this mapper exists
        // to support, and minting a new identity for it would cost the user the
        // same persisted selection and history the flat lane already owns —
        // for an otherwise unchanged quota. The flat-window guard above means
        // this branch only runs once the flat field is actually gone.
        let (window_key, label, is_model) = CLAUDE_SCOPED_FLAT_SUCCESSORS
            .iter()
            .find(|(model_slug, _, _, _)| *model_slug == slug)
            .map_or_else(
                || {
                    (
                        format!("weekly_scoped.{slug}.v1"),
                        format!("{display_name} only"),
                        true,
                    )
                },
                |(_, key, label, is_model)| ((*key).to_string(), (*label).to_string(), *is_model),
            );
        let resets_at = entry.resets_at.as_deref().and_then(parse_datetime);
        if let Some(window) = UsageWindow::try_from_provider_used_percent(
            label, percent, resets_at, now,
        )
        .map(|window| {
            let window = window.with_identity(
                window_key.clone(),
                Some(window_key),
                None,
                Some(DurationEvidence::contract(7 * 24 * 60 * 60)),
            );
            // The same slug the identity is derived from, so a consumer
            // filtering usage by scope and a consumer keying history by
            // window cannot disagree about which model this is. Designs and
            // Daily Routines narrow a quota to a product surface, not a model;
            // scoping them would filter usage to a model id no message carries.
            if is_model {
                window.with_model_scope(slug.clone())
            } else {
                window
            }
        }) {
            windows.push(window);
        }
    }
}

/// Model-name slugs that already have a flat-field lane, paired with the
/// semantic key and label that lane owns. Keeping these frozen is what lets a
/// quota move from `seven_day_*` into `limits[]` without the user losing a
/// pinned gauge or its learned pace. Entries here must match the identities
/// emitted by `claude_windows()` for the corresponding flat fields.
///
/// The fourth field says whether the slug names a model, which decides whether
/// the window carries a `model_scope`: this table is the one place a successor
/// slug is classified, so there is no second list to drift.
const CLAUDE_SCOPED_FLAT_SUCCESSORS: &[(&str, &str, &str, bool)] = &[
    ("sonnet", "sonnet.weekly.v1", "Sonnet", true),
    ("opus", "opus.weekly.v1", "Opus", true),
    ("designs", "design.weekly.v1", "Designs", false),
    (
        "daily-routines",
        "routines.weekly.v1",
        "Daily Routines",
        false,
    ),
];

fn claude_is_all_models_slug(slug: &str) -> bool {
    slug == "all-models" || slug.ends_with("-all-models")
}

fn claude_slug(value: &str) -> String {
    let mut slug = String::new();
    let mut pending_separator = false;
    for character in value.chars() {
        if character.is_alphanumeric() {
            if pending_separator && !slug.is_empty() {
                slug.push('-');
            }
            slug.extend(character.to_lowercase());
            pending_separator = false;
        } else if !slug.is_empty() {
            pending_separator = true;
        }
    }
    slug
}

/// Parse the `anthropic-ratelimit-unified-{5h,7d}-{utilization,reset}` response
/// headers into Session/Weekly usage windows. Pure — no network or I/O.
///
/// Unlike the oauth/usage JSON body (`utilization` 0..100, RFC3339 reset), these
/// headers use a 0..1 fraction and a Unix-epoch-seconds reset. This is the
/// fallback source for inference-only `claude setup-token` tokens.
fn parse_unified_ratelimit_windows(
    headers: &reqwest::header::HeaderMap,
    now: DateTime<Utc>,
) -> Vec<UsageWindow> {
    let read_f64 = |name: &str| -> Option<f64> {
        headers.get(name)?.to_str().ok()?.trim().parse::<f64>().ok()
    };
    let read_i64 = |name: &str| -> Option<i64> {
        headers.get(name)?.to_str().ok()?.trim().parse::<i64>().ok()
    };
    let mut windows = Vec::new();
    if let Some(window) = unified_ratelimit_window_with_identity(
        "Session",
        "session.v1",
        DurationEvidence::contract(300 * 60),
        read_f64("anthropic-ratelimit-unified-5h-utilization"),
        read_i64("anthropic-ratelimit-unified-5h-reset"),
        now,
    ) {
        windows.push(window);
    }
    if let Some(window) = unified_ratelimit_window_with_identity(
        "Weekly",
        "weekly.v1",
        DurationEvidence::contract(7 * 24 * 60 * 60),
        read_f64("anthropic-ratelimit-unified-7d-utilization"),
        read_i64("anthropic-ratelimit-unified-7d-reset"),
        now,
    ) {
        windows.push(window);
    }
    windows
}

/// Build one window from a unified-ratelimit header pair. Gated on utilization
/// (mirrors `map_claude_window`); reset is optional. `utilization_fraction` is
/// 0..1 (scaled ×100); `reset_epoch_seconds` is Unix seconds (like the Codex
/// `map_window` epoch handling).
fn unified_ratelimit_window_with_identity(
    label: &str,
    window_key: &str,
    contract_duration: DurationEvidence,
    utilization_fraction: Option<f64>,
    reset_epoch_seconds: Option<i64>,
    now: DateTime<Utc>,
) -> Option<UsageWindow> {
    let used = utilization_fraction? * 100.0;
    let resets_at = reset_epoch_seconds
        .filter(|seconds| *seconds > 0)
        .and_then(|seconds| Utc.timestamp_opt(seconds, 0).single());
    UsageWindow::try_from_provider_used_percent(label.to_string(), used, resets_at, now).map(
        |window| {
            window.with_identity(
                window_key,
                Some(window_key.to_string()),
                None,
                Some(contract_duration),
            )
        },
    )
}

#[cfg(test)]
fn unified_ratelimit_window(
    label: &str,
    utilization_fraction: Option<f64>,
    reset_epoch_seconds: Option<i64>,
    now: DateTime<Utc>,
) -> Option<UsageWindow> {
    let (window_key, duration) = if label.eq_ignore_ascii_case("Session") {
        ("session.v1", DurationEvidence::contract(300 * 60))
    } else {
        ("weekly.v1", DurationEvidence::contract(7 * 24 * 60 * 60))
    };
    unified_ratelimit_window_with_identity(
        label,
        window_key,
        duration,
        utilization_fraction,
        reset_epoch_seconds,
        now,
    )
}

fn claude_extra_usage_window(extra: Option<&ClaudeExtraUsage>) -> Option<UsageWindow> {
    let extra = extra?;
    if !extra.is_enabled {
        return None;
    }
    let used = extra.utilization.or_else(|| {
        let used = extra.used_credits?;
        let limit = extra.monthly_limit?;
        if limit > 0.0 {
            Some((used / limit) * 100.0)
        } else {
            None
        }
    })?;
    let reset_text = match (extra.used_credits, extra.monthly_limit) {
        (Some(used), Some(limit)) => Some(format!(
            "Monthly cap: {} / {}",
            format_currency_minor_units(used, extra.currency.as_deref()),
            format_currency_minor_units(limit, extra.currency.as_deref())
        )),
        _ => None,
    };
    let mut window = UsageWindow::try_from_provider_used_percent(
        "Extra usage".to_string(),
        used,
        None,
        Utc::now(),
    )?
    .with_identity(
        "extra_usage.v1",
        Some("extra_usage.v1".to_string()),
        None,
        None,
    );
    window.reset_text = reset_text;
    Some(window)
}

fn claude_credits(extra: Option<&ClaudeExtraUsage>) -> Option<CreditsSnapshot> {
    let extra = extra?;
    if !extra.is_enabled {
        return None;
    }
    let remaining = match (extra.monthly_limit, extra.used_credits) {
        (Some(limit), Some(used)) => Some(((limit - used) / 100.0).max(0.0)),
        _ => None,
    };
    Some(CreditsSnapshot {
        remaining,
        unlimited: false,
    })
}

fn format_currency_minor_units(value: f64, currency: Option<&str>) -> String {
    let major = value / 100.0;
    match currency.unwrap_or("USD").trim().to_uppercase().as_str() {
        "USD" => format!("${:.2}", major),
        code if !code.is_empty() => format!("{:.2} {}", major, code),
        _ => format!("${:.2}", major),
    }
}

fn additional_limit_label(limit: &CodexAdditionalRateLimit) -> String {
    let source = first_non_empty([
        limit.limit_name.as_deref(),
        limit.metered_feature.as_deref(),
    ])
    .unwrap_or("Codex extra limit");
    let lower = source.to_lowercase();
    if lower.contains("spark") {
        return "Codex Spark".to_string();
    }
    clean_limit_label(source)
}

fn first_non_empty(values: [Option<&str>; 2]) -> Option<&str> {
    values
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
}

fn clean_limit_label(value: &str) -> String {
    value
        .replace(['_', '-'], " ")
        .split_whitespace()
        .map(|part| {
            if part.eq_ignore_ascii_case("gpt") {
                "GPT".to_string()
            } else if part.eq_ignore_ascii_case("codex") {
                "Codex".to_string()
            } else {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn map_window_with_identity(
    label: &str,
    window: CodexWindow,
    now: DateTime<Utc>,
    card_id: impl Into<String>,
    window_key: Option<String>,
) -> Option<UsageWindow> {
    let resets_at = (window.reset_at != 0)
        .then(|| Utc.timestamp_opt(window.reset_at, 0).single())
        .flatten();
    let provider_duration = (window.limit_window_seconds != 0)
        .then(|| DurationEvidence::provider(window.reset_at, window.limit_window_seconds));
    UsageWindow::try_from_provider_used_percent(
        label.to_string(),
        window.used_percent,
        resets_at,
        now,
    )
    .map(|window| window.with_identity(card_id, window_key, provider_duration, None))
}

fn additional_limit_source(limit: &CodexAdditionalRateLimit) -> Option<String> {
    first_non_empty([
        limit.metered_feature.as_deref(),
        limit.limit_name.as_deref(),
    ])
    .map(str::to_string)
}

/// Hashes the value it is given, with nothing removed first.
///
/// It used to trim, which is the fourth place one config-directory identity was
/// silently rewritten before being hashed and the one no reader of
/// `claude_keychain_service` would have thought to open — the trim was two
/// calls away, inside a general-purpose helper, serving neither of its two
/// callers. A digest helper that edits its input is a digest of something the
/// caller did not ask about.
fn sha256_hex(value: String) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn reset_text(reset: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (reset - now).num_seconds();
    if seconds <= 0 {
        return "Resets now".to_string();
    }
    let minutes = (seconds + 59) / 60;
    if minutes < 60 {
        return format!("Resets in {}m", minutes);
    }
    let hours = minutes / 60;
    let mins = minutes % 60;
    // Anything spanning a day or more reads in days+hours so the weekly windows
    // stay consistent across agents (Claude reported 47h, Codex 2d — unify both
    // to days); sub-day windows (sessions) keep the hours/minutes form.
    if hours < 24 {
        if mins > 0 {
            return format!("Resets in {}h {}m", hours, mins);
        }
        return format!("Resets in {}h", hours);
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    if rem_hours > 0 {
        format!("Resets in {}d {}h", days, rem_hours)
    } else {
        format!("Resets in {}d", days)
    }
}

fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| crate::user_home_dir().map(|home| home.join(".codex")))
        .unwrap_or_else(|| PathBuf::from(".codex"))
}

fn claude_credentials_path() -> PathBuf {
    crate::user_home_dir()
        .map(|home| home.join(".claude/.credentials.json"))
        .unwrap_or_else(|| PathBuf::from(".claude/.credentials.json"))
}

fn codex_credentials_needs_refresh(
    access_token: &str,
    last_refresh: Option<DateTime<Utc>>,
) -> bool {
    codex_credentials_needs_refresh_at(access_token, last_refresh, Utc::now())
}

fn codex_credentials_needs_refresh_at(
    access_token: &str,
    last_refresh: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    if let Some(expires_at) = jwt_expiration(access_token) {
        return expires_at
            <= now + chrono::Duration::minutes(CODEX_ACCESS_TOKEN_REFRESH_WINDOW_MINUTES);
    }

    let Some(last_refresh) = last_refresh else {
        return true;
    };
    (now - last_refresh).num_days() > CODEX_TOKEN_REFRESH_INTERVAL_DAYS
}

fn jwt_expiration(token: &str) -> Option<DateTime<Utc>> {
    let seconds = jwt_payload(token)?.get("exp")?.as_i64()?;
    Utc.timestamp_opt(seconds, 0).single()
}

fn claude_credentials_expired(credentials: &ClaudeCredentials) -> bool {
    credentials
        .expires_at
        .is_some_and(|expires_at| Utc::now() >= expires_at)
}

pub(crate) fn parse_datetime(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.with_timezone(&Utc))
        .ok()
}

static CLAUDE_USER_AGENT: LazyLock<String> = LazyLock::new(detect_claude_user_agent);

fn claude_user_agent() -> &'static str {
    CLAUDE_USER_AGENT.as_str()
}

fn detect_claude_user_agent() -> String {
    let mut command = std::process::Command::new("claude");
    command.arg("--version");
    command
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| claude_user_agent_from_stdout(&output.stdout))
        .unwrap_or_else(|| "claude-code/2.1.0".to_string())
}

fn claude_user_agent_from_stdout(stdout: &[u8]) -> Option<String> {
    std::str::from_utf8(stdout)
        .ok()?
        .split_whitespace()
        .next()
        .filter(|version| !version.is_empty())
        .map(|version| format!("claude-code/{version}"))
}

fn form_urlencoded(params: &[(&str, &str)]) -> String {
    params
        .iter()
        .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

pub(crate) fn percent_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            b' ' => encoded.push('+'),
            _ => encoded.push_str(&format!("%{:02X}", byte)),
        }
    }
    encoded
}

fn string_key(
    map: &serde_json::Map<String, Value>,
    snake_case: &str,
    camel_case: &str,
) -> Option<String> {
    [snake_case, camel_case]
        .into_iter()
        .filter_map(|key| map.get(key).and_then(Value::as_str))
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(str::to_string)
}

/// Returns unverified claims; use them for identity only after the server has accepted the request.
pub(crate) fn jwt_payload(token: &str) -> Option<Value> {
    let mut parts = token.split('.');
    let header = parts.next()?;
    let payload = parts.next()?;
    let signature = parts.next()?;
    if header.is_empty() || payload.is_empty() || signature.is_empty() || parts.next().is_some() {
        return None;
    }

    let mut encoded = payload.replace('-', "+").replace('_', "/");
    while encoded.len() % 4 != 0 {
        encoded.push('=');
    }
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    serde_json::from_slice(&data).ok()
}

fn jwt_email(token: &str) -> Option<String> {
    let payload = jwt_payload(token)?;
    payload
        .get("email")
        .and_then(Value::as_str)
        .or_else(|| {
            payload
                .get("https://api.openai.com/profile")
                .and_then(Value::as_object)
                .and_then(|profile| profile.get("email"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn jwt_plan(token: &str) -> Option<String> {
    let payload = jwt_payload(token)?;
    payload
        .get("chatgpt_plan_type")
        .and_then(Value::as_str)
        .or_else(|| {
            payload
                .get("https://api.openai.com/auth")
                .and_then(Value::as_object)
                .and_then(|auth| auth.get("chatgpt_plan_type"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn clean_plan(value: impl AsRef<str>) -> String {
    value
        .as_ref()
        .split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn deserialize_optional_raw<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let raw = Option::<Box<serde_json::value::RawValue>>::deserialize(deserializer)?;
    Ok(raw.and_then(|raw| serde_json::from_str(raw.get()).ok()))
}

fn deserialize_optional_non_empty_string<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value
        .as_ref()
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string))
}

fn deserialize_optional_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.parse::<f64>().ok(),
        _ => None,
    })
}

fn deserialize_optional_claude_limits<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<ClaudeLimitEntry>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| {
        value.as_array().map(|entries| {
            entries
                .iter()
                .filter_map(|entry| serde_json::from_value(entry.clone()).ok())
                .collect()
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_account_scope::test_support::TestRefreshScope;

    /// The Codex half of the #345 pairing, driven through the real loader rather
    /// than against the constant: a missing `auth.json` has to produce the exact
    /// message `required_card_source` matches on, or the card reports `oauth`,
    /// stops being a setup placeholder, and a machine that has never run Codex
    /// gets a Codex tab again.
    #[test]
    fn absent_codex_auth_json_maps_to_an_unconfigured_card() {
        let scope = TestRefreshScope::new("codex", "unconfigured-source");
        let missing = scope.root().join("codex/auth.json");
        assert!(!missing.exists(), "the probe path must not exist");

        let display = load_codex_credentials_from(&missing).unwrap_err();
        assert_eq!(display, CODEX_UNCONFIGURED_ERROR);
        assert_eq!(
            required_card_source(
                &ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display)),
                CODEX_UNCONFIGURED_ERROR,
            ),
            "unconfigured"
        );
    }

    /// The inverse of the assertion above, and the one that keeps this fix from
    /// becoming the bug it removes. `read_to_string` fails for a permission
    /// problem, a directory at the path, or invalid UTF-8 as well as for an
    /// absent file. Those belong to an account that IS configured, so they must
    /// not reach the marker: `required_card_source` would hand them
    /// `unconfigured`, and the Codex card would leave the tab bar while telling
    /// the user to run `codex` — the silent disappearance, with the reason
    /// replaced by a wrong one. A directory is the reliably reproducible member
    /// of that set.
    #[test]
    fn a_codex_auth_json_that_exists_but_cannot_be_read_keeps_its_card() {
        let scope = TestRefreshScope::new("codex", "unreadable-source");
        let unreadable = scope.root().join("codex/auth.json");
        fs::create_dir_all(&unreadable).unwrap();
        assert!(
            unreadable.is_dir(),
            "the fixture must not be a regular file"
        );

        let display = load_codex_credentials_from(&unreadable).unwrap_err();
        assert_eq!(display, CODEX_CREDENTIALS_UNREADABLE_ERROR);
        assert_ne!(display, CODEX_UNCONFIGURED_ERROR);
        assert_eq!(
            required_card_source(
                &ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display)),
                CODEX_UNCONFIGURED_ERROR,
            ),
            "oauth",
            "an unreadable credential is a configured account, and keeps its tab"
        );
    }

    /// The control the `unconfigured` arm needs: everything that is not "there is
    /// no credential" stays `oauth`, so a configured-but-failing card keeps its
    /// tab. The transient case is the one that would hurt most — a card that
    /// could not be reached must not read as one that was never set up, and the
    /// display alone cannot tell them apart, which is why the arm matches the
    /// variant too.
    #[test]
    fn required_card_source_keeps_oauth_for_everything_except_absence() {
        let marker = CODEX_UNCONFIGURED_ERROR;
        let transient_with_marker = ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
            marker,
            None,
            SafeTransportDiagnostic::server_error(503),
        ));
        let other_terminal = ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
            "Codex auth.json exists but contains no OAuth tokens.",
        ));
        for outcome in [
            transient_with_marker,
            other_terminal,
            ProviderFetchOutcome::Absent,
        ] {
            assert_eq!(required_card_source(&outcome, marker), "oauth");
        }
    }

    /// The two required cards must not share a marker: matching Antigravity's
    /// absence against Codex's message (or the reverse) would hand one provider
    /// the other's verdict.
    #[test]
    fn required_card_markers_are_not_interchangeable() {
        let antigravity = ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
            agent_antigravity::ANTIGRAVITY_UNCONFIGURED_ERROR,
        ));
        assert_eq!(
            required_card_source(
                &antigravity,
                agent_antigravity::ANTIGRAVITY_UNCONFIGURED_ERROR
            ),
            "unconfigured"
        );
        assert_eq!(
            required_card_source(&antigravity, CODEX_UNCONFIGURED_ERROR),
            "oauth"
        );
    }

    /// The two properties `join_local_ordered` exists for, on futures that
    /// finish in the opposite order to the one they were given in — which is
    /// the case a version that pushed results as they arrived would pass by
    /// accident if every future took the same time.
    ///
    /// Mutations, both verified red: returning results in completion order
    /// (push instead of the indexed slot) reverses the sequence; removing the
    /// `queued < MAX_ACCOUNT_FETCHES_IN_FLIGHT` bound lets all seven run at
    /// once and the observed peak becomes 7.
    /// Two expired Claude accounts in one publication: the second refresh must
    /// wait on the gate, not reach the blocking refresh lock while the first
    /// holds it across an await. The stand-in lock uses `try_lock` so that
    /// case fails the test instead of hanging it.
    ///
    /// Mutation, verified red: calling the closure without the gate makes the
    /// second `try_lock` fail, its task panics, and one result is missing.
    #[test]
    fn concurrent_claude_refreshes_wait_instead_of_blocking_the_thread() {
        static REFRESH_LOCK: Mutex<()> = Mutex::new(());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let finished = runtime.block_on(async {
            let work: Vec<Pin<Box<dyn Future<Output = usize>>>> = (0..2usize)
                .map(|index| {
                    Box::pin(with_claude_refresh_gate(async move {
                        let _held = REFRESH_LOCK
                            .try_lock()
                            .expect("a second refresh reached the blocking lock");
                        tokio::task::yield_now().await;
                        index
                    })) as Pin<Box<dyn Future<Output = usize>>>
                })
                .collect();
            join_local_ordered(work).await
        });
        assert_eq!(finished, [0, 1]);
    }

    #[test]
    fn account_fetches_run_concurrently_bounded_and_return_in_input_order() {
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::Duration;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let live = Rc::new(Cell::new(0usize));
        let peak = Rc::new(Cell::new(0usize));
        let total = 7;
        let (ordered, observed_peak) = runtime.block_on(async {
            let mut work: Vec<Pin<Box<dyn Future<Output = usize>>>> = Vec::new();
            for index in 0..total {
                let live = Rc::clone(&live);
                let peak = Rc::clone(&peak);
                work.push(Box::pin(async move {
                    live.set(live.get() + 1);
                    peak.set(peak.get().max(live.get()));
                    // Later entries finish FIRST, so input order and completion
                    // order disagree for every pair.
                    tokio::time::sleep(Duration::from_millis(
                        ((total - index) * 10) as u64,
                    ))
                    .await;
                    live.set(live.get() - 1);
                    index
                }));
            }
            let ordered = join_local_ordered(work).await;
            (ordered, peak.get())
        });

        assert_eq!(
            ordered,
            (0..total).collect::<Vec<_>>(),
            "results came back in completion order, so the cards would be laid \
             out in whichever order the providers happened to answer"
        );
        assert_eq!(
            observed_peak, MAX_ACCOUNT_FETCHES_IN_FLIGHT,
            "the in-flight bound was not applied — {total} accounts would mean \
             {total} simultaneous requests to one provider"
        );
    }

    #[test]
    fn claude_user_agent_uses_first_version_token() {
        assert_eq!(
            claude_user_agent_from_stdout(b"2.1.5 (Claude Code)\r\n").as_deref(),
            Some("claude-code/2.1.5")
        );
        assert_eq!(claude_user_agent_from_stdout(b" \r\n"), None);
        assert_eq!(claude_user_agent_from_stdout(&[0xff]), None);
    }

    #[test]
    fn parses_retry_after_seconds_and_http_date() {
        let header = reqwest::header::HeaderValue::from_static("120");
        let parsed = parse_retry_after(Some(&header)).unwrap();
        let delta = (parsed - Utc::now()).num_seconds();
        assert!((118..=120).contains(&delta), "delta was {}", delta);

        let header = reqwest::header::HeaderValue::from_static("Fri, 21 Nov 2025 09:00:00 GMT");
        let parsed = parse_retry_after(Some(&header)).unwrap();
        assert_eq!(parsed.timestamp(), 1_763_715_600);

        let header = reqwest::header::HeaderValue::from_static("bogus");
        assert!(parse_retry_after(Some(&header)).is_none());
        assert!(parse_retry_after(None).is_none());
    }

    #[test]
    fn string_key_uses_first_valid_snake_or_camel_alias() {
        let cases = [
            (
                "snake priority",
                serde_json::json!({
                    "snake_key": " snake-value ",
                    "camelKey": "camel-value"
                }),
                Some("snake-value"),
            ),
            (
                "snake missing",
                serde_json::json!({ "camelKey": " camel-value " }),
                Some("camel-value"),
            ),
            (
                "snake null",
                serde_json::json!({ "snake_key": null, "camelKey": "camel-value" }),
                Some("camel-value"),
            ),
            (
                "snake empty",
                serde_json::json!({ "snake_key": "", "camelKey": "camel-value" }),
                Some("camel-value"),
            ),
            (
                "snake whitespace",
                serde_json::json!({ "snake_key": " \t\n ", "camelKey": "camel-value" }),
                Some("camel-value"),
            ),
            (
                "snake non-string",
                serde_json::json!({
                    "snake_key": { "unexpected": true },
                    "camelKey": "camel-value"
                }),
                Some("camel-value"),
            ),
            (
                "both invalid",
                serde_json::json!({ "snake_key": false, "camelKey": "   " }),
                None,
            ),
        ];

        for (label, value, expected) in cases {
            let map = value.as_object().unwrap();
            assert_eq!(
                string_key(map, "snake_key", "camelKey").as_deref(),
                expected,
                "{label}"
            );
        }
    }

    fn codex_test_access_token(exp: i64) -> String {
        use base64::Engine as _;

        let payload = serde_json::to_vec(&serde_json::json!({ "exp": exp })).unwrap();
        format!(
            "header.{}.signature",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload)
        )
    }

    #[test]
    fn codex_refresh_prefers_access_token_expiry_over_stale_last_refresh() {
        let now = Utc.timestamp_opt(1_758_080_400, 0).single().unwrap();
        let stale_last_refresh = Some(now - chrono::Duration::days(9));

        assert!(!codex_credentials_needs_refresh_at(
            &codex_test_access_token((now + chrono::Duration::minutes(6)).timestamp()),
            stale_last_refresh,
            now,
        ));
        assert!(codex_credentials_needs_refresh_at(
            &codex_test_access_token((now + chrono::Duration::minutes(5)).timestamp()),
            stale_last_refresh,
            now,
        ));
        assert!(codex_credentials_needs_refresh_at(
            &codex_test_access_token((now - chrono::Duration::seconds(1)).timestamp()),
            Some(now - chrono::Duration::days(1)),
            now,
        ));
    }

    #[test]
    fn codex_refresh_falls_back_to_last_refresh_without_valid_expiry() {
        let now = Utc.timestamp_opt(1_758_080_400, 0).single().unwrap();

        assert!(!codex_credentials_needs_refresh_at(
            "not-a-jwt",
            Some(now - chrono::Duration::days(8)),
            now,
        ));
        assert!(codex_credentials_needs_refresh_at(
            "not-a-jwt",
            Some(now - chrono::Duration::days(9)),
            now,
        ));
        assert!(codex_credentials_needs_refresh_at("not-a-jwt", None, now));
        assert!(jwt_expiration("header.eyJleHAiOiJub3QtYS1udW1iZXIifQ.signature").is_none());
    }

    #[test]
    fn jwt_payload_requires_exactly_three_nonempty_segments() {
        let token = codex_test_access_token(1_758_080_400);
        let payload = token.split('.').nth(1).unwrap();
        assert_eq!(jwt_payload(&token).unwrap()["exp"], 1_758_080_400);

        for malformed in [
            format!("header.{payload}"),
            format!("header.{payload}.signature.extra"),
            format!(".{payload}.signature"),
            format!("header.{payload}."),
            "header..signature".to_string(),
            format!("header.{payload}.signature."),
        ] {
            assert!(jwt_payload(&malformed).is_none(), "{malformed}");
        }
    }

    #[test]
    fn codex_refresh_uses_last_refresh_for_malformed_jwt_segments() {
        let now = Utc.timestamp_opt(1_758_080_400, 0).single().unwrap();
        let stale_last_refresh = Some(now - chrono::Duration::days(9));
        let token = codex_test_access_token((now + chrono::Duration::hours(1)).timestamp());

        assert!(!codex_credentials_needs_refresh_at(
            &token,
            stale_last_refresh,
            now,
        ));
        let two_segments = token.rsplit_once('.').unwrap().0;
        for malformed in [two_segments.to_string(), format!("{token}.extra")] {
            assert!(
                codex_credentials_needs_refresh_at(&malformed, stale_last_refresh, now),
                "{malformed}"
            );
        }
    }

    #[test]
    fn claude_refresh_response_ignores_invalid_optional_refresh_token() {
        let cases = [
            (
                "valid",
                serde_json::json!({
                    "access_token": "new-access",
                    "refresh_token": " new-refresh ",
                    "expires_in": 3600
                }),
                Some("new-refresh"),
            ),
            (
                "missing",
                serde_json::json!({ "access_token": "new-access", "expires_in": 3600 }),
                None,
            ),
            (
                "null",
                serde_json::json!({
                    "access_token": "new-access",
                    "refresh_token": null,
                    "expires_in": 3600
                }),
                None,
            ),
            (
                "empty",
                serde_json::json!({
                    "access_token": "new-access",
                    "refresh_token": "",
                    "expires_in": 3600
                }),
                None,
            ),
            (
                "whitespace",
                serde_json::json!({
                    "access_token": "new-access",
                    "refresh_token": " \t\n ",
                    "expires_in": 3600
                }),
                None,
            ),
            (
                "non-string",
                serde_json::json!({
                    "access_token": "new-access",
                    "refresh_token": { "unexpected": true },
                    "expires_in": 3600
                }),
                None,
            ),
        ];

        for (label, value, expected) in cases {
            let response: ClaudeRefreshResponse = serde_json::from_value(value).unwrap();
            assert_eq!(response.access_token, "new-access", "{label}");
            assert_eq!(response.expires_in, 3_600, "{label}");
            assert_eq!(response.refresh_token.as_deref(), expected, "{label}");
        }
        assert!(serde_json::from_value::<ClaudeRefreshResponse>(
            serde_json::json!({ "expires_in": 3600 })
        )
        .is_err());
        assert!(serde_json::from_value::<ClaudeRefreshResponse>(
            serde_json::json!({ "access_token": "new-access" })
        )
        .is_err());
    }

    #[test]
    fn claude_gate_is_binding_scoped_and_expires() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let scope = TestRefreshScope::new("claude", "local-gate");
        let binding_a = ProviderCacheBinding::primary(
            scope
                .resolve_current("fixture", "account-a", b"marker-a")
                .unwrap(),
        );
        let binding_b = ProviderCacheBinding::primary(
            scope
                .resolve_current("fixture", "account-b", b"marker-b")
                .unwrap(),
        );
        let mut gate = ClaudeUsageGate::default();

        gate.record_rate_limit(binding_a.clone(), None, now);
        let until = gate.blocked_until_for(&binding_a, now).unwrap();
        assert_eq!((until - now).num_seconds(), 300);

        assert!(gate.blocked_until_for(&binding_b, now).is_none());
        assert!(gate.blocked_until_for(&binding_a, now).is_none());

        gate.record_rate_limit(
            binding_a.clone(),
            Some(now + chrono::Duration::seconds(60)),
            now,
        );
        assert!(gate
            .blocked_until_for(&binding_a, now + chrono::Duration::seconds(61))
            .is_none());
        gate.clear();
        assert!(gate.blocked_until_for(&binding_a, now).is_none());
        scope.cleanup();
    }

    #[tokio::test]
    async fn claude_login_usage_gates_current_binding_before_refresh_and_request() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let scope = TestRefreshScope::new("claude", "routed-gate");
        let binding_a = ProviderCacheBinding::primary(
            scope
                .resolve_current("fixture", "account-a", b"marker-a")
                .unwrap(),
        );
        let binding_b = ProviderCacheBinding::primary(
            scope
                .resolve_current("fixture", "account-b", b"marker-b")
                .unwrap(),
        );
        let mut credentials = ClaudeCredentials {
            access_token: "claude-access".to_string(),
            refresh_token: Some("claude-refresh".to_string()),
            expires_at: Some(Utc::now() - chrono::Duration::minutes(1)),
            scopes: vec!["user:profile".to_string()],
            rate_limit_tier: None,
            subscription_type: None,
            source: ClaudeCredentialSource::File,
            raw_root: None,
            keychain_account: None,
            scope_slot: CredentialSlot {
                semantic_source: "fixture",
                canonical_location: "fixture".to_string(),
            },
        };
        let mut gate = ClaudeUsageGate::default();
        gate.record_rate_limit(binding_a.clone(), None, now);
        let refresh_calls = std::cell::Cell::new(0);
        let header_calls = std::cell::Cell::new(0);
        let usage_calls = std::cell::Cell::new(0);

        let (source, outcome) = fetch_claude_login_usage_with(
            credentials.clone(),
            binding_a.clone(),
            now,
            |binding, at| gate.blocked_until_for(binding, at),
            |credentials| {
                refresh_calls.set(refresh_calls.get() + 1);
                let binding = binding_a.clone();
                async move { Ok((credentials, binding.primary.clone(), Some(binding))) }
            },
            |_, _, _| async {
                header_calls.set(header_calls.get() + 1);
                claude_test_success_outcome()
            },
            |_, _, _, _| async {
                usage_calls.set(usage_calls.get() + 1);
                ("oauth", claude_test_success_outcome())
            },
        )
        .await;
        assert_eq!(source, "oauth");
        assert!(matches!(
            outcome,
            ProviderFetchOutcome::Failure(ProviderFetchFailure::Transient {
                attempt_binding: Some(ref binding),
                transport_diagnostic: SafeTransportDiagnostic {
                    category: TransportCategory::RateLimited,
                    status: Some(429),
                    ..
                },
                ..
            }) if binding == &binding_a
        ));
        assert_eq!(refresh_calls.get(), 0);
        assert_eq!(header_calls.get(), 0);
        assert_eq!(usage_calls.get(), 0);

        credentials.expires_at = None;
        credentials.scopes = vec!["org:create_api_key".to_string()];
        gate.record_rate_limit(binding_a.clone(), None, now);
        let (source, outcome) = fetch_claude_login_usage_with(
            credentials.clone(),
            binding_a.clone(),
            now,
            |binding, at| gate.blocked_until_for(binding, at),
            |credentials| {
                refresh_calls.set(refresh_calls.get() + 1);
                let binding = binding_a.clone();
                async move { Ok((credentials, binding.primary.clone(), Some(binding))) }
            },
            |_, _, _| async {
                header_calls.set(header_calls.get() + 1);
                claude_test_success_outcome()
            },
            |_, _, _, _| async {
                usage_calls.set(usage_calls.get() + 1);
                ("oauth", claude_test_success_outcome())
            },
        )
        .await;
        assert_eq!(source, "setup-token");
        assert!(matches!(outcome, ProviderFetchOutcome::Success { .. }));
        assert_eq!(refresh_calls.get(), 0);
        assert_eq!(header_calls.get(), 1);
        assert_eq!(usage_calls.get(), 0);
        assert!(gate.blocked_until_for(&binding_a, now).is_some());

        credentials.scopes = vec!["user:profile".to_string()];
        gate.record_rate_limit(binding_a.clone(), None, now);
        let (source, outcome) = fetch_claude_login_usage_with(
            credentials,
            binding_b.clone(),
            now,
            |binding, at| gate.blocked_until_for(binding, at),
            |credentials| {
                refresh_calls.set(refresh_calls.get() + 1);
                let binding = binding_b.clone();
                async move { Ok((credentials, binding.primary.clone(), Some(binding))) }
            },
            |_, _, _| async {
                header_calls.set(header_calls.get() + 1);
                claude_test_success_outcome()
            },
            |_, _, _, _| async {
                usage_calls.set(usage_calls.get() + 1);
                ("oauth", claude_test_success_outcome())
            },
        )
        .await;
        assert_eq!(source, "oauth");
        assert!(matches!(outcome, ProviderFetchOutcome::Success { .. }));
        assert_eq!(refresh_calls.get(), 0);
        assert_eq!(header_calls.get(), 1);
        assert_eq!(usage_calls.get(), 1);
        scope.cleanup();
    }

    fn cache_test_snapshot(
        client_id: ProviderId,
        account_scope: Result<AccountScope, AccountScopeError>,
        now: DateTime<Utc>,
    ) -> AgentUsageSnapshot {
        AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id,
            source: "oauth".to_string(),
            updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
            identity: Some(AgentIdentity {
                email: Some("fixture@example.invalid".to_string()),
                plan: Some("Fixture".to_string()),
            }),
            history_scope: account_scope
                .as_ref()
                .map(|scope| HistoryScope::for_test(scope.as_str()))
                .map_err(|error| *error),
            account_scope,
            windows: vec![UsageWindow::from_provider_used_percent(
                "Session".to_string(),
                20.0,
                Some(now + chrono::Duration::hours(5)),
                now,
            )
            .with_identity(
                "main.session.v1",
                Some("main.session.v1".to_string()),
                None,
                Some(DurationEvidence::contract(300 * 60)),
            )],
            credits: Some(CreditsSnapshot {
                remaining: Some(-2.5),
                unlimited: false,
            }),
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        }
    }

    #[test]
    fn quota_curve_series_only_binds_trusted_scopes() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let scope = TestRefreshScope::new("quota-curve", "trusted-scope");
        let trusted = scope
            .resolve_current("fixture", "account-a", b"marker-a")
            .unwrap();
        let payload = AgentUsagePayload {
            generated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
            publication_generation: 1,
            agents: vec![
                cache_test_snapshot(ProviderId::Codex, Ok(trusted.clone()), now),
                cache_test_snapshot(ProviderId::Claude, Err(AccountScopeError::NoTrustedEvidence), now),
                // Trusted scope, but the provider failed and these windows are
                // its last-good replay — the identity was not confirmed by this
                // run, so it must not become a binding.
                {
                    let mut stale = cache_test_snapshot(ProviderId::Copilot, Ok(trusted.clone()), now);
                    stale.error = Some("Copilot is unavailable.".to_string());
                    stale
                },
                // Trusted scope, degraded transport — same reasoning.
                {
                    let mut degraded = cache_test_snapshot(ProviderId::Grok, Ok(trusted.clone()), now);
                    degraded.transport_diagnostic =
                        Some(SafeTransportDiagnostic::server_error(503));
                    degraded
                },
            ],
            opencode_subscriptions: Vec::new(),
        };

        assert_eq!(
            payload.quota_curve_series(),
            vec![(
                // The primary account publishes under `None`.
                None,
                SeriesKey::new(
                    "codex",
                    &HistoryScope::for_test(trusted.as_str()),
                    "main.session.v1"
                )
            )]
        );
        scope.cleanup();
    }

    /// Claude's model-scoped weekly limits reach the binding table like any
    /// other identified window, so a curve can be requested for them.
    ///
    /// The keys asserted here are produced by the real mapper from a provider
    /// payload rather than written into the fixture by hand: the binding table
    /// is keyed by the literal `(client_id, window_key)` tuple, so a mapper-side
    /// identity change would otherwise unbind the curve silently and surface
    /// only as "quota curve binding is unavailable" at the Swift call site.
    ///
    /// The `Sonnet` entry covers the frozen flat-successor lane
    /// (`CLAUDE_SCOPED_FLAT_SUCCESSORS`) and `Fable` the dynamic
    /// `weekly_scoped.{slug}.v1` lane; those are the two shapes a scoped window
    /// key can take, and they bind on the same terms.
    #[test]
    fn quota_curve_series_binds_claude_scoped_weekly_windows() {
        let raw = r#"{
            "five_hour": {"utilization": 20, "resets_at": "2026-08-04T12:00:00Z"},
            "seven_day": {"utilization": 30, "resets_at": "2026-08-10T00:00:00Z"},
            "limits": [
                {"kind": "weekly_scoped", "group": "weekly", "percent": 40,
                 "resets_at": "2026-08-10T00:00:00Z",
                 "scope": {"model": {"display_name": "Sonnet"}}},
                {"kind": "weekly_scoped", "group": "weekly", "percent": 50,
                 "resets_at": "2026-08-10T00:00:00Z",
                 "scope": {"model": {"id": "claude/fable.5", "display_name": "Fable"}}}
            ]
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let windows = claude_windows(&usage, now);
        let scope = TestRefreshScope::new("quota-curve", "scoped-weekly");
        let trusted = scope
            .resolve_current("fixture", "account-a", b"marker-a")
            .unwrap();
        let payload = AgentUsagePayload {
            generated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
            publication_generation: 1,
            agents: vec![AgentUsageSnapshot {
                agy_login_marker: None,
                account_key: None,
                windows,
                ..cache_test_snapshot(ProviderId::Claude, Ok(trusted.clone()), now)
            }],
            opencode_subscriptions: Vec::new(),
        };

        assert_eq!(
            payload.quota_curve_series(),
            ["session.v1", "weekly.v1", "sonnet.weekly.v1", "weekly_scoped.fable.v1"]
                .map(|window_key| (
                    None,
                    SeriesKey::new(
                        "claude",
                        &HistoryScope::for_test(trusted.as_str()),
                        window_key
                    )
                ))
                .to_vec()
        );
        scope.cleanup();
    }

    fn claude_test_login_credentials() -> ClaudeCredentials {
        ClaudeCredentials {
            access_token: "claude-access".to_string(),
            refresh_token: Some("claude-refresh".to_string()),
            expires_at: None,
            scopes: vec!["user:profile".to_string()],
            rate_limit_tier: None,
            subscription_type: None,
            source: ClaudeCredentialSource::File,
            raw_root: None,
            keychain_account: None,
            scope_slot: CredentialSlot {
                semantic_source: "fixture",
                canonical_location: "fixture".to_string(),
            },
        }
    }

    fn claude_test_setup_token() -> ResolvedClaudeToken {
        ResolvedClaudeToken {
            access_token: "setup-access".to_string(),
            scope_slot: CredentialSlot {
                semantic_source: "fixture-setup",
                canonical_location: "fixture-setup".to_string(),
            },
        }
    }

    fn claude_test_success_outcome() -> ProviderFetchOutcome {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        ProviderFetchOutcome::Success {
            snapshot: cache_test_snapshot(ProviderId::Claude, Err(AccountScopeError::NoTrustedEvidence), now),
            cache_binding: None,
        }
    }

    #[tokio::test]
    async fn claude_login_precedence_falls_through_only_for_absent_credentials() {
        {
            let primary_calls = std::cell::Cell::new(0);
            let setup_loads = std::cell::Cell::new(0);
            let setup_calls = std::cell::Cell::new(0);
            let (source, outcome) = fetch_claude_login_or_setup_with(
                resolve_stored_claude_login("{", ClaudeCredentialSource::File),
                |_| async {
                    primary_calls.set(primary_calls.get() + 1);
                    ("oauth", claude_test_success_outcome())
                },
                || {
                    setup_loads.set(setup_loads.get() + 1);
                    Ok(Some(claude_test_setup_token()))
                },
                |_| async {
                    setup_calls.set(setup_calls.get() + 1);
                    ("setup-token", claude_test_success_outcome())
                },
            )
            .await;
            assert_eq!(source, "oauth");
            assert!(matches!(
                outcome,
                ProviderFetchOutcome::Failure(ProviderFetchFailure::Terminal { .. })
            ));
            assert_eq!(primary_calls.get(), 0);
            assert_eq!(setup_loads.get(), 0);
            assert_eq!(setup_calls.get(), 0);
        }

        for (label, primary_outcome) in [
            (
                "401",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(
                    "Claude OAuth token expired or invalid. Run `claude` to re-authenticate.",
                )),
            ),
            (
                "transient",
                ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                    "Claude usage request failed. Retrying automatically.",
                    None,
                    SafeTransportDiagnostic::server_error(503),
                )),
            ),
        ] {
            let primary_calls = std::cell::Cell::new(0);
            let setup_loads = std::cell::Cell::new(0);
            let setup_calls = std::cell::Cell::new(0);
            let (source, outcome) = fetch_claude_login_or_setup_with(
                ClaudeLoginResolution::Ready(claude_test_login_credentials()),
                |_| {
                    primary_calls.set(primary_calls.get() + 1);
                    async move { ("oauth", primary_outcome) }
                },
                || {
                    setup_loads.set(setup_loads.get() + 1);
                    Ok(Some(claude_test_setup_token()))
                },
                |_| async {
                    setup_calls.set(setup_calls.get() + 1);
                    ("setup-token", claude_test_success_outcome())
                },
            )
            .await;
            assert_eq!(source, "oauth", "{label}");
            match label {
                "401" => assert!(matches!(
                    outcome,
                    ProviderFetchOutcome::Failure(ProviderFetchFailure::Terminal { .. })
                )),
                _ => assert!(matches!(
                    outcome,
                    ProviderFetchOutcome::Failure(ProviderFetchFailure::Transient { .. })
                )),
            }
            assert_eq!(primary_calls.get(), 1, "{label}");
            assert_eq!(setup_loads.get(), 0, "{label}");
            assert_eq!(setup_calls.get(), 0, "{label}");
        }

        {
            let primary_calls = std::cell::Cell::new(0);
            let setup_loads = std::cell::Cell::new(0);
            let setup_calls = std::cell::Cell::new(0);
            let logged_out = resolve_stored_claude_login(
                r#"{"claudeAiOauth":{"refreshToken":"stale"}}"#,
                ClaudeCredentialSource::File,
            );
            assert!(matches!(logged_out, ClaudeLoginResolution::ExplicitLogout));
            let (source, outcome) = fetch_claude_login_or_setup_with(
                logged_out,
                |_| async {
                    primary_calls.set(primary_calls.get() + 1);
                    ("oauth", claude_test_success_outcome())
                },
                || {
                    setup_loads.set(setup_loads.get() + 1);
                    Ok(Some(claude_test_setup_token()))
                },
                |_| async {
                    setup_calls.set(setup_calls.get() + 1);
                    ("setup-token", claude_test_success_outcome())
                },
            )
            .await;
            assert_eq!(source, "setup-token");
            assert!(matches!(outcome, ProviderFetchOutcome::Success { .. }));
            assert_eq!(primary_calls.get(), 0);
            assert_eq!(setup_loads.get(), 1);
            assert_eq!(setup_calls.get(), 1);
        }
    }

    #[tokio::test]
    async fn claude_keychain_logout_blocks_stale_file_login_and_allows_setup_token() {
        const VALID_FILE_LOGIN: &str =
            r#"{"claudeAiOauth":{"accessToken":"file-access","refreshToken":"file-refresh"}}"#;

        for malformed in [
            r#"{"claudeAiOauth":{}}"#,
            r#"{"claudeAiOauth":{"accessToken":null}}"#,
        ] {
            assert!(matches!(
                resolve_stored_claude_login(malformed, ClaudeCredentialSource::Keychain),
                ClaudeLoginResolution::Terminal(_)
            ));
        }

        let missing_file_loads = std::cell::Cell::new(0);
        let missing = load_stored_claude_login_with(
            || Ok(None),
            || {
                missing_file_loads.set(missing_file_loads.get() + 1);
                Ok(Some(VALID_FILE_LOGIN.to_string()))
            },
        );
        assert!(matches!(
            missing,
            ClaudeLoginResolution::Ready(ClaudeCredentials {
                source: ClaudeCredentialSource::File,
                ..
            })
        ));
        assert_eq!(missing_file_loads.get(), 1);

        let file_loads = std::cell::Cell::new(0);
        let login = load_stored_claude_login_with(
            || {
                Ok(Some(
                    r#"{"claudeAiOauth":{"refreshToken":"stale-file-shape"}}"#.to_string(),
                ))
            },
            || {
                file_loads.set(file_loads.get() + 1);
                Ok(Some(VALID_FILE_LOGIN.to_string()))
            },
        );
        assert!(matches!(login, ClaudeLoginResolution::ExplicitLogout));
        assert_eq!(file_loads.get(), 0);

        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let scope = TestRefreshScope::new("claude", "keychain-explicit-logout");
        let binding = ProviderCacheBinding::primary(
            scope
                .resolve_current("fixture", "logged-in-account", b"marker")
                .unwrap(),
        );
        let mut gate = ClaudeUsageGate::default();
        gate.record_rate_limit(binding.clone(), None, now);
        assert!(gate.blocked_until_for(&binding, now).is_some());
        clear_claude_gate_for_login_resolution(&login, &mut gate);
        assert!(gate.blocked_until_for(&binding, now).is_none());

        let oauth_calls = std::cell::Cell::new(0);
        let setup_loads = std::cell::Cell::new(0);
        let setup_calls = std::cell::Cell::new(0);
        let (source, outcome) = fetch_claude_login_or_setup_with(
            login,
            |_| async {
                oauth_calls.set(oauth_calls.get() + 1);
                ("oauth", claude_test_success_outcome())
            },
            || {
                setup_loads.set(setup_loads.get() + 1);
                Ok(Some(claude_test_setup_token()))
            },
            |_| async {
                setup_calls.set(setup_calls.get() + 1);
                ("setup-token", claude_test_success_outcome())
            },
        )
        .await;
        assert_eq!(source, "setup-token");
        assert!(matches!(outcome, ProviderFetchOutcome::Success { .. }));
        assert_eq!(oauth_calls.get(), 0);
        assert_eq!(setup_loads.get(), 1);
        assert_eq!(setup_calls.get(), 1);
        scope.cleanup();
    }

    const MCP_OAUTH_ONLY_STORE: &str =
        r#"{"mcpOAuth":{"some-server":{"accessToken":"mcp-a","refreshToken":"mcp-r"}}}"#;

    #[test]
    fn claude_stored_login_resolution_classifies_every_store_shape() {
        for (raw, expected) in [
            (MCP_OAUTH_ONLY_STORE, "absent"),
            (r#"{"claudeAiOauth":null}"#, "absent"),
            (r#"{"claudeAiOauth":{}}"#, "terminal"),
            (r#"{"claudeAiOauth":{"accessToken":null}}"#, "terminal"),
            (
                r#"{"claudeAiOauth":{"refreshToken":"x"}}"#,
                "explicit-logout",
            ),
            (
                r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r"}}"#,
                "ready",
            ),
        ] {
            let actual = match resolve_stored_claude_login(raw, ClaudeCredentialSource::Keychain) {
                ClaudeLoginResolution::Absent => "absent",
                ClaudeLoginResolution::ExplicitLogout => "explicit-logout",
                ClaudeLoginResolution::Ready(_) => "ready",
                ClaudeLoginResolution::Terminal(_) => "terminal",
            };
            assert_eq!(actual, expected, "unexpected resolution for {raw}");
        }
    }

    /// A Keychain item that holds no Claude login must NOT fall through to
    /// `~/.claude/.credentials.json`. Deliberate: it is unproven whether the
    /// mcpOAuth-only shape is the post-logout shape, and if it is, falling
    /// through would silently resume a stale file token (and write rotated
    /// tokens back to it). Shadowing a valid file login is the intended
    /// behavior here — do not "fix" this by adding fall-through.
    #[test]
    fn claude_keychain_without_claude_login_does_not_fall_through_to_file() {
        let file_loads = std::cell::Cell::new(0);
        let login = load_stored_claude_login_with(
            || Ok(Some(MCP_OAUTH_ONLY_STORE.to_string())),
            || {
                file_loads.set(file_loads.get() + 1);
                Ok(Some(
                    r#"{"claudeAiOauth":{"accessToken":"file-access","refreshToken":"file-refresh"}}"#
                        .to_string(),
                ))
            },
        );
        assert!(matches!(login, ClaudeLoginResolution::Absent));
        assert_eq!(file_loads.get(), 0);
    }

    /// Issue #219: an mcpOAuth-only `Claude Code-credentials` item used to
    /// resolve to `Terminal` and fail closed with a permanent red error. It is
    /// absence, so the setup-token fallback must be reached.
    #[tokio::test]
    async fn issue_219_mcp_oauth_only_keychain_item_reaches_setup_token() {
        let login = load_stored_claude_login_with(
            || Ok(Some(MCP_OAUTH_ONLY_STORE.to_string())),
            || Ok(None),
        );
        assert!(matches!(login, ClaudeLoginResolution::Absent));

        let primary_calls = std::cell::Cell::new(0);
        let setup_loads = std::cell::Cell::new(0);
        let setup_calls = std::cell::Cell::new(0);
        let (source, outcome) = fetch_claude_login_or_setup_with(
            login,
            |_| async {
                primary_calls.set(primary_calls.get() + 1);
                ("oauth", claude_test_success_outcome())
            },
            || {
                setup_loads.set(setup_loads.get() + 1);
                Ok(Some(claude_test_setup_token()))
            },
            |_| async {
                setup_calls.set(setup_calls.get() + 1);
                ("setup-token", claude_test_success_outcome())
            },
        )
        .await;
        assert_eq!(source, "setup-token");
        assert!(matches!(outcome, ProviderFetchOutcome::Success { .. }));
        assert_eq!(primary_calls.get(), 0);
        assert_eq!(setup_loads.get(), 1);
        assert_eq!(setup_calls.get(), 1);
    }

    /// What `security -w` prints for a value with a non-printable byte.
    fn security_hex(value: &str) -> String {
        value.bytes().map(|b| format!("{b:02x}")).collect()
    }

    const SENTINEL_LOGIN: &str = r#"{"claudeAiOauth":"SENTINEL"}"#;
    const KEYCHAIN_EXIT_51: &str =
        "Claude credentials could not be loaded: Keychain read failed (security exit 51).";

    /// Issue #226: a login item holding "café" comes back from `security` as hex.
    #[test]
    fn issue_226_keychain_hex_output_decodes_to_the_stored_login() {
        const CAFE_LOGIN: &str = r#"{"claudeAiOauth":{"accessToken":"fake-access","refreshToken":"fake-refresh","subscriptionType":"café"}}"#;
        let stdout = format!("{}\n", security_hex(CAFE_LOGIN)).into_bytes();
        let raw = claude_keychain_item_output(Some(0), stdout)
            .unwrap()
            .unwrap();
        assert_eq!(raw, CAFE_LOGIN);
        assert!(matches!(
            resolve_stored_claude_login(&raw, ClaudeCredentialSource::Keychain),
            ClaudeLoginResolution::Ready(ref c) if c.subscription_type.as_deref() == Some("café")
        ));

        let ascii = r#"{"claudeAiOauth":{"accessToken":"fake-access"}}"#;
        let stdout = format!("{ascii}\n").into_bytes();
        assert_eq!(
            claude_keychain_item_output(Some(0), stdout),
            Ok(Some(ascii.to_string()))
        );
    }

    #[test]
    fn security_hex_decode_leaves_text_that_is_not_a_hex_rendering() {
        // Control: the accepted shape does decode.
        assert_eq!(
            decode_security_hex_output("636166c3a9").as_deref(),
            Some("café")
        );
        // Odd length, uppercase, not UTF-8, printable-only, plain text.
        for text in ["636166c3a", "636166C3A9", "ff", "6162", "fake-token"] {
            assert_eq!(decode_security_hex_output(text), None, "{text}");
            let bytes = text.as_bytes().to_vec();
            assert_eq!(
                claude_keychain_item_output(Some(0), bytes.clone()),
                Ok(Some(text.to_string()))
            );
            assert_eq!(
                claude_raw_token_output(Some(0), bytes),
                Ok(Some(text.to_string()))
            );
        }
        // A JSON-number item ("1234") is also a valid hex rendering, so it now
        // fails closed as malformed instead of reading as absent. Accepted in
        // the C1 plan: no login item holds a bare number.
        let raw = claude_keychain_item_output(Some(0), b"1234\n".to_vec())
            .unwrap()
            .unwrap();
        assert_eq!(raw, "\u{12}\u{34}");
        assert!(matches!(
            resolve_stored_claude_login(&raw, ClaudeCredentialSource::Keychain),
            ClaudeLoginResolution::Terminal(ref d) if d == CLAUDE_STORED_LOGIN_MALFORMED_ERROR
        ));
    }

    #[test]
    fn claude_setup_token_hex_output_decodes_and_trims_again() {
        let stdout = format!("{}\n", security_hex("fake-setup-token\n")).into_bytes();
        assert_eq!(
            claude_raw_token_output(Some(0), stdout),
            Ok(Some("fake-setup-token".to_string()))
        );
        // Only whitespace once decoded: empty, not a token.
        assert_eq!(
            claude_raw_token_output(Some(0), b"0a0a\n".to_vec()),
            Err(CLAUDE_SETUP_KEYCHAIN_EMPTY_ERROR.to_string())
        );
    }

    /// Issue #225: every read failure names its class; the setup-token item's
    /// messages never read as the login item's.
    #[test]
    fn claude_keychain_read_failures_carry_distinct_class_messages() {
        let cases = [
            (
                Some(51),
                vec![],
                KEYCHAIN_EXIT_51,
                "The Syrtis setup-token Keychain item could not be read (security exit 51).",
            ),
            (
                None,
                vec![],
                CLAUDE_KEYCHAIN_SIGNAL_ERROR,
                CLAUDE_SETUP_KEYCHAIN_SIGNAL_ERROR,
            ),
            (
                Some(0),
                vec![0xff],
                CLAUDE_KEYCHAIN_NOT_TEXT_ERROR,
                CLAUDE_SETUP_KEYCHAIN_NOT_TEXT_ERROR,
            ),
            (
                Some(0),
                b"\n".to_vec(),
                CLAUDE_KEYCHAIN_EMPTY_ERROR,
                CLAUDE_SETUP_KEYCHAIN_EMPTY_ERROR,
            ),
        ];
        for (exit, stdout, login, setup) in cases {
            assert_eq!(
                claude_keychain_item_output(exit, stdout.clone()),
                Err(login.to_string())
            );
            assert_eq!(
                claude_raw_token_output(exit, stdout),
                Err(setup.to_string())
            );
            assert_ne!(login, setup);
        }
        assert_ne!(
            CLAUDE_KEYCHAIN_SPAWN_ERROR,
            CLAUDE_SETUP_KEYCHAIN_SPAWN_ERROR
        );
        assert_eq!(
            claude_keychain_item_output(Some(44), b"x".to_vec()),
            Ok(None)
        );
        assert_eq!(claude_raw_token_output(Some(44), b"x".to_vec()), Ok(None));
    }

    /// Display test (c): each Terminal class survives resolution unchanged.
    #[test]
    fn claude_stored_login_terminal_carries_each_class_message() {
        for class in [
            CLAUDE_KEYCHAIN_SPAWN_ERROR,
            KEYCHAIN_EXIT_51,
            CLAUDE_KEYCHAIN_NOT_TEXT_ERROR,
            CLAUDE_KEYCHAIN_EMPTY_ERROR,
        ] {
            let file_loads = std::cell::Cell::new(0);
            let login = load_stored_claude_login_with(
                || Err(class.to_string()),
                || {
                    file_loads.set(file_loads.get() + 1);
                    Ok(None)
                },
            );
            assert!(
                matches!(login, ClaudeLoginResolution::Terminal(ref d) if d == class),
                "{class}"
            );
            assert_eq!(file_loads.get(), 0);
        }
        let login = load_stored_claude_login_with(
            || Ok(None),
            || Err(CLAUDE_CREDENTIALS_FILE_UNREADABLE_ERROR.to_string()),
        );
        assert!(matches!(
            login,
            ClaudeLoginResolution::Terminal(ref d) if d == CLAUDE_CREDENTIALS_FILE_UNREADABLE_ERROR
        ));
        for (raw, expected) in [
            ("{", CLAUDE_STORED_LOGIN_MALFORMED_ERROR),
            (
                r#"{"claudeAiOauth":{}}"#,
                CLAUDE_STORED_LOGIN_NO_ACCESS_TOKEN_ERROR,
            ),
            (SENTINEL_LOGIN, CLAUDE_STORED_LOGIN_MALFORMED_ERROR),
        ] {
            assert!(
                matches!(
                    resolve_stored_claude_login(raw, ClaudeCredentialSource::Keychain),
                    ClaudeLoginResolution::Terminal(ref d) if d == expected
                ),
                "{raw}"
            );
        }
    }

    /// Display tests (a) and (d): the Terminal text reaches the card verbatim,
    /// and neither request runs.
    #[tokio::test]
    async fn claude_terminal_display_reaches_the_card_verbatim() {
        let requests = std::cell::Cell::new(0);
        let setup_loads = std::cell::Cell::new(0);
        let (source, outcome) = fetch_claude_login_or_setup_with(
            ClaudeLoginResolution::Terminal(CLAUDE_STORED_LOGIN_MALFORMED_ERROR.to_string()),
            |_| async {
                requests.set(requests.get() + 1);
                ("oauth", claude_test_success_outcome())
            },
            || {
                setup_loads.set(setup_loads.get() + 1);
                Ok(Some(claude_test_setup_token()))
            },
            |_| async {
                requests.set(requests.get() + 1);
                ("setup-token", claude_test_success_outcome())
            },
        )
        .await;
        assert_eq!(source, "oauth");
        assert!(matches!(
            outcome,
            ProviderFetchOutcome::Failure(ProviderFetchFailure::Terminal { ref display })
                if display == CLAUDE_STORED_LOGIN_MALFORMED_ERROR
        ));
        assert_eq!((requests.get(), setup_loads.get()), (0, 0));

        let (source, outcome) = fetch_claude_login_or_setup_with(
            ClaudeLoginResolution::Absent,
            |_| async {
                requests.set(requests.get() + 1);
                ("oauth", claude_test_success_outcome())
            },
            || Err(CLAUDE_SETUP_KEYCHAIN_EMPTY_ERROR.to_string()),
            |_| async {
                requests.set(requests.get() + 1);
                ("setup-token", claude_test_success_outcome())
            },
        )
        .await;
        assert_eq!(source, "setup-token");
        assert!(matches!(
            outcome,
            ProviderFetchOutcome::Failure(ProviderFetchFailure::Terminal { ref display })
                if display == CLAUDE_SETUP_KEYCHAIN_EMPTY_ERROR
        ));
        assert_eq!(requests.get(), 0);
    }

    /// Display test (b) and config-dir class pass-through.
    #[test]
    fn claude_config_dir_account_shows_the_read_class_message() {
        for class in [
            CLAUDE_KEYCHAIN_SPAWN_ERROR,
            KEYCHAIN_EXIT_51,
            CLAUDE_KEYCHAIN_NOT_TEXT_ERROR,
            CLAUDE_KEYCHAIN_EMPTY_ERROR,
        ] {
            let error = load_claude_config_dir_credentials_with(G_TEST_CONFIG_DIR, |_| {
                Err(class.to_string())
            })
            .unwrap_err();
            assert_eq!(error, class);
        }
        let error = load_claude_config_dir_credentials_with(G_TEST_CONFIG_DIR, |_| {
            Ok(Some(SENTINEL_LOGIN.to_string()))
        })
        .unwrap_err();
        assert_eq!(error, CLAUDE_STORED_LOGIN_MALFORMED_ERROR);
    }

    /// serde's invalid-type error quotes the value, i.e. credential bytes; no
    /// card text may carry it, on the resolve path or the refresh reload path.
    #[tokio::test]
    async fn claude_malformed_login_error_never_quotes_the_stored_value() {
        // Control: the fixture does trigger a quoting serde error.
        let serde_error =
            serde_json::from_str::<ClaudeCredentialsRoot>(SENTINEL_LOGIN).unwrap_err();
        assert!(serde_error.to_string().contains("SENTINEL"));

        assert_eq!(
            parse_claude_credentials_data(SENTINEL_LOGIN, ClaudeCredentialSource::Keychain)
                .unwrap_err(),
            CLAUDE_STORED_LOGIN_MALFORMED_ERROR
        );
        assert!(matches!(
            resolve_stored_claude_login(SENTINEL_LOGIN, ClaudeCredentialSource::Keychain),
            ClaudeLoginResolution::Terminal(ref d) if !d.contains("SENTINEL")
        ));

        let scope = TestRefreshScope::new("claude", "sentinel-reload");
        let failure = refresh_claude_credentials_with(
            &claude_test_login_credentials(),
            &scope,
            |_| parse_claude_credentials_data(SENTINEL_LOGIN, ClaudeCredentialSource::Keychain),
            |_, _| async { Err(ProviderFetchFailure::terminal("request must not run")) },
            |_| Ok(()),
            |_| Ok(()),
            checkpoint_at(None),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            failure,
            ProviderFetchFailure::Terminal { ref display } if display == CLAUDE_STORED_LOGIN_MALFORMED_ERROR
        ));
        scope.cleanup();
    }

    fn timeout_diagnostic() -> SafeTransportDiagnostic {
        SafeTransportDiagnostic::from_facts(TransportErrorFacts::synthetic(
            true,
            false,
            TransportPhase::Request,
            None,
        ))
    }

    /// pr602 S5 (review 1810): a failed Cursor account's card keeps its own
    /// account key; a NeedsKey failure is published as `cursor-needs-key`.
    #[test]
    fn cursor_failure_keeps_its_account_key() {
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let failed = cursor_snapshot(
            &cache,
            ProviderId::Cursor,
            (
                Some("user_B".to_string()),
                Err(ProviderFetchFailure::terminal("Cursor usage API returned 500.")),
            ),
            now,
        )
        .unwrap();
        assert_eq!(failed.account_key.as_deref(), Some("user_B"));
        assert_eq!(failed.source, "oauth");

        let needs_key = cursor_snapshot(
            &cache,
            ProviderId::Cursor,
            (
                Some("user_C".to_string()),
                Err(ProviderFetchFailure::terminal(agent_cursor::NEEDS_KEY_MESSAGE)),
            ),
            now,
        )
        .unwrap();
        assert_eq!(needs_key.account_key.as_deref(), Some("user_C"));
        assert_eq!(needs_key.source, "cursor-needs-key");
    }

    #[test]
    fn copilot_malformed_optional_reset_remains_success_and_keeps_last_good() {
        let scope = TestRefreshScope::new("copilot", "lossy-optional-reset");
        let account_scope = scope
            .resolve_current("fixture", "account-a", b"marker-a")
            .unwrap();
        let binding = ProviderCacheBinding::primary(account_scope.clone());
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let fresh_at = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();

        apply_provider_outcome_with(
            &cache,
            ProviderId::Copilot,
            None,
            "oauth",
            fresh_at,
            ProviderFetchOutcome::Success {
                snapshot: cache_test_snapshot(ProviderId::Copilot, Ok(account_scope.clone()), fresh_at),
                cache_binding: Some(binding.clone()),
            },
            |_| {},
        )
        .unwrap();

        let response_at = fresh_at + chrono::Duration::minutes(1);
        let decoded = agent_copilot::decode_usage_response(
            r#"{
                "quota_reset_date": {"credential":"token-secret"},
                "quota_snapshots": {
                    "premium_interactions": {
                        "entitlement": 100,
                        "remaining": 60,
                        "percent_remaining": 60
                    }
                }
            }"#,
            response_at,
        );
        let outcome = match decoded {
            Ok((plan, windows)) => ProviderFetchOutcome::Success {
                snapshot: AgentUsageSnapshot {
                    agy_login_marker: None,
                    account_key: None,
                    client_id: ProviderId::Copilot,
                    source: "oauth".to_string(),
                    updated_at: response_at.to_rfc3339_opts(SecondsFormat::Millis, true),
                    identity: Some(AgentIdentity { email: None, plan }),
                    history_scope: Ok(HistoryScope::for_test(account_scope.as_str())),
                    account_scope: Ok(account_scope),
                    windows,
                    credits: None,
                    error: None,
                    transport_diagnostic: None,
                    summary_fallback: None,
                },
                cache_binding: Some(binding),
            },
            Err(failure) => ProviderFetchOutcome::Failure(failure),
        };
        let snapshot =
            apply_provider_outcome_with(&cache, ProviderId::Copilot, None, "oauth", response_at, outcome, |_| {})
                .unwrap();

        assert!(snapshot.error.is_none());
        assert_eq!(snapshot.windows.len(), 1);
        assert!((snapshot.windows[0].remaining_percent - 60.0).abs() < 0.01);
        assert!(snapshot.windows[0].resets_at.is_none());
        let cached = lock_last_good(&cache).entries[&account_slot(ProviderId::Copilot, None)].snapshot.clone();
        assert_eq!(cached.updated_at, snapshot.updated_at);
        assert_eq!(cached.windows.len(), 1);
        assert!(cached.error.is_none());
        assert!(cached.transport_diagnostic.is_none());
        scope.cleanup();
    }

    #[test]
    fn grokbot_adapter_preserves_only_same_request_transients() {
        let now = Utc.timestamp_opt(1_789_041_600, 0).single().unwrap();
        let scope = AccountScope::for_test("bot-account-a-personal");
        let binding = ProviderCacheBinding::primary(scope.clone());
        let other = ProviderCacheBinding::primary(AccountScope::for_test("bot-account-a-team"));
        let failures = [
            (
                "same request",
                Err(ProviderFetchFailure::transient(
                    "retry",
                    Some(binding.clone()),
                    timeout_diagnostic(),
                )),
                true,
            ),
            (
                "different team",
                Err(ProviderFetchFailure::transient(
                    "retry",
                    Some(other),
                    timeout_diagnostic(),
                )),
                false,
            ),
            (
                "unbound",
                Err(ProviderFetchFailure::transient(
                    "retry",
                    None,
                    timeout_diagnostic(),
                )),
                false,
            ),
            (
                "expired login",
                Err(ProviderFetchFailure::terminal("sign in again")),
                false,
            ),
            (
                "malformed meter",
                agent_grokbot::map_response("{}", now)
                    .map(Some)
                    .map_err(ProviderFetchFailure::terminal),
                false,
            ),
            ("signed out", Ok(None), false),
            (
                "no included allowance",
                agent_grokbot::map_response(
                    r#"{"hasNonZeroIncludedLimit":false,"usagePercent":0,
                        "nextResetTimestampUtc":"2026-09-15T12:00:00Z"}"#,
                    now,
                )
                .map(Some)
                .map_err(ProviderFetchFailure::terminal),
                false,
            ),
        ];
        for (label, failure, keep) in failures {
            let cache = Mutex::new(ProviderLastGoodCache::default());
            let mut data = agent_grokbot::map_response(
                r#"{
                "usagePercent": 25,
                "currentPeriodStart": "2026-09-08T12:00:00Z",
                "nextResetTimestampUtc": "2026-09-15T12:00:00Z"
            }"#,
                now,
            )
            .unwrap();
            data.account_scope = Ok(scope.clone());
            data.history_scope = Ok(HistoryScope::for_test("bot-history-a"));
            data.cache_binding = Some(binding.clone());
            let fresh = apply_provider_outcome_with(
                &cache,
                ProviderId::GrokBot,
                None,
                "oauth",
                now,
                grokbot_outcome(Ok(Some(data)), now),
                |_| {},
            )
            .unwrap();
            assert_eq!(fresh.windows[0].card_id, "weekly.v1");
            assert_eq!(fresh.windows[0].remaining_percent, 75.0);
            assert_eq!(lock_last_good(&cache).entries.len(), 1);
            let later = now + chrono::Duration::minutes(1);
            let result = apply_provider_outcome_with(
                &cache,
                ProviderId::GrokBot,
                None,
                "oauth",
                later,
                grokbot_outcome(failure, later),
                |_| panic!("failure must not enrich history"),
            );
            if keep {
                let fallback = result.unwrap();
                assert_eq!(fallback.updated_at, fresh.updated_at);
                assert_eq!(fallback.windows.len(), 1);
                assert!(fallback.error.is_some());
                assert!(fallback.account_scope.is_err());
            } else {
                assert!(
                    result.is_none_or(|snapshot| snapshot.windows.is_empty()),
                    "{label}"
                );
                assert!(lock_last_good(&cache).entries.is_empty(), "{label}");
            }
        }
    }

    /// A withheld Keychain consent has to reach Swift as a setup state, not as
    /// an error. Both travel as a `Terminal` failure with a non-nil `error`, so
    /// `source` is the only field that separates them — and Swift checks it
    /// before it checks `error`. If this mapping regresses, a user who answered
    /// "don't allow" is told the app is broken.
    #[test]
    fn withheld_keychain_consent_publishes_a_setup_source_not_an_error_source() {
        let now = Utc.timestamp_opt(1_757_000_000, 0).single().unwrap();
        let consent = grokbot_outcome(
            Err(ProviderFetchFailure::terminal(
                agent_grokbot::GROK_BOT_KEYCHAIN_CONSENT_REQUIRED,
            )),
            now,
        );
        assert_eq!(grokbot_failure_source(&consent), "keychain-consent");

        // Control: every other terminal failure keeps the old source, so this
        // test cannot pass by mapping everything to the new marker.
        let broken = grokbot_outcome(
            Err(ProviderFetchFailure::terminal("Could not read the Grok Bot login.")),
            now,
        );
        assert_eq!(grokbot_failure_source(&broken), "oauth");

        // A grant that did not produce access is its own state: the app has to
        // revert the stored answer, or the next poll reopens the dialog.
        #[cfg(target_os = "macos")]
        {
            let refused = grokbot_outcome(
                Err(ProviderFetchFailure::terminal(
                    crate::macos_safe_storage::KEYCHAIN_ACCESS_DENIED,
                )),
                now,
            );
            assert_eq!(grokbot_failure_source(&refused), "keychain-denied");
        }
        let success = grokbot_outcome(
            agent_grokbot::map_response(
                r#"{"usagePercent":25,"nextResetTimestampUtc":"2099-01-01T00:00:00Z"}"#,
                now,
            )
            .map(Some)
            .map_err(ProviderFetchFailure::terminal),
            now,
        );
        assert_eq!(grokbot_failure_source(&success), "oauth");

        // And the source survives into the published snapshot, which is what
        // Swift actually reads.
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let snapshot = apply_provider_outcome_with(
            &cache,
            ProviderId::GrokBot,
            None,
            grokbot_failure_source(&consent),
            now,
            consent,
            |_| panic!("a consent prompt must not enrich history"),
        )
        .expect("a withheld consent must still publish a card");
        assert_eq!(snapshot.source, "keychain-consent");
        assert!(snapshot.windows.is_empty());
        assert_eq!(
            snapshot.error.as_deref(),
            Some(agent_grokbot::GROK_BOT_KEYCHAIN_CONSENT_REQUIRED)
        );
    }

    #[test]
    fn last_good_same_binding_fallback_preserves_clean_snapshot_without_enrichment() {
        let scope = TestRefreshScope::new("codex", "last-good-same-binding");
        let account_scope = scope
            .resolve_current("fixture", "account-a", b"marker-a")
            .unwrap();
        let binding = ProviderCacheBinding::primary(account_scope.clone());
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let fresh_at = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let failure_at = fresh_at + chrono::Duration::minutes(1);
        let enrich_calls = std::cell::Cell::new(0);

        let fresh = apply_provider_outcome_with(
            &cache,
            ProviderId::Codex,
            None,
            "oauth",
            fresh_at,
            ProviderFetchOutcome::Success {
                snapshot: cache_test_snapshot(ProviderId::Codex, Ok(account_scope), fresh_at),
                cache_binding: Some(binding.clone()),
            },
            |snapshot| {
                enrich_calls.set(enrich_calls.get() + 1);
                snapshot.windows[0].pace_status = PaceStatusPayload {
                    state: PaceState::Available,
                    window_key: Some("main.session.v1".to_string()),
                    duration_seconds: Some(300 * 60),
                    duration_source: Some(DurationSource::Contract),
                    complete_cycles: 6,
                    reason: None,
                };
                snapshot.windows[0].historical_pace = Some(HistoricalPacePayload {
                    expected_used_percent: 35.0,
                    eta_seconds: Some(1_800.0),
                    will_last_to_reset: false,
                    run_out_probability: Some(0.42),
                });
            },
        )
        .unwrap();
        assert_eq!(enrich_calls.get(), 1);

        let fallback = apply_provider_outcome_with(
            &cache,
            ProviderId::Codex,
            None,
            "oauth",
            failure_at,
            ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                "Codex usage request failed. Retrying automatically.",
                Some(binding.clone()),
                timeout_diagnostic(),
            )),
            |_| enrich_calls.set(enrich_calls.get() + 1),
        )
        .unwrap();
        assert_eq!(enrich_calls.get(), 1);
        assert_eq!(fallback.updated_at, fresh.updated_at);
        assert_eq!(fallback.source, fresh.source);
        assert_eq!(
            fallback.identity.as_ref().unwrap().plan.as_deref(),
            Some("Fixture")
        );
        assert_eq!(fallback.windows.len(), 1);
        assert_eq!(fallback.windows[0].pace_status.complete_cycles, 6);
        assert_eq!(
            fallback.windows[0]
                .historical_pace
                .as_ref()
                .map(|pace| pace.expected_used_percent),
            Some(35.0)
        );
        assert_eq!(
            fallback
                .credits
                .as_ref()
                .and_then(|credits| credits.remaining),
            Some(-2.5)
        );
        assert!(matches!(
            fallback.account_scope,
            Err(AccountScopeError::NoTrustedEvidence)
        ));
        assert!(fallback.error.is_some());
        assert_eq!(
            fallback
                .transport_diagnostic
                .map(|diagnostic| diagnostic.category),
            Some(TransportCategory::Timeout)
        );

        let cached = lock_last_good(&cache)
            .entries
            .get(&account_slot(ProviderId::Codex, None))
            .unwrap()
            .snapshot
            .clone();
        assert!(cached.error.is_none());
        assert!(cached.transport_diagnostic.is_none());
        drop(cached);

        let fallback_again = apply_provider_outcome_with(
            &cache,
            ProviderId::Codex,
            None,
            "oauth",
            failure_at + chrono::Duration::minutes(1),
            ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                "Codex usage request failed. Retrying automatically.",
                Some(binding.clone()),
                SafeTransportDiagnostic::server_error(503),
            )),
            |_| enrich_calls.set(enrich_calls.get() + 1),
        )
        .unwrap();
        assert_eq!(enrich_calls.get(), 1);
        assert_eq!(fallback_again.updated_at, fresh.updated_at);
        assert_eq!(fallback_again.windows[0].pace_status.complete_cycles, 6);

        let dns_fallback = apply_provider_outcome_with(
            &cache,
            ProviderId::Codex,
            None,
            "oauth",
            failure_at + chrono::Duration::minutes(2),
            ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                "Codex usage request failed. Retrying automatically.",
                Some(binding),
                SafeTransportDiagnostic::from_facts(TransportErrorFacts {
                    is_timeout: false,
                    is_connect: true,
                    is_dns: true,
                    is_tls: false,
                    phase: TransportPhase::Request,
                    raw_os_code: None,
                }),
            )),
            |_| enrich_calls.set(enrich_calls.get() + 1),
        )
        .unwrap();
        assert_eq!(enrich_calls.get(), 1);
        assert_eq!(dns_fallback.updated_at, fresh.updated_at);
        assert_eq!(dns_fallback.windows[0].pace_status.complete_cycles, 6);
        assert_eq!(
            dns_fallback
                .transport_diagnostic
                .map(|diagnostic| diagnostic.category),
            Some(TransportCategory::Dns)
        );
        scope.cleanup();
    }

    #[test]
    fn opencode_go_success_is_cached_and_survives_a_same_binding_transient() {
        // Regression for the OpenCode Go provider: `usable_success` must admit
        // client_id "opencode" so a successful Go fetch enters PROVIDER_LAST_GOOD
        // and a later transient failure keeps the last-good card. Dropping
        // "opencode" from `usable_success` turns this red: the success is never
        // cached, so the transient failure returns a bare error instead.
        let scope = TestRefreshScope::new("opencode", "opencode-last-good");
        let account_scope = scope
            .resolve_current("fixture", "account-go", b"marker-go")
            .unwrap();
        let binding = ProviderCacheBinding::primary(account_scope.clone());
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let fresh_at = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let failure_at = fresh_at + chrono::Duration::minutes(1);

        let fresh = apply_provider_outcome_with(
            &cache,
            ProviderId::OpenCode,
            None,
            "api",
            fresh_at,
            ProviderFetchOutcome::Success {
                snapshot: cache_test_snapshot(ProviderId::OpenCode, Ok(account_scope), fresh_at),
                cache_binding: Some(binding.clone()),
            },
            |_| {},
        )
        .unwrap();
        assert!(fresh.error.is_none());
        assert_eq!(fresh.windows.len(), 1);
        // The success reached the cache under the opencode slot.
        assert!(lock_last_good(&cache)
            .entries
            .contains_key(&account_slot(ProviderId::OpenCode, None)));

        let fallback = apply_provider_outcome_with(
            &cache,
            ProviderId::OpenCode,
            None,
            "api",
            failure_at,
            ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                "OpenCode Go usage request failed. Retrying automatically.",
                Some(binding.clone()),
                timeout_diagnostic(),
            )),
            |_| {},
        )
        .unwrap();
        // The last-good window is preserved; the current error rides on top.
        assert_eq!(fallback.updated_at, fresh.updated_at);
        assert_eq!(fallback.windows.len(), 1);
        assert_eq!(fallback.windows[0].label_for_test(), "Session");
        assert!(fallback.error.is_some());
        scope.cleanup();
    }

    #[test]
    fn last_good_mismatch_unbound_terminal_and_absent_clear_cache() {
        let scope = TestRefreshScope::new("codex", "last-good-clear");
        let scope_a = scope
            .resolve_current("fixture", "account-a", b"marker-a")
            .unwrap();
        let scope_b = scope
            .resolve_current("fixture", "account-b", b"marker-b")
            .unwrap();
        let binding_a = ProviderCacheBinding::primary(scope_a.clone());
        let binding_b = ProviderCacheBinding::primary(scope_b);
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();

        for failure in [
            ProviderFetchFailure::transient("mismatch", Some(binding_b), timeout_diagnostic()),
            ProviderFetchFailure::transient("unbound", None, timeout_diagnostic()),
            ProviderFetchFailure::terminal("terminal"),
        ] {
            let cache = Mutex::new(ProviderLastGoodCache::default());
            apply_provider_outcome_with(
                &cache,
                ProviderId::Codex,
                None,
                "oauth",
                now,
                ProviderFetchOutcome::Success {
                    snapshot: cache_test_snapshot(ProviderId::Codex, Ok(scope_a.clone()), now),
                    cache_binding: Some(binding_a.clone()),
                },
                |_| {},
            );
            let result = apply_provider_outcome_with(
                &cache,
                ProviderId::Codex,
                None,
                "oauth",
                now + chrono::Duration::seconds(1),
                ProviderFetchOutcome::Failure(failure),
                |_| panic!("failure must not enrich"),
            )
            .unwrap();
            assert!(result.windows.is_empty());
            assert!(!lock_last_good(&cache).entries.contains_key(&account_slot(ProviderId::Codex, None)));
        }

        let cache = Mutex::new(ProviderLastGoodCache::default());
        apply_provider_outcome_with(
            &cache,
            ProviderId::Codex,
            None,
            "oauth",
            now,
            ProviderFetchOutcome::Success {
                snapshot: cache_test_snapshot(ProviderId::Codex, Ok(scope_a), now),
                cache_binding: Some(binding_a),
            },
            |_| {},
        );
        assert!(apply_provider_outcome_with(
            &cache,
            ProviderId::Codex,
            None,
            "oauth",
            now,
            ProviderFetchOutcome::Absent,
            |_| panic!("absent must not enrich"),
        )
        .is_none());
        assert!(!lock_last_good(&cache).entries.contains_key(&account_slot(ProviderId::Codex, None)));
        scope.cleanup();
    }

    #[test]
    fn uncacheable_or_invalid_success_clears_prior_last_good() {
        let scope = TestRefreshScope::new("antigravity", "last-good-uncacheable");
        let account_scope = scope
            .resolve_current("fixture", "account-a", b"marker-a")
            .unwrap();
        let binding = ProviderCacheBinding::primary(account_scope.clone());
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();

        let cache = Mutex::new(ProviderLastGoodCache::default());
        apply_provider_outcome_with(
            &cache,
            ProviderId::Antigravity,
            None,
            "oauth",
            now,
            ProviderFetchOutcome::Success {
                snapshot: cache_test_snapshot(ProviderId::Antigravity, Ok(account_scope.clone()), now),
                cache_binding: Some(binding.clone()),
            },
            |_| {},
        );
        let anonymous = apply_provider_outcome_with(
            &cache,
            ProviderId::Antigravity,
            None,
            "local",
            now,
            ProviderFetchOutcome::Success {
                snapshot: cache_test_snapshot(
                    ProviderId::Antigravity,
                    Err(AccountScopeError::NoTrustedEvidence),
                    now,
                ),
                cache_binding: None,
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(anonymous.windows.len(), 1);
        assert!(!lock_last_good(&cache).entries.contains_key(&account_slot(ProviderId::Antigravity, None)));

        apply_provider_outcome_with(
            &cache,
            ProviderId::Antigravity,
            None,
            "oauth",
            now,
            ProviderFetchOutcome::Success {
                snapshot: cache_test_snapshot(ProviderId::Antigravity, Ok(account_scope.clone()), now),
                cache_binding: Some(binding.clone()),
            },
            |_| {},
        );
        let mut empty = cache_test_snapshot(ProviderId::Antigravity, Ok(account_scope.clone()), now);
        empty.windows.clear();
        let live_empty = apply_provider_outcome_with(
            &cache,
            ProviderId::Antigravity,
            None,
            "oauth",
            now,
            ProviderFetchOutcome::Success {
                snapshot: empty,
                cache_binding: Some(binding.clone()),
            },
            |_| {},
        )
        .unwrap();
        assert!(live_empty.windows.is_empty());
        assert!(!lock_last_good(&cache).entries.contains_key(&account_slot(ProviderId::Antigravity, None)));

        apply_provider_outcome_with(
            &cache,
            ProviderId::Antigravity,
            None,
            "oauth",
            now,
            ProviderFetchOutcome::Success {
                snapshot: cache_test_snapshot(ProviderId::Antigravity, Ok(account_scope), now),
                cache_binding: Some(binding),
            },
            |_| {},
        );
        let enrich_calls = std::cell::Cell::new(0);
        let invalid = apply_provider_outcome_with(
            &cache,
            ProviderId::Antigravity,
            None,
            "oauth",
            now,
            ProviderFetchOutcome::Success {
                snapshot: cache_test_snapshot(
                    ProviderId::Antigravity,
                    Err(AccountScopeError::MetadataRead),
                    now,
                ),
                cache_binding: None,
            },
            |_| enrich_calls.set(enrich_calls.get() + 1),
        )
        .unwrap();
        assert!(invalid.windows.is_empty());
        assert_eq!(enrich_calls.get(), 0);
        assert!(!lock_last_good(&cache).entries.contains_key(&account_slot(ProviderId::Antigravity, None)));
        scope.cleanup();
    }

    #[tokio::test]
    async fn status_before_body_enforces_terminal_transient_and_claude_exception() {
        use std::cell::Cell;

        for status in [401, 403, 418, 429, 500, 503] {
            let reads = Cell::new(0);
            let result = read_response_body(status, false, || async {
                reads.set(reads.get() + 1);
                Ok("sensitive body".to_string())
            })
            .await;
            assert_eq!(reads.get(), 0, "status {status} must not read body");
            match status {
                429 | 500 | 503 => {
                    assert!(matches!(result, Err(ResponseReadFailure::Transient(_))))
                }
                _ => assert_eq!(result, Err(ResponseReadFailure::Terminal(status))),
            }
        }

        let reads = Cell::new(0);
        let body = read_response_body(200, false, || async {
            reads.set(reads.get() + 1);
            Ok("success".to_string())
        })
        .await
        .unwrap();
        assert_eq!(body, "success");
        assert_eq!(reads.get(), 1);

        let reads = Cell::new(0);
        let failure = read_response_body(200, false, || async {
            reads.set(reads.get() + 1);
            Err(TransportErrorFacts::synthetic(
                false,
                false,
                TransportPhase::ResponseBody,
                Some(54),
            ))
        })
        .await
        .unwrap_err();
        assert_eq!(reads.get(), 1);
        assert!(matches!(
            failure,
            ResponseReadFailure::Transient(SafeTransportDiagnostic {
                category: TransportCategory::ConnectionReset,
                os_code: Some(54),
                ..
            })
        ));

        let reads = Cell::new(0);
        let body = read_response_body(403, true, || async {
            reads.set(reads.get() + 1);
            Ok("missing user:profile".to_string())
        })
        .await
        .unwrap();
        assert_eq!(body, "missing user:profile");
        assert_eq!(reads.get(), 1);

        let reads = Cell::new(0);
        let failure = read_response_body(403, true, || async {
            reads.set(reads.get() + 1);
            Err(TransportErrorFacts::synthetic(
                true,
                false,
                TransportPhase::ResponseBody,
                None,
            ))
        })
        .await
        .unwrap_err();
        assert_eq!(reads.get(), 1);
        assert_eq!(failure, ResponseReadFailure::Terminal(403));
    }

    #[test]
    fn kiro_success_is_cached_and_survives_a_same_binding_transient() {
        // A Kiro success has a non-empty window, so `usable_success("kiro")`
        // admits it to the last-good cache; a later same-binding transient
        // failure then replays that card instead of returning a bare error.
        // Drop "kiro" from `usable_success` and the fallback below carries no
        // window.
        let scope = TestRefreshScope::new("kiro", "kiro-last-good");
        let account_scope = scope
            .resolve_current("fixture", "account-a", b"marker-a")
            .unwrap();
        let binding = ProviderCacheBinding::primary(account_scope.clone());
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let fresh_at = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let failure_at = fresh_at + chrono::Duration::minutes(1);

        apply_provider_outcome_with(
            &cache,
            ProviderId::Kiro,
            None,
            "oauth",
            fresh_at,
            ProviderFetchOutcome::Success {
                snapshot: cache_test_snapshot(ProviderId::Kiro, Ok(account_scope), fresh_at),
                cache_binding: Some(binding.clone()),
            },
            |_| {},
        )
        .unwrap();

        let fallback = apply_provider_outcome_with(
            &cache,
            ProviderId::Kiro,
            None,
            "oauth",
            failure_at,
            ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                "Kiro usage request failed. Retrying automatically.",
                Some(binding.clone()),
                timeout_diagnostic(),
            )),
            |_| {},
        )
        .unwrap();
        assert_eq!(
            fallback.windows.len(),
            1,
            "a kiro transient must replay the cached window"
        );
        assert!(fallback.error.is_some());
        assert!(matches!(
            fallback.account_scope,
            Err(AccountScopeError::NoTrustedEvidence)
        ));
    }

    #[tokio::test]
    async fn verified_binding_failure_prevents_every_provider_request() {
        // The ids label one generic call rather than dispatching per provider;
        // walking the table keeps the label list from drifting (it had lost
        // grok-bot) without claiming more coverage than the call gives.
        for provider in QUOTA_PROVIDERS.iter().map(|provider| provider.id.as_str()) {
            let sends = std::cell::Cell::new(0);
            let result: Result<(), &str> =
                request_after_verified_binding(Err::<(), _>("scope unavailable"), |()| async {
                    sends.set(sends.get() + 1);
                    Ok(())
                })
                .await;
            assert_eq!(result, Err("scope unavailable"), "{provider}");
            assert_eq!(sends.get(), 0, "{provider}");
        }
    }

    // ---- Perplexity: what its CLI said, as a card ----

    fn perplexity_ready(credits: Option<f64>) -> PendingOutcome {
        let scope = AccountScope::for_test("perplexity-one");
        perplexity_pending(ProviderId::Perplexity, agent_perplexity::PerplexityLoad::Ready(
            agent_perplexity::PerplexityData {
                identity: None,
                account_scope: Ok(scope.clone()),
                history_scope: Err(AccountScopeError::NoTrustedEvidence),
                cache_binding: Some(ProviderCacheBinding::primary(scope)),
                windows: Vec::new(),
                credits,
            },
        ))
    }

    fn perplexity_failed(failure: ProviderFetchFailure) -> PendingOutcome {
        perplexity_pending(ProviderId::Perplexity, agent_perplexity::PerplexityLoad::Failed(failure))
    }

    /// A balance without a weekly allowance is a whole card, and it stays when
    /// the next poll cannot reach Perplexity.
    #[test]
    fn a_perplexity_balance_alone_survives_a_failed_poll() {
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let publish = |pending| {
            finalize_pending_outcomes_with(&cache, vec![pending], |_| Ok(Vec::new()))
        };
        let first = publish(perplexity_ready(Some(4000.0)));
        assert_eq!(first[0].client_id.as_str(), "perplexity");
        assert_eq!(first[0].source, "cli");
        assert!(first[0].error.is_none());
        let failed = publish(perplexity_failed(ProviderFetchFailure::transient(
            "later",
            Some(ProviderCacheBinding::primary(AccountScope::for_test("perplexity-one"))),
            SafeTransportDiagnostic::of(TransportCategory::Timeout),
        )));
        assert_eq!(failed[0].error.as_deref(), Some("later"));
        assert_eq!(
            failed[0].credits.as_ref().and_then(|credits| credits.remaining),
            Some(4000.0)
        );
        // Another account's failure never shows this account's balance.
        let other = publish(perplexity_failed(ProviderFetchFailure::transient(
            "later",
            Some(ProviderCacheBinding::primary(AccountScope::for_test("perplexity-two"))),
            SafeTransportDiagnostic::of(TransportCategory::Timeout),
        )));
        assert!(other[0].credits.is_none());
    }

    #[test]
    fn a_signed_out_perplexity_cli_is_a_setup_card_and_a_missing_one_is_no_card() {
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let publish = |pending| {
            finalize_pending_outcomes_with(&cache, vec![pending], |_| Ok(Vec::new()))
        };
        let card = publish(perplexity_failed(ProviderFetchFailure::terminal(
            agent_perplexity::SIGNED_OUT,
        )));
        assert_eq!(card[0].source, "unconfigured");
        assert_eq!(card[0].error.as_deref(), Some(agent_perplexity::SIGNED_OUT));
        assert!(publish(perplexity_pending(ProviderId::Perplexity, agent_perplexity::PerplexityLoad::Absent)).is_empty());
    }

    // ---- #324: the provider table is the single registration point ----

    fn table_test_snapshot(client_id: ProviderId) -> AgentUsageSnapshot {
        cache_test_snapshot(
            client_id,
            Err(AccountScopeError::NoTrustedEvidence),
            Utc.timestamp_opt(1_800_000_000, 0).single().unwrap(),
        )
    }

    fn ids(snapshots: &[AgentUsageSnapshot]) -> Vec<&str> {
        snapshots.iter().map(|s| s.client_id.as_str()).collect()
    }

    fn stub(
        snapshots: Vec<AgentUsageSnapshot>,
    ) -> Pin<Box<dyn Future<Output = Vec<AgentUsageSnapshot>>>> {
        Box::pin(async move { snapshots })
    }

    #[test]
    fn the_provider_table_is_todays_card_order() {
        // Pinned on purpose. The consistency checks walk the table, so they
        // stop checking a provider that is REMOVED from it; this is the check
        // that covers every provider for that case (a few older selftests
        // happen to name codex, kiro and opencode directly).
        let ids: Vec<&str> = QUOTA_PROVIDERS.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "codex",
                "claude",
                "antigravity",
                "copilot",
                "cursor",
                "grok",
                "grok-bot",
                "kiro",
                "opencode",
                "droid",
                "perplexity"
            ]
        );
    }

    #[tokio::test]
    async fn fetches_land_in_table_order_whatever_order_they_finish_in() {
        let slow_first: Pin<Box<dyn Future<Output = Vec<AgentUsageSnapshot>>>> = Box::pin(async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            vec![table_test_snapshot(ProviderId::Test("a"))]
        });
        let out = fetch_in_order(vec![slow_first, stub(vec![table_test_snapshot(ProviderId::Test("b"))])]).await;
        assert_eq!(ids(&out), ["a", "b"]);
    }

    #[tokio::test]
    async fn an_empty_fetch_contributes_no_card_and_a_multi_account_fetch_keeps_its_order() {
        let out = fetch_in_order(vec![
            stub(vec![table_test_snapshot(ProviderId::Test("a"))]),
            stub(Vec::new()),
            stub(vec![table_test_snapshot(ProviderId::Test("c1")), table_test_snapshot(ProviderId::Test("c2"))]),
        ])
        .await;
        assert_eq!(ids(&out), ["a", "c1", "c2"]);
    }

    #[tokio::test]
    async fn fetches_run_concurrently() {
        // Each stub finishes only after the other has started, so awaiting
        // them one after another deadlocks and the timeout fails the test.
        let (a_started, a_seen) = tokio::sync::oneshot::channel::<()>();
        let (b_started, b_seen) = tokio::sync::oneshot::channel::<()>();
        let a: Pin<Box<dyn Future<Output = Vec<AgentUsageSnapshot>>>> = Box::pin(async move {
            a_started.send(()).unwrap();
            b_seen.await.unwrap();
            vec![table_test_snapshot(ProviderId::Test("a"))]
        });
        let b: Pin<Box<dyn Future<Output = Vec<AgentUsageSnapshot>>>> = Box::pin(async move {
            b_started.send(()).unwrap();
            a_seen.await.unwrap();
            vec![table_test_snapshot(ProviderId::Test("b"))]
        });
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            fetch_in_order(vec![a, b]),
        )
        .await
        .expect("fetches must be polled concurrently");
        assert_eq!(ids(&out), ["a", "b"]);
    }

    #[tokio::test]
    async fn each_fetch_is_handed_its_own_entry_id() {
        // Each stub publishes whatever id it is handed, so the output ids are
        // exactly the ids `fetch_table` passed in.
        fn echo(id: ProviderId) -> ProviderFetch {
            provider_fetch(async move {
                vec![PendingOutcome::new(
                    id,
                    None,
                    "fixture",
                    ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(String::new())),
                )]
            })
        }
        let table = [
            QuotaProvider { id: ProviderId::Test("first"), fetch: echo },
            QuotaProvider { id: ProviderId::Test("second"), fetch: echo },
        ];
        assert_eq!(ids(&fetch_table(&table).await), ["first", "second"]);
    }

    #[test]
    fn the_caller_id_is_stamped_on_a_successful_snapshot() {
        // A snapshot built under another id is published under the caller's
        // id. The slot is computed from the caller's id either way; what the
        // stamp changes is the published id and the `usable_success` verdict
        // that decides whether the snapshot is cached in that slot.
        let scope = TestRefreshScope::new("kiro", "kiro-stamp");
        let account_scope = scope
            .resolve_current("fixture", "account-a", b"marker-a")
            .unwrap();
        let binding = ProviderCacheBinding::primary(account_scope.clone());
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let built_under = ProviderId::Test("written-by-the-fetch");
        let fixture = cache_test_snapshot(built_under, Ok(account_scope), now);
        // Control: the fixture really carries the other id going in.
        assert_eq!(fixture.client_id, built_under);
        let snapshot = apply_provider_outcome_with(
            &cache,
            ProviderId::Kiro,
            None,
            "oauth",
            now,
            ProviderFetchOutcome::Success {
                snapshot: fixture,
                cache_binding: Some(binding),
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(snapshot.client_id, ProviderId::Kiro);
        let cache = lock_last_good(&cache);
        assert!(cache.entries.contains_key(&account_slot(ProviderId::Kiro, None)));
    }

    #[test]
    fn every_provider_in_the_table_has_a_usable_success_rule() {
        // A missing arm no longer compiles (the match is exhaustive); this
        // checks that each arm accepts its provider's success shape.
        let base = table_test_snapshot(ProviderId::Test("any")).windows[0].clone();
        let card = |id: &str| base.clone().with_identity(id, Some(id.to_string()), None, None);
        for provider in QUOTA_PROVIDERS {
            let mut snapshot = table_test_snapshot(provider.id);
            snapshot.windows = vec![
                card("session.v1"),
                card("billing.weekly.v1"),
                card(agent_grokbot::WEEKLY_WINDOW_KEY),
            ];
            assert!(
                usable_success(&snapshot),
                "{} has no usable_success rule; a transient failure would drop its last-good card",
                provider.id.as_str()
            );
        }
        // A Codex window alone is a success, with no credits reading.
        let mut codex_without_credits = table_test_snapshot(ProviderId::Codex);
        codex_without_credits.credits = None;
        codex_without_credits.windows = vec![card("session.v1")];
        assert!(
            usable_success(&codex_without_credits),
            "a Codex window without a credits reading is still a success"
        );
        // Grok's own CLI may name a month; the 1.x meters need their week.
        for (source, usable) in [("cli", true), ("oauth", false)] {
            let mut monthly = table_test_snapshot(ProviderId::Grok);
            monthly.source = source.to_string();
            monthly.windows = vec![card(agent_grok::MONTHLY_WINDOW_KEY)];
            assert_eq!(usable_success(&monthly), usable, "{source}");
            monthly.windows.clear();
            assert!(!usable_success(&monthly), "{source}");
        }
        // Control: the same success shape under the test-only fixture id is
        // refused, so a success shape alone does not make an arm pass.
        let mut stranger = table_test_snapshot(ProviderId::Test("not-a-provider"));
        stranger.windows = vec![card("session.v1")];
        assert!(!usable_success(&stranger));
    }

    #[derive(Debug)]
    struct SensitiveTestError(&'static str);

    impl std::fmt::Display for SensitiveTestError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str(self.0)
        }
    }

    impl std::error::Error for SensitiveTestError {}

    #[derive(Debug)]
    struct NestedTestError {
        source: Box<dyn std::error::Error + Send + Sync>,
    }

    impl NestedTestError {
        fn new(source: impl std::error::Error + Send + Sync + 'static) -> Self {
            Self {
                source: Box::new(source),
            }
        }
    }

    impl std::fmt::Display for NestedTestError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("nested transport failure")
        }
    }

    impl std::error::Error for NestedTestError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(self.source.as_ref())
        }
    }

    #[derive(Debug, Clone, Copy)]
    struct InjectedDnsFailureResolver;

    impl reqwest::dns::Resolve for InjectedDnsFailureResolver {
        fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
            Box::pin(async {
                Err(Box::new(DnsResolutionError::new(SensitiveTestError(
                    "token-secret user@example.invalid /private/credential/path",
                )))
                    as Box<dyn std::error::Error + Send + Sync>)
            })
        }
    }

    #[tokio::test]
    async fn typed_gai_adapter_preserves_loopback_addresses_without_network_io() {
        let name: reqwest::dns::Name = "127.0.0.1".parse().unwrap();
        let addresses = reqwest::dns::Resolve::resolve(&TypedGaiResolver, name)
            .await
            .unwrap()
            .collect::<Vec<_>>();
        assert!(!addresses.is_empty());
        assert!(addresses.iter().all(|address| address.ip().is_loopback()));
        assert!(provider_http_client_builder().build().is_ok());
    }

    #[tokio::test]
    async fn injected_typed_dns_failure_is_classified_without_source_disclosure() {
        let client = reqwest::Client::builder()
            .no_proxy()
            .dns_resolver(InjectedDnsFailureResolver)
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .unwrap();
        let error = client
            .get("http://account-123.example.invalid/private/path?token=token-secret")
            .send()
            .await
            .unwrap_err();
        let diagnostic = SafeTransportDiagnostic::from_facts(TransportErrorFacts::from_reqwest(
            &error,
            TransportPhase::Request,
        ));
        assert_eq!(diagnostic.category, TransportCategory::Dns);
        let wire = serde_json::to_string(&diagnostic).unwrap();
        assert_eq!(wire, r#"{"category":"dns"}"#);
        for secret in [
            "token-secret",
            "user@example.invalid",
            "account-123",
            "example.invalid",
            "/private/path",
            "/private/credential/path",
        ] {
            assert!(!wire.contains(secret));
        }
    }

    #[test]
    fn nested_typed_sources_are_found_without_text_classification() {
        let dns_error = NestedTestError::new(std::io::Error::other(DnsResolutionError::new(
            SensitiveTestError("token-secret"),
        )));
        let dns_facts = transport_source_facts(&dns_error);
        assert!(dns_facts.is_dns);
        assert!(!dns_facts.is_tls);
        assert_eq!(dns_facts.raw_os_code, None);

        let tls_error = NestedTestError::new(std::io::Error::other(rustls::Error::General(
            "token-secret".to_string(),
        )));
        let tls_facts = transport_source_facts(&tls_error);
        assert!(!tls_facts.is_dns);
        assert!(tls_facts.is_tls);
        assert_eq!(tls_facts.raw_os_code, None);

        let os_error =
            NestedTestError::new(std::io::Error::other(std::io::Error::from_raw_os_error(61)));
        assert_eq!(transport_source_facts(&os_error).raw_os_code, Some(61));
    }

    #[tokio::test]
    async fn loopback_plaintext_on_tls_endpoint_is_classified_as_tls() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut client_hello = [0_u8; 1024];
            let _ = stream.read(&mut client_hello).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                .await;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        });
        let client = provider_http_client_builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(3))
            .build()
            .unwrap();
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client.get(format!("https://{address}/")).send(),
        )
        .await
        .expect("loopback TLS request timed out")
        .unwrap_err();
        let facts = TransportErrorFacts::from_reqwest(&error, TransportPhase::Request);
        assert!(facts.is_tls);
        assert_eq!(
            SafeTransportDiagnostic::from_facts(facts).category,
            TransportCategory::Tls
        );
        server.await.unwrap();
    }

    #[test]
    fn transport_diagnostic_precedence_and_generic_categories_are_stable() {
        let facts =
            |is_timeout, is_connect, is_dns, is_tls, phase, raw_os_code| TransportErrorFacts {
                is_timeout,
                is_connect,
                is_dns,
                is_tls,
                phase,
                raw_os_code,
            };
        let category = |facts| SafeTransportDiagnostic::from_facts(facts).category;

        assert_eq!(
            category(facts(
                true,
                true,
                true,
                true,
                TransportPhase::Request,
                Some(61),
            )),
            TransportCategory::Timeout
        );
        assert_eq!(
            category(facts(
                false,
                true,
                true,
                true,
                TransportPhase::Request,
                Some(61),
            )),
            TransportCategory::ConnectionRefused
        );
        assert_eq!(
            category(facts(
                false,
                true,
                true,
                true,
                TransportPhase::Request,
                Some(54),
            )),
            TransportCategory::ConnectionReset
        );
        assert_eq!(
            category(facts(
                false,
                true,
                true,
                true,
                TransportPhase::Request,
                None,
            )),
            TransportCategory::Dns
        );
        assert_eq!(
            category(facts(
                false,
                true,
                false,
                true,
                TransportPhase::Request,
                None,
            )),
            TransportCategory::Tls
        );
        assert_eq!(
            category(facts(
                false,
                true,
                false,
                false,
                TransportPhase::Request,
                None,
            )),
            TransportCategory::Connect
        );
        assert_eq!(
            category(facts(
                false,
                false,
                false,
                false,
                TransportPhase::Request,
                None,
            )),
            TransportCategory::Request
        );
        assert_eq!(
            category(facts(
                false,
                false,
                false,
                false,
                TransportPhase::ResponseBody,
                None,
            )),
            TransportCategory::ResponseBody
        );
    }

    #[test]
    fn structured_transport_diagnostic_serializes_only_allowlisted_fields() {
        let diagnostic = SafeTransportDiagnostic::from_facts(TransportErrorFacts::synthetic(
            false,
            true,
            TransportPhase::Request,
            Some(61),
        ));
        let wire = serde_json::to_string(&diagnostic).unwrap();
        assert_eq!(wire, r#"{"category":"connectionRefused","osCode":61}"#);
        for secret in [
            "token-secret",
            "Authorization",
            "https://example.invalid/path?query=secret#fragment",
            "user@example.invalid",
            "account-123",
            "/private/credential/path",
        ] {
            assert!(!wire.contains(secret));
        }
        assert_eq!(
            serde_json::to_value(SafeTransportDiagnostic::rate_limited(429)).unwrap(),
            serde_json::json!({ "category": "rateLimited", "status": 429 })
        );
        assert_eq!(
            serde_json::to_value(SafeTransportDiagnostic::server_error(503)).unwrap(),
            serde_json::json!({ "category": "serverError", "status": 503 })
        );
    }

    #[test]
    fn codex_credit_is_usable_only_when_balance_is_finite() {
        let credits = |balance, unlimited| CodexCredits { balance, unlimited };

        assert_eq!(
            finite_codex_balance(Some(&credits(Some(12.5), false))),
            Some(12.5)
        );
        assert_eq!(
            finite_codex_balance(Some(&credits(Some(-2.5), false))),
            Some(-2.5),
            "finite negative balances preserve the existing present-credit semantics"
        );
        assert_eq!(
            finite_codex_balance(Some(&credits(Some(0.0), false))),
            Some(0.0)
        );
        assert_eq!(
            finite_codex_balance(Some(&credits(Some(f64::NAN), false))),
            None
        );
        assert_eq!(
            finite_codex_balance(Some(&credits(Some(f64::INFINITY), false))),
            None
        );
        assert_eq!(
            finite_codex_balance(Some(&credits(None, true))),
            None,
            "unlimited without a balance is not usable credit"
        );
        assert_eq!(finite_codex_balance(None), None);
    }

    #[test]
    fn maps_codex_primary_and_secondary_windows() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let rate_limit = CodexRateLimit {
            primary_window: Some(CodexWindow {
                used_percent: 8.0,
                reset_at: 1_700_005_400,
                limit_window_seconds: 18_000,
            }),
            secondary_window: Some(CodexWindow {
                used_percent: 35.0,
                reset_at: 1_700_172_800,
                limit_window_seconds: 604_800,
            }),
        };
        let windows = codex_windows(Some(&rate_limit), None, now);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "Session");
        assert_eq!(windows[0].remaining_percent, 92.0);
        assert_eq!(windows[0].window_minutes, Some(300));
        assert_eq!(windows[1].label, "Weekly");
        assert_eq!(windows[1].remaining_percent, 65.0);
        assert_eq!(windows[1].window_minutes, Some(10_080));
    }

    #[test]
    fn stage0_freezes_codex_duration_roles_and_unknown_window_baseline() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let reversed = CodexRateLimit {
            primary_window: Some(CodexWindow {
                used_percent: 35.0,
                reset_at: 1_700_172_800,
                limit_window_seconds: 604_800,
            }),
            secondary_window: Some(CodexWindow {
                used_percent: 8.0,
                reset_at: 1_700_005_400,
                limit_window_seconds: 18_000,
            }),
        };
        let windows = codex_windows(Some(&reversed), None, now);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "Session", "codex.main.18000.session");
        assert_eq!(windows[0].card_id, "main.session.v1");
        assert_eq!(windows[0].window_key.as_deref(), Some("main.session.v1"));
        assert_eq!(windows[0].window_minutes, Some(300));
        assert_eq!(windows[1].label, "Weekly", "codex.main.604800.weekly");
        assert_eq!(windows[1].card_id, "main.weekly.v1");
        assert_eq!(windows[1].window_key.as_deref(), Some("main.weekly.v1"));
        assert_eq!(windows[1].window_minutes, Some(10_080));

        let unknown_rate_limit = CodexRateLimit {
            primary_window: Some(CodexWindow {
                used_percent: 10.0,
                reset_at: now.timestamp() + 3_600,
                limit_window_seconds: 3_600,
            }),
            secondary_window: None,
        };
        let unknown = codex_windows(Some(&unknown_rate_limit), None, now);
        assert_eq!(unknown.len(), 1);
        let unknown = &unknown[0];
        assert_eq!(unknown.card_id, "row.main.primary.v1");
        assert_eq!(unknown.window_key, None);
        assert_eq!(unknown.window_minutes, None);
        assert_eq!(unknown.pace_status.state, PaceState::Unavailable);
        assert_eq!(
            unknown.pace_status.reason.as_deref(),
            Some("windowIdentity")
        );
        let wire = serde_json::to_value(unknown).unwrap();
        assert_eq!(wire["cardId"], "row.main.primary.v1");
        assert!(wire["paceStatus"].get("windowKey").is_none());
        assert_eq!(wire["paceStatus"]["state"], "unavailable");
        assert_eq!(wire["paceStatus"]["reason"], "windowIdentity");
    }

    #[test]
    fn serializes_nested_historical_pace_without_legacy_scalars() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let mut window = UsageWindow::from_used_percent(
            "Weekly".to_string(),
            60.0,
            Some(now + chrono::Duration::hours(12)),
            now,
            Some(10_080),
        )
        .with_identity(
            "weekly.v1",
            Some("weekly.v1".to_string()),
            None,
            Some(DurationEvidence::contract(10_080 * 60)),
        );
        window.pace_status.state = PaceState::Available;
        window.historical_pace = Some(HistoricalPacePayload {
            expected_used_percent: 55.0,
            eta_seconds: Some(3_600.0),
            will_last_to_reset: false,
            run_out_probability: Some(0.8),
        });

        let value = serde_json::to_value(&window).unwrap();
        assert!(value.get("historicalPace").is_some());
        assert!(value.get("historicalExpectedPercent").is_none());
        assert!(value.get("runOutProbability").is_none());
        let historical = value.get("historicalPace").unwrap();
        assert_eq!(historical["expectedUsedPercent"], 55.0);
        assert_eq!(historical["etaSeconds"], 3_600.0);
        assert_eq!(historical["willLastToReset"], false);
        assert_eq!(historical["runOutProbability"], 0.8);
    }

    #[test]
    fn stage1_credential_markers_follow_the_frozen_provider_routes() {
        let slot = CredentialSlot {
            semantic_source: "fixture",
            canonical_location: "fixture".to_string(),
        };
        let codex = CodexCredentials {
            access_token: "codex-access".to_string(),
            refresh_token: Some("codex-refresh".to_string()),
            id_token: None,
            account_id: None,
            last_refresh: None,
            auth_path: PathBuf::new(),
            raw_json: Value::Null,
            scope_slot: slot.clone(),
        };
        assert_eq!(codex.scope_marker(), b"codex-refresh");
        let mut codex_access_only = codex.clone();
        codex_access_only.refresh_token = None;
        assert_eq!(codex_access_only.scope_marker(), b"codex-access");

        let claude_login = ClaudeCredentials {
            access_token: "claude-access".to_string(),
            refresh_token: Some("claude-refresh".to_string()),
            expires_at: None,
            scopes: Vec::new(),
            rate_limit_tier: None,
            subscription_type: None,
            source: ClaudeCredentialSource::File,
            raw_root: None,
            keychain_account: None,
            scope_slot: slot.clone(),
        };
        assert_eq!(
            claude_login.scope_marker(),
            Some(b"claude-refresh".as_slice())
        );
        let mut login_without_refresh = claude_login.clone();
        login_without_refresh.refresh_token = None;
        assert_eq!(login_without_refresh.scope_marker(), None);

        let claude_setup = ClaudeCredentials {
            source: ClaudeCredentialSource::Environment,
            scope_slot: slot,
            ..login_without_refresh
        };
        assert_eq!(
            claude_setup.scope_marker(),
            Some(b"claude-access".as_slice())
        );
    }

    #[test]
    fn provider_cache_binding_requires_structural_exact_match() {
        let scope_store = TestRefreshScope::new("codex", "binding-exact-match");
        let primary_a = scope_store
            .resolve_current("fixture", "primary-a", b"primary-a")
            .unwrap();
        let primary_b = scope_store
            .resolve_current("fixture", "primary-b", b"primary-b")
            .unwrap();
        let corroborating_a = scope_store
            .resolve_current("fixture", "corroborating-a", b"corroborating-a")
            .unwrap();
        let corroborating_b = scope_store
            .resolve_current("fixture", "corroborating-b", b"corroborating-b")
            .unwrap();

        let full = ProviderCacheBinding::new(primary_a.clone(), Some(corroborating_a.clone()));
        assert_eq!(full, full.clone());
        assert_ne!(
            full,
            ProviderCacheBinding::new(primary_b, Some(corroborating_a.clone()))
        );
        assert_ne!(
            full,
            ProviderCacheBinding::new(primary_a.clone(), Some(corroborating_b))
        );
        assert_ne!(full, ProviderCacheBinding::primary(primary_a));
        scope_store.cleanup();
    }

    #[test]
    fn maps_codex_additional_model_limits() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let extra = CodexAdditionalRateLimit {
            limit_name: Some("gpt-5.2-codex-spark".to_string()),
            metered_feature: None,
            rate_limit: Some(CodexRateLimit {
                primary_window: Some(CodexWindow {
                    used_percent: 41.0,
                    reset_at: 1_700_003_600,
                    limit_window_seconds: 18_000,
                }),
                secondary_window: None,
            }),
        };
        let windows = codex_windows(None, Some(&[extra]), now);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "Codex Spark");
        assert_eq!(windows[0].remaining_percent, 59.0);
    }

    #[test]
    fn stage0_freezes_codex_additional_identity_baseline() {
        let metered_only = CodexAdditionalRateLimit {
            limit_name: None,
            metered_feature: Some("gpt-5.2-codex-spark".to_string()),
            rate_limit: None,
        };
        assert_eq!(
            additional_limit_label(&metered_only),
            "Codex Spark",
            "codex.additional.metered-feature.primary"
        );

        let named = CodexAdditionalRateLimit {
            limit_name: Some("named-limit".to_string()),
            metered_feature: Some("metered-feature".to_string()),
            rate_limit: None,
        };
        assert_eq!(
            additional_limit_label(&named),
            "Named Limit",
            "display label remains separate from the metered-feature identity"
        );

        let anonymous = CodexAdditionalRateLimit {
            limit_name: None,
            metered_feature: None,
            rate_limit: None,
        };
        assert_eq!(additional_limit_source(&anonymous), None);

        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let both_slots = CodexAdditionalRateLimit {
            limit_name: Some("named-limit".to_string()),
            metered_feature: Some(" metered-feature ".to_string()),
            rate_limit: Some(CodexRateLimit {
                primary_window: Some(CodexWindow {
                    used_percent: 10.0,
                    reset_at: 1_700_003_600,
                    limit_window_seconds: 18_000,
                }),
                secondary_window: Some(CodexWindow {
                    used_percent: 20.0,
                    reset_at: 1_700_086_400,
                    limit_window_seconds: 604_800,
                }),
            }),
        };
        assert_eq!(
            additional_limit_source(&both_slots).as_deref(),
            Some("metered-feature")
        );
        let windows = codex_windows(None, Some(&[both_slots]), now);
        assert_eq!(
            windows.len(),
            2,
            "codex.additional.primary-secondary emits both semantic slots"
        );
        let digest = sha256_hex("metered-feature".to_string());
        let primary_key = format!("additional.{digest}.primary.v1");
        let secondary_key = format!("additional.{digest}.secondary.v1");
        assert_eq!(windows[0].card_id, primary_key);
        assert_eq!(
            windows[0].window_key.as_deref(),
            Some(windows[0].card_id.as_str())
        );
        assert_eq!(windows[1].card_id, secondary_key);
        assert_eq!(
            windows[1].window_key.as_deref(),
            Some(windows[1].card_id.as_str())
        );
    }

    #[test]
    fn codex_unknown_and_anonymous_windows_are_structural_and_skip_history() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let unknown_main = CodexRateLimit {
            primary_window: Some(CodexWindow {
                used_percent: 5.0,
                reset_at: now.timestamp() + 3_600,
                limit_window_seconds: 3_600,
            }),
            secondary_window: None,
        };
        let anonymous = |primary_used: f64, secondary_used: f64| CodexAdditionalRateLimit {
            limit_name: None,
            metered_feature: None,
            rate_limit: Some(CodexRateLimit {
                primary_window: Some(CodexWindow {
                    used_percent: primary_used,
                    reset_at: now.timestamp() + 7_200,
                    limit_window_seconds: 7_200,
                }),
                secondary_window: Some(CodexWindow {
                    used_percent: secondary_used,
                    reset_at: now.timestamp() + 86_400,
                    limit_window_seconds: 86_400,
                }),
            }),
        };
        let windows = codex_windows(
            Some(&unknown_main),
            Some(&[anonymous(10.0, 20.0), anonymous(30.0, 40.0)]),
            now,
        );
        assert_eq!(windows.len(), 3);
        assert_eq!(
            windows
                .iter()
                .map(|window| window.card_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "row.main.primary.v1",
                "row.additional.unknown.primary.v1",
                "row.additional.unknown.secondary.v1"
            ]
        );
        assert_eq!(
            windows
                .iter()
                .map(|window| window.used_percent)
                .collect::<Vec<_>>(),
            vec![5.0, 10.0, 20.0],
            "duplicate anonymous slots keep the provider-order first row"
        );
        for window in &windows[1..] {
            assert_eq!(window.label_for_test(), "Unknown");
            assert_ne!(window.label_for_test(), "Codex extra limit");
        }
        for window in &windows {
            assert_eq!(window.window_key, None);
            assert_eq!(window.pace_status.state, PaceState::Unavailable);
            assert_eq!(window.pace_status.reason.as_deref(), Some("windowIdentity"));
        }

        let scope = TestRefreshScope::new("codex", "unknown-windows");
        let account_scope = scope
            .resolve_current("fixture", "unknown-windows", b"marker")
            .unwrap();
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Codex,
            source: "fixture".to_string(),
            updated_at: String::new(),
            identity: None,
            history_scope: Ok(HistoryScope::for_test(account_scope.as_str())),
            account_scope: Ok(account_scope),
            windows,
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };
        let history_calls = std::cell::Cell::new(0);
        enrich_snapshot_with(&mut snapshot, now.timestamp(), |_, _, _| {
            history_calls.set(history_calls.get() + 1);
            Ok(Vec::new())
        });
        assert_eq!(history_calls.get(), 0);

        let wire = serde_json::to_value(&snapshot).unwrap();
        let rows = wire["windows"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert!(row["paceStatus"].get("windowKey").is_none());
            assert_eq!(row["paceStatus"]["state"], "unavailable");
            assert_eq!(row["paceStatus"]["reason"], "windowIdentity");
        }
        scope.cleanup();
    }

    /// Both cache tests write the same process-wide static, and Cargo runs tests
    /// in parallel by default.
    static CLAUDE_PROFILE_CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn claude_plan_keeps_the_last_known_only_when_the_lookup_did_not_answer() {
        let known = || Some("Max".to_string());

        // Timed out or failed -> keep the last known live plan.
        assert_eq!(claude_plan_or_last_known(None, known()), known());
        // Answered with a plan -> use it, even when it differs from the cache.
        assert_eq!(
            claude_plan_or_last_known(Some(Some("Ultra".into())), known()),
            Some("Ultra".into())
        );
        // Answered with no plan -> a live empty answer is not a failure; the
        // caller falls back to the credential snapshot rather than re-stamping
        // an obsolete label.
        assert_eq!(claude_plan_or_last_known(Some(None), known()), None);
        assert_eq!(claude_plan_or_last_known(None, None), None);
    }

    #[test]
    fn claude_profile_plan_reports_the_live_subscription() {
        let profile = |body: &str| {
            let parsed: ClaudeProfileResponse = serde_json::from_str(body).unwrap();
            parsed.organization.as_ref().and_then(claude_profile_plan)
        };

        // The account this endpoint was added for: Keychain still says "pro".
        assert_eq!(
            profile(
                r#"{"organization":{"organization_type":"claude_max","rate_limit_tier":"default_claude_max_5x"}}"#
            )
            .as_deref(),
            Some("Max")
        );
        assert_eq!(
            profile(
                r#"{"organization":{"organization_type":"claude_pro","rate_limit_tier":"default_claude_ai"}}"#
            )
            .as_deref(),
            Some("Pro")
        );
        // Max 5x and Max 20x are sold as Max and Ultra now; the API identifiers
        // did not change.
        assert_eq!(
            profile(
                r#"{"organization":{"organization_type":"claude_max","rate_limit_tier":"default_claude_max_20x"}}"#
            )
            .as_deref(),
            Some("Ultra")
        );
        // Only those exact pairs are renamed: another type with such a tier keeps its multiplier.
        assert_eq!(
            profile(
                r#"{"organization":{"organization_type":"claude_team","rate_limit_tier":"default_claude_max_5x"}}"#
            )
            .as_deref(),
            Some("Team 5x")
        );
        assert_eq!(
            profile(
                r#"{"organization":{"organization_type":"claude_team","rate_limit_tier":"default_claude_team_20x"}}"#
            )
            .as_deref(),
            Some("Team 20x")
        );
        // No organization type -> nothing to report, so the caller keeps its fallback.
        assert_eq!(
            profile(r#"{"organization":{"rate_limit_tier":"default_claude_max_20x"}}"#),
            None
        );
        assert_eq!(profile(r#"{}"#), None);
    }

    #[test]
    fn claude_cached_plan_separates_fresh_hits_from_fallback_values() {
        let _cache_guard = CLAUDE_PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Utc::now();
        // Replaces the whole map, so each case below starts from exactly the
        // entries it names — the assertions keep the meaning they had when this
        // cache was a single slot.
        let set = |entries: Vec<(&str, ClaudeProfileCacheEntry)>| {
            *CLAUDE_PROFILE_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = entries
                .into_iter()
                .map(|(account, entry)| (account.to_string(), entry))
                .collect();
        };

        // Fresh: serve it without spending a request on the 60s/300s poll.
        set(vec![("scope-a", (now, Some("Max".to_string())))]);
        assert_eq!(
            claude_cached_plan(now, &AccountScope::for_test("scope-a")),
            Ok(Some("Max".into()))
        );

        // Expired: not a hit, but still the value a failed request falls back on
        // instead of dropping to the stale Keychain snapshot. The key is the
        // account scope, so this survives the token refresh that happens far more
        // often than a plan change.
        let old = now - chrono::Duration::seconds(CLAUDE_PROFILE_TTL_SECS + 1);
        set(vec![("scope-a", (old, Some("Max".to_string())))]);
        assert_eq!(
            claude_cached_plan(now, &AccountScope::for_test("scope-a")),
            Err(Some("Max".into()))
        );

        // Another account's entry is never served or fallen back on.
        set(vec![("scope-b", (now, Some("Max".to_string())))]);
        assert_eq!(
            claude_cached_plan(now, &AccountScope::for_test("scope-a")),
            Err(None)
        );

        // Two accounts coexist and each hits its own entry. A single slot
        // holding whichever polled last would make both of these miss on every
        // alternating poll, defeating the hour-long TTL against an endpoint
        // this file rate-limits elsewhere.
        //
        // This covers the lookup, not the writer: the entries are placed
        // directly, so a regression that made the writer replace the map
        // instead of inserting into it would not turn this red. The writer sits
        // inside an HTTP request with no seam to drive it hermetically.
        set(vec![
            ("scope-a", (now, Some("Max".to_string()))),
            ("scope-b", (now, Some("Pro".to_string()))),
        ]);
        assert_eq!(
            claude_cached_plan(now, &AccountScope::for_test("scope-a")),
            Ok(Some("Max".into())),
            "the second account's entry displaced the first"
        );
        assert_eq!(
            claude_cached_plan(now, &AccountScope::for_test("scope-b")),
            Ok(Some("Pro".into())),
            "the first account's entry displaced the second"
        );

        // A cached failure is a real hit: it is what stops the retry every poll.
        set(vec![("scope-a", (now, None))]);
        assert_eq!(
            claude_cached_plan(now, &AccountScope::for_test("scope-a")),
            Ok(None)
        );

        set(Vec::new());
        assert_eq!(
            claude_cached_plan(now, &AccountScope::for_test("scope-a")),
            Err(None)
        );
    }

    /// A profile endpoint that accepts the connection and then says nothing —
    /// the shape that would otherwise sit on the usage request's full 30s
    /// timeout, once per poll.
    #[tokio::test]
    async fn claude_live_plan_is_bounded_and_caches_its_failure() {
        let _cache_guard = CLAUDE_PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _accepted = listener.accept().await;
            std::future::pending::<()>().await;
        });

        // Entry written before a token refresh: same account scope, and the
        // credentials now carry the rotated token.
        let credentials = claude_test_login_credentials();
        let expired = Utc::now() - chrono::Duration::seconds(CLAUDE_PROFILE_TTL_SECS + 1);
        *CLAUDE_PROFILE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner()) =
            HashMap::from([("scope-a".to_string(), (expired, Some("Max".to_string())))]);

        let client = provider_http_client_builder()
            .no_proxy()
            .resolve("api.anthropic.com", address)
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap();

        let started = std::time::Instant::now();
        let plan =
            claude_live_plan(&client, &credentials, &AccountScope::for_test("scope-a")).await;
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(CLAUDE_PROFILE_TIMEOUT_SECS + 5),
            "profile lookup rode the usage timeout instead of its own: {elapsed:?}"
        );
        // The last known live plan survives both the failed request and the token
        // rotation; only a cold cache drops to the Keychain snapshot.
        assert_eq!(plan.as_deref(), Some("Max"));
        // Cached despite failing, so the next poll does not pay for it again.
        assert_eq!(
            claude_cached_plan(Utc::now(), &AccountScope::for_test("scope-a")),
            Ok(Some("Max".into()))
        );

        // A different account with the cache still warm: it must neither serve nor
        // fall back on scope-a's plan, and its own failure has to be cached too —
        // otherwise every poll re-pays for the same refusal.
        let refused = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let client = provider_http_client_builder()
            .no_proxy()
            .resolve("api.anthropic.com", refused)
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap();

        assert_eq!(
            claude_live_plan(&client, &credentials, &AccountScope::for_test("scope-b")).await,
            None
        );
        assert_eq!(
            claude_cached_plan(Utc::now(), &AccountScope::for_test("scope-b")),
            Ok(None)
        );

        CLAUDE_PROFILE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    #[test]
    fn parses_claude_credentials_file() {
        let raw = r#"{
            "claudeAiOauth": {
                "accessToken": "access",
                "refreshToken": "refresh",
                "expiresAt": 1700000000000,
                "scopes": ["user:profile"],
                "rateLimitTier": "max",
                "subscriptionType": "pro"
            }
        }"#;
        let credentials = parse_claude_credentials_data(raw, ClaudeCredentialSource::File).unwrap();
        assert_eq!(credentials.access_token, "access");
        assert_eq!(credentials.refresh_token.as_deref(), Some("refresh"));
        assert_eq!(credentials.scopes, vec!["user:profile"]);
        assert_eq!(credentials.subscription_type.as_deref(), Some("pro"));
    }

    #[test]
    fn merge_claude_credentials_rotates_tokens_and_preserves_other_fields() {
        let raw = r#"{
            "claudeAiOauth": {
                "accessToken": "old-access",
                "refreshToken": "old-refresh",
                "expiresAt": 1700000000000,
                "scopes": ["user:profile"],
                "subscriptionType": "pro"
            }
        }"#;
        let mut credentials =
            parse_claude_credentials_data(raw, ClaudeCredentialSource::File).unwrap();
        credentials.access_token = "new-access".to_string();
        credentials.refresh_token = Some("new-refresh".to_string());
        credentials.expires_at = Utc.timestamp_millis_opt(1_700_009_999_000).single();

        let merged = merge_claude_credentials_json(&credentials, raw).unwrap();
        let reparsed =
            parse_claude_credentials_data(&merged, ClaudeCredentialSource::File).unwrap();
        assert_eq!(reparsed.access_token, "new-access");
        assert_eq!(reparsed.refresh_token.as_deref(), Some("new-refresh"));
        assert_eq!(
            reparsed.expires_at,
            Utc.timestamp_millis_opt(1_700_009_999_000).single()
        );
        // Untouched fields the Claude CLI wrote survive the merge.
        assert_eq!(reparsed.subscription_type.as_deref(), Some("pro"));
        assert_eq!(reparsed.scopes, vec!["user:profile"]);
    }

    #[test]
    fn atomic_write_replaces_existing_file_contents() {
        let dir = std::env::temp_dir().join(format!("tb_atomic_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".credentials.json");
        fs::write(&path, "old").unwrap();

        atomic_write(&path, "new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        // No temp turds left in the directory.
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "temp file not cleaned up");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn maps_claude_oauth_windows() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let usage = ClaudeUsageResponse {
            five_hour: Some(ClaudeWindow {
                utilization: Some(8.0),
                resets_at: Some("2023-11-14T23:13:20Z".to_string()),
            }),
            seven_day: Some(ClaudeWindow {
                utilization: Some(23.0),
                resets_at: Some("2023-11-17T22:13:20Z".to_string()),
            }),
            seven_day_oauth_apps: None,
            seven_day_opus: None,
            seven_day_sonnet: Some(ClaudeWindow {
                utilization: Some(3.0),
                resets_at: None,
            }),
            seven_day_design: Some(ClaudeWindow {
                utilization: Some(0.0),
                resets_at: None,
            }),
            seven_day_routines: None,
            extra_usage: None,
            ..Default::default()
        };
        let windows = claude_windows(&usage, now);
        assert_eq!(windows.len(), 4);
        assert_eq!(windows[0].label, "Session");
        assert_eq!(windows[0].remaining_percent, 92.0);
        assert_eq!(windows[1].label, "Weekly");
        assert_eq!(windows[1].remaining_percent, 77.0);
        assert_eq!(windows[2].label, "Sonnet");
        assert_eq!(windows[2].remaining_percent, 97.0);
        assert_eq!(windows[3].label, "Designs");
        assert_eq!(windows[3].remaining_percent, 100.0);
    }

    #[test]
    fn maps_claude_fable_scoped_weekly_limit() {
        let raw = r#"{
            "limits": [{
                "kind": "weekly_scoped",
                "group": "weekly",
                "percent": 12.5,
                "resets_at": "2026-08-10T00:00:00Z",
                "scope": {"model": {
                    "id": "claude/fable.5:promo",
                    "display_name": "Fable"
                }}
            }]
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let windows = claude_windows(&usage, now);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "Fable only");
        assert_eq!(windows[0].card_id, "weekly_scoped.fable.v1");
        assert_eq!(windows[0].used_percent, 12.5);
        assert_eq!(
            windows[0].resets_at.as_deref(),
            Some("2026-08-10T00:00:00.000Z")
        );
        // The scope reaches the consumer, and it is the DISPLAY-NAME slug.
        // `scope.model.id` here is "claude/fable.5:promo" — deliberately
        // unlike the slug, so an implementation that switched to the id
        // would fail rather than coincide. The live payload reports that id
        // as null anyway, which is why identity comes from the display name.
        assert_eq!(windows[0].model_scope.as_deref(), Some("fable"));
        let wire = serde_json::to_value(&windows[0]).expect("serialize window");
        assert_eq!(wire["modelScope"], "fable");
    }

    /// A window nobody scoped must say so by ABSENCE, not by an empty string.
    ///
    /// "Designs" and "Daily Routines" are narrow windows whose scope is not a
    /// model, and the flat `seven_day_*` fields declare no scope at all. A
    /// consumer filtering usage by scope has to be able to tell "not scoped"
    /// from "scoped to something", and the key is omitted rather than emitted
    /// null so the distinction survives the wire.
    #[test]
    fn an_unscoped_claude_window_carries_no_model_scope() {
        let usage = ClaudeUsageResponse {
            seven_day: Some(ClaudeWindow {
                utilization: Some(23.0),
                resets_at: None,
            }),
            seven_day_design: Some(ClaudeWindow {
                utilization: Some(0.0),
                resets_at: None,
            }),
            ..Default::default()
        };
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let windows = claude_windows(&usage, now);
        assert!(!windows.is_empty());
        for window in &windows {
            assert_eq!(window.model_scope, None, "{}", window.label);
            let wire = serde_json::to_value(window).expect("serialize window");
            assert!(
                wire.get("modelScope").is_none(),
                "{} emitted a modelScope key",
                window.label
            );
        }
    }

    #[test]
    fn maps_claude_scoped_limit_even_when_inactive() {
        let raw = r#"{
            "limits": [{
                "kind": "weekly_scoped",
                "group": "weekly",
                "percent": 12.5,
                "resets_at": "2026-08-10T00:00:00Z",
                "is_active": false,
                "scope": {"model": {
                    "id": "claude/fable.5:promo",
                    "display_name": "Fable"
                }}
            }]
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        assert_eq!(claude_windows(&usage, now).len(), 1);
    }

    #[test]
    fn skips_claude_scoped_all_models_limit() {
        let raw = r#"{
            "limits": [{
                "kind": "weekly_scoped",
                "group": "weekly",
                "percent": 12.5,
                "scope": {"model": {
                    "id": "claude/all-models",
                    "display_name": "All Models"
                }}
            }]
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        assert!(claude_windows(&usage, now).is_empty());
    }

    #[test]
    fn deduplicates_claude_scoped_opus_against_flat_window() {
        let raw = r#"{
            "seven_day_opus": {"utilization": 25},
            "limits": [{
                "kind": "weekly_scoped",
                "group": "weekly",
                "percent": 80,
                "scope": {"model": {
                    "id": "claude/opus.5",
                    "display_name": "Opus"
                }}
            }]
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let windows = claude_windows(&usage, now);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "Opus");
        assert!(!windows[0].label.ends_with(" only"));
        assert_eq!(windows[0].used_percent, 25.0);
    }

    /// The migration case: once Anthropic drops a flat field, the scoped entry
    /// must take over rather than leaving the model with no window at all — and
    /// it must inherit the flat lane's identity, or the handover costs the user
    /// their pinned gauge and the window's learned pace for a quota that never
    /// actually changed.
    #[test]
    fn maps_claude_scoped_opus_when_flat_window_absent() {
        let raw = r#"{
            "limits": [{
                "kind": "weekly_scoped",
                "group": "weekly",
                "percent": 80,
                "scope": {"model": {
                    "id": "claude/opus.5",
                    "display_name": "Opus"
                }}
            }]
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let windows = claude_windows(&usage, now);
        assert_eq!(windows.len(), 1);
        // Identical to what the flat `seven_day_opus` lane emits, so a pinned
        // gauge and its history survive the handover untouched.
        assert_eq!(windows[0].label, "Opus");
        assert_eq!(windows[0].card_id, "opus.weekly.v1");
        assert_eq!(windows[0].window_key.as_deref(), Some("opus.weekly.v1"));
        assert_eq!(windows[0].used_percent, 80.0);
    }

    /// `CLAUDE_SCOPED_FLAT_SUCCESSORS` is hand-written, so it can drift from the
    /// identities `claude_windows()` actually emits for the flat fields. Drive
    /// both lanes with the same quota and require the identity to be identical:
    /// if either side is renamed or re-keyed without the other, this fails.
    #[test]
    fn claude_scoped_successors_match_their_flat_lane_identities() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let cases = [
            ("seven_day_sonnet", "Sonnet"),
            ("seven_day_opus", "Opus"),
            ("seven_day_design", "Designs"),
            ("seven_day_routines", "Daily Routines"),
        ];

        for (flat_field, display_name) in cases {
            let flat = claude_windows(
                &serde_json::from_str::<ClaudeUsageResponse>(&format!(
                    r#"{{"{flat_field}": {{"utilization": 40}}}}"#
                ))
                .unwrap(),
                now,
            );
            let scoped = claude_windows(
                &serde_json::from_str::<ClaudeUsageResponse>(&format!(
                    r#"{{"limits": [{{"kind": "weekly_scoped", "group": "weekly",
                         "percent": 40,
                         "scope": {{"model": {{"id": null,
                                               "display_name": "{display_name}"}}}}}}]}}"#
                ))
                .unwrap(),
                now,
            );

            assert_eq!(flat.len(), 1, "flat lane for {flat_field}");
            assert_eq!(scoped.len(), 1, "scoped lane for {display_name}");
            assert_eq!(
                scoped[0].card_id, flat[0].card_id,
                "card id drifted for {display_name}"
            );
            assert_eq!(
                scoped[0].window_key, flat[0].window_key,
                "window key drifted for {display_name}"
            );
            assert_eq!(
                scoped[0].label, flat[0].label,
                "label drifted for {display_name}"
            );
        }
    }

    /// A successor keeps its flat lane's identity, but only a MODEL successor
    /// keeps a model scope. Designs and Daily Routines narrow a quota to a
    /// product surface, not a model; scoping them would filter usage to a
    /// model id no message carries, so the window would read empty bars and
    /// zero-token history. Sonnet (a model successor) and Fable (the dynamic
    /// lane) are the controls: they must still carry their slug.
    #[test]
    fn a_designs_or_routines_successor_carries_no_model_scope() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let cases = [
            ("Designs", "design.weekly.v1", None),
            ("Daily Routines", "routines.weekly.v1", None),
            ("Sonnet", "sonnet.weekly.v1", Some("sonnet")),
            ("Fable", "weekly_scoped.fable.v1", Some("fable")),
        ];

        for (display_name, card_id, expected_scope) in cases {
            let windows = claude_windows(
                &serde_json::from_str::<ClaudeUsageResponse>(&format!(
                    r#"{{"limits": [{{"kind": "weekly_scoped", "group": "weekly",
                         "percent": 40,
                         "scope": {{"model": {{"id": null,
                                               "display_name": "{display_name}"}}}}}}]}}"#
                ))
                .unwrap(),
                now,
            );
            assert_eq!(windows.len(), 1, "scoped lane for {display_name}");
            assert_eq!(windows[0].card_id, card_id, "card id for {display_name}");
            assert_eq!(
                windows[0].model_scope.as_deref(),
                expected_scope,
                "model scope for {display_name}"
            );
            // `None` must be an absent key, not `null`, so "not scoped" stays
            // distinguishable from "scoped to something" on the wire.
            let wire = serde_json::to_value(&windows[0]).expect("serialize window");
            match expected_scope {
                Some(scope) => assert_eq!(
                    wire["modelScope"], scope,
                    "wire modelScope for {display_name}"
                ),
                None => assert!(
                    wire.get("modelScope").is_none(),
                    "{display_name} emitted a modelScope key"
                ),
            }
        }
    }

    /// End-to-end shape check against a real `oauth/usage` response captured
    /// 2026-08-04 (percentages and timestamps replaced with neutral test
    /// values; every field, including the ones we do not parse, kept verbatim).
    ///
    /// This pins three things the synthetic fixtures above cannot, because the
    /// live payload differs from what the reference implementations led us to
    /// expect:
    ///   - the account-wide weekly entry is `kind: "weekly_all"` with a null
    ///     scope, not an all-models scope, so `kind` is what actually keeps it
    ///     out of the scoped lane;
    ///   - the real Fable entry carries `scope.model.id: null`, so identity
    ///     falls back to the display name;
    ///   - the real Fable entry carries `resets_at: null` and must still
    ///     produce a window.
    #[test]
    fn maps_live_claude_usage_payload_shape() {
        let raw = r#"{
            "five_hour": {"utilization": 55.0, "resets_at": "2026-08-10T20:40:00.197695+00:00",
                          "limit_dollars": null, "used_dollars": null, "remaining_dollars": null},
            "seven_day": {"utilization": 33.0, "resets_at": "2026-08-12T10:00:00.197716+00:00",
                          "limit_dollars": null, "used_dollars": null, "remaining_dollars": null},
            "seven_day_oauth_apps": null, "seven_day_opus": null, "seven_day_sonnet": null,
            "seven_day_cowork": null, "seven_day_omelette": null, "tangelo": null,
            "iguana_necktie": null, "omelette_promotional": null, "nimbus_quill": null,
            "cinder_cove": null, "amber_ladder": null,
            "extra_usage": {"is_enabled": false, "monthly_limit": null, "used_credits": null,
                            "utilization": null, "currency": null, "decimal_places": null,
                            "disabled_reason": null, "user_disabled": true,
                            "spend_limit_reached": false, "credits_ever_enabled": true,
                            "daily": null, "weekly": null},
            "limits": [
                {"kind": "session", "group": "session", "percent": 55, "severity": "normal",
                 "resets_at": "2026-08-10T20:40:00.197695+00:00", "scope": null, "is_active": true},
                {"kind": "weekly_all", "group": "weekly", "percent": 33, "severity": "normal",
                 "resets_at": "2026-08-12T10:00:00.197716+00:00", "scope": null, "is_active": false},
                {"kind": "weekly_scoped", "group": "weekly", "percent": 0, "severity": "normal",
                 "resets_at": null,
                 "scope": {"model": {"id": null, "display_name": "Fable"}, "surface": null},
                 "is_active": false}
            ],
            "spend": {"used": {"amount_minor": 0, "currency": "USD", "exponent": 2},
                      "limit": null, "percent": 0, "severity": "normal", "enabled": false,
                      "disabled_reason": null, "cap": null, "balance": null, "auto_reload": null,
                      "disclaimer": "Usage credits cover you when you hit your plan limits.",
                      "can_purchase_credits": false, "can_toggle": false},
            "member_dashboard_available": false
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let windows = claude_windows(&usage, now);

        // Session and Weekly come from the flat fields; the `session` and
        // `weekly_all` entries in `limits[]` describe the same two quotas and
        // must not add duplicates.
        assert_eq!(
            windows
                .iter()
                .map(|window| window.label.as_str())
                .collect::<Vec<_>>(),
            ["Session", "Weekly", "Fable only"]
        );
        assert_eq!(windows[0].used_percent, 55.0);
        assert_eq!(windows[1].used_percent, 33.0);

        let fable = &windows[2];
        assert_eq!(fable.card_id, "weekly_scoped.fable.v1");
        assert_eq!(fable.used_percent, 0.0);
        assert_eq!(fable.remaining_percent, 100.0);
        assert_eq!(fable.resets_at, None);
    }

    /// Per-entry tolerance: one unusable element must not discard its valid
    /// siblings, which is what separates element-wise parsing from decoding the
    /// array as a whole.
    #[test]
    fn keeps_valid_claude_scoped_limit_beside_malformed_sibling() {
        let raw = r#"{
            "limits": [
                42,
                {"kind": "weekly_scoped", "group": "weekly", "percent": "oops",
                 "scope": {"model": {"display_name": "Broken"}}},
                {"kind": "weekly_scoped", "group": "weekly", "percent": 12.5,
                 "scope": {"model": {
                    "id": "claude/fable.5:promo", "display_name": "Fable"
                 }}}
            ]
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let windows = claude_windows(&usage, now);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "Fable only");
        assert_eq!(windows[0].used_percent, 12.5);
    }

    #[test]
    fn ignores_malformed_claude_scoped_limits() {
        let raw = r#"{
            "limits": [
                42,
                {"kind": "session", "group": "weekly", "percent": 10,
                 "scope": {"model": {"display_name": "Session"}}},
                {"kind": "weekly_scoped", "group": "monthly", "percent": 10,
                 "scope": {"model": {"display_name": "Monthly"}}},
                {"kind": "weekly_scoped", "group": "weekly", "percent": "NaN",
                 "scope": {"model": {"display_name": "Infinite"}}},
                {"kind": "weekly_scoped", "group": "weekly", "percent": 10,
                 "scope": {"model": {"display_name": "   "}}}
            ]
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        assert!(claude_windows(&usage, now).is_empty());
    }

    #[test]
    fn deduplicates_duplicate_claude_scoped_limit_slugs_first_wins() {
        let raw = r#"{
            "limits": [
                {"kind": "weekly_scoped", "group": "weekly", "percent": 12,
                 "scope": {"model": {
                    "id": "claude/fable.5:promo", "display_name": "Fable"
                 }}},
                {"kind": "weekly_scoped", "group": "weekly", "percent": 99,
                 "scope": {"model": {
                    "id": "claude/fable.5:promo-v2", "display_name": "Fable"
                 }}}
            ]
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let windows = claude_windows(&usage, now);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].used_percent, 12.0);
        assert_eq!(windows[0].label, "Fable only");
    }

    /// Regression: `scope.model.id` is null in the live payload but the field
    /// exists, so Anthropic populating it later must not move the window's
    /// identity. A moved `card_id` silently drops the user's persisted gauge
    /// selection (Swift matches `clientId|cardId` exactly) and restarts the
    /// quota-history series, with no visible change to the label.
    #[test]
    fn claude_scoped_identity_survives_model_id_appearing() {
        let with_null_id = r#"{
            "limits": [{"kind": "weekly_scoped", "group": "weekly", "percent": 7,
                        "scope": {"model": {"id": null, "display_name": "Fable"}}}]
        }"#;
        let with_populated_id = r#"{
            "limits": [{"kind": "weekly_scoped", "group": "weekly", "percent": 7,
                        "scope": {"model": {
                            "id": "claude/fable.5:promo", "display_name": "Fable"
                        }}}]
        }"#;
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();

        let before = claude_windows(
            &serde_json::from_str::<ClaudeUsageResponse>(with_null_id).unwrap(),
            now,
        );
        let after = claude_windows(
            &serde_json::from_str::<ClaudeUsageResponse>(with_populated_id).unwrap(),
            now,
        );

        assert_eq!(before.len(), 1);
        assert_eq!(after.len(), 1);
        assert_eq!(before[0].card_id, "weekly_scoped.fable.v1");
        assert_eq!(after[0].card_id, before[0].card_id);
        assert_eq!(after[0].window_key, before[0].window_key);
    }

    #[test]
    fn stage4_claude_json_and_headers_share_canonical_duration_contracts() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let reset = Some("2026-07-24T00:00:00Z".to_string());
        let window = |utilization| ClaudeWindow {
            utilization: Some(utilization),
            resets_at: reset.clone(),
        };
        let usage = ClaudeUsageResponse {
            five_hour: Some(window(5.0)),
            seven_day: Some(window(10.0)),
            seven_day_oauth_apps: Some(window(15.0)),
            seven_day_sonnet: Some(window(20.0)),
            seven_day_opus: Some(window(25.0)),
            ..Default::default()
        };
        let windows = claude_windows(&usage, now);
        let contracts = windows
            .iter()
            .map(|window| {
                (
                    window.card_id.as_str(),
                    window.pace_status.window_key.as_deref(),
                    window.duration_seconds,
                    window.duration_source,
                    window.pace_status.state,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            contracts,
            vec![
                (
                    "session.v1",
                    Some("session.v1"),
                    Some(18_000),
                    Some(DurationSource::Contract),
                    PaceState::LearningHistory,
                ),
                (
                    "weekly.v1",
                    Some("weekly.v1"),
                    Some(604_800),
                    Some(DurationSource::Contract),
                    PaceState::LearningHistory,
                ),
                (
                    "oauth_apps.weekly.v1",
                    Some("oauth_apps.weekly.v1"),
                    Some(604_800),
                    Some(DurationSource::Contract),
                    PaceState::LearningHistory,
                ),
                (
                    "sonnet.weekly.v1",
                    Some("sonnet.weekly.v1"),
                    Some(604_800),
                    Some(DurationSource::Contract),
                    PaceState::LearningHistory,
                ),
                (
                    "opus.weekly.v1",
                    Some("opus.weekly.v1"),
                    Some(604_800),
                    Some(DurationSource::Contract),
                    PaceState::LearningHistory,
                ),
            ]
        );

        let headers = header_map(&[
            ("anthropic-ratelimit-unified-5h-utilization", "0.11"),
            ("anthropic-ratelimit-unified-5h-reset", "1783111200"),
            ("anthropic-ratelimit-unified-7d-utilization", "0.6"),
            ("anthropic-ratelimit-unified-7d-reset", "1783504800"),
        ]);
        let header_windows = parse_unified_ratelimit_windows(&headers, now);
        assert_eq!(header_windows.len(), 2);
        for (window, expected_key, expected_duration) in [
            (&header_windows[0], "session.v1", 18_000),
            (&header_windows[1], "weekly.v1", 604_800),
        ] {
            assert_eq!(window.card_id, expected_key);
            assert_eq!(window.pace_status.window_key.as_deref(), Some(expected_key));
            assert_eq!(window.duration_seconds, Some(expected_duration));
            assert_eq!(window.duration_source, Some(DurationSource::Contract));
            assert_eq!(window.pace_status.state, PaceState::LearningHistory);
        }
    }

    #[test]
    fn decodes_claude_alias_windows_without_duplicate_error() {
        let raw = r#"{
            "five_hour": { "utilization": 5, "resets_at": "2026-05-28T14:00:00Z" },
            "seven_day": { "utilization": 23, "resets_at": "2026-05-31T14:00:00Z" },
            "seven_day_sonnet": { "utilization": 3, "resets_at": null },
            "seven_day_omelette": { "utilization": 0, "resets_at": null },
            "omelette_promotional": { "utilization": 0, "resets_at": null },
            "seven_day_cowork": { "utilization": 0, "resets_at": null }
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let windows = claude_windows(&usage, now);
        assert_eq!(
            windows.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            vec!["Session", "Weekly", "Sonnet", "Designs", "Daily Routines"]
        );
    }

    #[test]
    fn stage4_claude_weekly_alias_groups_share_canonical_contracts() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let design_aliases = [
            "seven_day_design",
            "seven_day_claude_design",
            "claude_design",
            "design",
            "seven_day_omelette",
            "omelette",
            "omelette_promotional",
        ];
        for alias in design_aliases {
            let raw =
                format!(r#"{{"{alias}":{{"utilization":12,"resets_at":"2026-07-24T00:00:00Z"}}}}"#);
            let usage: ClaudeUsageResponse = serde_json::from_str(&raw).unwrap();
            let windows = claude_windows(&usage, now);
            assert_eq!(windows.len(), 1, "claude.design.aliases: {alias}");
            assert_eq!(
                windows[0].label, "Designs",
                "claude.design.aliases: {alias}"
            );
            assert_eq!(windows[0].card_id, "design.weekly.v1", "{alias}");
            assert_eq!(
                windows[0].pace_status.window_key.as_deref(),
                Some("design.weekly.v1"),
                "{alias}"
            );
            assert_eq!(windows[0].duration_seconds, Some(604_800), "{alias}");
            assert_eq!(
                windows[0].duration_source,
                Some(DurationSource::Contract),
                "{alias}"
            );
            assert_eq!(windows[0].pace_status.state, PaceState::LearningHistory);
        }

        let routines_aliases = [
            "seven_day_routines",
            "seven_day_claude_routines",
            "claude_routines",
            "routines",
            "routine",
            "seven_day_cowork",
            "cowork",
        ];
        for alias in routines_aliases {
            let raw =
                format!(r#"{{"{alias}":{{"utilization":12,"resets_at":"2026-07-24T00:00:00Z"}}}}"#);
            let usage: ClaudeUsageResponse = serde_json::from_str(&raw).unwrap();
            let windows = claude_windows(&usage, now);
            assert_eq!(windows.len(), 1, "claude.routines.aliases: {alias}");
            assert_eq!(
                windows[0].label, "Daily Routines",
                "claude.routines.aliases: {alias}"
            );
            assert_eq!(windows[0].card_id, "routines.weekly.v1", "{alias}");
            assert_eq!(
                windows[0].pace_status.window_key.as_deref(),
                Some("routines.weekly.v1"),
                "{alias}"
            );
            assert_eq!(windows[0].duration_seconds, Some(604_800), "{alias}");
            assert_eq!(
                windows[0].duration_source,
                Some(DurationSource::Contract),
                "{alias}"
            );
            assert_eq!(windows[0].pace_status.state, PaceState::LearningHistory);
        }
    }

    #[test]
    fn stage0_freezes_claude_named_windows_and_invalid_baseline() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let raw = r#"{
            "five_hour": { "utilization": 5, "resets_at": "2026-07-18T00:00:00Z" },
            "seven_day": { "utilization": 10, "resets_at": "2026-07-19T00:00:00Z" },
            "seven_day_oauth_apps": { "utilization": 15, "resets_at": "2026-07-20T00:00:00Z" },
            "seven_day_sonnet": { "utilization": 20, "resets_at": "2026-07-21T00:00:00Z" },
            "seven_day_opus": { "utilization": 25, "resets_at": "2026-07-22T00:00:00Z" }
        }"#;
        let usage: ClaudeUsageResponse = serde_json::from_str(raw).unwrap();
        let windows = claude_windows(&usage, now);
        let mapped: Vec<_> = windows
            .iter()
            .map(|window| (window.label.as_str(), window.window_minutes))
            .collect();
        assert_eq!(
            mapped,
            vec![
                ("Session", Some(300)),
                ("Weekly", Some(10_080)),
                ("OAuth Apps", Some(10_080)),
                ("Sonnet", Some(10_080)),
                ("Opus", Some(10_080)),
            ],
            "claude.named-window-contracts"
        );

        let out_of_range = UsageWindow::from_used_percent(
            "Out of range".to_string(),
            150.0,
            Some(now - chrono::Duration::seconds(1)),
            now,
            Some(-1),
        );
        assert_eq!(
            out_of_range.used_percent, 100.0,
            "invalid.out-of-range captures the current clamping baseline"
        );
        assert!(
            out_of_range.resets_at.is_some(),
            "invalid.expired-reset captures the current emitted baseline"
        );
        assert_eq!(
            out_of_range.window_minutes, None,
            "invalid.contradictory-duration is not emitted as legacy duration"
        );

        let non_finite =
            UsageWindow::from_used_percent("Non-finite".to_string(), f64::NAN, None, now, None);
        assert!(
            non_finite.used_percent.is_nan(),
            "invalid.non-finite captures the current emitted baseline"
        );
    }

    #[test]
    fn stage4_claude_extra_usage_is_active_without_recording_an_observation() {
        let window = claude_extra_usage_window(Some(&ClaudeExtraUsage {
            is_enabled: true,
            monthly_limit: Some(10_000.0),
            used_credits: Some(2_500.0),
            utilization: None,
            currency: Some("USD".to_string()),
        }))
        .unwrap();
        assert_eq!(window.label, "Extra usage");
        assert_eq!(window.card_id, "extra_usage.v1");
        assert_eq!(window.used_percent, 25.0);
        assert!(window.resets_at.is_none());
        assert_eq!(
            window.pace_status.window_key.as_deref(),
            Some("extra_usage.v1")
        );
        assert_eq!(window.pace_status.state, PaceState::Unavailable);
        assert_eq!(window.pace_status.reason.as_deref(), Some("missingReset"));
        assert!(window.duration_seconds.is_none());
        assert!(window.historical_pace.is_none());

        let scope = TestRefreshScope::new("claude", "extra-usage");
        let account_scope = scope
            .resolve_current("fixture", "extra-usage", b"extra-usage-marker")
            .unwrap();
        let expected_scope = account_scope.as_str().to_string();
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Claude,
            source: "oauth".to_string(),
            updated_at: String::new(),
            identity: None,
            history_scope: Ok(HistoryScope::for_test(account_scope.as_str())),
            account_scope: Ok(account_scope),
            windows: vec![window],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };
        let calls = std::cell::Cell::new(0);
        enrich_snapshot_with(&mut snapshot, 1_700_000_000, |active, observations, _| {
            calls.set(calls.get() + 1);
            assert_eq!(
                active,
                &[SeriesKey::new(
                    "claude",
                    &HistoryScope::for_test(&expected_scope),
                    "extra_usage.v1"
                )]
            );
            assert!(observations.is_empty());
            Ok(Vec::new())
        });
        assert_eq!(calls.get(), 1);
        assert_eq!(
            snapshot.windows[0].pace_status.state,
            PaceState::Unavailable
        );
        assert_eq!(
            snapshot.windows[0].pace_status.reason.as_deref(),
            Some("missingReset")
        );
        scope.cleanup();
    }

    #[test]
    fn stage4_emitted_unavailable_series_survives_capacity_admission() {
        let scope = TestRefreshScope::new("claude", "emitted-capacity");
        let account_scope = scope
            .resolve_current("fixture", "capacity", b"capacity-marker")
            .unwrap();
        let account_scope_value = account_scope.as_str().to_string();
        let history_path = scope
            .root()
            .join(crate::agent_quota_history::HISTORY_FILE_NAME);
        let seed_now = 1_800_000_000_i64;
        let seed_reset = seed_now + 86_400;
        let weekly_key = SeriesKey::new(
            "claude",
            &HistoryScope::for_test(&account_scope_value),
            "weekly.v1",
        );
        let mut seeded_keys = vec![weekly_key.clone()];
        seeded_keys.extend(
            (0..crate::agent_quota_history::MAX_SERIES - 1).map(|index| {
                SeriesKey::new(
                    "claude",
                    &HistoryScope::for_test(&account_scope_value),
                    format!("zzzz.{index:04}.v1"),
                )
            }),
        );
        for (sample_index, sampled_at) in [
            seed_now,
            seed_now + 86_400 / 5,
            seed_now + 2 * 86_400 / 5,
            seed_now + 3 * 86_400 / 5,
            seed_now + 4 * 86_400 / 5,
            seed_reset - 1,
        ]
        .into_iter()
        .enumerate()
        {
            let seeded_observations = seeded_keys
                .iter()
                .cloned()
                .map(|key| QuotaObservation {
                    key,
                    reset_at: Some(seed_reset),
                    used_percent: 10.0 + sample_index as f64 * 10.0,
                    provider: None,
                    contract: Some(DurationEvidence::contract(86_400)),
                })
                .collect::<Vec<_>>();
            let seeded = crate::agent_quota_history::record_observations_at_path_and_evaluate(
                &seeded_keys,
                &seeded_observations,
                sampled_at,
                &history_path,
            )
            .unwrap();
            assert_eq!(seeded.len(), crate::agent_quota_history::MAX_SERIES);
        }

        let now = seed_reset + 15 * 60 + 1;
        let now_date = Utc.timestamp_opt(now, 0).single().unwrap();
        let mut weekly =
            UsageWindow::from_provider_used_percent("Weekly".to_string(), 20.0, None, now_date)
                .with_identity(
                    "weekly.v1",
                    Some("weekly.v1".to_string()),
                    None,
                    Some(DurationEvidence::contract(86_400)),
                );
        weekly.unavailable("missingReset");
        let new_window = UsageWindow::from_provider_used_percent(
            "New quota".to_string(),
            5.0,
            Some(Utc.timestamp_opt(now + 86_400, 0).single().unwrap()),
            now_date,
        )
        .with_identity(
            "new.v1",
            Some("new.v1".to_string()),
            None,
            Some(DurationEvidence::contract(86_400)),
        );
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Claude,
            source: "oauth".to_string(),
            updated_at: String::new(),
            identity: None,
            history_scope: Ok(HistoryScope::for_test(account_scope.as_str())),
            account_scope: Ok(account_scope),
            windows: vec![weekly, new_window],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };

        enrich_snapshot_with(
            &mut snapshot,
            now,
            |active, observations, transaction_now| {
                assert_eq!(active.len(), 2);
                assert!(active.contains(&weekly_key));
                assert_eq!(observations.len(), 1);
                assert_eq!(observations[0].key.window_key, "new.v1");
                crate::agent_quota_history::record_observations_at_path_and_evaluate(
                    active,
                    observations,
                    transaction_now,
                    &history_path,
                )
            },
        );

        let store: Value = serde_json::from_slice(&fs::read(&history_path).unwrap()).unwrap();
        let series = store["series"].as_array().unwrap();
        assert_eq!(series.len(), crate::agent_quota_history::MAX_SERIES);
        assert!(series.iter().any(|entry| {
            entry["providerId"] == "claude"
                && entry["accountScope"] == account_scope_value
                && entry["windowKey"] == "weekly.v1"
        }));
        assert_eq!(
            snapshot.windows[0].pace_status.reason.as_deref(),
            Some("missingReset")
        );
        scope.cleanup();
    }

    fn header_map(pairs: &[(&'static str, &'static str)]) -> reqwest::header::HeaderMap {
        let mut headers = reqwest::header::HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                reqwest::header::HeaderName::from_static(name),
                reqwest::header::HeaderValue::from_static(value),
            );
        }
        headers
    }

    #[test]
    fn parses_unified_ratelimit_headers() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let headers = header_map(&[
            ("anthropic-ratelimit-unified-5h-utilization", "0.11"),
            ("anthropic-ratelimit-unified-5h-reset", "1783111200"),
            ("anthropic-ratelimit-unified-7d-utilization", "0.6"),
            ("anthropic-ratelimit-unified-7d-reset", "1783504800"),
        ]);
        let windows = parse_unified_ratelimit_windows(&headers, now);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "Session");
        assert!((windows[0].used_percent - 11.0).abs() < 1e-9);
        assert!((windows[0].remaining_percent - 89.0).abs() < 1e-9);
        assert_eq!(windows[0].window_minutes, Some(300));
        assert!(windows[0].resets_at.is_some());
        assert!(windows[0].reset_text.is_some());
        assert_eq!(windows[1].label, "Weekly");
        assert!((windows[1].used_percent - 60.0).abs() < 1e-9);
        assert!((windows[1].remaining_percent - 40.0).abs() < 1e-9);
        assert_eq!(windows[1].window_minutes, Some(10_080));
    }

    #[test]
    fn unified_reset_text_is_relative() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let reset = 1_700_000_000 + 3600; // now + 1h
        let window = unified_ratelimit_window("Session", Some(0.5), Some(reset), now).unwrap();
        assert!((window.used_percent - 50.0).abs() < 1e-9);
        assert!(window.reset_text.as_deref().unwrap().contains("1h"));
    }

    #[test]
    fn unified_windows_skip_missing_and_unparseable() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        // empty -> nothing
        assert!(parse_unified_ratelimit_windows(&header_map(&[]), now).is_empty());

        // only 5h -> just Session
        let windows = parse_unified_ratelimit_windows(
            &header_map(&[("anthropic-ratelimit-unified-5h-utilization", "0.2")]),
            now,
        );
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "Session");

        // unparseable 5h + valid 7d -> just Weekly
        let windows = parse_unified_ratelimit_windows(
            &header_map(&[
                ("anthropic-ratelimit-unified-5h-utilization", "abc"),
                ("anthropic-ratelimit-unified-7d-utilization", "0.4"),
            ]),
            now,
        );
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].label, "Weekly");

        // utilization present, reset absent -> window with no reset fields
        let window = unified_ratelimit_window("Weekly", Some(0.4), None, now).unwrap();
        assert!(window.resets_at.is_none());
        assert!(window.reset_text.is_none());
    }

    #[test]
    fn unified_window_rejects_invalid_fraction_before_wire() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let zero = unified_ratelimit_window("Session", Some(0.0), None, now).unwrap();
        assert!((zero.used_percent - 0.0).abs() < 1e-9);
        assert!((zero.remaining_percent - 100.0).abs() < 1e-9);
        let full = unified_ratelimit_window("Session", Some(1.0), None, now).unwrap();
        assert!((full.used_percent - 100.0).abs() < 1e-9);
        assert!((full.remaining_percent - 0.0).abs() < 1e-9);

        assert!(unified_ratelimit_window("Session", Some(1.5), None, now).is_none());
        assert!(unified_ratelimit_window("Session", Some(f64::NAN), None, now).is_none());
        assert!(parse_unified_ratelimit_windows(
            &header_map(&[
                ("anthropic-ratelimit-unified-5h-utilization", "NaN"),
                ("anthropic-ratelimit-unified-5h-reset", "1700003600"),
            ]),
            now,
        )
        .is_empty());

        // None utilization -> no window
        assert!(unified_ratelimit_window("Session", None, Some(1_783_111_200), now).is_none());
    }

    #[test]
    fn provider_adapters_reject_invalid_percentages_before_wire() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        assert!(map_claude_window(
            "Session",
            "session.v1",
            DurationEvidence::contract(300 * 60),
            &ClaudeWindow {
                utilization: Some(150.0),
                resets_at: None,
            },
            now,
        )
        .is_none());
        assert!(claude_extra_usage_window(Some(&ClaudeExtraUsage {
            is_enabled: true,
            monthly_limit: None,
            used_credits: None,
            utilization: Some(f64::NAN),
            currency: None,
        }))
        .is_none());
        assert!(map_window_with_identity(
            "Weekly",
            CodexWindow {
                used_percent: -1.0,
                reset_at: 1_700_003_600,
                limit_window_seconds: 604_800,
            },
            now,
            "main.weekly.v1",
            Some("main.weekly.v1".to_string()),
        )
        .is_none());

        let valid_duplicate = codex_windows(
            Some(&CodexRateLimit {
                primary_window: Some(CodexWindow {
                    used_percent: 150.0,
                    reset_at: 1_700_003_600,
                    limit_window_seconds: 18_000,
                }),
                secondary_window: Some(CodexWindow {
                    used_percent: 20.0,
                    reset_at: 1_700_003_600,
                    limit_window_seconds: 18_000,
                }),
            }),
            None,
            now,
        );
        assert_eq!(valid_duplicate.len(), 1);
        assert_eq!(valid_duplicate[0].card_id, "main.session.v1");
        assert_eq!(valid_duplicate[0].used_percent, 20.0);
    }

    #[test]
    fn provider_payloads_isolate_malformed_percentage_rows() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        for invalid in ["1e400", r#""NaN""#] {
            let codex: CodexUsageResponse = serde_json::from_str(&format!(
                r#"{{
                    "rate_limit": {{
                        "primary_window": {{
                            "used_percent": {invalid},
                            "reset_at": 1700003600,
                            "limit_window_seconds": 18000
                        }},
                        "secondary_window": {{
                            "used_percent": 20,
                            "reset_at": 1700003600,
                            "limit_window_seconds": 18000
                        }}
                    }}
                }}"#
            ))
            .unwrap();
            let codex_windows = codex_windows(codex.rate_limit.as_ref(), None, now);
            assert_eq!(codex_windows.len(), 1);
            assert_eq!(codex_windows[0].card_id, "main.session.v1");
            assert_eq!(codex_windows[0].used_percent, 20.0);

            let claude: ClaudeUsageResponse = serde_json::from_str(&format!(
                r#"{{
                    "five_hour": {{
                        "utilization": {invalid},
                        "resets_at": "2023-11-15T00:13:20Z"
                    }},
                    "seven_day": {{
                        "utilization": 20,
                        "resets_at": "2023-11-21T22:13:20Z"
                    }},
                    "seven_day_design": {{
                        "utilization": {invalid},
                        "resets_at": "2023-11-21T22:13:20Z"
                    }},
                    "design": {{
                        "utilization": 30,
                        "resets_at": "2023-11-21T22:13:20Z"
                    }},
                    "seven_day_routines": {{
                        "utilization": {invalid},
                        "resets_at": "2023-11-21T22:13:20Z"
                    }},
                    "routines": {{
                        "utilization": 40,
                        "resets_at": "2023-11-21T22:13:20Z"
                    }},
                    "extra_usage": {{
                        "is_enabled": true,
                        "utilization": {invalid}
                    }}
                }}"#
            ))
            .unwrap();
            let claude_windows = claude_windows(&claude, now);
            assert_eq!(claude_windows.len(), 3);
            assert!(claude_windows
                .iter()
                .any(|window| window.card_id == "weekly.v1" && window.used_percent == 20.0));
            assert!(claude_windows
                .iter()
                .any(|window| window.card_id == "design.weekly.v1" && window.used_percent == 30.0));
            assert!(claude_windows.iter().any(
                |window| window.card_id == "routines.weekly.v1" && window.used_percent == 40.0
            ));
        }
    }

    #[test]
    fn reads_claude_code_oauth_token_via_lookup() {
        let token = claude_token_from_lookup(|key| match key {
            "CLAUDE_CODE_OAUTH_TOKEN" => Some("  sk-ant-oat01-test  ".to_string()),
            _ => None,
        });
        assert_eq!(token.as_deref(), Some("sk-ant-oat01-test"));
        assert!(claude_token_from_lookup(|_| None).is_none());
        assert!(claude_token_from_lookup(|_| Some("   ".to_string())).is_none());
    }

    #[test]
    fn refreshes_or_expires_cached_windows() {
        let base = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let window =
            unified_ratelimit_window("Session", Some(0.2), Some(1_700_000_000 + 3600), base)
                .unwrap();

        // 30 min later, still before the reset: reset_text recomputed to the
        // shorter countdown (not the frozen original).
        let later = base + chrono::Duration::seconds(1800);
        let refreshed = refresh_cached_windows(std::slice::from_ref(&window), later).unwrap();
        assert_eq!(refreshed.len(), 1);
        assert!(refreshed[0].reset_text.as_deref().unwrap().contains("30m"));

        // Past the reset: stale -> expire (None) so the caller re-probes.
        let after = base + chrono::Duration::seconds(3700);
        assert!(refresh_cached_windows(std::slice::from_ref(&window), after).is_none());
    }

    struct RecordingRefreshScope<'a> {
        inner: &'a TestRefreshScope,
        resolves: Mutex<usize>,
        transfers: Mutex<Vec<(Vec<u8>, Vec<u8>)>>,
    }

    impl<'a> RecordingRefreshScope<'a> {
        fn new(inner: &'a TestRefreshScope) -> Self {
            Self {
                inner,
                resolves: Mutex::new(0),
                transfers: Mutex::new(Vec::new()),
            }
        }

        fn resolve_count(&self) -> usize {
            *self.resolves.lock().unwrap()
        }

        fn transfers(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
            self.transfers.lock().unwrap().clone()
        }
    }

    impl RefreshScopeTransaction for RecordingRefreshScope<'_> {
        fn resolve_current(
            &self,
            semantic_source: &str,
            canonical_location: &str,
            marker: &[u8],
        ) -> Result<AccountScope, AccountScopeError> {
            *self.resolves.lock().unwrap() += 1;
            self.inner
                .resolve_current(semantic_source, canonical_location, marker)
        }

        fn transfer(
            &self,
            semantic_source: &str,
            canonical_location: &str,
            old_marker: &[u8],
            new_marker: &[u8],
        ) -> Result<AccountScope, AccountScopeError> {
            self.transfers
                .lock()
                .unwrap()
                .push((old_marker.to_vec(), new_marker.to_vec()));
            self.inner
                .transfer(semantic_source, canonical_location, old_marker, new_marker)
        }
    }

    struct MetadataFailingRefreshScope<'a> {
        inner: &'a TestRefreshScope,
    }

    impl RefreshScopeTransaction for MetadataFailingRefreshScope<'_> {
        fn resolve_current(
            &self,
            semantic_source: &str,
            canonical_location: &str,
            marker: &[u8],
        ) -> Result<AccountScope, AccountScopeError> {
            self.inner
                .resolve_current(semantic_source, canonical_location, marker)
        }

        fn transfer(
            &self,
            semantic_source: &str,
            canonical_location: &str,
            old_marker: &[u8],
            new_marker: &[u8],
        ) -> Result<AccountScope, AccountScopeError> {
            self.inner.fail_metadata_save();
            self.inner
                .transfer(semantic_source, canonical_location, old_marker, new_marker)
        }
    }

    fn checkpoint_at(
        target: Option<RefreshCheckpoint>,
    ) -> impl FnMut(RefreshCheckpoint) -> Result<(), ProviderFetchFailure> {
        move |checkpoint| {
            if Some(checkpoint) == target {
                Err(ProviderFetchFailure::terminal("injected crash"))
            } else {
                Ok(())
            }
        }
    }

    async fn codex_test_response(
        refresh_token: String,
        _attempt_binding: ProviderCacheBinding,
    ) -> Result<Value, ProviderFetchFailure> {
        assert_eq!(refresh_token, "codex-old-refresh");
        Ok(serde_json::json!({
            "access_token": "codex-new-access",
            "refresh_token": "codex-new-refresh"
        }))
    }

    fn setup_codex_refresh(
        tag: &str,
    ) -> (TestRefreshScope, PathBuf, AccountScope, Vec<u8>, String) {
        let scope = TestRefreshScope::new("codex", tag);
        let path = scope.root().join("codex/auth.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "tokens": {
                    "access_token": " codex-old-access ",
                    "refresh_token": " codex-old-refresh ",
                    "id_token": " codex-old-id "
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let credentials = load_codex_credentials_from(&path).unwrap();
        let location = credentials.scope_slot.canonical_location.clone();
        let old_scope = scope
            .resolve_current(
                credentials.scope_slot.semantic_source,
                &location,
                credentials.scope_marker(),
            )
            .unwrap();
        let metadata = scope.metadata_bytes();
        (scope, path, old_scope, metadata, location)
    }

    async fn run_codex_refresh<R: RefreshScopeTransaction + ?Sized>(
        scope: &R,
        path: &Path,
        crash: Option<RefreshCheckpoint>,
    ) -> Result<(CodexCredentials, ProviderCacheBinding), ProviderFetchFailure> {
        refresh_codex_credentials_with(
            path,
            scope,
            codex_test_response,
            save_codex_credentials,
            checkpoint_at(crash),
        )
        .await
    }

    #[tokio::test]
    async fn codex_refresh_rejects_concurrent_account_switch_without_touching_b() {
        const B_BYTES: &[u8] = br#"{
  "tokens": {
    "access_token": "account-b-access",
    "refresh_token": "account-b-refresh",
    "id_token": "account-b-id",
    "account_id": "account-b"
  },
  "sibling": {"writer": "b", "revision": 2}
}
"#;
        let (scope, path, _, metadata_before, _) = setup_codex_refresh("codex-target-switch");
        let recording = RecordingRefreshScope::new(&scope);
        let request_path = path.clone();

        let failure = refresh_codex_credentials_with(
            &path,
            &recording,
            move |refresh_token, _attempt_binding| async move {
                assert_eq!(refresh_token, "codex-old-refresh");
                fs::write(&request_path, B_BYTES).unwrap();
                Ok(serde_json::json!({
                    "access_token": "codex-new-access",
                    "refresh_token": "codex-new-refresh"
                }))
            },
            save_codex_credentials,
            checkpoint_at(None),
        )
        .await
        .unwrap_err();

        assert!(matches!(failure, ProviderFetchFailure::Terminal { .. }));
        assert!(recording.transfers().is_empty());
        assert_eq!(scope.metadata_bytes(), metadata_before);
        let stored_bytes = fs::read(&path).unwrap();
        assert_eq!(stored_bytes, B_BYTES);
        assert!(!String::from_utf8_lossy(&stored_bytes).contains("codex-new"));
        let stored = load_codex_credentials_from(&path).unwrap();
        assert_eq!(stored.access_token, "account-b-access");
        assert_eq!(stored.refresh_token.as_deref(), Some("account-b-refresh"));
        assert_eq!(stored.account_id.as_deref(), Some("account-b"));
        scope.cleanup();
    }

    #[tokio::test]
    async fn codex_refresh_patches_unchanged_target_and_preserves_siblings() {
        let (scope, path, old_scope, _, location) = setup_codex_refresh("codex-target-unchanged");
        let original = serde_json::json!({
            "tokens": {
                "access_token": "codex-old-access",
                "refresh_token": "codex-old-refresh",
                "id_token": "codex-old-id",
                "token_sibling": {"keep": true}
            },
            "sibling": {"writer": "before", "revision": 1}
        });
        fs::write(&path, serde_json::to_vec_pretty(&original).unwrap()).unwrap();
        let current = serde_json::json!({
            "tokens": original["tokens"].clone(),
            "sibling": {"writer": "codex-cli", "revision": 2},
            "unrelated": [1, 2, 3]
        });
        let current_bytes = serde_json::to_vec_pretty(&current).unwrap();
        let request_path = path.clone();

        let (refreshed, post_binding) = refresh_codex_credentials_with(
            &path,
            &scope,
            move |refresh_token, _attempt_binding| async move {
                assert_eq!(refresh_token, "codex-old-refresh");
                fs::write(&request_path, current_bytes).unwrap();
                Ok(serde_json::json!({
                    "access_token": "codex-new-access",
                    "refresh_token": "codex-new-refresh"
                }))
            },
            save_codex_credentials,
            checkpoint_at(None),
        )
        .await
        .unwrap();

        assert_eq!(refreshed.access_token, "codex-new-access");
        assert_eq!(post_binding.primary, old_scope);
        let stored: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored["tokens"]["access_token"], "codex-new-access");
        assert_eq!(stored["tokens"]["refresh_token"], "codex-new-refresh");
        assert_eq!(stored["tokens"]["id_token"], "codex-old-id");
        assert_eq!(stored["tokens"]["token_sibling"]["keep"], true);
        assert_eq!(stored["sibling"]["writer"], "codex-cli");
        assert_eq!(stored["sibling"]["revision"], 2);
        assert_eq!(stored["unrelated"], serde_json::json!([1, 2, 3]));
        assert_eq!(
            scope
                .resolve_current("codex-auth-json", &location, b"codex-old-refresh")
                .unwrap(),
            old_scope
        );
        assert_eq!(
            scope
                .resolve_current("codex-auth-json", &location, b"codex-new-refresh")
                .unwrap(),
            old_scope
        );
        scope.cleanup();
    }

    #[tokio::test]
    async fn codex_refresh_rejects_concurrent_logout_without_restoring_a() {
        const LOGGED_OUT_BYTES: &[u8] = br#"{
  "sibling": {"writer": "logout", "revision": 2}
}
"#;
        let (scope, path, _, metadata_before, _) = setup_codex_refresh("codex-target-logout");
        let recording = RecordingRefreshScope::new(&scope);
        let request_path = path.clone();

        let failure = refresh_codex_credentials_with(
            &path,
            &recording,
            move |refresh_token, _attempt_binding| async move {
                assert_eq!(refresh_token, "codex-old-refresh");
                fs::write(&request_path, LOGGED_OUT_BYTES).unwrap();
                Ok(serde_json::json!({
                    "access_token": "codex-new-access",
                    "refresh_token": "codex-new-refresh"
                }))
            },
            save_codex_credentials,
            checkpoint_at(None),
        )
        .await
        .unwrap_err();

        assert!(matches!(failure, ProviderFetchFailure::Terminal { .. }));
        assert!(recording.transfers().is_empty());
        assert_eq!(scope.metadata_bytes(), metadata_before);
        let stored_bytes = fs::read(&path).unwrap();
        assert_eq!(stored_bytes, LOGGED_OUT_BYTES);
        assert!(!String::from_utf8_lossy(&stored_bytes).contains("codex-new"));
        let stored: Value = serde_json::from_slice(&stored_bytes).unwrap();
        assert!(stored.get("tokens").is_none());
        scope.cleanup();
    }

    #[tokio::test]
    async fn codex_refresh_canonicalizes_tokens_and_preserves_unrotated_marker() {
        for (tag, refresh_value) in [
            ("missing", None),
            ("null", Some(Value::Null)),
            ("empty", Some(Value::String(String::new()))),
            ("whitespace", Some(Value::String(" \t\n ".to_string()))),
            (
                "non-string",
                Some(serde_json::json!({ "unexpected": true })),
            ),
        ] {
            let (scope, path, old_scope, _, _) =
                setup_codex_refresh(&format!("codex-canonical-{tag}"));
            let recording = RecordingRefreshScope::new(&scope);
            let mut response = serde_json::json!({
                "access_token": { "unexpected": true },
                "accessToken": " codex-new-access ",
                "id_token": " \t\n ",
                "idToken": " codex-new-id "
            });
            if let Some(refresh_value) = refresh_value {
                response
                    .as_object_mut()
                    .unwrap()
                    .insert("refresh_token".to_string(), refresh_value);
            }

            let (refreshed, post_binding) = refresh_codex_credentials_with(
                &path,
                &recording,
                move |refresh_token, _attempt_binding| async move {
                    assert_eq!(refresh_token, "codex-old-refresh");
                    Ok(response)
                },
                save_codex_credentials,
                checkpoint_at(None),
            )
            .await
            .unwrap();

            assert_eq!(refreshed.access_token, "codex-new-access", "{tag}");
            assert_eq!(
                refreshed.refresh_token.as_deref(),
                Some("codex-old-refresh"),
                "{tag}"
            );
            assert_eq!(refreshed.id_token.as_deref(), Some("codex-new-id"), "{tag}");
            assert_eq!(post_binding.primary, old_scope, "{tag}");
            assert_eq!(post_binding.corroborating, None, "{tag}");
            assert_eq!(
                recording.transfers(),
                vec![(b"codex-old-refresh".to_vec(), b"codex-old-refresh".to_vec())],
                "{tag}"
            );

            let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(
                stored["tokens"]["refresh_token"],
                Value::String("codex-old-refresh".to_string()),
                "{tag}"
            );
            let reloaded = load_codex_credentials_from(&path).unwrap();
            assert_eq!(reloaded.access_token, refreshed.access_token, "{tag}");
            assert_eq!(reloaded.refresh_token, refreshed.refresh_token, "{tag}");
            assert_eq!(reloaded.id_token, refreshed.id_token, "{tag}");
            assert_eq!(reloaded.scope_marker(), refreshed.scope_marker(), "{tag}");
            assert_eq!(
                scope
                    .resolve_current(
                        reloaded.scope_slot.semantic_source,
                        &reloaded.scope_slot.canonical_location,
                        reloaded.scope_marker(),
                    )
                    .unwrap(),
                old_scope,
                "{tag}"
            );
            scope.cleanup();
        }
    }

    #[tokio::test]
    async fn codex_refresh_rejects_invalid_success_schema_before_state_or_usage() {
        for (tag, response) in [
            ("array", serde_json::json!([])),
            ("empty-object", serde_json::json!({})),
            ("null", Value::Null),
            ("bool", Value::Bool(true)),
            ("string", Value::String("codex-new-access".to_string())),
            (
                "blank-access",
                serde_json::json!({ "access_token": " \t\n " }),
            ),
            (
                "invalid-aliases",
                serde_json::json!({
                    "access_token": false,
                    "accessToken": [],
                    "refreshToken": " codex-new-refresh "
                }),
            ),
        ] {
            let (scope, path, old_scope, metadata_before, location) =
                setup_codex_refresh(&format!("codex-invalid-schema-{tag}"));
            let credentials_before = fs::read(&path).unwrap();
            let recording = RecordingRefreshScope::new(&scope);
            let save_calls = std::cell::Cell::new(0);
            let usage_calls = std::cell::Cell::new(0);

            let refresh_result = refresh_codex_credentials_with(
                &path,
                &recording,
                move |refresh_token, _attempt_binding| async move {
                    assert_eq!(refresh_token, "codex-old-refresh");
                    Ok(response)
                },
                |_| -> Result<CodexCredentialWriteReceipt, String> {
                    save_calls.set(save_calls.get() + 1);
                    Err("unexpected save".to_string())
                },
                checkpoint_at(None),
            )
            .await;
            let result: Result<(), ProviderFetchFailure> =
                request_after_verified_binding(refresh_result, |_| async {
                    usage_calls.set(usage_calls.get() + 1);
                    Ok(())
                })
                .await;

            assert!(
                matches!(result, Err(ProviderFetchFailure::Terminal { .. })),
                "{tag}"
            );
            assert!(recording.transfers().is_empty(), "{tag}");
            assert_eq!(save_calls.get(), 0, "{tag}");
            assert_eq!(usage_calls.get(), 0, "{tag}");
            assert_eq!(fs::read(&path).unwrap(), credentials_before, "{tag}");
            assert_eq!(scope.metadata_bytes(), metadata_before, "{tag}");
            let reloaded = load_codex_credentials_from(&path).unwrap();
            assert_eq!(reloaded.access_token, "codex-old-access", "{tag}");
            assert_eq!(
                reloaded.refresh_token.as_deref(),
                Some("codex-old-refresh"),
                "{tag}"
            );
            assert!(reloaded.last_refresh.is_none(), "{tag}");
            assert_eq!(
                scope
                    .resolve_current("codex-auth-json", &location, reloaded.scope_marker())
                    .unwrap(),
                old_scope,
                "{tag}"
            );
            scope.cleanup();
        }
    }

    #[tokio::test]
    async fn codex_refresh_crash_boundaries_and_scope_gate_use_production_sequence() {
        // These checkpoints model process stops, not a cross-resource transaction:
        // after credential persistence, metadata may still be the pre-refresh bytes.
        for boundary in [
            RefreshCheckpoint::Reloaded,
            RefreshCheckpoint::NetworkReturned,
            RefreshCheckpoint::CredentialsPersisted,
            RefreshCheckpoint::MetadataHandled,
        ] {
            let (scope, path, old_scope, before, location) = setup_codex_refresh("codex-crash");
            let failure = run_codex_refresh(&scope, &path, Some(boundary))
                .await
                .unwrap_err();
            assert!(matches!(
                failure,
                ProviderFetchFailure::Terminal { ref display } if display == "injected crash"
            ));
            let credentials_persisted = matches!(
                boundary,
                RefreshCheckpoint::CredentialsPersisted | RefreshCheckpoint::MetadataHandled
            );
            let stored = load_codex_credentials_from(&path).unwrap();
            assert_eq!(
                stored.refresh_token.as_deref(),
                Some(if credentials_persisted {
                    "codex-new-refresh"
                } else {
                    "codex-old-refresh"
                })
            );
            if boundary == RefreshCheckpoint::MetadataHandled {
                assert_ne!(scope.metadata_bytes(), before);
                assert_eq!(
                    scope
                        .resolve_current("codex-auth-json", &location, b"codex-old-refresh")
                        .unwrap(),
                    old_scope
                );
                assert_eq!(
                    scope
                        .resolve_current("codex-auth-json", &location, b"codex-new-refresh")
                        .unwrap(),
                    old_scope
                );
            } else {
                assert_eq!(scope.metadata_bytes(), before);
            }
            scope.cleanup();
        }

        let (scope, path, old_scope, before, location) = setup_codex_refresh("codex-metadata-fail");
        let auth_before = fs::read(&path).unwrap();
        let failing = MetadataFailingRefreshScope { inner: &scope };
        let failure = run_codex_refresh(&failing, &path, None).await.unwrap_err();
        assert!(matches!(failure, ProviderFetchFailure::Terminal { .. }));
        assert_eq!(scope.metadata_bytes(), before);
        assert_eq!(fs::read(&path).unwrap(), auth_before);
        let persisted = load_codex_credentials_from(&path).unwrap();
        assert_eq!(persisted.access_token, "codex-old-access");
        assert_eq!(
            persisted.refresh_token.as_deref(),
            Some("codex-old-refresh")
        );
        assert_eq!(
            scope
                .resolve_current("codex-auth-json", &location, persisted.scope_marker())
                .unwrap(),
            old_scope
        );
        scope.cleanup();

        const CONCURRENT_LOGIN_BYTES: &[u8] = br#"{
  "tokens": {
    "access_token": "concurrent-access",
    "refresh_token": "concurrent-refresh",
    "id_token": "concurrent-id",
    "account_id": "concurrent-account"
  },
  "sibling": {"writer": "codex-cli", "revision": 3}
}
"#;
        let (scope, path, _, metadata_before, _) =
            setup_codex_refresh("codex-metadata-fail-concurrent-login");
        let failing = MetadataFailingRefreshScope { inner: &scope };
        let save_path = path.clone();
        let failure = refresh_codex_credentials_with(
            &path,
            &failing,
            codex_test_response,
            move |credentials| {
                let receipt = save_codex_credentials(credentials)?;
                fs::write(&save_path, CONCURRENT_LOGIN_BYTES)
                    .map_err(|error| format!("inject concurrent Codex login: {error}"))?;
                Ok(receipt)
            },
            checkpoint_at(None),
        )
        .await
        .unwrap_err();
        assert!(matches!(failure, ProviderFetchFailure::Terminal { .. }));
        assert_eq!(scope.metadata_bytes(), metadata_before);
        assert_eq!(fs::read(&path).unwrap(), CONCURRENT_LOGIN_BYTES);
        scope.cleanup();

        let (scope, path, _, metadata_before, _) = setup_codex_refresh("codex-save-fail");
        let auth_before = fs::read(&path).unwrap();
        let recording = RecordingRefreshScope::new(&scope);
        let failure = refresh_codex_credentials_with(
            &path,
            &recording,
            codex_test_response,
            |_| Err("injected save failure".to_string()),
            checkpoint_at(None),
        )
        .await
        .unwrap_err();
        assert!(matches!(failure, ProviderFetchFailure::Terminal { .. }));
        assert!(recording.transfers().is_empty());
        assert_eq!(scope.metadata_bytes(), metadata_before);
        assert_eq!(fs::read(&path).unwrap(), auth_before);
        scope.cleanup();

        let (scope, path, old_scope, _, location) = setup_codex_refresh("codex-success");
        let recording = RecordingRefreshScope::new(&scope);
        let (_, post_binding) = refresh_codex_credentials_with(
            &path,
            &recording,
            codex_test_response,
            save_codex_credentials,
            checkpoint_at(None),
        )
        .await
        .unwrap();
        assert_eq!(recording.resolve_count(), 1);
        assert_eq!(post_binding.primary, old_scope);
        assert_eq!(post_binding.corroborating, None);
        assert_eq!(
            scope
                .resolve_current("codex-auth-json", &location, b"codex-new-refresh")
                .unwrap(),
            old_scope
        );
        scope.cleanup();
    }

    #[tokio::test]
    async fn codex_refresh_transient_uses_lock_reloaded_binding_not_outer_binding() {
        let (scope, path, inner_scope, _, location) = setup_codex_refresh("codex-lock-binding");
        let outer_scope = scope
            .resolve_current("codex-auth-json", &location, b"outer-refresh-a")
            .unwrap();
        assert_ne!(outer_scope, inner_scope);
        let expected = ProviderCacheBinding::primary(inner_scope);
        let request_expected = expected.clone();

        let failure = refresh_codex_credentials_with(
            &path,
            &scope,
            move |refresh_token, attempt_binding| async move {
                assert_eq!(refresh_token, "codex-old-refresh");
                assert_eq!(attempt_binding, request_expected);
                Err(ProviderFetchFailure::transient(
                    "Codex token refresh failed. Retrying automatically.",
                    Some(attempt_binding),
                    SafeTransportDiagnostic::from_facts(TransportErrorFacts::synthetic(
                        true,
                        false,
                        TransportPhase::Request,
                        None,
                    )),
                ))
            },
            save_codex_credentials,
            checkpoint_at(None),
        )
        .await
        .unwrap_err();

        match failure {
            ProviderFetchFailure::Transient {
                attempt_binding, ..
            } => assert_eq!(attempt_binding, Some(expected)),
            ProviderFetchFailure::Terminal { .. } => panic!("timeout must remain transient"),
        }
        scope.cleanup();
    }

    async fn claude_test_response(
        refresh_token: String,
        _attempt_binding: ProviderCacheBinding,
    ) -> Result<ClaudeRefreshResponse, ProviderFetchFailure> {
        assert_eq!(refresh_token, "claude-old-refresh");
        Ok(ClaudeRefreshResponse {
            access_token: " claude-new-access ".to_string(),
            refresh_token: Some("claude-new-refresh".to_string()),
            expires_in: 3_600,
        })
    }

    fn setup_claude_refresh(
        tag: &str,
    ) -> (
        TestRefreshScope,
        PathBuf,
        ClaudeCredentials,
        AccountScope,
        Vec<u8>,
        String,
    ) {
        let scope = TestRefreshScope::new("claude", tag);
        let path = scope.root().join("claude/.credentials.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let raw = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "claude-old-access",
                "refreshToken": "claude-old-refresh",
                "expiresAt": 0
            }
        })
        .to_string();
        fs::write(&path, &raw).unwrap();
        let mut credentials =
            parse_claude_credentials_data(&raw, ClaudeCredentialSource::File).unwrap();
        credentials.scope_slot = CredentialSlot {
            semantic_source: "claude-login-file",
            canonical_location: agent_account_scope::canonical_file_location(
                &path,
                Some("claudeAiOauth"),
            )
            .unwrap(),
        };
        let location = credentials.scope_slot.canonical_location.clone();
        let old_scope = scope
            .resolve_current(
                credentials.scope_slot.semantic_source,
                &location,
                credentials.scope_marker().unwrap(),
            )
            .unwrap();
        let metadata = scope.metadata_bytes();
        (scope, path, credentials, old_scope, metadata, location)
    }

    async fn run_claude_refresh(
        scope: &TestRefreshScope,
        path: &Path,
        original: &ClaudeCredentials,
        crash: Option<RefreshCheckpoint>,
    ) -> Result<
        (
            ClaudeCredentials,
            AccountScope,
            Option<ProviderCacheBinding>,
        ),
        ProviderFetchFailure,
    > {
        let reload_path = path.to_path_buf();
        let preflight_path = path.to_path_buf();
        let save_path = path.to_path_buf();
        refresh_claude_credentials_with(
            original,
            scope,
            move |template| {
                let raw = fs::read_to_string(&reload_path)
                    .map_err(|error| format!("reload Claude test credentials: {error}"))?;
                let mut credentials =
                    parse_claude_credentials_data(&raw, ClaudeCredentialSource::File)?;
                credentials.scope_slot = template.scope_slot.clone();
                Ok(credentials)
            },
            claude_test_response,
            move |credentials| validate_claude_credentials_file(credentials, &preflight_path),
            move |credentials| save_claude_credentials_to_file(credentials, &save_path),
            checkpoint_at(crash),
        )
        .await
    }

    fn stored_claude_refresh_token(path: &Path) -> Option<String> {
        parse_claude_credentials_data(
            &fs::read_to_string(path).unwrap(),
            ClaudeCredentialSource::File,
        )
        .unwrap()
        .refresh_token
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ClaudeTargetCase {
        PreflightChanged,
        PreflightAccountChanged,
        PreflightMissing,
        PreflightLogout,
        PreflightMcpOnly,
        PreflightMalformed,
        PreflightUnverified,
        PostChanged,
        PostAccountChanged,
        PostMissing,
        PostMalformed,
        PostUnverified,
        Persistence,
        Success,
    }

    const CLAUDE_TARGET_CASES: [ClaudeTargetCase; 12] = [
        ClaudeTargetCase::PreflightChanged,
        ClaudeTargetCase::PreflightMissing,
        ClaudeTargetCase::PreflightLogout,
        ClaudeTargetCase::PreflightMcpOnly,
        ClaudeTargetCase::PreflightMalformed,
        ClaudeTargetCase::PreflightUnverified,
        ClaudeTargetCase::PostChanged,
        ClaudeTargetCase::PostMissing,
        ClaudeTargetCase::PostMalformed,
        ClaudeTargetCase::PostUnverified,
        ClaudeTargetCase::Persistence,
        ClaudeTargetCase::Success,
    ];

    const CLAUDE_KEYCHAIN_ACCOUNT_CASES: [ClaudeTargetCase; 2] = [
        ClaudeTargetCase::PreflightAccountChanged,
        ClaudeTargetCase::PostAccountChanged,
    ];

    impl ClaudeTargetCase {
        fn preflight_terminal(self) -> bool {
            matches!(
                self,
                Self::PreflightChanged
                    | Self::PreflightAccountChanged
                    | Self::PreflightMissing
                    | Self::PreflightLogout
                    | Self::PreflightMcpOnly
                    | Self::PreflightMalformed
                    | Self::PreflightUnverified
            )
        }

        fn post_terminal(self) -> bool {
            matches!(
                self,
                Self::PostChanged
                    | Self::PostAccountChanged
                    | Self::PostMissing
                    | Self::PostMalformed
                    | Self::PostUnverified
            )
        }

        fn continues(self) -> bool {
            matches!(self, Self::Persistence | Self::Success)
        }

        fn expected_display(self) -> Option<&'static str> {
            match self {
                Self::PreflightMissing
                | Self::PreflightLogout
                | Self::PreflightMcpOnly
                | Self::PostMissing => Some("Claude credential target disappeared during refresh."),
                Self::PreflightChanged
                | Self::PreflightAccountChanged
                | Self::PostChanged
                | Self::PostAccountChanged => {
                    Some("Claude credential target changed during refresh.")
                }
                Self::PreflightMalformed | Self::PostMalformed => {
                    Some("Claude credential target became malformed during refresh.")
                }
                Self::PreflightUnverified | Self::PostUnverified => {
                    Some("Claude credential target could not be verified during refresh.")
                }
                Self::Persistence | Self::Success => None,
            }
        }
    }

    #[derive(Clone, PartialEq, Eq)]
    enum ClaudeStoreSnapshot {
        Missing,
        Directory,
        File(Vec<u8>),
        Keychain(Result<Option<String>, ()>, Result<Option<String>, ()>),
    }

    enum ClaudeTestStore {
        File(PathBuf),
        Keychain {
            account: Result<Option<String>, ()>,
            item: Result<Option<String>, ()>,
        },
    }

    fn borrowed_target(value: &Result<Option<String>, ()>) -> Result<Option<&str>, ()> {
        value.as_ref().map(|value| value.as_deref()).map_err(|_| ())
    }

    impl ClaudeTestStore {
        fn snapshot(&self) -> ClaudeStoreSnapshot {
            match self {
                Self::File(path) => match fs::symlink_metadata(path) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        ClaudeStoreSnapshot::Missing
                    }
                    Ok(metadata) if metadata.is_dir() => ClaudeStoreSnapshot::Directory,
                    Ok(_) => ClaudeStoreSnapshot::File(
                        fs::read(path).expect("fixture file must be readable"),
                    ),
                    Err(_) => panic!("fixture path state could not be inspected"),
                },
                Self::Keychain { account, item } => {
                    ClaudeStoreSnapshot::Keychain(account.clone(), item.clone())
                }
            }
        }

        fn raw(&self) -> Option<String> {
            match self {
                Self::File(path) => fs::read_to_string(path).ok(),
                Self::Keychain { item, .. } => item.clone().ok().flatten(),
            }
        }

        fn write_raw(&mut self, raw: String) {
            match self {
                Self::File(path) => fs::write(path, raw).unwrap(),
                Self::Keychain { item, .. } => *item = Ok(Some(raw)),
            }
        }

        fn reload(&self, template: &ClaudeCredentials) -> Result<ClaudeCredentials, String> {
            let raw = self
                .raw()
                .ok_or_else(|| "fixture target unavailable".to_string())?;
            let source = match self {
                Self::File(_) => ClaudeCredentialSource::File,
                Self::Keychain { .. } => ClaudeCredentialSource::Keychain,
            };
            let mut credentials = parse_claude_credentials_data(&raw, source)?;
            if let Self::Keychain { account, .. } = self {
                credentials.keychain_account = borrowed_target(account)
                    .map_err(|_| "fixture account query failed".to_string())?
                    .map(str::to_string);
            }
            credentials.scope_slot = template.scope_slot.clone();
            Ok(credentials)
        }

        fn preflight(&self, credentials: &ClaudeCredentials) -> Result<(), RefreshTargetError> {
            match self {
                Self::File(path) => validate_claude_credentials_file(credentials, path),
                Self::Keychain { account, item } => {
                    claude_keychain_target_with(credentials, || account.clone(), |_| item.clone())
                        .map(|_| ())
                }
            }
        }

        fn apply(&mut self, case: ClaudeTargetCase) {
            match case {
                ClaudeTargetCase::PreflightChanged | ClaudeTargetCase::PostChanged => self
                    .write_raw(
                        serde_json::json!({
                            "claudeAiOauth": {
                                "accessToken": "account-b-access",
                                "refreshToken": "account-b-refresh",
                                "expiresAt": 4_102_444_800_000_i64
                            },
                            "sibling": {"writer": "b", "revision": 2}
                        })
                        .to_string(),
                    ),
                ClaudeTargetCase::PreflightAccountChanged
                | ClaudeTargetCase::PostAccountChanged => match self {
                    Self::Keychain { account, .. } => *account = Ok(Some("account-b".to_string())),
                    Self::File(_) => unreachable!("account-only mutation is Keychain-specific"),
                },
                ClaudeTargetCase::PreflightMissing | ClaudeTargetCase::PostMissing => match self {
                    Self::File(path) => fs::remove_file(path).unwrap(),
                    Self::Keychain { account, item } => {
                        *item = Ok(None);
                        *account = Ok(None);
                    }
                },
                ClaudeTargetCase::PreflightLogout => self.write_raw(
                    serde_json::json!({
                        "claudeAiOauth": {
                            "accessToken": Value::Null,
                            "refreshToken": "claude-old-refresh"
                        }
                    })
                    .to_string(),
                ),
                ClaudeTargetCase::PreflightMcpOnly => {
                    self.write_raw(serde_json::json!({"mcpOAuth": {"fixture": true}}).to_string())
                }
                ClaudeTargetCase::PreflightMalformed | ClaudeTargetCase::PostMalformed => self
                    .write_raw(
                        serde_json::json!({
                            "claudeAiOauth": {
                                "accessToken": {"invalid": true},
                                "refreshToken": "claude-old-refresh"
                            }
                        })
                        .to_string(),
                    ),
                ClaudeTargetCase::PreflightUnverified | ClaudeTargetCase::PostUnverified => {
                    match self {
                        Self::File(path) => {
                            fs::remove_file(&*path).unwrap();
                            fs::create_dir(path).unwrap();
                        }
                        Self::Keychain { account, .. } => *account = Err(()),
                    }
                }
                ClaudeTargetCase::Success => {
                    let mut root: Value = serde_json::from_str(&self.raw().unwrap()).unwrap();
                    root.as_object_mut().unwrap().insert(
                        "sibling".to_string(),
                        serde_json::json!({"writer": "claude-cli", "revision": 2}),
                    );
                    self.write_raw(root.to_string());
                }
                ClaudeTargetCase::Persistence => {}
            }
        }

        fn save(
            &mut self,
            credentials: &ClaudeCredentials,
            fail_writer: bool,
            observation: &ClaudeTargetObservation,
        ) -> Result<(), RefreshTargetError> {
            match self {
                Self::File(path) => {
                    save_claude_credentials_to_file_with(credentials, path, |path, data| {
                        observation.writer.set(observation.writer.get() + 1);
                        if fail_writer {
                            Err("injected writer failure".to_string())
                        } else {
                            atomic_write(path, data)
                        }
                    })
                }
                Self::Keychain { account, item } => {
                    let current_account = account.clone();
                    let current_item = item.clone();
                    let (pinned, data) = prepare_claude_keychain_write_with(
                        credentials,
                        || current_account,
                        |_| current_item,
                    )?;
                    observation.writer.set(observation.writer.get() + 1);
                    observation.pin.set(pinned == "account-a");
                    if fail_writer {
                        Err(RefreshTargetError::Persistence)
                    } else {
                        *item = Ok(Some(data));
                        Ok(())
                    }
                }
            }
        }

        fn success_preserved(&self) -> bool {
            let Some(raw) = self.raw() else {
                return false;
            };
            let Ok(root) = serde_json::from_str::<Value>(&raw) else {
                return false;
            };
            root["claudeAiOauth"]["accessToken"] == "claude-new-access"
                && root["claudeAiOauth"]["refreshToken"] == "claude-new-refresh"
                && root["sibling"]["writer"] == "claude-cli"
        }
    }

    #[derive(Default)]
    struct ClaudeTargetObservation {
        request: std::cell::Cell<usize>,
        preflight: std::cell::Cell<usize>,
        save: std::cell::Cell<usize>,
        writer: std::cell::Cell<usize>,
        header: std::cell::Cell<usize>,
        usage: std::cell::Cell<usize>,
        token: std::cell::Cell<bool>,
        scope: std::cell::Cell<bool>,
        binding: std::cell::Cell<bool>,
        gate_binding: std::cell::Cell<bool>,
        pin: std::cell::Cell<bool>,
        checkpoints: std::cell::RefCell<Vec<RefreshCheckpoint>>,
    }

    async fn run_claude_target_case(case: ClaudeTargetCase, keychain: bool) {
        let (scope, store, original, old_scope, metadata_before, location) = if keychain {
            let scope = TestRefreshScope::new("claude", "claude-keychain-target");
            let raw = serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": "claude-old-access",
                    "refreshToken": "claude-old-refresh",
                    "expiresAt": 0
                },
                "sibling": {"writer": "initial", "revision": 1}
            })
            .to_string();
            let mut original =
                parse_claude_credentials_data(&raw, ClaudeCredentialSource::Keychain).unwrap();
            original.keychain_account = Some("account-a".to_string());
            original.scope_slot = CredentialSlot {
                semantic_source: "claude-login-keychain",
                canonical_location: "fixture-keychain-item".to_string(),
            };
            let old_scope = scope
                .resolve_current(
                    original.scope_slot.semantic_source,
                    &original.scope_slot.canonical_location,
                    original.scope_marker().unwrap(),
                )
                .unwrap();
            let metadata = scope.metadata_bytes();
            (
                scope,
                ClaudeTestStore::Keychain {
                    account: Ok(Some("account-a".to_string())),
                    item: Ok(Some(raw)),
                },
                original,
                old_scope,
                metadata,
                "fixture-keychain-item".to_string(),
            )
        } else {
            let (scope, path, original, old_scope, metadata, location) =
                setup_claude_refresh("claude-file-target");
            (
                scope,
                ClaudeTestStore::File(path),
                original,
                old_scope,
                metadata,
                location,
            )
        };
        let source = original.scope_slot.semantic_source;
        let initial = store.snapshot();
        let store = std::rc::Rc::new(std::cell::RefCell::new(store));
        let expected = std::rc::Rc::new(std::cell::RefCell::new(initial.clone()));
        let observation = std::rc::Rc::new(ClaudeTargetObservation::default());
        let recording = RecordingRefreshScope::new(&scope);
        let expected_usage_binding = (case == ClaudeTargetCase::Success)
            .then(|| ProviderCacheBinding::primary(old_scope.clone()));
        let store_reload = std::rc::Rc::clone(&store);
        let store_request = std::rc::Rc::clone(&store);
        let store_preflight = std::rc::Rc::clone(&store);
        let store_save = std::rc::Rc::clone(&store);
        let expected_request = std::rc::Rc::clone(&expected);
        let expected_preflight = std::rc::Rc::clone(&expected);
        let obs_request = std::rc::Rc::clone(&observation);
        let obs_preflight = std::rc::Rc::clone(&observation);
        let obs_save = std::rc::Rc::clone(&observation);
        let obs_checkpoint = std::rc::Rc::clone(&observation);
        let obs_header = std::rc::Rc::clone(&observation);
        let obs_usage = std::rc::Rc::clone(&observation);
        let expected_scope = old_scope.clone();
        let expected_gate = ProviderCacheBinding::primary(old_scope.clone());
        let transaction_scope = &recording;

        let (route, outcome) = fetch_claude_login_usage_with(
            original,
            ProviderCacheBinding::primary(old_scope.clone()),
            DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            |_, _| None,
            move |outer| async move {
                refresh_claude_credentials_with(
                    &outer,
                    transaction_scope,
                    move |template| store_reload.borrow().reload(template),
                    move |refresh_token, _| async move {
                        obs_request.request.set(obs_request.request.get() + 1);
                        assert!(
                            refresh_token == "claude-old-refresh",
                            "REFRESH-TARGET-CHECKPOINT-SEQUENCE"
                        );
                        if case.preflight_terminal() {
                            let mut current = store_request.borrow_mut();
                            current.apply(case);
                            *expected_request.borrow_mut() = current.snapshot();
                        }
                        Ok(ClaudeRefreshResponse {
                            access_token: "claude-new-access".to_string(),
                            refresh_token: Some("claude-new-refresh".to_string()),
                            expires_in: 3_600,
                        })
                    },
                    move |credentials| {
                        obs_preflight
                            .preflight
                            .set(obs_preflight.preflight.get() + 1);
                        let result = store_preflight.borrow().preflight(credentials);
                        if result.is_ok()
                            && (case.post_terminal() || case == ClaudeTargetCase::Success)
                        {
                            let mut current = store_preflight.borrow_mut();
                            current.apply(case);
                            *expected_preflight.borrow_mut() = current.snapshot();
                        }
                        result
                    },
                    move |credentials| {
                        obs_save.save.set(obs_save.save.get() + 1);
                        store_save.borrow_mut().save(
                            credentials,
                            case == ClaudeTargetCase::Persistence,
                            &obs_save,
                        )
                    },
                    move |checkpoint| {
                        obs_checkpoint.checkpoints.borrow_mut().push(checkpoint);
                        Ok(())
                    },
                )
                .await
            },
            move |_, _, _| async move {
                obs_header.header.set(obs_header.header.get() + 1);
                claude_test_success_outcome()
            },
            move |credentials, account_scope, binding, gate_binding| async move {
                obs_usage.usage.set(obs_usage.usage.get() + 1);
                obs_usage
                    .token
                    .set(credentials.access_token == "claude-new-access");
                obs_usage.scope.set(account_scope == expected_scope);
                obs_usage.binding.set(binding == expected_usage_binding);
                obs_usage.gate_binding.set(gate_binding == expected_gate);
                ("oauth", claude_test_success_outcome())
            },
        )
        .await;

        let terminal_label = if case.preflight_terminal() {
            "REFRESH-TARGET-PREFLIGHT-TERMINAL"
        } else {
            "REFRESH-TARGET-POST-PREFLIGHT-TERMINAL"
        };
        assert_eq!(route, "oauth", "REFRESH-TARGET-USAGE-BLOCKED");
        if let Some(expected_display) = case.expected_display() {
            assert!(
                matches!(
                    outcome,
                    ProviderFetchOutcome::Failure(ProviderFetchFailure::Terminal { display })
                        if display == expected_display
                ),
                "{terminal_label}"
            );
        } else {
            assert!(
                matches!(outcome, ProviderFetchOutcome::Success { .. }),
                "REFRESH-TARGET-PERSISTENCE-FAILSOFT"
            );
        }
        assert_eq!(
            observation.request.get(),
            1,
            "REFRESH-TARGET-CHECKPOINT-SEQUENCE"
        );
        assert_eq!(
            observation.preflight.get(),
            1,
            "REFRESH-TARGET-CHECKPOINT-SEQUENCE"
        );
        assert_eq!(
            observation.save.get(),
            usize::from(!case.preflight_terminal()),
            "REFRESH-TARGET-CHECKPOINT-SEQUENCE"
        );
        assert_eq!(
            observation.writer.get(),
            usize::from(case.continues()),
            "REFRESH-TARGET-PERSISTENCE-FAILSOFT"
        );
        assert_eq!(observation.header.get(), 0, "REFRESH-TARGET-USAGE-BLOCKED");
        assert_eq!(
            observation.usage.get(),
            usize::from(case.continues()),
            "REFRESH-TARGET-USAGE-BLOCKED"
        );
        assert_eq!(
            recording.resolve_count(),
            1 + usize::from(case == ClaudeTargetCase::Success),
            "REFRESH-TARGET-CHECKPOINT-SEQUENCE"
        );
        assert_eq!(
            recording.transfers().len(),
            usize::from(!case.preflight_terminal()),
            "REFRESH-TARGET-CHECKPOINT-SEQUENCE"
        );
        let mut expected_checkpoints = vec![
            RefreshCheckpoint::Reloaded,
            RefreshCheckpoint::NetworkReturned,
        ];
        if !case.preflight_terminal() {
            expected_checkpoints.extend([
                RefreshCheckpoint::MetadataHandled,
                RefreshCheckpoint::CredentialsPersisted,
            ]);
        }
        assert_eq!(
            *observation.checkpoints.borrow(),
            expected_checkpoints,
            "REFRESH-TARGET-CHECKPOINT-SEQUENCE"
        );
        if case.continues() {
            assert!(
                observation.token.get()
                    && observation.scope.get()
                    && observation.binding.get()
                    && observation.gate_binding.get(),
                "REFRESH-TARGET-PERSISTENCE-FAILSOFT"
            );
            if keychain {
                assert!(observation.pin.get(), "REFRESH-TARGET-KEYCHAIN-PIN");
            }
        }
        assert!(
            (scope.metadata_bytes() == metadata_before) == case.preflight_terminal(),
            "{terminal_label}"
        );
        let current = store.borrow().snapshot();
        if case.expected_display().is_some() {
            assert!(
                current == *expected.borrow(),
                "REFRESH-TARGET-DURABLE-PRESERVED"
            );
        } else if case == ClaudeTargetCase::Persistence {
            assert!(current == initial, "REFRESH-TARGET-PERSISTENCE-FAILSOFT");
        } else {
            assert!(
                store.borrow().success_preserved(),
                "REFRESH-TARGET-SIBLING-PRESERVATION"
            );
        }
        let lineage_marker: &[u8] = if case.preflight_terminal() {
            b"claude-old-refresh"
        } else {
            b"claude-new-refresh"
        };
        assert!(
            scope
                .resolve_current(source, &location, lineage_marker)
                .is_ok_and(|resolved| resolved == old_scope),
            "{terminal_label}"
        );
        scope.cleanup();
    }

    #[tokio::test]
    async fn claude_file_refresh_target_matrix_blocks_stale_usage() {
        for case in CLAUDE_TARGET_CASES {
            run_claude_target_case(case, false).await;
        }
    }

    #[tokio::test]
    async fn claude_keychain_refresh_target_matrix_blocks_stale_usage_without_real_keychain() {
        for case in CLAUDE_TARGET_CASES
            .into_iter()
            .chain(CLAUDE_KEYCHAIN_ACCOUNT_CASES)
        {
            run_claude_target_case(case, true).await;
        }
    }

    #[tokio::test]
    async fn claude_file_refresh_preserves_concurrent_top_level_sibling() {
        const CURRENT_WITH_NEW_SIBLING: &str = r#"{
            "claudeAiOauth": {
                "accessToken": "claude-old-access",
                "refreshToken": "claude-old-refresh",
                "expiresAt": 0
            },
            "sibling": {"writer": "claude-cli", "revision": 2}
        }"#;
        let (scope, path, original, old_scope, _, _) =
            setup_claude_refresh("claude-file-sibling-race");
        let reload_path = path.clone();
        let request_path = path.clone();
        let preflight_path = path.clone();
        let save_path = path.clone();

        let (refreshed, scope_outcome, cache_binding) = refresh_claude_credentials_with(
            &original,
            &scope,
            move |template| {
                let raw = fs::read_to_string(&reload_path)
                    .map_err(|error| format!("reload Claude test credentials: {error}"))?;
                let mut credentials =
                    parse_claude_credentials_data(&raw, ClaudeCredentialSource::File)?;
                credentials.scope_slot = template.scope_slot.clone();
                Ok(credentials)
            },
            move |refresh_token, _attempt_binding| async move {
                assert_eq!(refresh_token, "claude-old-refresh");
                fs::write(&request_path, CURRENT_WITH_NEW_SIBLING).unwrap();
                Ok(ClaudeRefreshResponse {
                    access_token: "claude-new-access".to_string(),
                    refresh_token: Some("claude-new-refresh".to_string()),
                    expires_in: 3_600,
                })
            },
            move |credentials| validate_claude_credentials_file(credentials, &preflight_path),
            move |credentials| save_claude_credentials_to_file(credentials, &save_path),
            checkpoint_at(None),
        )
        .await
        .unwrap();

        assert_eq!(refreshed.access_token, "claude-new-access");
        assert_eq!(scope_outcome, old_scope);
        assert_eq!(
            cache_binding,
            Some(ProviderCacheBinding::primary(old_scope.clone()))
        );
        let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored["claudeAiOauth"]["accessToken"], "claude-new-access");
        assert_eq!(
            stored["claudeAiOauth"]["refreshToken"],
            "claude-new-refresh"
        );
        assert_eq!(stored["sibling"]["writer"], "claude-cli");
        assert_eq!(stored["sibling"]["revision"], 2);
        scope.cleanup();
    }

    /// The token request, one function for the primary and every folder, must
    /// not send the refresh token on to a redirect's `Location`.
    #[tokio::test]
    async fn claude_refresh_post_is_never_redirected() {
        use std::io::{Read as _, Write as _};
        let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/token", origin.local_addr().unwrap());
        let location = format!("http://{}/stolen", elsewhere.local_addr().unwrap());
        origin.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            // Bounded, so a request that never arrives fails the test.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut stream = loop {
                match origin.accept() {
                    Ok((stream, _)) => break stream,
                    Err(_) if std::time::Instant::now() < deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(error) => panic!("the token request never arrived: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            // `client_id` is the last field of the body.
            while !String::from_utf8_lossy(&request).contains(CLAUDE_CLIENT_ID) {
                match stream.read(&mut buffer).unwrap() {
                    0 => break,
                    read => request.extend_from_slice(&buffer[..read]),
                }
            }
            let answer = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(answer.as_bytes()).unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        let scope = TestRefreshScope::new("claude", "refresh-redirect");
        let binding = ProviderCacheBinding::primary(
            scope.resolve_current("fixture", "fixture", b"m").unwrap(),
        );
        // A followed redirect waits on `elsewhere`, which never answers.
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            request_claude_refresh_at(&url, "SECRET-refresh".to_string(), binding),
        )
        .await;
        // Control: the token did reach the origin.
        assert!(server.join().unwrap().contains("SECRET-refresh"));
        elsewhere.set_nonblocking(true).unwrap();
        assert!(elsewhere.accept().is_err(), "the redirect was followed");
        assert!(matches!(
            outcome,
            Ok(Err(ProviderFetchFailure::Terminal { .. }))
        ));
        scope.cleanup();
    }

    #[tokio::test]
    async fn claude_refresh_invalid_new_refresh_preserves_old_marker_and_store() {
        for (tag, refresh_value) in [
            ("claude-invalid-refresh-empty", serde_json::json!("")),
            (
                "claude-invalid-refresh-non-string",
                serde_json::json!({ "unexpected": true }),
            ),
        ] {
            let (scope, path, original, old_scope, _, location) = setup_claude_refresh(tag);
            let response: ClaudeRefreshResponse = serde_json::from_value(serde_json::json!({
                "access_token": "claude-new-access",
                "refresh_token": refresh_value,
                "expires_in": 3600
            }))
            .unwrap();
            let reload_path = path.clone();
            let preflight_path = path.clone();
            let save_path = path.clone();
            let (refreshed, scope_outcome, cache_binding) = refresh_claude_credentials_with(
                &original,
                &scope,
                move |template| {
                    let raw = fs::read_to_string(&reload_path)
                        .map_err(|error| format!("reload Claude test credentials: {error}"))?;
                    let mut credentials =
                        parse_claude_credentials_data(&raw, ClaudeCredentialSource::File)?;
                    credentials.scope_slot = template.scope_slot.clone();
                    Ok(credentials)
                },
                move |refresh_token, _attempt_binding| async move {
                    assert_eq!(refresh_token, "claude-old-refresh");
                    Ok(response)
                },
                move |credentials| validate_claude_credentials_file(credentials, &preflight_path),
                move |credentials| save_claude_credentials_to_file(credentials, &save_path),
                checkpoint_at(None),
            )
            .await
            .unwrap();

            assert_eq!(refreshed.access_token, "claude-new-access");
            assert_eq!(
                refreshed.refresh_token.as_deref(),
                Some("claude-old-refresh")
            );
            assert_eq!(scope_outcome, old_scope);
            assert_eq!(
                cache_binding,
                Some(ProviderCacheBinding::primary(old_scope.clone()))
            );
            assert_eq!(
                scope
                    .resolve_current("claude-login-file", &location, b"claude-old-refresh")
                    .unwrap(),
                old_scope
            );
            assert_eq!(
                stored_claude_refresh_token(&path).as_deref(),
                Some("claude-old-refresh")
            );
            let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(
                stored["claudeAiOauth"]["refreshToken"],
                Value::String("claude-old-refresh".to_string())
            );
            scope.cleanup();
        }
    }

    #[tokio::test]
    async fn claude_refresh_blank_access_token_is_terminal_before_metadata_or_save() {
        let (scope, path, original, old_scope, before, location) =
            setup_claude_refresh("claude-blank-access");
        let store_before = fs::read(&path).unwrap();
        let reload_path = path.clone();
        let save_calls = std::cell::Cell::new(0);

        let failure = refresh_claude_credentials_with(
            &original,
            &scope,
            move |template| {
                let raw = fs::read_to_string(&reload_path)
                    .map_err(|error| format!("reload Claude test credentials: {error}"))?;
                let mut credentials =
                    parse_claude_credentials_data(&raw, ClaudeCredentialSource::File)?;
                credentials.scope_slot = template.scope_slot.clone();
                Ok(credentials)
            },
            |refresh_token, _attempt_binding| async move {
                assert_eq!(refresh_token, "claude-old-refresh");
                Ok(ClaudeRefreshResponse {
                    access_token: " \t\n ".to_string(),
                    refresh_token: Some("claude-new-refresh".to_string()),
                    expires_in: 3_600,
                })
            },
            |_| Ok(()),
            |_| {
                save_calls.set(save_calls.get() + 1);
                Ok(())
            },
            checkpoint_at(None),
        )
        .await
        .unwrap_err();

        assert!(matches!(
            failure,
            ProviderFetchFailure::Terminal { ref display }
                if display == "Claude OAuth refresh response has no access token."
        ));
        assert_eq!(save_calls.get(), 0);
        assert_eq!(scope.metadata_bytes(), before);
        assert_eq!(fs::read(&path).unwrap(), store_before);
        assert_eq!(
            scope
                .resolve_current("claude-login-file", &location, b"claude-old-refresh")
                .unwrap(),
            old_scope
        );
        scope.cleanup();
    }

    #[tokio::test]
    async fn claude_refresh_crash_boundaries_and_scope_gate_use_production_sequence() {
        for boundary in [
            RefreshCheckpoint::Reloaded,
            RefreshCheckpoint::NetworkReturned,
            RefreshCheckpoint::MetadataHandled,
            RefreshCheckpoint::CredentialsPersisted,
        ] {
            let (scope, path, original, old_scope, before, location) =
                setup_claude_refresh("claude-crash");
            let failure = run_claude_refresh(&scope, &path, &original, Some(boundary))
                .await
                .unwrap_err();
            assert!(matches!(
                failure,
                ProviderFetchFailure::Terminal { ref display } if display == "injected crash"
            ));
            assert_eq!(
                stored_claude_refresh_token(&path).as_deref(),
                Some(if boundary == RefreshCheckpoint::CredentialsPersisted {
                    "claude-new-refresh"
                } else {
                    "claude-old-refresh"
                })
            );
            if matches!(
                boundary,
                RefreshCheckpoint::Reloaded | RefreshCheckpoint::NetworkReturned
            ) {
                assert_eq!(scope.metadata_bytes(), before);
            } else {
                assert_ne!(scope.metadata_bytes(), before);
                assert_eq!(
                    scope
                        .resolve_current("claude-login-file", &location, b"claude-old-refresh")
                        .unwrap(),
                    old_scope
                );
                assert_eq!(
                    scope
                        .resolve_current("claude-login-file", &location, b"claude-new-refresh")
                        .unwrap(),
                    old_scope
                );
            }
            scope.cleanup();
        }

        let (scope, path, original, old_scope, before, location) =
            setup_claude_refresh("claude-metadata-fail");
        scope.fail_metadata_save();
        let failure = run_claude_refresh(&scope, &path, &original, None)
            .await
            .unwrap_err();
        assert!(matches!(failure, ProviderFetchFailure::Terminal { .. }));
        assert_eq!(scope.metadata_bytes(), before);
        assert_eq!(
            stored_claude_refresh_token(&path).as_deref(),
            Some("claude-old-refresh")
        );
        assert_eq!(
            scope
                .resolve_current("claude-login-file", &location, b"claude-old-refresh")
                .unwrap(),
            old_scope
        );
        scope.cleanup();

        let (scope, path, original, old_scope, _, location) =
            setup_claude_refresh("claude-save-fail");
        let reload_path = path.clone();
        let preflight_path = path.clone();
        let (refreshed, scope_outcome, cache_binding) = refresh_claude_credentials_with(
            &original,
            &scope,
            move |template| {
                let raw = fs::read_to_string(&reload_path)
                    .map_err(|error| format!("reload Claude test credentials: {error}"))?;
                let mut credentials =
                    parse_claude_credentials_data(&raw, ClaudeCredentialSource::File)?;
                credentials.scope_slot = template.scope_slot.clone();
                Ok(credentials)
            },
            claude_test_response,
            move |credentials| validate_claude_credentials_file(credentials, &preflight_path),
            |_| Err(RefreshTargetError::Persistence),
            checkpoint_at(None),
        )
        .await
        .unwrap();
        assert_eq!(refreshed.access_token, "claude-new-access");
        assert_eq!(scope_outcome, old_scope);
        assert_eq!(cache_binding, None);
        assert_eq!(
            stored_claude_refresh_token(&path).as_deref(),
            Some("claude-old-refresh")
        );
        assert_eq!(
            scope
                .resolve_current("claude-login-file", &location, b"claude-new-refresh")
                .unwrap(),
            old_scope
        );
        scope.cleanup();

        let (scope, path, original, old_scope, _, location) =
            setup_claude_refresh("claude-success");
        let (_, scope_outcome, cache_binding) = run_claude_refresh(&scope, &path, &original, None)
            .await
            .unwrap();
        assert_eq!(scope_outcome, old_scope);
        assert_eq!(
            cache_binding,
            Some(ProviderCacheBinding::primary(old_scope.clone()))
        );
        assert_eq!(
            scope
                .resolve_current("claude-login-file", &location, b"claude-new-refresh")
                .unwrap(),
            old_scope
        );
        scope.cleanup();
    }

    #[tokio::test]
    async fn claude_refresh_transient_uses_lock_reloaded_binding_not_outer_binding() {
        let (scope, path, mut original, inner_scope, _, location) =
            setup_claude_refresh("claude-lock-binding");
        original.refresh_token = Some("outer-refresh-a".to_string());
        let outer_scope = scope
            .resolve_current("claude-login-file", &location, b"outer-refresh-a")
            .unwrap();
        assert_ne!(outer_scope, inner_scope);
        let expected = ProviderCacheBinding::primary(inner_scope);
        let request_expected = expected.clone();
        let reload_path = path.clone();

        let failure = refresh_claude_credentials_with(
            &original,
            &scope,
            move |template| {
                let raw = fs::read_to_string(&reload_path)
                    .map_err(|error| format!("reload Claude test credentials: {error}"))?;
                let mut credentials =
                    parse_claude_credentials_data(&raw, ClaudeCredentialSource::File)?;
                credentials.scope_slot = template.scope_slot.clone();
                Ok(credentials)
            },
            move |refresh_token, attempt_binding| async move {
                assert_eq!(refresh_token, "claude-old-refresh");
                assert_eq!(attempt_binding, request_expected);
                Err(ProviderFetchFailure::transient(
                    "Claude OAuth refresh failed. Retrying automatically.",
                    Some(attempt_binding),
                    SafeTransportDiagnostic::from_facts(TransportErrorFacts::synthetic(
                        true,
                        false,
                        TransportPhase::Request,
                        None,
                    )),
                ))
            },
            |_| Ok(()),
            |_| Ok(()),
            checkpoint_at(None),
        )
        .await
        .unwrap_err();

        match failure {
            ProviderFetchFailure::Transient {
                attempt_binding, ..
            } => assert_eq!(attempt_binding, Some(expected)),
            ProviderFetchFailure::Terminal { .. } => panic!("timeout must remain transient"),
        }
        scope.cleanup();
    }

    #[test]
    fn stage4_codex_and_claude_matrix_assigns_semantic_keys() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let rate_limit = CodexRateLimit {
            primary_window: Some(CodexWindow {
                used_percent: 8.0,
                reset_at: now.timestamp() + 18_000,
                limit_window_seconds: 18_000,
            }),
            secondary_window: Some(CodexWindow {
                used_percent: 35.0,
                reset_at: now.timestamp() + 604_800,
                limit_window_seconds: 604_800,
            }),
        };
        let codex = codex_windows(Some(&rate_limit), None, now);
        assert_eq!(
            codex[0].pace_status.window_key.as_deref(),
            Some("main.session.v1")
        );
        assert_eq!(
            codex[1].pace_status.window_key.as_deref(),
            Some("main.weekly.v1")
        );

        let claude = ClaudeUsageResponse {
            five_hour: Some(ClaudeWindow {
                utilization: Some(10.0),
                resets_at: Some("2026-07-18T00:00:00Z".to_string()),
            }),
            seven_day: Some(ClaudeWindow {
                utilization: Some(20.0),
                resets_at: Some("2026-07-19T00:00:00Z".to_string()),
            }),
            ..Default::default()
        };
        let claude = claude_windows(&claude, now);
        assert_eq!(
            claude[0].pace_status.window_key.as_deref(),
            Some("session.v1")
        );
        assert_eq!(
            claude[1].pace_status.window_key.as_deref(),
            Some("weekly.v1")
        );
        assert_eq!(claude[0].window_minutes_for_test(), Some(300));
        assert_eq!(claude[1].window_minutes_for_test(), Some(10_080));
    }

    #[test]
    fn stage4_duplicate_snapshot_rows_are_removed_before_history_and_wire() {
        let scope = TestRefreshScope::new("stage4", "duplicate-rows");
        let account_scope = scope
            .resolve_current("fixture", "duplicate", b"duplicate-marker")
            .unwrap();
        let now = 1_700_000_000;
        let reset = Utc.timestamp_opt(now + 86_400, 0).single().unwrap();
        let make_window = |label: &str, card_id: &str, window_key: &str, used: f64| {
            UsageWindow::from_provider_used_percent(
                label.to_string(),
                used,
                Some(reset),
                Utc.timestamp_opt(now, 0).single().unwrap(),
            )
            .with_identity(
                card_id,
                Some(window_key.to_string()),
                None,
                Some(DurationEvidence::contract(86_400)),
            )
        };
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Test("fixture"),
            source: "fixture".to_string(),
            updated_at: String::new(),
            identity: None,
            history_scope: Ok(HistoryScope::for_test(account_scope.as_str())),
            account_scope: Ok(account_scope),
            windows: vec![
                make_window("First", "shared-card.v1", "first.v1", 10.0),
                make_window("Duplicate key", "second-card.v1", "first.v1", 20.0),
                make_window("Duplicate card", "shared-card.v1", "third.v1", 30.0),
            ],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };

        enrich_snapshot_with(&mut snapshot, now, |active, observations, _| {
            assert_eq!(active.len(), 1);
            assert_eq!(observations.len(), 1);
            assert_eq!(active[0].window_key, "first.v1");
            assert_eq!(observations[0].used_percent, 10.0);
            Ok(vec![Ok((HistoryOutcome::LearningDuration, None, 0))])
        });

        assert_eq!(snapshot.windows.len(), 1);
        assert_eq!(snapshot.windows[0].label_for_test(), "First");
        let wire = serde_json::to_value(&snapshot).unwrap();
        let rows = wire["windows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["cardId"], "shared-card.v1");
        assert_eq!(rows[0]["paceStatus"]["windowKey"], "first.v1");
        scope.cleanup();
    }

    #[test]
    fn stage4_chained_identity_collisions_keep_only_actual_uniques() {
        let scope = TestRefreshScope::new("stage4", "chained-collisions");
        let account_scope = scope
            .resolve_current("fixture", "chained", b"chained-marker")
            .unwrap();
        let now = 1_700_000_000;
        let reset = Utc.timestamp_opt(now + 86_400, 0).single().unwrap();
        let make_window = |label: &str, card_id: &str, window_key: &str, used: f64| {
            UsageWindow::from_provider_used_percent(
                label.to_string(),
                used,
                Some(reset),
                Utc.timestamp_opt(now, 0).single().unwrap(),
            )
            .with_identity(
                card_id,
                Some(window_key.to_string()),
                None,
                Some(DurationEvidence::contract(86_400)),
            )
        };
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Test("fixture"),
            source: "fixture".to_string(),
            updated_at: String::new(),
            identity: None,
            history_scope: Ok(HistoryScope::for_test(account_scope.as_str())),
            account_scope: Ok(account_scope),
            windows: vec![
                make_window("A/X", "a.v1", "x.v1", 10.0),
                make_window("A/Y", "a.v1", "y.v1", 20.0),
                make_window("C/Y", "c.v1", "y.v1", 30.0),
                make_window("B/X", "b.v1", "x.v1", 40.0),
                make_window("B/Z", "b.v1", "z.v1", 50.0),
            ],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };

        enrich_snapshot_with(&mut snapshot, now, |active, observations, _| {
            assert_eq!(active.len(), 3);
            assert_eq!(observations.len(), 3);
            assert_eq!(active[0].window_key, "x.v1");
            assert_eq!(active[1].window_key, "y.v1");
            assert_eq!(active[2].window_key, "z.v1");
            assert_eq!(
                observations
                    .iter()
                    .map(|observation| observation.used_percent)
                    .collect::<Vec<_>>(),
                vec![10.0, 30.0, 50.0]
            );
            Ok(vec![
                Ok((HistoryOutcome::LearningDuration, None, 0)),
                Ok((HistoryOutcome::LearningDuration, None, 0)),
                Ok((HistoryOutcome::LearningDuration, None, 0)),
            ])
        });

        assert_eq!(snapshot.windows.len(), 3);
        assert_eq!(
            snapshot
                .windows
                .iter()
                .map(UsageWindow::label_for_test)
                .collect::<Vec<_>>(),
            vec!["A/X", "C/Y", "B/Z"]
        );
        let wire = serde_json::to_value(&snapshot).unwrap();
        let rows = wire["windows"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row["cardId"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["a.v1", "c.v1", "b.v1"]
        );
        assert_eq!(
            rows.iter()
                .map(|row| row["paceStatus"]["windowKey"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["x.v1", "y.v1", "z.v1"]
        );
        scope.cleanup();
    }

    #[test]
    fn stage4_batch_maps_results_once_without_network() {
        let scope = TestRefreshScope::new("stage4", "batch-map");
        let account_scope = scope
            .resolve_current("fixture", "batch", b"batch-marker")
            .unwrap();
        let now = 1_700_000_000;
        let reset = Utc.timestamp_opt(now + 86_400, 0).single().unwrap();
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Test("fixture"),
            source: "fixture".to_string(),
            updated_at: String::new(),
            identity: None,
            history_scope: Ok(HistoryScope::for_test(account_scope.as_str())),
            account_scope: Ok(account_scope),
            windows: vec![
                UsageWindow::from_provider_used_percent(
                    "First".to_string(),
                    20.0,
                    Some(reset),
                    Utc.timestamp_opt(now, 0).single().unwrap(),
                )
                .with_identity(
                    "first.v1",
                    Some("first.v1".to_string()),
                    None,
                    Some(DurationEvidence::contract(86_400)),
                ),
                UsageWindow::from_provider_used_percent(
                    "Second".to_string(),
                    40.0,
                    Some(reset),
                    Utc.timestamp_opt(now, 0).single().unwrap(),
                )
                .with_identity(
                    "second.v1",
                    Some("second.v1".to_string()),
                    None,
                    Some(DurationEvidence::contract(86_400)),
                ),
            ],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };
        let calls = std::cell::Cell::new(0);
        enrich_snapshot_with(&mut snapshot, now, |active, observations, _| {
            calls.set(calls.get() + 1);
            assert_eq!(active.len(), 2);
            assert_eq!(observations.len(), 2);
            assert_eq!(active[0].window_key, "first.v1");
            assert_eq!(active[1].window_key, "second.v1");
            Ok(vec![
                Ok((HistoryOutcome::LearningDuration, None, 0)),
                Ok((
                    HistoryOutcome::Ready {
                        duration_seconds: 86_400,
                        source: DurationSource::Contract,
                        sampled: true,
                    },
                    Some(HistoricalPace {
                        expected_percent: 42.0,
                        eta_seconds: Some(900.0),
                        will_last_to_reset: false,
                        run_out_probability: Some(0.25),
                    }),
                    4,
                )),
            ])
        });
        assert_eq!(
            calls.get(),
            1,
            "one snapshot means one batch and no new request"
        );
        assert_eq!(
            snapshot.windows[0].pace_status.state,
            PaceState::LearningDuration
        );
        assert_eq!(snapshot.windows[1].pace_status.state, PaceState::Available);
        assert_eq!(snapshot.windows[1].window_minutes_for_test(), Some(1_440));
        let wire = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(wire["windows"][0]["paceStatus"]["completeCycles"], 0);
        assert_eq!(wire["windows"][1]["paceStatus"]["completeCycles"], 4);
        scope.cleanup();
    }

    #[test]
    fn stage4_learning_history_uses_batch_complete_cycles() {
        let scope = TestRefreshScope::new("stage4", "learning-history");
        let account_scope = scope
            .resolve_current("fixture", "learning", b"learning-marker")
            .unwrap();
        let now = 1_700_000_000;
        let reset = Utc.timestamp_opt(now + 86_400, 0).single().unwrap();
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Test("fixture"),
            source: "fixture".to_string(),
            updated_at: String::new(),
            identity: None,
            history_scope: Ok(HistoryScope::for_test(account_scope.as_str())),
            account_scope: Ok(account_scope),
            windows: vec![UsageWindow::from_provider_used_percent(
                "Weekly".to_string(),
                20.0,
                Some(reset),
                Utc.timestamp_opt(now, 0).single().unwrap(),
            )
            .with_identity(
                "weekly.v1",
                Some("weekly.v1".to_string()),
                None,
                Some(DurationEvidence::contract(86_400)),
            )],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };

        enrich_snapshot_with(&mut snapshot, now, |_, _, _| {
            Ok(vec![Ok((
                HistoryOutcome::Ready {
                    duration_seconds: 86_400,
                    source: DurationSource::Contract,
                    sampled: true,
                },
                None,
                2,
            ))])
        });

        assert_eq!(
            snapshot.windows[0].pace_status.state,
            PaceState::LearningHistory
        );
        assert_eq!(snapshot.windows[0].pace_status.complete_cycles, 2);
        let wire = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(wire["windows"][0]["paceStatus"]["completeCycles"], 2);
        scope.cleanup();
    }

    #[test]
    fn stage4_incoherent_historical_result_is_typed_unavailable() {
        let scope = TestRefreshScope::new("stage4", "incoherent-history");
        let account_scope = scope
            .resolve_current("fixture", "incoherent", b"incoherent-marker")
            .unwrap();
        let now = 1_700_000_000;
        let reset = Utc.timestamp_opt(now + 86_400, 0).single().unwrap();
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Test("fixture"),
            source: "fixture".to_string(),
            updated_at: String::new(),
            identity: None,
            history_scope: Ok(HistoryScope::for_test(account_scope.as_str())),
            account_scope: Ok(account_scope),
            windows: vec![UsageWindow::from_provider_used_percent(
                "Weekly".to_string(),
                20.0,
                Some(reset),
                Utc.timestamp_opt(now, 0).single().unwrap(),
            )
            .with_identity(
                "weekly.v1",
                Some("weekly.v1".to_string()),
                None,
                Some(DurationEvidence::contract(86_400)),
            )],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };

        enrich_snapshot_with(&mut snapshot, now, |_, _, _| {
            Ok(vec![Ok((
                HistoryOutcome::Ready {
                    duration_seconds: 86_400,
                    source: DurationSource::Contract,
                    sampled: true,
                },
                Some(HistoricalPace {
                    expected_percent: 42.0,
                    eta_seconds: Some(900.0),
                    will_last_to_reset: true,
                    run_out_probability: Some(0.25),
                }),
                4,
            ))])
        });

        assert_eq!(
            snapshot.windows[0].pace_status.state,
            PaceState::Unavailable
        );
        assert_eq!(
            snapshot.windows[0].pace_status.reason.as_deref(),
            Some("history")
        );
        let wire = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(wire["windows"][0]["paceStatus"]["state"], "unavailable");
        assert!(wire["windows"][0].get("historicalPace").is_none());
        scope.cleanup();
    }

    #[test]
    fn stage4_historical_eta_and_will_last_are_exactly_coherent() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let reset = now + chrono::Duration::days(1);
        let base =
            UsageWindow::from_provider_used_percent("Daily".to_string(), 30.0, Some(reset), now)
                .with_identity(
                    "daily.v1",
                    Some("daily.v1".to_string()),
                    None,
                    Some(DurationEvidence::contract(86_400)),
                );
        let cases = [
            (
                "will-last",
                HistoricalPace {
                    expected_percent: 42.0,
                    eta_seconds: None,
                    will_last_to_reset: true,
                    run_out_probability: Some(0.1),
                },
                true,
            ),
            (
                "will-run-out",
                HistoricalPace {
                    expected_percent: 42.0,
                    eta_seconds: Some(900.0),
                    will_last_to_reset: false,
                    run_out_probability: Some(0.25),
                },
                true,
            ),
            (
                "will-last-with-eta",
                HistoricalPace {
                    expected_percent: 42.0,
                    eta_seconds: Some(900.0),
                    will_last_to_reset: true,
                    run_out_probability: Some(0.25),
                },
                false,
            ),
            (
                "will-run-out-without-eta",
                HistoricalPace {
                    expected_percent: 42.0,
                    eta_seconds: None,
                    will_last_to_reset: false,
                    run_out_probability: Some(0.25),
                },
                false,
            ),
        ];

        for (label, pace, expected) in cases {
            assert_eq!(historical_pace_is_coherent(&pace), expected, "{label}");
            let mut window = base.clone();
            window.pace_status.state = PaceState::Available;
            window.historical_pace = Some(historical_pace_payload(pace));
            assert_eq!(serde_json::to_value(&window).is_ok(), expected, "{label}");
        }
    }

    #[test]
    fn stage4_scope_error_is_sticky_and_skips_history() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Test("fixture"),
            source: "fixture".to_string(),
            updated_at: String::new(),
            identity: None,
            // The one field this slice is forced to add to a test it must not
            // otherwise modify. `Ok` on purpose: it keeps this test proving that
            // the account-scope guard alone suppresses history.
            history_scope: Ok(HistoryScope::for_test("stage4-history-scope")),
            account_scope: Err(AccountScopeError::MetadataWrite),
            windows: vec![
                UsageWindow::from_provider_used_percent(
                    "Session".to_string(),
                    20.0,
                    Some(now + chrono::Duration::hours(5)),
                    now,
                )
                .with_identity(
                    "session.v1",
                    Some("session.v1".to_string()),
                    None,
                    Some(DurationEvidence::contract(300 * 60)),
                ),
                UsageWindow::from_provider_used_percent(
                    "Unknown".to_string(),
                    30.0,
                    Some(now + chrono::Duration::hours(5)),
                    now,
                )
                .with_identity("row.unknown.v1", None, None, None),
            ],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };
        let calls = std::cell::Cell::new(0);
        enrich_snapshot_with(&mut snapshot, now.timestamp(), |_, _, _| {
            calls.set(calls.get() + 1);
            Ok(Vec::new())
        });
        assert_eq!(calls.get(), 0);
        assert_eq!(
            snapshot.windows[0].pace_status.reason.as_deref(),
            Some("accountScope")
        );
        assert_eq!(
            snapshot.windows[0].pace_status.state,
            PaceState::Unavailable
        );
        assert_eq!(
            snapshot.windows[1].pace_status.reason.as_deref(),
            Some("windowIdentity")
        );
        assert!(snapshot.windows[1].pace_status.window_key.is_none());
        assert!(serde_json::to_value(&snapshot).is_ok());
    }

    fn histid_window(used_percent: f64, reset_at: i64, sampled_at: i64) -> UsageWindow {
        UsageWindow::from_provider_used_percent(
            "Session".to_string(),
            used_percent,
            Some(Utc.timestamp_opt(reset_at, 0).single().unwrap()),
            Utc.timestamp_opt(sampled_at, 0).single().unwrap(),
        )
        .with_identity(
            "session.v1",
            Some("session.v1".to_string()),
            None,
            Some(DurationEvidence::contract(5 * 3_600)),
        )
    }

    /// An unused Antigravity bucket, its reset rolling with Google's clock,
    /// carried through the agy parser and `enrich_snapshot_with` into a real
    /// history store, with this Mac's clock one second behind Google's and in
    /// step with it. As a contract it read `invalidEvidence` behind, and in
    /// step every poll opened a fresh cycle. It now stays in
    /// `learningDuration` (no contract, no sample) at either clock until it
    /// is used: its reset rolls on every poll, so the observed duration can
    /// never settle while it is idle.
    #[test]
    fn an_unused_rolling_agy_bucket_stays_learning_through_enrichment_at_any_clock() {
        // Google's now is 13:30:15Z; the unused 5h bucket resets at that plus 5h.
        let body = br#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
              {"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.8,"reset_time":"2026-10-08T18:46:28Z"},
              {"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1,"reset_time":"2026-10-04T18:30:15Z"}
            ]}]}}}"#;
        for second in [14, 15] {
            let scope = TestRefreshScope::new("antigravity", &format!("rolling-{second}"));
            let history_path = scope
                .root()
                .join(crate::agent_quota_history::HISTORY_FILE_NAME);
            let account_scope = scope
                .resolve_current("antigravity", "rolling", b"rolling-marker")
                .unwrap();
            let history_scope = scope.resolve_history("antigravity", None).unwrap();
            let local = Utc.with_ymd_and_hms(2026, 10, 4, 13, 30, second).unwrap();
            let windows = crate::agent_antigravity::parse_agy_usage(body, local)
                .unwrap()
                .windows;
            let mut snapshot = AgentUsageSnapshot {
                agy_login_marker: None,
                account_key: None,
                client_id: ProviderId::Antigravity,
                source: "agy".to_string(),
                updated_at: String::new(),
                identity: None,
                account_scope: Ok(account_scope),
                history_scope: Ok(history_scope),
                windows,
                credits: None,
                error: None,
                transport_diagnostic: None,
                summary_fallback: None,
            };

            enrich_snapshot_with(&mut snapshot, local.timestamp(), |active, observations, now| {
                crate::agent_quota_history::record_observations_at_path_and_evaluate(
                    active,
                    observations,
                    now,
                    &history_path,
                )
            });

            let wire = serde_json::to_value(&snapshot).unwrap();
            let card = |id: &str| {
                wire["windows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|w| w["cardId"] == id)
                    .cloned()
                    .unwrap()
            };
            let rolling = card("agy.gemini-5h.v1");
            assert_eq!(
                rolling["paceStatus"]["state"], "learningDuration",
                "13:30:{second}Z: {rolling}"
            );
            // Control: the weekly bucket in use keeps its contract.
            let weekly = card("agy.gemini-weekly.v1");
            assert_eq!(weekly["paceStatus"]["durationSeconds"], 7 * 86_400, "{weekly}");
            scope.cleanup();
        }
    }

    /// Issue #183: a sibling application rotating the shared OAuth refresh token
    /// used to mint a fresh lineage, a fresh account scope, a fresh `SeriesKey`
    /// and therefore a history that restarts from zero.
    #[test]
    fn histid_a_history_survives_three_external_credential_rotations() {
        let scope = TestRefreshScope::new("claude", "histid-rotation");
        let history_path = scope
            .root()
            .join(crate::agent_quota_history::HISTORY_FILE_NAME);
        let start = 1_800_000_000_i64;
        let reset = start + 5 * 3_600;
        let mut account_scopes = Vec::new();
        let mut observed_keys = Vec::new();

        for (index, marker) in [
            b"rotation-one".as_slice(),
            b"rotation-two".as_slice(),
            b"rotation-three".as_slice(),
        ]
        .into_iter()
        .enumerate()
        {
            let account_scope = scope
                .resolve_current("fixture", "histid-rotation", marker)
                .unwrap();
            let history_scope = scope.resolve_history("claude", None).unwrap();
            account_scopes.push(account_scope.as_str().to_string());
            let sampled_at = start + index as i64 * 900;
            let mut snapshot = AgentUsageSnapshot {
                agy_login_marker: None,
                account_key: None,
                client_id: ProviderId::Claude,
                source: "oauth".to_string(),
                updated_at: String::new(),
                identity: None,
                account_scope: Ok(account_scope),
                history_scope: Ok(history_scope),
                windows: vec![histid_window(10.0 + index as f64 * 10.0, reset, sampled_at)],
                credits: None,
                error: None,
                transport_diagnostic: None,
                summary_fallback: None,
            };
            enrich_snapshot_with(&mut snapshot, sampled_at, |active, observations, now| {
                observed_keys.extend(active.iter().cloned());
                crate::agent_quota_history::record_observations_at_path_and_evaluate(
                    active,
                    observations,
                    now,
                    &history_path,
                )
            });
        }

        // Precondition: the three markers really did fragment the account scope.
        // Without this the rest of the fixture could pass for the wrong reason.
        assert_ne!(account_scopes[0], account_scopes[1]);
        assert_ne!(account_scopes[1], account_scopes[2]);
        assert_ne!(account_scopes[0], account_scopes[2]);

        assert_eq!(observed_keys.len(), 3);
        assert!(observed_keys.windows(2).all(|pair| pair[0] == pair[1]));
        assert!(account_scopes
            .iter()
            .all(|value| value != &observed_keys[0].account_scope));

        let store: Value = serde_json::from_slice(&fs::read(&history_path).unwrap()).unwrap();
        let series = store["series"].as_array().unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0]["samples"].as_array().unwrap().len(), 3);
        scope.cleanup();
    }

    /// The other half of the split: the two short-lived consumers must keep
    /// fragmenting on the same rotation, because that is what refuses to serve
    /// another account's cached data.
    #[test]
    fn histid_a_rotation_still_fragments_cache_binding_and_plan_cache() {
        let _cache_guard = CLAUDE_PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let scope = TestRefreshScope::new("claude", "histid-binding");
        let account_scopes = [
            b"binding-one".as_slice(),
            b"binding-two".as_slice(),
            b"binding-three".as_slice(),
        ]
        .into_iter()
        .map(|marker| {
            scope
                .resolve_current("fixture", "histid-binding", marker)
                .unwrap()
        })
        .collect::<Vec<_>>();

        let bindings = account_scopes
            .iter()
            .cloned()
            .map(ProviderCacheBinding::primary)
            .collect::<Vec<_>>();
        assert_ne!(bindings[0], bindings[1]);
        assert_ne!(bindings[1], bindings[2]);
        assert_ne!(bindings[0], bindings[2]);

        let now = Utc::now();
        for (index, account) in account_scopes.iter().enumerate() {
            // Only this account is present for the round, so the misses below
            // still mean "another account's plan is never served here" rather
            // than "this account has not been polled yet".
            *CLAUDE_PROFILE_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = HashMap::from([(
                account.as_str().to_string(),
                (now, Some(format!("Plan {index}"))),
            )]);
            assert_eq!(
                claude_cached_plan(now, account),
                Ok(Some(format!("Plan {index}")))
            );
            for other in account_scopes
                .iter()
                .filter(|other| other.as_str() != account.as_str())
            {
                assert_eq!(claude_cached_plan(now, other), Err(None));
            }
        }
        CLAUDE_PROFILE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        scope.cleanup();
    }

    /// A5: the account-scope guard is the sole suppressor. The Antigravity local
    /// route reaches here with non-empty windows and `Err(NoTrustedEvidence)`
    /// (`agent_antigravity.rs` `parse_user_status`, admitted by
    /// `apply_provider_outcome_with`), while its history scope resolves fine.
    #[test]
    fn histid_a_unverified_account_records_no_history_even_with_a_resolvable_history_scope() {
        let scope = TestRefreshScope::new("antigravity", "histid-fail-closed");
        let history_scope = scope.resolve_history("antigravity", None).unwrap();
        let start = 1_800_000_000_i64;
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Antigravity,
            source: "cli".to_string(),
            updated_at: String::new(),
            identity: None,
            account_scope: Err(AccountScopeError::NoTrustedEvidence),
            history_scope: Ok(history_scope),
            windows: vec![histid_window(20.0, start + 5 * 3_600, start)],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };
        let calls = std::cell::Cell::new(0);
        enrich_snapshot_with(&mut snapshot, start, |_, _, _| {
            calls.set(calls.get() + 1);
            Ok(Vec::new())
        });
        assert_eq!(calls.get(), 0);
        assert_eq!(
            snapshot.windows[0].pace_status.reason.as_deref(),
            Some("accountScope")
        );
        assert_eq!(
            snapshot.windows[0].pace_status.state,
            PaceState::Unavailable
        );
        scope.cleanup();
    }

    /// A verified account whose history scope failed to resolve is a storage
    /// failure, reported as `history` rather than `accountScope`: Swift stops
    /// reading the curve of an `accountScope` window, and this one may already
    /// have recorded cycles.
    #[test]
    fn verified_account_with_unresolved_history_scope_reports_history() {
        let scope = TestRefreshScope::new("antigravity", "histid-history-scope-failed");
        let account_scope = scope
            .resolve_authoritative("antigravity", AuthoritativeIdKind::Email, "a@example.com")
            .unwrap();
        let start = 1_800_000_000_i64;
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: None,
            client_id: ProviderId::Antigravity,
            source: "local".to_string(),
            updated_at: String::new(),
            identity: None,
            account_scope: Ok(account_scope),
            history_scope: Err(AccountScopeError::StorageUnavailable),
            windows: vec![histid_window(20.0, start + 5 * 3_600, start)],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };
        let calls = std::cell::Cell::new(0);
        enrich_snapshot_with(&mut snapshot, start, |_, _, _| {
            calls.set(calls.get() + 1);
            Ok(Vec::new())
        });
        assert_eq!(calls.get(), 0);
        assert_eq!(snapshot.windows[0].pace_status.reason.as_deref(), Some("history"));
        assert_eq!(snapshot.windows[0].pace_status.state, PaceState::Unavailable);
        scope.cleanup();
    }

    /// A verified account with no history identity on purpose (a Grok Bot
    /// token with no subject) records nothing, ever: it stays `accountScope`,
    /// so Swift does not report its missing curve as a failed read. The
    /// snapshot's provider is incidental; the mapping does not depend on it.
    #[test]
    fn verified_account_without_history_identity_reports_account_scope() {
        let scope = TestRefreshScope::new("claude", "histid-history-scope-untrusted");
        let account_scope = scope
            .resolve_authoritative("claude", AuthoritativeIdKind::Email, "a@example.com")
            .unwrap();
        let start = 1_800_000_000_i64;
        let mut snapshot = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: Some("/tmp/extra".to_string()),
            client_id: ProviderId::Claude,
            source: "oauth".to_string(),
            updated_at: String::new(),
            identity: None,
            account_scope: Ok(account_scope),
            history_scope: Err(AccountScopeError::NoTrustedEvidence),
            windows: vec![histid_window(20.0, start + 5 * 3_600, start)],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        };
        let calls = std::cell::Cell::new(0);
        enrich_snapshot_with(&mut snapshot, start, |_, _, _| {
            calls.set(calls.get() + 1);
            Ok(Vec::new())
        });
        assert_eq!(calls.get(), 0);
        assert_eq!(snapshot.windows[0].pace_status.reason.as_deref(), Some("accountScope"));
        assert_eq!(snapshot.windows[0].pace_status.state, PaceState::Unavailable);
        scope.cleanup();
    }

    fn histid_codex_credentials(account_id: Option<&str>) -> CodexCredentials {
        CodexCredentials {
            access_token: "codex-access".to_string(),
            refresh_token: Some("codex-refresh".to_string()),
            id_token: None,
            account_id: account_id.map(str::to_string),
            last_refresh: None,
            auth_path: PathBuf::new(),
            raw_json: Value::Null,
            scope_slot: CredentialSlot {
                semantic_source: "fixture",
                canonical_location: "fixture".to_string(),
            },
        }
    }

    /// A2: Codex resolves authoritatively today and must keep doing so. Its
    /// history scope has to stay byte-equal to the account scope the cache
    /// binding corroborates on, or two accounts would share one series.
    #[test]
    fn histid_a_codex_history_scope_consumes_the_authoritative_account_id() {
        let scope = TestRefreshScope::new("codex", "histid-codex");
        let resolve = |provider: &str, authoritative: Option<(AuthoritativeIdKind, &str)>| {
            scope.resolve_history(provider, authoritative)
        };

        let one = codex_history_scope_with(&histid_codex_credentials(Some("acct-1")), resolve)
            .expect("authoritative history scope");
        let expected = scope
            .resolve_authoritative("codex", AuthoritativeIdKind::OpaqueId, "acct-1")
            .unwrap();
        assert_eq!(one.as_str(), expected.as_str());

        let two = codex_history_scope_with(&histid_codex_credentials(Some("acct-2")), resolve)
            .expect("second authoritative history scope");
        assert_ne!(
            SeriesKey::new("codex", &one, "main.weekly.v1"),
            SeriesKey::new("codex", &two, "main.weekly.v1")
        );

        let constant = scope.resolve_history("codex", None).unwrap();
        for absent in [None, Some(""), Some("   ")] {
            let fallback = codex_history_scope_with(&histid_codex_credentials(absent), resolve)
                .expect("account-id-less Codex must fall back to the constant, not error");
            assert_eq!(fallback.as_str(), constant.as_str());
            assert_ne!(fallback.as_str(), one.as_str());
            assert_ne!(fallback.as_str(), two.as_str());
        }
        scope.cleanup();
    }

    /// G6. The Keychain service name for an isolated config directory.
    ///
    /// The expected value is not computed by this test — it is the service a
    /// real Keychain item on this machine carries for
    /// `/Users/nanako/.claude-work`, read with `security find-generic-password`
    /// before the code was written. A test that derived its own expectation
    /// from the same function would agree with any derivation, including a
    /// wrong one.
    ///
    /// Getting this wrong is not an error the user would see: the read simply
    /// finds no item, the account falls back to another credential source, and
    /// the card shows the primary's numbers under the second account's name.
    #[test]
    fn g6_keychain_service_matches_the_real_item_for_an_isolated_config_dir() {
        assert_eq!(
            claude_keychain_service(Some("/Users/nanako/.claude-work")),
            "Claude Code-credentials-7d296157"
        );

        // The primary directory uses the bare service, and the blank forms a
        // caller could produce must not invent a suffix.
        // `Some("   ")` is deliberately NOT in this list, though it used to be.
        // Whitespace-only is not the primary — it is an invalid extra
        // directory, refused upstream by `claude_config_dirs::normalize`
        // because it is not an absolute path. Treating it as the primary here
        // required trimming, and trimming is what G6b exists to forbid.
        for primary in [None, Some("")] {
            assert_eq!(
                claude_keychain_service(primary),
                "Claude Code-credentials",
                "the primary directory must read the unsuffixed item"
            );
        }

        // Two directories must not share a service, or one account would read
        // the other's credentials.
        assert_ne!(
            claude_keychain_service(Some("/Users/nanako/.claude-work")),
            claude_keychain_service(Some("/Users/nanako/.claude-other"))
        );
    }

    /// G6b. Every identity derived from a config directory must use the
    /// directory's exact string, and all three of them must agree.
    ///
    /// One assertion covering three functions on purpose. The rule was written
    /// three times — which Keychain item to read, which durable history series
    /// to write, and which account key reaches the wire — and all three trimmed.
    /// Correcting the registry's own normalization while these stood changed
    /// nothing, because the preserved value was trimmed again one call later;
    /// a per-function gate would have gone green on that non-fix.
    ///
    /// The failure has no error in it. A directory whose name really ends in a
    /// space — legal, and reachable through the folder picker — would have its
    /// transcripts scanned under the real path while all three identities
    /// addressed a directory that does not exist. The card reports no login
    /// found, forever, for an account that is logged in.
    #[test]
    fn g6b_every_config_dir_identity_uses_the_exact_path() {
        let spaced = "/Users/someone/claude dir ";
        let trimmed = "/Users/someone/claude dir";

        assert_ne!(
            claude_keychain_service(Some(spaced)),
            claude_keychain_service(Some(trimmed)),
            "the Keychain service was derived from the trimmed path, so this \
             account reads an item that does not exist"
        );

        let scope = TestRefreshScope::new("claude", "g6b-claude");
        let resolve = |provider: &str, authoritative: Option<(AuthoritativeIdKind, &str)>| {
            scope.resolve_history(provider, authoritative)
        };
        assert_ne!(
            claude_history_scope_with(Some(spaced), resolve)
                .expect("spaced directory resolves")
                .as_str(),
            claude_history_scope_with(Some(trimmed), resolve)
                .expect("trimmed directory resolves")
                .as_str(),
            "the durable history scope was derived from the trimmed path, so \
             this account's samples land in another directory's series"
        );

        // And the account key that reaches the wire — the UI identity and the
        // quota-curve binding key — is the directory verbatim.
        let identity = claude_account_identity_with(
            Some(spaced),
            &claude_config_dir_test_credentials(spaced),
            resolve,
        );
        assert_eq!(
            identity.account_key.as_deref(),
            Some(spaced),
            "the account key was trimmed, so the card is addressed by a path \
             the registry never stored"
        );

        // And the last-good cache slot, which is a fifth consumer of the same
        // rule. Collapsed, the two accounts share one entry and each refresh
        // overwrites the other's fallback — one account's state stored under
        // another's name, which nothing downstream can detect.
        assert_ne!(
            account_slot(ProviderId::Claude, Some(spaced)),
            account_slot(ProviderId::Claude, Some(trimmed)),
            "the last-good cache slot was derived from the trimmed path"
        );

        // The primary is still addressed by absence, and an empty string is
        // still the primary — that is what distinguishes "no account" from
        // "an account whose name happens to be blank", and it is checked
        // without trimming so a whitespace-only value is not promoted to
        // primary.
        assert_eq!(account_key_component(None), None);
        assert_eq!(account_key_component(Some("")), None);
        assert_eq!(account_key_component(Some("  ")), Some("  "));

        scope.cleanup();
    }

    /// G9a. The primary's last-good entry must survive a second account of the
    /// same client writing its own.
    ///
    /// Keyed on `client_id` alone, the second account's every refresh would
    /// overwrite the primary's entry, and the primary would have nothing to
    /// fall back to the next time its own fetch failed — it would drop straight
    /// to an error card. Nothing reports that, because a cache returning
    /// someone else's snapshot under the right key looks exactly like a cache
    /// working.
    ///
    /// Asserted at the cache rather than through a refresh cycle: M1 assembles
    /// no second snapshot, so the live three-round scenario cannot happen
    /// inside it. That scenario is G9b, in M2.
    #[test]
    fn g9a_a_second_account_does_not_evict_the_primarys_last_good() {
        let scope = TestRefreshScope::new("claude", "g9a-last-good");
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let scope_primary = scope
            .resolve_current("fixture", "account-primary", b"marker-primary")
            .unwrap();
        let scope_second = scope
            .resolve_current("fixture", "account-second", b"marker-second")
            .unwrap();
        let binding = ProviderCacheBinding::primary(scope_primary.clone());

        let primary = account_slot(ProviderId::Claude, None);
        let second = account_slot(ProviderId::Claude, Some("/Users/someone/.claude-work"));
        assert_ne!(primary, second, "the account dimension collapsed");

        let cache = Mutex::new(ProviderLastGoodCache::default());
        lock_last_good(&cache).replace(
            &primary,
            binding.clone(),
            cache_test_snapshot(ProviderId::Claude, Ok(scope_primary.clone()), now),
        );
        lock_last_good(&cache).replace(
            &second,
            binding.clone(),
            cache_test_snapshot(ProviderId::Claude, Ok(scope_second.clone()), now),
        );

        let recovered = lock_last_good(&cache)
            .clean_for(&primary, &binding)
            .expect("the primary must still have a last-good");
        assert_eq!(
            recovered.account_scope.as_ref().unwrap().as_str(),
            scope_primary.as_str(),
            "the second account overwrote the primary's slot"
        );
        assert_eq!(
            lock_last_good(&cache)
                .clean_for(&second, &binding)
                .expect("the second account must have its own")
                .account_scope
                .as_ref()
                .unwrap()
                .as_str(),
            scope_second.as_str()
        );

        // Clearing one account must not evict the other.
        lock_last_good(&cache).clear(&second);
        assert!(
            lock_last_good(&cache).clean_for(&primary, &binding).is_some(),
            "clearing the second account evicted the primary"
        );
        assert!(lock_last_good(&cache).clean_for(&second, &binding).is_none());
        scope.cleanup();
    }

    /// G1b. The primary config directory must keep resolving through the
    /// lineage constant — that value addresses every series already on disk,
    /// and nothing migrates a series whose key stops matching.
    ///
    /// This pins the derivation, not the call sites. `claude_header_snapshot`
    /// and `fetch_claude_oauth_usage_request` both resolve the scope after
    /// their HTTP call, so no hermetic test can observe what they pass; that
    /// half is covered by G1d, which runs the app and asserts the baseline
    /// scope keeps growing.
    #[test]
    fn g1b_claude_history_scope_keeps_the_primary_on_the_lineage_constant() {
        let scope = TestRefreshScope::new("claude", "g1b-claude");
        let resolve = |provider: &str, authoritative: Option<(AuthoritativeIdKind, &str)>| {
            scope.resolve_history(provider, authoritative)
        };

        let constant = scope.resolve_history("claude", None).unwrap();

        // Primary: no directory, and the blank form a caller could produce.
        // Whitespace-only is not here — see G6b; it is an invalid extra
        // directory, not the primary, and calling it the primary took a trim.
        for primary in [None, Some("")] {
            let resolved = claude_history_scope_with(primary, resolve)
                .expect("the primary directory must resolve, not error");
            assert_eq!(
                resolved.as_str(),
                constant.as_str(),
                "the primary account left the lineage constant, which orphans every existing series"
            );
        }

        // An isolated directory resolves authoritatively, on the SHA-256 of the
        // directory path rather than the path — see `claude_history_scope_with`
        // for why the shared resolver's trim cannot be given the raw path.
        let a = "/Users/someone/.claude-work";
        let b = "/Users/someone/.claude-other";
        let resolved_a = claude_history_scope_with(Some(a), resolve).expect("authoritative scope");
        assert_eq!(
            resolved_a.as_str(),
            scope
                .resolve_authoritative(
                    "claude",
                    AuthoritativeIdKind::OpaqueId,
                    &sha256_hex(a.to_string())
                )
                .unwrap()
                .as_str()
        );
        assert_ne!(
            resolved_a.as_str(),
            constant.as_str(),
            "an extra account sharing the primary's scope is the contamination this exists to stop"
        );

        let resolved_b = claude_history_scope_with(Some(b), resolve).expect("second scope");
        assert_ne!(
            SeriesKey::new("claude", &resolved_a, "session.v1"),
            SeriesKey::new("claude", &resolved_b, "session.v1"),
            "two directories collapsed to one series key"
        );

        scope.cleanup();
    }

    /// A `CLAUDE_CONFIG_DIR`-isolated account's credential: the same login
    /// blob, read from the Keychain item that directory selects.
    fn claude_config_dir_test_credentials(config_dir: &str) -> ClaudeCredentials {
        ClaudeCredentials {
            scope_slot: CredentialSlot {
                semantic_source: CLAUDE_CONFIG_DIR_KEYCHAIN_SOURCE,
                canonical_location: claude_keychain_service(Some(config_dir)),
            },
            ..claude_test_login_credentials()
        }
    }

    #[test]
    fn claude_keychain_service_of_follows_the_credentials_own_item() {
        let config_dir = "/Users/test/.claude-extra";
        let primary = ClaudeCredentials {
            source: ClaudeCredentialSource::Keychain,
            scope_slot: claude_login_scope_slot(ClaudeCredentialSource::Keychain).unwrap(),
            ..claude_test_login_credentials()
        };
        assert_eq!(
            claude_keychain_service_of(&primary),
            CLAUDE_KEYCHAIN_SERVICE
        );
        let extra = claude_config_dir_test_credentials(config_dir);
        assert_eq!(
            claude_keychain_service_of(&extra),
            claude_keychain_service(Some(config_dir))
        );
        assert_ne!(claude_keychain_service_of(&extra), CLAUDE_KEYCHAIN_SERVICE);
    }

    /// An isolated config directory's expired login rotates its own Keychain
    /// item end to end — reload, target check and write-back all resolve the
    /// hashed service — while the primary's item is neither read nor written.
    #[tokio::test]
    async fn claude_config_dir_refresh_rotates_only_its_own_keychain_item() {
        let config_dir = "/Users/test/.claude-extra";
        let extra_service = claude_keychain_service(Some(config_dir));
        let extra_raw = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "extra-old-access",
                "refreshToken": "extra-old-refresh",
                "expiresAt": 0
            },
            "sibling": {"writer": "claude-cli"}
        })
        .to_string();
        let primary_raw = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "primary-access",
                "refreshToken": "primary-refresh",
                "expiresAt": 0
            }
        })
        .to_string();
        let keychain: Mutex<std::collections::HashMap<String, (String, String)>> =
            Mutex::new(std::collections::HashMap::from([
                (
                    CLAUDE_KEYCHAIN_SERVICE.to_string(),
                    ("primary-user".to_string(), primary_raw.clone()),
                ),
                (
                    extra_service.clone(),
                    ("extra-user".to_string(), extra_raw.clone()),
                ),
            ]));
        let account_of = |service: &str| {
            keychain
                .lock()
                .unwrap()
                .get(service)
                .map(|(account, _)| account.clone())
        };
        let item_of = |service: &str, account: &str| -> Result<Option<String>, String> {
            Ok(keychain
                .lock()
                .unwrap()
                .get(service)
                .filter(|(stored, _)| stored == account)
                .map(|(_, raw)| raw.clone()))
        };

        let original = load_claude_config_dir_credentials_with(config_dir, |dir| {
            assert_eq!(dir, Some(config_dir));
            Ok(Some(extra_raw.clone()))
        })
        .unwrap();
        let scope = TestRefreshScope::new("claude", "claude-config-dir-own-item");
        let old_scope = scope
            .resolve_current(
                original.scope_slot.semantic_source,
                &original.scope_slot.canonical_location,
                original.scope_marker().unwrap(),
            )
            .unwrap();

        let (refreshed, scope_outcome, cache_binding) = refresh_claude_credentials_with(
            &original,
            &scope,
            |template| reload_claude_keychain_credentials_with(template, account_of, item_of),
            |refresh_token, _attempt_binding| async move {
                assert_eq!(refresh_token, "extra-old-refresh");
                Ok(ClaudeRefreshResponse {
                    access_token: "extra-new-access".to_string(),
                    refresh_token: Some("extra-new-refresh".to_string()),
                    expires_in: 3_600,
                })
            },
            |credentials| {
                let service = claude_keychain_service_of(credentials);
                claude_keychain_target_with(
                    credentials,
                    || Ok(account_of(service)),
                    |account| item_of(service, account).map_err(|_| ()),
                )
                .map(|_| ())
            },
            |credentials| {
                let service = claude_keychain_service_of(credentials).to_string();
                let (account, data) = prepare_claude_keychain_write_with(
                    credentials,
                    || Ok(account_of(&service)),
                    |account| item_of(&service, account).map_err(|_| ()),
                )?;
                let account = account.to_string();
                keychain.lock().unwrap().insert(service, (account, data));
                Ok(())
            },
            checkpoint_at(None),
        )
        .await
        .unwrap();

        assert_eq!(refreshed.access_token, "extra-new-access");
        assert_eq!(
            refreshed.scope_slot.semantic_source,
            CLAUDE_CONFIG_DIR_KEYCHAIN_SOURCE
        );
        assert_eq!(claude_keychain_service_of(&refreshed), extra_service);
        assert_eq!(scope_outcome, old_scope);
        assert_eq!(
            cache_binding,
            Some(ProviderCacheBinding::primary(old_scope.clone()))
        );
        let stored = keychain.lock().unwrap();
        let (extra_account, extra_stored) = &stored[&extra_service];
        assert_eq!(extra_account, "extra-user");
        let extra_stored: Value = serde_json::from_str(extra_stored).unwrap();
        assert_eq!(
            extra_stored["claudeAiOauth"]["accessToken"],
            "extra-new-access"
        );
        assert_eq!(
            extra_stored["claudeAiOauth"]["refreshToken"],
            "extra-new-refresh"
        );
        assert_eq!(extra_stored["sibling"]["writer"], "claude-cli");
        assert_eq!(
            stored[CLAUDE_KEYCHAIN_SERVICE],
            ("primary-user".to_string(), primary_raw)
        );
        drop(stored);
        scope.cleanup();
    }

    /// One recordable session window, so `enrich_snapshot_with` produces an
    /// observation rather than skipping the snapshot for an unrelated reason.
    fn claude_identity_test_snapshot(
        identity: &ClaudeAccountIdentity,
        account_scope: AccountScope,
        used_percent: f64,
        now: i64,
    ) -> AgentUsageSnapshot {
        let now_date = Utc.timestamp_opt(now, 0).single().unwrap();
        let window = UsageWindow::from_provider_used_percent(
            "Session".to_string(),
            used_percent,
            Some(now_date + chrono::Duration::hours(5)),
            now_date,
        )
        .with_identity(
            "session.v1",
            Some("session.v1".to_string()),
            None,
            Some(DurationEvidence::contract(5 * 3600)),
        );
        AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: identity.account_key.clone(),
            client_id: ProviderId::Claude,
            source: "oauth".to_string(),
            updated_at: now_date.to_rfc3339_opts(SecondsFormat::Millis, true),
            identity: None,
            account_scope: Ok(account_scope),
            history_scope: identity.history_scope.clone(),
            windows: vec![window],
            credits: None,
            error: None,
            transport_diagnostic: None,
            summary_fallback: None,
        }
    }

    /// The `claude` series in a v3 store, by the scope they are filed under.
    fn claude_series_for(store: &Value, account_scope: &str) -> Vec<Value> {
        store["series"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["providerId"] == "claude" && entry["accountScope"] == account_scope)
            .cloned()
            .collect()
    }

    const G_TEST_CONFIG_DIR: &str = "/Users/someone/.claude-work";

    /// G2. The primary and an isolated config directory must resolve to
    /// different durable identities.
    ///
    /// Sharing one is not a visible failure: both accounts' samples land in one
    /// series, the pace estimate is fitted across two accounts' consumption,
    /// and nothing separates them afterwards.
    #[test]
    fn g2_the_primary_and_an_extra_account_resolve_to_different_history_scopes() {
        let scope = TestRefreshScope::new("claude", "g2-two-accounts");
        let resolve = |provider: &str, authoritative: Option<(AuthoritativeIdKind, &str)>| {
            scope.resolve_history(provider, authoritative)
        };

        let primary =
            claude_account_identity_with(None, &claude_test_login_credentials(), resolve);
        let extra = claude_account_identity_with(
            Some(G_TEST_CONFIG_DIR),
            &claude_config_dir_test_credentials(G_TEST_CONFIG_DIR),
            resolve,
        );

        assert_eq!(primary.account_key, None, "the primary publishes no accountKey");
        assert_eq!(extra.account_key.as_deref(), Some(G_TEST_CONFIG_DIR));

        let primary_scope = primary
            .history_scope
            .expect("the primary must keep resolving");
        let extra_scope = extra
            .history_scope
            .expect("a config-dir credential must resolve authoritatively");
        assert_ne!(
            primary_scope.as_str(),
            extra_scope.as_str(),
            "the extra account shares the primary's identity, which merges their history"
        );
        assert_eq!(
            primary_scope.as_str(),
            scope.resolve_history("claude", None).unwrap().as_str(),
            "the primary left the lineage constant, which orphans every existing series"
        );
        assert_ne!(
            SeriesKey::new("claude", &primary_scope, "session.v1"),
            SeriesKey::new("claude", &extra_scope, "session.v1")
        );
        scope.cleanup();
    }

    /// G3. An extra account's samples go to its own series, and the primary's
    /// series is untouched — same count, same content.
    #[test]
    fn g3_an_extra_accounts_samples_land_in_its_own_series() {
        let scope = TestRefreshScope::new("claude", "g3-own-series");
        let resolve = |provider: &str, authoritative: Option<(AuthoritativeIdKind, &str)>| {
            scope.resolve_history(provider, authoritative)
        };
        let history_path = scope
            .root()
            .join(crate::agent_quota_history::HISTORY_FILE_NAME);
        let account_scope = scope
            .resolve_current("fixture", "g3-account", b"g3-marker")
            .unwrap();

        let primary =
            claude_account_identity_with(None, &claude_test_login_credentials(), resolve);
        let extra = claude_account_identity_with(
            Some(G_TEST_CONFIG_DIR),
            &claude_config_dir_test_credentials(G_TEST_CONFIG_DIR),
            resolve,
        );
        let primary_scope = primary.history_scope.as_ref().unwrap().as_str().to_string();
        let extra_scope = extra.history_scope.as_ref().unwrap().as_str().to_string();

        let now = 1_800_000_000_i64;
        let mut primary_snapshot =
            claude_identity_test_snapshot(&primary, account_scope.clone(), 20.0, now);
        enrich_snapshot_with(&mut primary_snapshot, now, |active, observations, at| {
            crate::agent_quota_history::record_observations_at_path_and_evaluate(
                active,
                observations,
                at,
                &history_path,
            )
        });
        let after_primary: Value = serde_json::from_slice(&fs::read(&history_path).unwrap()).unwrap();
        let primary_series_before = claude_series_for(&after_primary, &primary_scope);
        assert_eq!(
            primary_series_before.len(),
            1,
            "the primary must have recorded one series to compare against"
        );

        let mut extra_snapshot =
            claude_identity_test_snapshot(&extra, account_scope.clone(), 77.0, now + 600);
        enrich_snapshot_with(&mut extra_snapshot, now + 600, |active, observations, at| {
            crate::agent_quota_history::record_observations_at_path_and_evaluate(
                active,
                observations,
                at,
                &history_path,
            )
        });
        let after_extra: Value = serde_json::from_slice(&fs::read(&history_path).unwrap()).unwrap();

        assert_eq!(
            claude_series_for(&after_extra, &primary_scope),
            primary_series_before,
            "the extra account's write changed the primary's series"
        );
        let extra_series = claude_series_for(&after_extra, &extra_scope);
        assert_eq!(
            extra_series.len(),
            1,
            "the extra account recorded no series of its own"
        );
        assert_eq!(extra_series[0]["windowKey"], "session.v1");
        assert_ne!(
            primary_scope, extra_scope,
            "one scope for both accounts is the contamination this gate exists to catch"
        );
        scope.cleanup();
    }

    /// G4. When an extra account's scope cannot be resolved, it records
    /// nothing — and in particular does not fall back to the primary's
    /// identity, which would merge its samples into the primary's series with
    /// no way to separate them afterwards.
    #[test]
    fn g4_an_unresolvable_extra_account_records_nothing_and_leaves_the_primary_alone() {
        let scope = TestRefreshScope::new("claude", "g4-fail-closed");
        // Only the authoritative branch fails: passing `None` would still
        // succeed, so a fallback would be silent rather than an error.
        let resolve = |provider: &str, authoritative: Option<(AuthoritativeIdKind, &str)>| {
            if authoritative.is_some() {
                Err(AccountScopeError::NoTrustedEvidence)
            } else {
                scope.resolve_history(provider, None)
            }
        };
        let history_path = scope
            .root()
            .join(crate::agent_quota_history::HISTORY_FILE_NAME);
        let account_scope = scope
            .resolve_current("fixture", "g4-account", b"g4-marker")
            .unwrap();

        let now = 1_800_000_000_i64;
        let primary =
            claude_account_identity_with(None, &claude_test_login_credentials(), resolve);
        let mut primary_snapshot =
            claude_identity_test_snapshot(&primary, account_scope.clone(), 20.0, now);
        enrich_snapshot_with(&mut primary_snapshot, now, |active, observations, at| {
            crate::agent_quota_history::record_observations_at_path_and_evaluate(
                active,
                observations,
                at,
                &history_path,
            )
        });
        let store_before = fs::read(&history_path).unwrap();

        let extra = claude_account_identity_with(
            Some(G_TEST_CONFIG_DIR),
            &claude_config_dir_test_credentials(G_TEST_CONFIG_DIR),
            resolve,
        );
        assert!(
            extra.history_scope.is_err(),
            "an unresolvable extra account must have no durable identity at all"
        );
        assert_eq!(
            extra.account_key.as_deref(),
            Some(G_TEST_CONFIG_DIR),
            "it still publishes a card; only its history is withheld"
        );

        let writes = std::cell::Cell::new(0);
        let mut extra_snapshot =
            claude_identity_test_snapshot(&extra, account_scope, 77.0, now + 600);
        enrich_snapshot_with(&mut extra_snapshot, now + 600, |active, observations, at| {
            writes.set(writes.get() + 1);
            crate::agent_quota_history::record_observations_at_path_and_evaluate(
                active,
                observations,
                at,
                &history_path,
            )
        });
        assert_eq!(writes.get(), 0, "it opened a history transaction anyway");
        assert_eq!(
            fs::read(&history_path).unwrap(),
            store_before,
            "the store changed, so the samples went somewhere — the primary's series"
        );
        scope.cleanup();
    }

    /// G4b. A credential that the config directory did not select must not
    /// record durable history under that directory's name.
    ///
    /// The directory is admissible as an identity only because it selects the
    /// Keychain item the credential was read from. Any of the other five
    /// sources — env token, login-shell harvest, `TOKENBAR_*` override, the
    /// hardcoded credentials file, the fixed-service setup-token item — belongs
    /// to whichever account happens to own it, and filing its numbers under
    /// this directory stores one account's usage under another's name.
    ///
    /// The scope here resolves fine, which is the point: this is not the same
    /// fail-closed rule as G4 and G4's gate cannot catch it.
    #[test]
    fn g4b_a_credential_from_another_source_records_no_history_for_an_extra_account() {
        let scope = TestRefreshScope::new("claude", "g4b-credential-source");
        let resolve = |provider: &str, authoritative: Option<(AuthoritativeIdKind, &str)>| {
            scope.resolve_history(provider, authoritative)
        };
        let history_path = scope
            .root()
            .join(crate::agent_quota_history::HISTORY_FILE_NAME);
        let account_scope = scope
            .resolve_current("fixture", "g4b-account", b"g4b-marker")
            .unwrap();

        let now = 1_800_000_000_i64;
        let primary =
            claude_account_identity_with(None, &claude_test_login_credentials(), resolve);
        let mut primary_snapshot =
            claude_identity_test_snapshot(&primary, account_scope.clone(), 20.0, now);
        enrich_snapshot_with(&mut primary_snapshot, now, |active, observations, at| {
            crate::agent_quota_history::record_observations_at_path_and_evaluate(
                active,
                observations,
                at,
                &history_path,
            )
        });
        let store_before = fs::read(&history_path).unwrap();

        // Every source `fetch_claude_inner` can resolve that a directory does
        // not choose.
        for semantic_source in [
            "claude-code-environment",
            "claude-code-login-shell",
            "claude-setup-keychain",
            "claude-environment",
            "claude-login-keychain",
            "claude-login-file",
        ] {
            let credentials = ClaudeCredentials {
                scope_slot: CredentialSlot {
                    semantic_source,
                    canonical_location: "unrelated".to_string(),
                },
                ..claude_test_login_credentials()
            };
            let extra =
                claude_account_identity_with(Some(G_TEST_CONFIG_DIR), &credentials, resolve);
            assert!(
                extra.history_scope.is_err(),
                "{semantic_source} was allowed to record under a directory that did not select it"
            );

            let writes = std::cell::Cell::new(0);
            let mut snapshot =
                claude_identity_test_snapshot(&extra, account_scope.clone(), 77.0, now + 600);
            enrich_snapshot_with(&mut snapshot, now + 600, |active, observations, at| {
                writes.set(writes.get() + 1);
                crate::agent_quota_history::record_observations_at_path_and_evaluate(
                    active,
                    observations,
                    at,
                    &history_path,
                )
            });
            assert_eq!(writes.get(), 0, "{semantic_source} opened a history transaction");
        }

        assert_eq!(
            fs::read(&history_path).unwrap(),
            store_before,
            "the primary's series moved while an unselected credential was in play"
        );

        // And the one source a directory does select still records, so the gate
        // above is a discriminator rather than a blanket refusal.
        let allowed = claude_account_identity_with(
            Some(G_TEST_CONFIG_DIR),
            &claude_config_dir_test_credentials(G_TEST_CONFIG_DIR),
            resolve,
        );
        assert!(allowed.history_scope.is_ok());
        scope.cleanup();
    }

    /// G5. With no extra config directory set, nothing about this feature is
    /// observable: no `accountKey` on the wire, and no additional Keychain
    /// read.
    #[test]
    fn g5_an_unconfigured_process_adds_no_account_key_and_no_keychain_read() {
        let _guard = crate::claude_config_dirs::TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        crate::claude_config_dirs::reset_for_test();

        // Reads are one per configured directory...
        let reads = std::cell::Cell::new(0);
        let loaded = load_claude_config_dir_credentials_with(G_TEST_CONFIG_DIR, |dir| {
            reads.set(reads.get() + 1);
            assert_eq!(dir, Some(G_TEST_CONFIG_DIR), "it read another account's item");
            Ok(None)
        });
        assert!(loaded.is_err(), "a missing item must not fall back to the primary's credential");
        assert_eq!(reads.get(), 1, "one configured account costs exactly one read");
        // ...and there are no configured directories until the setter is called.
        assert!(crate::claude_config_dirs::snapshot().is_empty());

        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let scope = TestRefreshScope::new("claude", "g5-wire");
        let account_scope = scope
            .resolve_current("fixture", "g5-account", b"g5-marker")
            .unwrap();
        let primary = cache_test_snapshot(ProviderId::Claude, Ok(account_scope.clone()), now);
        let json = serde_json::to_string(&primary).unwrap();
        assert!(
            !json.contains("accountKey"),
            "the primary's payload gained a field: {json}"
        );
        assert!(
            json.starts_with(r#"{"clientId":"claude","source":"#),
            "something was inserted where accountKey would go: {json}"
        );

        // The field is not dead: an extra account does carry it.
        let extra = AgentUsageSnapshot {
            agy_login_marker: None,
            account_key: Some(G_TEST_CONFIG_DIR.to_string()),
            ..cache_test_snapshot(ProviderId::Claude, Ok(account_scope), now)
        };
        let extra_json = serde_json::to_string(&extra).unwrap();
        assert!(
            extra_json.contains(&format!(r#""accountKey":"{G_TEST_CONFIG_DIR}""#)),
            "{extra_json}"
        );
        scope.cleanup();
        crate::claude_config_dirs::reset_for_test();
    }

    /// G9b. The live three-round scenario M1 could not stage: the primary
    /// succeeds, an extra account succeeds, and then the primary fails.
    ///
    /// Keyed on `client_id` alone the second round overwrites the primary's
    /// last-good entry, and the third round finds a binding that does not match
    /// — so the primary drops to an error card the moment one poll fails,
    /// while its own good snapshot was discarded a round earlier.
    #[test]
    fn g9b_the_primary_recovers_its_own_last_good_after_an_extra_account_succeeds() {
        let scope = TestRefreshScope::new("claude", "g9b-three-rounds");
        let primary_scope = scope
            .resolve_current("fixture", "g9b-primary", b"g9b-primary-marker")
            .unwrap();
        let extra_scope = scope
            .resolve_current("fixture", "g9b-extra", b"g9b-extra-marker")
            .unwrap();
        let primary_binding = ProviderCacheBinding::primary(primary_scope.clone());
        let extra_binding = ProviderCacheBinding::primary(extra_scope.clone());
        let round_one = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let round_two = round_one + chrono::Duration::seconds(60);
        let round_three = round_two + chrono::Duration::seconds(60);
        let cache = Mutex::new(ProviderLastGoodCache::default());

        let primary_snapshot = cache_test_snapshot(ProviderId::Claude, Ok(primary_scope.clone()), round_one);
        let primary_updated_at = primary_snapshot.updated_at.clone();
        apply_provider_outcome_with(
            &cache,
            ProviderId::Claude,
            None,
            "oauth",
            round_one,
            ProviderFetchOutcome::Success {
                snapshot: primary_snapshot,
                cache_binding: Some(primary_binding.clone()),
            },
            |_| {},
        )
        .unwrap();

        apply_provider_outcome_with(
            &cache,
            ProviderId::Claude,
            Some(G_TEST_CONFIG_DIR),
            "oauth",
            round_two,
            ProviderFetchOutcome::Success {
                snapshot: AgentUsageSnapshot {
                    agy_login_marker: None,
                    account_key: Some(G_TEST_CONFIG_DIR.to_string()),
                    ..cache_test_snapshot(ProviderId::Claude, Ok(extra_scope.clone()), round_two)
                },
                cache_binding: Some(extra_binding.clone()),
            },
            |_| {},
        )
        .unwrap();

        let recovered = apply_provider_outcome_with(
            &cache,
            ProviderId::Claude,
            None,
            "oauth",
            round_three,
            ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                "Claude usage request failed. Retrying automatically.",
                Some(primary_binding.clone()),
                SafeTransportDiagnostic::server_error(503),
            )),
            |_| {},
        )
        .unwrap();

        assert!(
            !recovered.windows.is_empty(),
            "the primary lost its last-good and fell back to an error card"
        );
        assert_eq!(
            recovered.updated_at, primary_updated_at,
            "the primary was served the extra account's snapshot"
        );
        assert_eq!(
            recovered.account_key, None,
            "the recovered card is not the primary's"
        );
        assert!(recovered.error.is_some(), "a failed round must still report the failure");

        // The extra account kept its own entry through all three rounds.
        assert!(
            lock_last_good(&cache)
                .clean_for(&account_slot(ProviderId::Claude, Some(G_TEST_CONFIG_DIR)), &extra_binding)
                .is_some()
        );
        scope.cleanup();
    }

    /// The 429 cooldown is per account, for the same reason the last-good cache
    /// is. One slot and two accounts means each poll finds the other's binding,
    /// clears it and sends a request — so a rate-limited account never waits out
    /// its cooldown against an endpoint that rate-limits aggressively.
    #[test]
    fn two_claude_accounts_keep_independent_rate_limit_cooldowns() {
        let scope = TestRefreshScope::new("claude", "gate-per-account");
        let primary_binding = ProviderCacheBinding::primary(
            scope
                .resolve_current("fixture", "gate-primary", b"gate-primary-marker")
                .unwrap(),
        );
        let extra_binding = ProviderCacheBinding::primary(
            scope
                .resolve_current("fixture", "gate-extra", b"gate-extra-marker")
                .unwrap(),
        );
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();

        with_gate(None, |gate| {
            gate.record_rate_limit(primary_binding.clone(), None, now)
        });
        // The extra account polls: it must neither be blocked by the primary's
        // cooldown nor clear it.
        assert!(with_gate(Some(G_TEST_CONFIG_DIR), |gate| gate
            .blocked_until_for(&extra_binding, now))
        .is_none());
        assert!(
            with_gate(None, |gate| gate.blocked_until_for(&primary_binding, now)).is_some(),
            "the extra account's poll cleared the primary's cooldown"
        );

        with_gate(None, ClaudeUsageGate::clear);
        with_gate(Some(G_TEST_CONFIG_DIR), ClaudeUsageGate::clear);
        scope.cleanup();
    }

    #[test]
    fn stage4_wire_rejects_internal_nested_drift_and_preserves_observed_learning() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let reset = now + chrono::Duration::days(1);
        let base =
            UsageWindow::from_provider_used_percent("Daily".to_string(), 30.0, Some(reset), now)
                .with_identity(
                    "daily.v1",
                    Some("daily.v1".to_string()),
                    None,
                    Some(DurationEvidence::contract(86_400)),
                );

        let mut key_drift = base.clone();
        key_drift.pace_status.window_key = Some("other.v1".to_string());
        assert!(serde_json::to_value(&key_drift).is_err());

        let mut duration_drift = base.clone();
        duration_drift.pace_status.duration_seconds = Some(3_600);
        assert!(serde_json::to_value(&duration_drift).is_err());

        let mut source_drift = base.clone();
        source_drift.pace_status.duration_source = Some(DurationSource::Provider);
        assert!(serde_json::to_value(&source_drift).is_err());

        let mut minutes_drift = base.clone();
        minutes_drift.window_minutes = Some(1);
        assert!(serde_json::to_value(&minutes_drift).is_err());

        let mut learning =
            UsageWindow::from_provider_used_percent("Learning".to_string(), 30.0, Some(reset), now)
                .with_identity("learning.v1", Some("learning.v1".to_string()), None, None);
        learning.duration_source = Some(DurationSource::Observed);
        learning.pace_status.duration_source = Some(DurationSource::Observed);
        let wire = serde_json::to_value(&learning).unwrap();
        assert_eq!(wire["paceStatus"]["state"], "learningDuration");
        assert_eq!(wire["paceStatus"]["durationSource"], "observed");
        assert!(wire["paceStatus"].get("durationSeconds").is_none());
    }

    #[test]
    fn stage4_wire_rejects_available_without_historical_pace() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        let mut window = UsageWindow::from_provider_used_percent(
            "Weekly".to_string(),
            30.0,
            Some(now + chrono::Duration::days(7)),
            now,
        )
        .with_identity(
            "weekly.v1",
            Some("weekly.v1".to_string()),
            None,
            Some(DurationEvidence::contract(7 * 24 * 60 * 60)),
        );
        window.pace_status.state = PaceState::Available;
        window.historical_pace = None;
        assert!(serde_json::to_value(&window).is_err());
    }

    #[test]
    fn provider_quota_pace_v3_fixture_locks_production_serializer() {
        fn window(
            card_id: &str,
            label: &str,
            used_percent: f64,
            resets_at: Option<&str>,
            window_key: Option<&str>,
            state: PaceState,
            duration_seconds: Option<i64>,
            duration_source: Option<DurationSource>,
            complete_cycles: usize,
            reason: Option<&str>,
            historical_pace: Option<HistoricalPacePayload>,
        ) -> UsageWindow {
            UsageWindow {
                card_id: card_id.to_string(),
                label: label.to_string(),
                used_percent,
                remaining_percent: 100.0 - used_percent,
                resets_at: resets_at.map(|value| value.to_string()),
                reset_text: None,
                window_minutes: duration_seconds.map(|seconds| seconds / 60),
                window_key: window_key.map(|value| value.to_string()),
                duration_seconds,
                duration_source,
                provider_duration: None,
                contract_duration: None,
                pace_status: PaceStatusPayload {
                    state,
                    window_key: window_key.map(|value| value.to_string()),
                    duration_seconds,
                    duration_source,
                    complete_cycles,
                    reason: reason.map(|value| value.to_string()),
                },
                historical_pace,
                model_scope: None,
            }
        }

        let payload = AgentUsagePayload {
            generated_at: "2026-07-10T12:00:00.000Z".to_string(),
            publication_generation: 1,
            agents: vec![AgentUsageSnapshot {
                agy_login_marker: None,
                account_key: None,
                client_id: ProviderId::Test("provider-fixture.invalid"),
                source: "fixture.invalid".to_string(),
                updated_at: "2026-07-10T12:00:00.000Z".to_string(),
                identity: None,
                history_scope: Err(AccountScopeError::NoTrustedEvidence),
                account_scope: Err(AccountScopeError::NoTrustedEvidence),
                windows: vec![
                    window(
                        "ahead.invalid",
                        "Ahead quota",
                        72.0,
                        Some("2026-07-10T15:00:00Z"),
                        Some("quota.ahead.invalid"),
                        PaceState::Available,
                        Some(18_000),
                        Some(DurationSource::Provider),
                        5,
                        None,
                        Some(HistoricalPacePayload {
                            expected_used_percent: 32.0,
                            eta_seconds: Some(3_600.0),
                            will_last_to_reset: false,
                            run_out_probability: Some(0.75),
                        }),
                    ),
                    window(
                        "behind.invalid",
                        "Behind quota",
                        28.0,
                        Some("2026-07-15T12:00:00Z"),
                        Some("quota.behind.invalid"),
                        PaceState::Available,
                        Some(604_800),
                        Some(DurationSource::Contract),
                        7,
                        None,
                        Some(HistoricalPacePayload {
                            expected_used_percent: 56.0,
                            eta_seconds: None,
                            will_last_to_reset: true,
                            run_out_probability: Some(0.2),
                        }),
                    ),
                    window(
                        "current-fit.invalid",
                        "Current fit",
                        36.0,
                        Some("2026-07-10T15:00:00Z"),
                        Some("quota.current-fit.invalid"),
                        PaceState::Available,
                        Some(18_000),
                        Some(DurationSource::Provider),
                        0,
                        None,
                        Some(HistoricalPacePayload {
                            expected_used_percent: 30.0,
                            eta_seconds: Some(5_400.0),
                            will_last_to_reset: false,
                            run_out_probability: None,
                        }),
                    ),
                    window(
                        "exhausted.invalid",
                        "Exhausted quota",
                        100.0,
                        Some("2026-07-10T15:00:00Z"),
                        Some("quota.exhausted.invalid"),
                        PaceState::Available,
                        Some(18_000),
                        Some(DurationSource::Provider),
                        0,
                        None,
                        Some(HistoricalPacePayload {
                            expected_used_percent: 80.0,
                            eta_seconds: Some(0.0),
                            will_last_to_reset: false,
                            run_out_probability: Some(1.0),
                        }),
                    ),
                    window(
                        "learning-history.invalid",
                        "Learning history",
                        40.0,
                        Some("2026-07-10T15:00:00Z"),
                        Some("quota.learning-history.invalid"),
                        PaceState::LearningHistory,
                        Some(18_000),
                        Some(DurationSource::Provider),
                        2,
                        None,
                        None,
                    ),
                    window(
                        "learning-duration.invalid",
                        "Learning duration",
                        40.0,
                        Some("2026-07-10T15:00:00Z"),
                        Some("quota.learning-duration.invalid"),
                        PaceState::LearningDuration,
                        None,
                        Some(DurationSource::Observed),
                        0,
                        None,
                        None,
                    ),
                    window(
                        "missing-reset.invalid",
                        "Missing reset",
                        50.0,
                        None,
                        Some("quota.missing-reset.invalid"),
                        PaceState::Unavailable,
                        None,
                        None,
                        0,
                        Some("missingReset"),
                        None,
                    ),
                    window(
                        "shared-first.invalid",
                        "Shared label",
                        10.0,
                        Some("2026-07-10T15:00:00Z"),
                        Some("quota.shared-first.invalid"),
                        PaceState::LearningHistory,
                        Some(18_000),
                        Some(DurationSource::Provider),
                        2,
                        None,
                        None,
                    ),
                    window(
                        "shared-second.invalid",
                        "Shared label",
                        20.0,
                        Some("2026-07-10T15:00:00Z"),
                        Some("quota.shared-second.invalid"),
                        PaceState::LearningHistory,
                        Some(18_000),
                        Some(DurationSource::Provider),
                        2,
                        None,
                        None,
                    ),
                ],
                credits: None,
                error: None,
                transport_diagnostic: None,
                summary_fallback: None,
            }],
            opencode_subscriptions: Vec::new(),
        };

        let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Fixtures/CrossCheck/provider-quota-pace-v3.json");
        let fixture: Value = serde_json::from_str(
            &fs::read_to_string(&fixture_path)
                .unwrap_or_else(|error| panic!("read {}: {error}", fixture_path.display())),
        )
        .unwrap_or_else(|error| panic!("decode {}: {error}", fixture_path.display()));
        assert_eq!(fixture["schemaVersion"], 3);
        let mut serialized = serde_json::to_value(payload).unwrap();
        assert_eq!(serialized["publicationGeneration"], 1);
        assert_eq!(
            serialized["agents"][0]["windows"][2]["paceStatus"]["state"],
            "available"
        );
        assert_eq!(
            serialized["agents"][0]["windows"][2]["paceStatus"]["completeCycles"],
            0
        );
        assert!(serialized["agents"][0]["windows"][2]["historicalPace"]
            .get("runOutProbability")
            .is_none());
        assert_eq!(
            serialized["agents"][0]["windows"][3]["historicalPace"]["etaSeconds"],
            0.0
        );
        assert_eq!(
            serialized["agents"][0]["windows"][3]["historicalPace"]["willLastToReset"],
            false
        );
        assert_eq!(
            serialized["agents"][0]["windows"][3]["historicalPace"]["runOutProbability"],
            1.0
        );
        serialized
            .as_object_mut()
            .expect("payload serializes as an object")
            .remove("publicationGeneration");
        assert_eq!(fixture["payload"], serialized);
    }

    /// Captured Antigravity accounts compose after the primary, each through
    /// its own per-account outcome: a key whose item is gone is an error card
    /// for that key alone, the others still arrive with their windows, and no
    /// card carries the token, the raw sub or a Google error_description.
    #[tokio::test]
    async fn a_failing_captured_antigravity_account_errors_alone() {
        use crate::agent_antigravity::captured_test_support::*;
        use crate::agent_antigravity::CapturedAccount;
        use std::rc::Rc;

        let mut fake = FakeIo::new("usage-captured");
        fake.token = Box::new(|_, refresh_token| {
            if refresh_token.ends_with("-d") {
                Ok((
                    400,
                    r#"{"error":"invalid_grant","error_description":"SENTINELDESC"}"#.to_string(),
                ))
            } else {
                Ok(token_ok("ya29.SENTINELTOKEN", serde_json::json!({})))
            }
        });
        let io = Rc::new(fake);
        let key = crate::agent_antigravity::captured_key;
        let (key_a, key_b, key_c, key_d) = (
            key("SENTINELSUB-a"),
            key("SENTINELSUB-b"),
            key("SENTINELSUB-c"),
            key("SENTINELSUB-d"),
        );
        for (k, refresh_token) in [
            (&key_a, "1//SENTINELTOKEN-a"),
            (&key_c, "1//SENTINELTOKEN-c"),
            (&key_d, "1//SENTINELTOKEN-d"),
        ] {
            io.items
                .borrow_mut()
                .insert(k.clone(), stored_value(refresh_token, AUD, &secret('a')));
        }
        // b has no item at all; d's refresh is rejected with a description.
        let accounts: Vec<CapturedAccount> = [&key_a, &key_b, &key_c, &key_d]
            .iter()
            .zip([
                "a@example.com",
                "b@example.com",
                "c@example.com",
                "d@example.com",
            ])
            .map(|(k, label)| CapturedAccount {
                key: (*k).clone(),
                label: label.to_string(),
            })
            .collect();

        let cache = Rc::new(new_token_cache());
        let last_good = Rc::new(Mutex::new(ProviderLastGoodCache::default()));
        let now = Utc::now();
        let id = ProviderId::Antigravity;
        let primary_cache = Rc::clone(&last_good);
        let primary: SnapshotFuture = Box::pin(async move {
            apply_provider_outcome_with(
                &primary_cache,
                id,
                None,
                "oauth",
                now,
                ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal("primary marker")),
                |_| {},
            )
            .unwrap()
        });
        let snapshots = {
            let io = Rc::clone(&io);
            antigravity_accounts_with(
                move |offer| {
                    assert!(offer.is_none(), "no account is bound");
                    primary
                },
                accounts,
                move |account| {
                let io = Rc::clone(&io);
                let cache = Rc::clone(&cache);
                let last_good = Rc::clone(&last_good);
                Box::pin(async move {
                    let result = crate::agent_antigravity::fetch_captured_with(
                        &*io,
                        &cache,
                        &account.key,
                        &account.label,
                        now,
                    )
                    .await;
                    apply_provider_outcome_with(
                        &last_good,
                        id,
                        Some(&account.key),
                        "oauth",
                        now,
                        captured_antigravity_outcome(id, &account.key, result, now),
                        |_| {},
                    )
                    .unwrap()
                })
                },
                None,
                |_, _| panic!("no account is bound"),
            )
            .await
        };

        let keys: Vec<Option<&str>> = snapshots
            .iter()
            .map(|snapshot| snapshot.account_key.as_deref())
            .collect();
        assert_eq!(
            keys,
            vec![
                None,
                Some(key_a.as_str()),
                Some(key_b.as_str()),
                Some(key_c.as_str()),
                Some(key_d.as_str())
            ],
            "primary first, then the accounts in registry order"
        );
        assert_eq!(snapshots[0].error.as_deref(), Some("primary marker"));
        for ok in [&snapshots[1], &snapshots[3]] {
            assert!(ok.error.is_none(), "{:?}", ok.error);
            assert_eq!(ok.windows.len(), 1);
            assert_eq!(ok.source, "oauth");
        }
        assert_eq!(
            snapshots[1]
                .identity
                .as_ref()
                .and_then(|identity| identity.email.as_deref()),
            Some("a@example.com")
        );
        assert_eq!(
            snapshots[2].error.as_deref(),
            Some(crate::agent_antigravity::CAPTURED_ITEM_MISSING)
        );
        assert!(snapshots[2].windows.is_empty());
        assert!(snapshots[4].error.is_some() && snapshots[4].windows.is_empty());
        for snapshot in &snapshots {
            let wire = serde_json::to_string(snapshot).unwrap();
            for sentinel in ["SENTINELTOKEN", "SENTINELSUB", "SENTINELDESC"] {
                assert!(!wire.contains(sentinel), "{wire}");
            }
        }
    }

    #[test]
    fn unavailable_pace_rejects_a_historical_projection() {
        let mut snapshot = table_test_snapshot(ProviderId::Test("unavailable-with-history"));
        let window = &mut snapshot.windows[0];
        window.duration_seconds = None;
        window.duration_source = None;
        window.window_minutes = None;
        window.pace_status.state = PaceState::Unavailable;
        window.pace_status.reason = Some("missingReset".to_string());
        window.pace_status.duration_seconds = None;
        window.pace_status.duration_source = None;
        window.pace_status.complete_cycles = 0;
        window.historical_pace = Some(HistoricalPacePayload {
            expected_used_percent: 10.0,
            eta_seconds: None,
            will_last_to_reset: true,
            run_out_probability: None,
        });
        assert_eq!(
            window.validate_wire().unwrap_err(),
            "unavailable pace invariant failed"
        );
    }

    #[test]
    fn percent_encode_uses_plus_for_spaces() {
        assert_eq!(percent_encode("a b&c"), "a+b%26c");
        assert_eq!(percent_encode("AZaz09-_.~"), "AZaz09-_.~");
    }

    #[test]
    fn a_fresh_codex_token_does_not_need_refresh() {
        let fresh = codex_test_access_token((Utc::now() + chrono::Duration::days(30)).timestamp());
        assert!(!codex_credentials_needs_refresh(&fresh, Some(Utc::now())));
        assert!(codex_credentials_needs_refresh("not-a-jwt", None));
    }

    #[tokio::test]
    async fn s1b_5_three_phase_pipeline_preserves_client_id_scopes_last_good_single_save_and_errors(
    ) {
        use crate::agent_antigravity::captured_test_support::FakeIo;
        use crate::agent_antigravity::CapturedIo;
        use crate::agent_quota_history::{
            read_series_at_path, record_observation_batches_at_path_and_evaluate,
            reset_save_call_count, save_call_count,
        };

        let tempdir = tempfile::tempdir().expect("tempdir");
        let history_path = tempdir.path().join("quota-pace-history-v3.json");
        let last_good = Mutex::new(ProviderLastGoodCache::default());

        let t0 = 1_750_000_000_i64;
        let now_a = Utc.timestamp_opt(t0, 0).single().unwrap();
        let now_b = Utc.timestamp_opt(t0 + 25, 0).single().unwrap();
        let now_c = Utc.timestamp_opt(t0 + 15, 0).single().unwrap();

        // 0) Verify `#296`: `PendingOutcome::new` self-reads `Utc::now()` without an external `now`.
        let before = Utc::now();
        let self_timed = PendingOutcome::new(
            ProviderId::Codex,
            None,
            "oauth",
            ProviderFetchOutcome::Absent,
        );
        let after = Utc::now();
        assert!(self_timed.now >= before && self_timed.now <= after);

        let kiro_key = SeriesKey::new(
            "kiro",
            &HistoryScope::for_test("kiro-hist"),
            "main.session.v1",
        );
        // Seed one complete prior 5-hour cycle for Kiro so Poll #1's history
        // enrichment produces `complete_cycles == 1`, strictly distinct from
        // the un-enriched raw fixture (`complete_cycles == 0`).
        let prev_reset = t0 - 60;
        let prev_duration = 18_000_i64;
        let seed_batches: Vec<ObservationBatchEntry> =
            [0.01_f64, 0.10, 0.25, 0.40, 0.60, 0.75, 0.90, 0.99]
                .into_iter()
                .map(|phase| {
                    let sampled_at =
                        prev_reset - prev_duration + (prev_duration as f64 * phase).round() as i64;
                    ObservationBatchEntry {
                        emitted_active_keys: vec![kiro_key.clone()],
                        observations: vec![QuotaObservation {
                            key: kiro_key.clone(),
                            reset_at: Some(prev_reset),
                            used_percent: (80.0 * phase).max(0.5),
                            provider: None,
                            contract: Some(DurationEvidence::contract(prev_duration)),
                        }],
                        now: sampled_at,
                    }
                })
                .collect();
        record_observation_batches_at_path_and_evaluate(&seed_batches, &history_path)
            .expect("seed complete cycle for kiro");

        // Build fixtures for every SEC-S1b-5 edge case in one poll round:
        // (1) Wrong `snapshot.client_id` stamped to `ProviderId::Kiro` BEFORE SeriesKey creation.
        let kiro_scope = AccountScope::for_test("kiro-scope");
        let mut wrong_id_snapshot =
            cache_test_snapshot(ProviderId::Test("wrong-id"), Ok(kiro_scope.clone()), now_a);
        wrong_id_snapshot.history_scope = Ok(HistoryScope::for_test("kiro-hist"));
        assert_eq!(wrong_id_snapshot.client_id, ProviderId::Test("wrong-id"));
        assert_eq!(
            wrong_id_snapshot.windows[0].pace_status.state,
            PaceState::LearningHistory,
            "raw fixture starts un-enriched in LearningHistory"
        );
        assert_eq!(
            wrong_id_snapshot.windows[0].pace_status.complete_cycles, 0,
            "raw fixture starts un-enriched with 0 complete cycles"
        );
        assert!(
            wrong_id_snapshot.windows[0].historical_pace.is_none(),
            "raw fixture starts un-enriched with no historical pace"
        );

        // (2) Second healthy provider (`ProviderId::Claude`) at a later timestamp `t0 + 25`.
        let claude_scope = AccountScope::for_test("claude-scope");
        let mut claude_snapshot =
            cache_test_snapshot(ProviderId::Claude, Ok(claude_scope.clone()), now_b);
        claude_snapshot.history_scope = Ok(HistoryScope::for_test("claude-hist"));

        // (3) Verified account with `history_scope: Err(NoTrustedEvidence)`:
        //     contributes 0 batches, marks windows `accountScope`, STILL enters `PROVIDER_LAST_GOOD`.
        let grok_scope = AccountScope::for_test("grok-scope");
        let mut no_hist_snapshot =
            cache_test_snapshot(ProviderId::Grok, Ok(grok_scope.clone()), now_c);
        no_hist_snapshot.windows[0].card_id = "billing.weekly.v1".to_string();
        no_hist_snapshot.windows[0].window_key = Some("billing.weekly.v1".to_string());
        no_hist_snapshot.history_scope = Err(AccountScopeError::NoTrustedEvidence);

        // (4) `account_scope: Err(NoTrustedEvidence)` -> 0 batches, `accountScope`, not cached.
        let no_trust_snapshot = cache_test_snapshot(
            ProviderId::Copilot,
            Err(AccountScopeError::NoTrustedEvidence),
            now_c,
        );

        // (5) `account_scope: Err(StorageUnavailable)` (untrusted) -> rejected to error snapshot, 0 batches.
        let bad_scope_snapshot = cache_test_snapshot(
            ProviderId::Droid,
            Err(AccountScopeError::StorageUnavailable),
            now_c,
        );

        // (6) An agy-route primary (no scopes, no binding) -> 0 batches, clears primary slot.
        let io = FakeIo::new("s1b-5-agy-primary");
        let agy_key = agent_antigravity::captured_key("sub-s1b-5");
        let (agy_acc_scope, agy_hist_scope) = io.scopes(&agy_key);
        let mut agy_primary = io
            .quota(
                "ya29.test".to_string(),
                agy_acc_scope.expect("scope"),
                agy_hist_scope,
                now_c,
            )
            .await
            .expect("fetched");
        agy_primary.source = "agy".to_string();
        agy_primary.cache_binding = None;
        agy_primary.account_scope = Err(AccountScopeError::NoTrustedEvidence);
        agy_primary.history_scope = Err(AccountScopeError::NoTrustedEvidence);

        // (7) Active-keys-only card (window already `Unavailable` -> 0 observations, 1 active_key):
        //     MUST still participate in Phase 2 so its active key protects history from eviction.
        let opencode_scope = AccountScope::for_test("opencode-scope");
        let mut active_only_snapshot =
            cache_test_snapshot(ProviderId::OpenCode, Ok(opencode_scope.clone()), now_c);
        active_only_snapshot.history_scope = Ok(HistoryScope::for_test("opencode-hist"));
        active_only_snapshot.windows[0].unavailable("invalidEvidence");

        // (8) Transient failure with no prior last-good -> 0 batches, error snapshot.
        let transient_diag = SafeTransportDiagnostic::from_facts(TransportErrorFacts::synthetic(
            true,
            false,
            TransportPhase::Request,
            None,
        ));

        let pending = vec![
            PendingOutcome::with_now(
                ProviderId::Kiro,
                None,
                "oauth",
                now_a,
                ProviderFetchOutcome::Success {
                    snapshot: wrong_id_snapshot,
                    cache_binding: Some(ProviderCacheBinding::primary(kiro_scope.clone())),
                },
            ),
            PendingOutcome::with_now(
                ProviderId::Claude,
                None,
                "oauth",
                now_b,
                ProviderFetchOutcome::Success {
                    snapshot: claude_snapshot,
                    cache_binding: Some(ProviderCacheBinding::primary(claude_scope.clone())),
                },
            ),
            PendingOutcome::with_now(
                ProviderId::Grok,
                None,
                "oauth",
                now_c,
                ProviderFetchOutcome::Success {
                    snapshot: no_hist_snapshot,
                    cache_binding: Some(ProviderCacheBinding::primary(grok_scope.clone())),
                },
            ),
            PendingOutcome::with_now(
                ProviderId::Copilot,
                None,
                "oauth",
                now_c,
                ProviderFetchOutcome::Success {
                    snapshot: no_trust_snapshot,
                    cache_binding: None,
                },
            ),
            PendingOutcome::with_now(
                ProviderId::Droid,
                None,
                "api",
                now_c,
                ProviderFetchOutcome::Success {
                    snapshot: bad_scope_snapshot,
                    cache_binding: None,
                },
            ),
            PendingOutcome::with_now(
                ProviderId::Antigravity,
                None,
                "oauth",
                now_c,
                primary_antigravity_outcome(ProviderId::Antigravity, Ok(agy_primary), now_c),
            ),
            PendingOutcome::with_now(
                ProviderId::OpenCode,
                None,
                "api",
                now_c,
                ProviderFetchOutcome::Success {
                    snapshot: active_only_snapshot,
                    cache_binding: Some(ProviderCacheBinding::primary(opencode_scope)),
                },
            ),
            PendingOutcome::with_now(
                ProviderId::GrokBot,
                None,
                "oauth",
                now_c,
                ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                    "timeout",
                    None,
                    transient_diag,
                )),
            ),
            PendingOutcome::with_now(
                ProviderId::Cursor,
                None,
                "oauth",
                now_c,
                ProviderFetchOutcome::Absent,
            ),
        ];

        let mut observed_batch_count = 0usize;
        let mut observed_batch_providers = Vec::new();
        reset_save_call_count();
        let snapshots = finalize_pending_outcomes_with(&last_good, pending, |batches| {
            observed_batch_count = batches.len();
            observed_batch_providers = batches
                .iter()
                .map(|b| {
                    (
                        b.emitted_active_keys
                            .first()
                            .map(|k| k.provider_id.clone())
                            .unwrap_or_default(),
                        b.emitted_active_keys.len(),
                        b.observations.len(),
                    )
                })
                .collect();
            record_observation_batches_at_path_and_evaluate(batches, &history_path)
        });

        // Only Kiro, Claude, and active-keys-only OpenCode participate in Phase 2;
        // NoTrustedEvidence, InvalidAccountScope, the agy primary, Transient, Absent,
        // and history_scope=NoTrustedEvidence contribute 0 keys and 0 observations.
        assert_eq!(observed_batch_count, 3);
        assert_eq!(
            observed_batch_providers,
            vec![
                ("kiro".to_string(), 1, 1),
                ("claude".to_string(), 1, 1),
                ("opencode".to_string(), 1, 0),
            ]
        );
        // Single atomic save across the whole poll round!
        assert_eq!(save_call_count(), 1);
        // Absent Cursor omitted -> 8 cards returned in deterministic table order.
        assert_eq!(snapshots.len(), 8);
        assert_eq!(snapshots[0].client_id, ProviderId::Kiro);
        assert_eq!(
            snapshots[0].windows[0].pace_status.state,
            PaceState::Available,
            "Poll #1 enrichment against the seeded cycle transitions Kiro to Available"
        );
        assert_eq!(
            snapshots[0].windows[0].pace_status.complete_cycles, 1,
            "Poll #1 enrichment must populate complete_cycles from seeded history"
        );
        assert!(
            snapshots[0].windows[0].historical_pace.is_some(),
            "Poll #1 enrichment must compute historical_pace from seeded history"
        );
        assert_eq!(snapshots[1].client_id, ProviderId::Claude);
        assert_eq!(
            snapshots[1].windows[0].pace_status.state,
            PaceState::LearningHistory
        );
        // Grok (`history_scope: Err(NoTrustedEvidence)`): `accountScope` pace reason AND cached in last-good!
        assert_eq!(
            snapshots[2].windows[0].pace_status.reason.as_deref(),
            Some("accountScope")
        );
        assert!(lock_last_good(&last_good)
            .entries
            .contains_key(&account_slot(ProviderId::Grok, None)));
        // Droid (`account_scope: Err(StorageUnavailable)`): rejected to verification error snapshot.
        assert!(snapshots[4]
            .error
            .as_deref()
            .unwrap()
            .contains("account identity could not be verified"));

        // Verify individual `sampled_at` timestamps & corrected `client_id` ("kiro") on disk!
        let claude_key = SeriesKey::new(
            "claude",
            &HistoryScope::for_test("claude-hist"),
            "main.session.v1",
        );
        let kiro_series = read_series_at_path(&kiro_key, &history_path, t0 + 30)
            .unwrap()
            .expect("kiro series recorded under stamped client_id");
        let claude_series = read_series_at_path(&claude_key, &history_path, t0 + 30)
            .unwrap()
            .expect("claude series recorded");
        assert_eq!(kiro_series.samples.last().unwrap().sampled_at, t0);
        assert_eq!(claude_series.samples[0].sampled_at, t0 + 25);

        // Poll #2: Transient failure for Kiro MUST receive the ENRICHED snapshot cached by Poll #1
        // (`complete_cycles == 1`, strictly distinct from the raw un-enriched fixture's `0`).
        let mut poll2_batches_called = 0usize;
        let poll2_snapshots = finalize_pending_outcomes_with(
            &last_good,
            vec![PendingOutcome::with_now(
                ProviderId::Kiro,
                None,
                "oauth",
                now_b,
                ProviderFetchOutcome::Failure(ProviderFetchFailure::transient(
                    "temporary outage",
                    Some(ProviderCacheBinding::primary(kiro_scope.clone())),
                    transient_diag,
                )),
            )],
            |_| {
                poll2_batches_called += 1;
                Ok(Vec::new())
            },
        );
        assert_eq!(poll2_batches_called, 0);
        assert_eq!(poll2_snapshots.len(), 1);
        assert_eq!(
            poll2_snapshots[0].error.as_deref(),
            Some("temporary outage")
        );
        assert_eq!(
            poll2_snapshots[0].windows[0].pace_status.state,
            PaceState::Available,
            "Transient fallback must replay the enriched snapshot stored after Phase 3"
        );
        assert_eq!(
            poll2_snapshots[0].windows[0].pace_status.complete_cycles, 1,
            "Transient fallback must preserve the Phase-3 enriched complete_cycles distinct from raw fixture (0)"
        );
        assert!(
            poll2_snapshots[0].windows[0].historical_pace.is_some(),
            "Transient fallback must preserve the Phase-3 enriched historical_pace absent from raw fixture"
        );
        assert!(matches!(
            poll2_snapshots[0].account_scope,
            Err(AccountScopeError::NoTrustedEvidence)
        ));

        // Poll #3 (SEC-S1b-2 & SEC-S1b-6): Store-level `StoreCapacity` and `AtomicSave`
        // degrade ONLY participating cards' `pace_status` without dropping live cards
        // or skipping `PROVIDER_LAST_GOOD` updates.
        for (store_err, expected_reason) in [
            (HistoryError::StoreCapacity, "storeCapacity"),
            (HistoryError::AtomicSave, "history"),
        ] {
            let err_last_good = Mutex::new(ProviderLastGoodCache::default());
            let mut live_snap =
                cache_test_snapshot(ProviderId::Kiro, Ok(kiro_scope.clone()), now_b);
            live_snap.history_scope = Ok(HistoryScope::for_test("kiro-hist"));
            let out = finalize_pending_outcomes_with(
                &err_last_good,
                vec![PendingOutcome::with_now(
                    ProviderId::Kiro,
                    None,
                    "oauth",
                    now_b,
                    ProviderFetchOutcome::Success {
                        snapshot: live_snap,
                        cache_binding: Some(ProviderCacheBinding::primary(kiro_scope.clone())),
                    },
                )],
                |_| Err(store_err),
            );
            assert_eq!(out.len(), 1);
            assert!(
                out[0].error.is_none(),
                "live card must not be turned into an error card"
            );
            assert_eq!(out[0].windows[0].pace_status.state, PaceState::Unavailable);
            assert_eq!(
                out[0].windows[0].pace_status.reason.as_deref(),
                Some(expected_reason)
            );
            assert!(
                lock_last_good(&err_last_good)
                    .entries
                    .contains_key(&account_slot(ProviderId::Kiro, None)),
                "store-level history error must not skip PROVIDER_LAST_GOOD update"
            );
        }
    }

    #[test]
    fn r4867901186_purged_claude_account_not_restored_by_stale_inflight_outcome() {
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let config_dir = "/tmp/r4867901186-claude-extra";
        let slot = account_slot(ProviderId::Claude, Some(config_dir));
        let now = Utc.timestamp_opt(1_750_000_100, 0).single().unwrap();
        let scope = AccountScope::for_test("claude-extra-scope");

        let make_outcome = |rev: u64, t: DateTime<Utc>| {
            let mut snap = cache_test_snapshot(ProviderId::Claude, Ok(scope.clone()), t);
            snap.account_key = Some(config_dir.to_string());
            snap.history_scope = Ok(HistoryScope::for_test("claude-extra-hist"));
            PendingOutcome::with_now(
                ProviderId::Claude,
                Some(config_dir.to_string()),
                "oauth",
                t,
                ProviderFetchOutcome::Success {
                    snapshot: snap,
                    cache_binding: Some(ProviderCacheBinding::primary(scope.clone())),
                },
            )
            .with_purge_revision(rev)
        };

        // Capture purge revision before the in-flight fetch completes (even before any slot exists).
        let rev0 = lock_last_good(&cache).claude_purge_revision(config_dir);
        let stale_outcome = make_outcome(rev0, now);

        // User removes the extra Claude directory while the poll is in flight.
        purge_claude_accounts_in(&cache, &[config_dir.to_string()]);
        let rev1 = lock_last_good(&cache).claude_purge_revision(config_dir);
        assert_eq!(rev1, rev0 + 1);
        assert!(
            !lock_last_good(&cache).entries.contains_key(&slot),
            "purge removes the extra Claude slot"
        );

        // Phase 3 for the stale in-flight outcome must NOT restore the purged slot.
        let _ = finalize_pending_outcomes_with(&cache, vec![stale_outcome], |batches| {
            Ok(batches
                .iter()
                .map(|b| Ok(vec![Err(HistoryError::AtomicSave); b.observations.len()]))
                .collect())
        });
        assert!(
            !lock_last_good(&cache).entries.contains_key(&slot),
            "stale outcome captured before purge must not repopulate PROVIDER_LAST_GOOD"
        );

        // Re-adding the directory starts a fresh fetch that captures `rev1` and populates the slot.
        let fresh_outcome = make_outcome(rev1, now + chrono::Duration::seconds(30));
        let _ = finalize_pending_outcomes_with(&cache, vec![fresh_outcome], |batches| {
            Ok(batches
                .iter()
                .map(|b| Ok(vec![Err(HistoryError::AtomicSave); b.observations.len()]))
                .collect())
        });
        assert!(
            lock_last_good(&cache).entries.contains_key(&slot),
            "fresh fetch started after purge/re-add must populate PROVIDER_LAST_GOOD"
        );

        // A late stale Terminal/Absent outcome from `rev0` must NOT clear the re-added entry either.
        let stale_absent = PendingOutcome::with_now(
            ProviderId::Claude,
            Some(config_dir.to_string()),
            "oauth",
            now + chrono::Duration::seconds(5),
            ProviderFetchOutcome::Absent,
        )
        .with_purge_revision(rev0);
        let _ = finalize_pending_outcomes_with(&cache, vec![stale_absent], |_| Ok(Vec::new()));
        assert!(
            lock_last_good(&cache).entries.contains_key(&slot),
            "stale rev0 outcome must not clear a slot populated under rev1"
        );
    }

    #[test]
    fn r4867901195_cursor_and_grokbot_share_single_timestamp_for_row_and_history() {
        use crate::agent_quota_history::{
            read_series_at_path, record_observation_batches_at_path_and_evaluate,
        };

        let tempdir = tempfile::tempdir().expect("tempdir");
        let history_path = tempdir.path().join("quota-pace-history-v3.json");
        let cache = Mutex::new(ProviderLastGoodCache::default());

        // Pick an instant 50 ms before a reset second so any split clock read
        // between row construction and history observation would cross the boundary.
        let now = Utc
            .timestamp_opt(1_750_000_000, 950_000_000)
            .single()
            .unwrap();
        let resets_at = Utc.timestamp_opt(1_750_000_001, 0).single().unwrap();
        let expected_updated_at = now.to_rfc3339_opts(SecondsFormat::Millis, true);

        let cursor_scope = AccountScope::for_test("cursor-r4867901195");
        let cursor_hist = HistoryScope::for_test("cursor-hist-r4867901195");
        let cursor_window = UsageWindow::from_provider_used_percent(
            "Weekly".to_string(),
            35.0,
            Some(resets_at),
            now,
        )
        .with_identity(
            "cursor.weekly.v1",
            Some(agent_cursor::WEEKLY_WINDOW_KEY.to_string()),
            None,
            Some(DurationEvidence::contract(7 * 86_400)),
        );
        let cursor_pending = pending_cursor_outcome(
            ProviderId::Cursor,
            (
                Some("acct-a".to_string()),
                Ok(agent_cursor::CursorAccountData {
                    identity: None,
                    account_scope: Ok(cursor_scope.clone()),
                    history_scope: Ok(cursor_hist.clone()),
                    cache_binding: Some(ProviderCacheBinding::primary(cursor_scope)),
                    windows: vec![cursor_window],
                }),
            ),
            now,
        );

        let grokbot_scope = AccountScope::for_test("grokbot-r4867901195");
        let grokbot_hist = HistoryScope::for_test("grokbot-hist-r4867901195");
        let grokbot_window = UsageWindow::from_provider_used_percent(
            "Weekly".to_string(),
            42.0,
            Some(resets_at),
            now,
        )
        .with_identity(
            "grokbot.weekly.v1",
            Some(agent_grokbot::WEEKLY_WINDOW_KEY.to_string()),
            None,
            Some(DurationEvidence::contract(7 * 86_400)),
        );
        let grokbot_pending = pending_grokbot_outcome(
            ProviderId::GrokBot,
            Ok(Some(agent_grokbot::GrokBotData {
                identity: None,
                account_scope: Ok(grokbot_scope.clone()),
                history_scope: Ok(grokbot_hist.clone()),
                cache_binding: Some(ProviderCacheBinding::primary(grokbot_scope)),
                windows: vec![grokbot_window],
            })),
            now,
        );

        assert_eq!(cursor_pending.now, now);
        assert_eq!(grokbot_pending.now, now);

        let snapshots = finalize_pending_outcomes_with(
            &cache,
            vec![cursor_pending, grokbot_pending],
            |batches| {
                assert_eq!(batches.len(), 2);
                assert_eq!(batches[0].now, now.timestamp());
                assert_eq!(batches[1].now, now.timestamp());
                record_observation_batches_at_path_and_evaluate(batches, &history_path)
            },
        );
        assert_eq!(snapshots.len(), 2);
        assert_eq!(snapshots[0].updated_at, expected_updated_at);
        assert_eq!(snapshots[1].updated_at, expected_updated_at);

        let cursor_series = read_series_at_path(
            &SeriesKey::new(
                ProviderId::Cursor.as_str(),
                &cursor_hist,
                agent_cursor::WEEKLY_WINDOW_KEY,
            ),
            &history_path,
            now.timestamp(),
        )
        .unwrap()
        .expect("cursor sample recorded at the exact shared timestamp");
        let grokbot_series = read_series_at_path(
            &SeriesKey::new(
                ProviderId::GrokBot.as_str(),
                &grokbot_hist,
                agent_grokbot::WEEKLY_WINDOW_KEY,
            ),
            &history_path,
            now.timestamp(),
        )
        .unwrap()
        .expect("grokbot sample recorded at the exact shared timestamp");
        assert_eq!(cursor_series.samples[0].sampled_at, now.timestamp());
        assert_eq!(grokbot_series.samples[0].sampled_at, now.timestamp());
    }

    #[test]
    fn nitpick_1556_cursor_needs_key_and_account_key_survive_production_finalizer() {
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let now = Utc.timestamp_opt(1_750_000_200, 0).single().unwrap();
        let needs_key_pending = pending_cursor_outcome(
            ProviderId::Cursor,
            (
                Some("user_C".to_string()),
                Err(ProviderFetchFailure::terminal(
                    agent_cursor::NEEDS_KEY_MESSAGE,
                )),
            ),
            now,
        );
        let generic_err_pending = pending_cursor_outcome(
            ProviderId::Cursor,
            (
                Some("user_B".to_string()),
                Err(ProviderFetchFailure::terminal(
                    "Cursor usage API returned 500.",
                )),
            ),
            now,
        );

        let mut recorder_calls = 0usize;
        let snapshots = finalize_pending_outcomes_with(
            &cache,
            vec![needs_key_pending, generic_err_pending],
            |_| {
                recorder_calls += 1;
                Ok(Vec::new())
            },
        );
        assert_eq!(
            recorder_calls, 0,
            "failed Cursor outcomes must not enter history transaction"
        );
        assert_eq!(snapshots.len(), 2);

        assert_eq!(snapshots[0].client_id, ProviderId::Cursor);
        assert_eq!(snapshots[0].account_key.as_deref(), Some("user_C"));
        assert_eq!(snapshots[0].source, "cursor-needs-key");
        assert_eq!(
            snapshots[0].error.as_deref(),
            Some(agent_cursor::NEEDS_KEY_MESSAGE)
        );

        assert_eq!(snapshots[1].client_id, ProviderId::Cursor);
        assert_eq!(snapshots[1].account_key.as_deref(), Some("user_B"));
        assert_eq!(snapshots[1].source, "oauth");
        assert_eq!(
            snapshots[1].error.as_deref(),
            Some("Cursor usage API returned 500.")
        );
    }
}

/// Plan E, the agent-usage half: the agy primary's card and wire
/// shape, the raw-result offer, and the bound-first orchestration.
#[cfg(test)]
mod plan_e_usage_tests {
    use super::*;
    use crate::agent_antigravity::captured_test_support::FakeIo;
    use crate::agent_antigravity::{BoundOAuth, CapturedAccount, CapturedIo};

    const MARKER: &str = r#"0x32303236303932333137343035365A00  "20260923174056Z\000""#;

    fn account(sub: &str) -> CapturedAccount {
        CapturedAccount {
            key: agent_antigravity::captured_key(sub),
            label: format!("{sub}@example.com"),
        }
    }

    /// A captured account's raw result as `fetch_captured_with` returns it,
    /// plus its account scope (for seeding last-good bindings).
    async fn captured(io: &FakeIo, key: &str) -> (agent_antigravity::Fetched, AccountScope) {
        let (account_scope, history_scope) = io.scopes(key);
        let account_scope = account_scope.expect("a test scope");
        let fetched = io
            .quota("ya29.test".to_string(), account_scope.clone(), history_scope, Utc::now())
            .await
            .expect("the fake quota answers");
        (fetched, account_scope)
    }

    fn wire(snapshot: &AgentUsageSnapshot) -> serde_json::Value {
        serde_json::to_value(snapshot).unwrap()
    }

    /// T16 and the wire contract: an agy-route primary is a primary card (no
    /// account key) carrying the run's marker, and its success clears the
    /// primary slot's last-good instead of writing one. Control: the captured
    /// card carries no marker.
    #[tokio::test]
    async fn an_agy_primary_carries_its_marker_and_clears_the_primary_last_good() {
        let io = FakeIo::new("usage-plan-e-t16");
        let a = account("sub-a");
        let (fetched, account_scope) = captured(&io, &a.key).await;

        let id = ProviderId::Antigravity;
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let primary_slot = account_slot(id, None);
        let now = Utc::now();
        let seeded = apply_provider_outcome_with(
            &cache,
            id,
            None,
            "oauth",
            now,
            captured_antigravity_outcome(id, &a.key, Ok(fetched.clone()), now),
            |_| {},
        )
        .unwrap();
        lock_last_good(&cache).replace(&primary_slot, ProviderCacheBinding::primary(account_scope), seeded);
        assert!(lock_last_good(&cache).entries.contains_key(&primary_slot));

        let mut agy = fetched.clone();
        agy.source = "agy".to_string();
        agy.agy_login_marker = Some(MARKER.to_string());
        agy.cache_binding = None;
        let agy_card = apply_provider_outcome_with(
            &cache,
            id,
            None,
            "agy",
            now,
            primary_antigravity_outcome(id, Ok(agy), now),
            |_| {},
        )
        .unwrap();
        assert_eq!(agy_card.source, "agy");
        assert_eq!(agy_card.account_key, None);
        assert!(agy_card.error.is_none());
        assert_eq!(wire(&agy_card)["agyLoginMarker"], serde_json::json!(MARKER));
        assert!(wire(&agy_card).get("accountKey").is_none());
        assert!(
            !lock_last_good(&cache).entries.contains_key(&primary_slot),
            "T16: the primary slot keeps no last-good after an agy success"
        );

        let captured_card = apply_provider_outcome_with(
            &cache,
            id,
            Some(&a.key),
            "oauth",
            now,
            captured_antigravity_outcome(id, &a.key, Ok(fetched), now),
            |_| {},
        )
        .unwrap();
        assert!(wire(&captured_card).get("agyLoginMarker").is_none());
    }

    /// T17 and T5: the RAW captured result decides. A transient failure
    /// served from last-good still shows the account's card with windows, and a
    /// terminal failure its own error card; both tell the primary whose login
    /// it is, so agy's reading is recorded. Only a raw success does not.
    #[tokio::test]
    async fn the_raw_captured_result_decides_not_its_last_good_card() {
        let io = FakeIo::new("usage-plan-e-t17");
        let a = account("sub-a");
        let (fetched, account_scope) = captured(&io, &a.key).await;
        let cache = Mutex::new(ProviderLastGoodCache::default());
        let id = ProviderId::Antigravity;
        let now = Utc::now();
        let marker = || MARKER.to_string();
        // Whether the primary is to record under this account.
        let offered = |offer: Option<BoundOAuth>| {
            offer.expect("the account is known either way").identity_without_quota().is_some()
        };

        let (card, offer) = captured_card_and_offer(&cache, id, &a, marker(), Ok(fetched), now, |_| {});
        assert!(card.error.is_none() && !card.windows.is_empty());
        assert!(!offered(offer), "a raw success is recorded by its own card");

        let transient = ProviderFetchFailure::transient(
            "captured transient",
            Some(ProviderCacheBinding::primary(account_scope)),
            SafeTransportDiagnostic::from_facts(TransportErrorFacts::synthetic(
                true,
                false,
                TransportPhase::Request,
                None,
            )),
        );
        let (card, offer) = captured_card_and_offer(&cache, id, &a, marker(), Err(transient), now, |_| {});
        assert_eq!(card.account_key.as_deref(), Some(a.key.as_str()));
        assert!(!card.windows.is_empty(), "served from last-good");
        assert_eq!(card.error.as_deref(), Some("captured transient"));
        assert!(offered(offer), "T17: a last-good stand-in is not a recording");

        let (card, offer) = captured_card_and_offer(
            &cache,
            id,
            &a,
            marker(),
            Err(ProviderFetchFailure::terminal("captured terminal")),
            now,
            |_| {},
        );
        assert_eq!(card.account_key.as_deref(), Some(a.key.as_str()));
        assert_eq!(card.error.as_deref(), Some("captured terminal"));
        assert!(offered(offer), "T5: an error card is still shown");
    }

    /// Orchestration: the bound account is fetched first and once, its offer
    /// (or none) reaches the primary, the other accounts are not held back,
    /// and its card keeps its registry position.
    #[tokio::test]
    async fn the_bound_account_is_fetched_first_once_and_keeps_its_position() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let io = FakeIo::new("usage-plan-e-order");
        let (a, b, c) = (account("sub-a"), account("sub-b"), account("sub-c"));
        let (fetched, _) = captured(&io, &b.key).await;
        let id = ProviderId::Antigravity;
        let card = move |key: Option<&str>| empty_error_snapshot(id, key, "oauth", Utc::now(), "stub".to_string(), None);

        for offered in [true, false] {
            let events: Rc<RefCell<Vec<String>>> = Rc::default();
            let offer = offered.then(|| fetched.clone());
            let (primary_events, each_events, bound_events) =
                (Rc::clone(&events), Rc::clone(&events), Rc::clone(&events));
            let b_key = b.key.clone();
            let snapshots = antigravity_accounts_with(
                move |offer| {
                    primary_events.borrow_mut().push(format!("primary offered={}", offer.is_some()));
                    Box::pin(async move { card(None) })
                },
                vec![a.clone(), b.clone(), c.clone()],
                move |account| {
                    assert_ne!(account.key, b_key, "the bound account is fetched once");
                    each_events.borrow_mut().push("each".to_string());
                    Box::pin(async move { card(Some(&account.key)) })
                },
                Some((b.clone(), MARKER.to_string())),
                move |account, marker_pre| {
                    bound_events.borrow_mut().push(format!("bound {marker_pre}"));
                    let offer = offer.map(|fetched| {
                        BoundOAuth::from_raw(account.key.clone(), marker_pre, &Ok(fetched))
                    });
                    Box::pin(async move { (card(Some(&account.key)), offer) })
                },
            )
            .await;
            let chain: Vec<String> = events.borrow().iter().filter(|e| *e != "each").cloned().collect();
            assert_eq!(chain, [format!("bound {MARKER}"), format!("primary offered={offered}")]);
            assert_eq!(events.borrow().iter().filter(|e| *e == "each").count(), 2);
            let keys: Vec<Option<&str>> = snapshots.iter().map(|s| s.account_key.as_deref()).collect();
            assert_eq!(keys, vec![None, Some(a.key.as_str()), Some(b.key.as_str()), Some(c.key.as_str())]);
        }
    }

    /// Gate tests for `fetch_antigravity_accounts_with`:
    /// - captured gate OFF + registered accounts -> returns primary plus one
    ///   paused error card per registered account (naming the Settings switch),
    ///   without reading binding/marker or calling per-account fetch;
    /// - captured gate ON -> binds the matching account.
    #[tokio::test]
    async fn fetch_antigravity_accounts_gate_preserves_paused_cards_and_blocks_polling() {
        use std::cell::Cell;
        use std::rc::Rc;

        let (a, b) = (account("sub-a"), account("sub-b"));
        let id = ProviderId::Antigravity;
        let now = Utc::now();
        let binding = agent_antigravity::AntigravityBinding {
            key: a.key.clone(),
            marker: MARKER.to_string(),
        };
        let card = move |key: Option<&str>, msg: &str| {
            empty_error_snapshot(id, key, "oauth", now, msg.to_string(), None)
        };

        // Case 1: captured gate OFF with registered accounts -> cards stay visible with disabled message.
        let binding_reads = Rc::new(Cell::new(0u32));
        let marker_reads = Rc::new(Cell::new(0u32));
        let each_calls = Rc::new(Cell::new(0u32));
        let bound_calls = Rc::new(Cell::new(0u32));
        let snapshots = fetch_antigravity_accounts_with(
            id,
            vec![a.clone(), b.clone()],
            false,
            {
                let binding_reads = Rc::clone(&binding_reads);
                let binding = binding.clone();
                move || {
                    binding_reads.set(binding_reads.get() + 1);
                    Some(binding)
                }
            },
            {
                let marker_reads = Rc::clone(&marker_reads);
                move || {
                    marker_reads.set(marker_reads.get() + 1);
                    async { Some(MARKER.to_string()) }
                }
            },
            move |offer| {
                assert!(offer.is_none());
                Box::pin(async move { card(None, "primary") })
            },
            {
                let each_calls = Rc::clone(&each_calls);
                move |account| {
                    each_calls.set(each_calls.get() + 1);
                    Box::pin(async move { card(Some(&account.key), "unexpected") })
                }
            },
            {
                let bound_calls = Rc::clone(&bound_calls);
                move |account, _| {
                    bound_calls.set(bound_calls.get() + 1);
                    Box::pin(async move { (card(Some(&account.key), "unexpected"), None) })
                }
            },
            move |account| {
                card(
                    Some(&account.key),
                    agent_antigravity::CAPTURED_ACCOUNTS_DISABLED_ERROR,
                )
            },
        )
        .await;
        assert_eq!(binding_reads.get(), 0);
        assert_eq!(marker_reads.get(), 0);
        assert_eq!(each_calls.get(), 0);
        assert_eq!(bound_calls.get(), 0);
        assert_eq!(snapshots.len(), 3);
        assert_eq!(snapshots[0].account_key, None);
        assert_eq!(snapshots[1].account_key.as_deref(), Some(a.key.as_str()));
        assert_eq!(snapshots[2].account_key.as_deref(), Some(b.key.as_str()));
        for paused in &snapshots[1..] {
            assert_eq!(
                paused.error.as_deref(),
                Some(agent_antigravity::CAPTURED_ACCOUNTS_DISABLED_ERROR)
            );
            assert!(paused
                .error
                .as_deref()
                .unwrap()
                .contains("Multi-account capture & polling"));
        }

        // Case 2: captured gate ON -> bound account uses bound_each and other uses each.
        let binding_reads = Rc::new(Cell::new(0u32));
        let marker_reads = Rc::new(Cell::new(0u32));
        let each_calls = Rc::new(Cell::new(0u32));
        let bound_calls = Rc::new(Cell::new(0u32));
        let snapshots = fetch_antigravity_accounts_with(
            id,
            vec![a.clone(), b.clone()],
            true,
            {
                let binding_reads = Rc::clone(&binding_reads);
                move || {
                    binding_reads.set(binding_reads.get() + 1);
                    Some(binding)
                }
            },
            {
                let marker_reads = Rc::clone(&marker_reads);
                move || {
                    marker_reads.set(marker_reads.get() + 1);
                    async { Some(MARKER.to_string()) }
                }
            },
            move |offer| {
                assert!(offer.is_none());
                Box::pin(async move { card(None, "primary") })
            },
            {
                let each_calls = Rc::clone(&each_calls);
                move |account| {
                    each_calls.set(each_calls.get() + 1);
                    Box::pin(async move { card(Some(&account.key), "polled") })
                }
            },
            {
                let bound_calls = Rc::clone(&bound_calls);
                move |account, _| {
                    bound_calls.set(bound_calls.get() + 1);
                    Box::pin(async move { (card(Some(&account.key), "bound"), None) })
                }
            },
            move |account| card(Some(&account.key), "disabled"),
        )
        .await;
        assert_eq!(binding_reads.get(), 1);
        assert_eq!(marker_reads.get(), 1);
        assert_eq!(each_calls.get(), 1);
        assert_eq!(bound_calls.get(), 1);
        assert_eq!(snapshots.len(), 3);
    }

    #[test]
    fn summary_fallback_wire_contract_and_last_good_cache_clearing() {
        let now = Utc::now();
        let fallback = SafeQuotaSummaryFallback {
            reason: QuotaSummaryFallbackReason::Forbidden,
            status: Some(403),
            has_project: true,
        };
        let make_fetched = |summary_fallback| agent_antigravity::Fetched {
            source: "oauth".to_string(),
            identity: None,
            account_scope: Err(AccountScopeError::NoTrustedEvidence),
            history_scope: Err(AccountScopeError::NoTrustedEvidence),
            cache_binding: None,
            windows: Vec::new(),
            agy_login_marker: None,
            summary_fallback,
        };
        let extract = |outcome| match outcome {
            ProviderFetchOutcome::Success { snapshot, .. } => snapshot,
            _ => panic!("a fetched card is a success"),
        };

        let with_fb = extract(primary_antigravity_outcome(
            ProviderId::Antigravity,
            Ok(make_fetched(Some(fallback))),
            now,
        ));
        let without_fb = extract(primary_antigravity_outcome(
            ProviderId::Antigravity,
            Ok(make_fetched(None)),
            now,
        ));
        let with_json = serde_json::to_string(&with_fb).unwrap();
        let without_json = serde_json::to_string(&without_fb).unwrap();
        assert!(with_json.contains(
            r#""summaryFallback":{"reason":"forbidden","status":403,"hasProject":true}"#
        ));
        assert!(!without_json.contains("summaryFallback"));
        assert_eq!(
            with_json.replace(
                r#","summaryFallback":{"reason":"forbidden","status":403,"hasProject":true}"#,
                ""
            ),
            without_json
        );

        let no_status = extract(primary_antigravity_outcome(
            ProviderId::Antigravity,
            Ok(make_fetched(Some(SafeQuotaSummaryFallback {
                reason: QuotaSummaryFallbackReason::EmptyGroups,
                status: None,
                has_project: false,
            }))),
            now,
        ));
        let no_status_json = serde_json::to_string(&no_status).unwrap();
        assert!(no_status_json.contains(
            r#""summaryFallback":{"reason":"emptyGroups","hasProject":false}"#
        ));

        let mut cache = ProviderLastGoodCache::default();
        let slot: AccountSlot = ("antigravity".to_string(), None);
        let binding = ProviderCacheBinding::primary(AccountScope::for_test("summary-fallback-cache"));
        cache.replace(&slot, binding.clone(), with_fb);
        let cached = cache.clean_for(&slot, &binding).unwrap();
        assert_eq!(cached.summary_fallback, None);
    }
}
