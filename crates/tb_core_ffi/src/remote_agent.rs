//! The embedded remote-usage agent (`syrtis-agent`): one `Agent` per process,
//! its management operations, and the copy of the app's pricing files into
//! the agent's pricing directory.
//!
//! Nothing about pairing, grants, authorization, transport, caches or
//! uninstall is computed here. Management operations that exist as frozen
//! control commands (offer create and cancel, pending list, approve, reject,
//! revoke, listen configure) go through `control::Client` against the agent's
//! own socket, with the control token read from the state store and held only
//! in memory for that call. The only direct calls are
//! `Runtime::enable_sharing` / `disable_sharing` / `remove_peer`,
//! `Agent::approve_scope`, the receiver's `PairingClient`, `PeerStore` and
//! `security::parse_pair_url` (the destination preview), and one `set_listen_config` that
//! writes the node label back with the host and port the listen command just
//! stored (the frozen listen command carries no label).
//!
//! Errors are fixed class strings: never a path, a token, a Pair URL or an
//! address. The FFI entry points in `lib.rs` wrap one process-wide
//! [`RemoteAgent`]; tests build their own instances.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::c_char,
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    },
    thread,
    time::Duration,
};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use syrtis_agent::{
    agent::{Agent, AgentConfig, AgentError, ScannerSettings},
    cache_store::CachedBody,
    control::{self, Client, Command, ControlError},
    noise::StaticKey,
    pairing::{ClaimAttempts, Claimed, ClientError, Clock, GrantStatus, PairingClient, PeerCode},
    peer_store::{decode_peers, PeerRecord, PeerState, PEERS_FILE, PEERS_FILE_MAX_BYTES},
    report_peer::{FetchError, Fetched, ReportQuery},
    runtime::{Options, PullError, RuntimeError},
    secure_fs::{SecureRoot, StorageError},
    security::{
        clock_status, decode_fixed_hex, hex_encode, pair_url, parse_pair_url, GrantState,
        MemoryLedger, SecurityError,
    },
    source::owner_inputs_sha256,
    state_store::{
        decode_state, Secret32, StoredState, NODE_LABEL_MAX_BYTES, STATE_FILE, STATE_FILE_MAX_BYTES,
    },
};

pub(crate) type Reply = Result<Value, String>;

/// The engine's pricing files (`RemotePricingSnapshot::from_cache_root`).
pub(crate) const PRICING_FILES: [&str; 2] = ["pricing-litellm.json", "pricing-openrouter.json"];
/// The monitor period: how often the scan inputs are recomputed (a changed
/// digest restarts the agent) and a newer app pricing file is copied again.
/// Neither the app's pricing refresh nor a hand edit of the tokscale
/// `settings.json` has an FFI event to hook, so both are polled.
pub(crate) const PRICING_PERIOD: Duration = Duration::from_secs(300);
/// The secure root below an override home. Short on purpose: the frozen
/// suffix below a `/tmp` or `.build` home overflows the 104-byte `sun_path`
/// of the control socket.
pub(crate) const OVERRIDE_SUFFIX: &[&str] = &["a"];
/// How long a (re)start waits for the previous owner lock to be released.
const BUSY_RETRIES: u32 = 100;
const BUSY_PAUSE: Duration = Duration::from_millis(20);

/// Everything an agent is started with.
pub(crate) struct Inputs {
    pub home: PathBuf,
    pub state_suffix: &'static [&'static str],
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub settings: ScannerSettings,
    /// The app's pricing cache directory (the copy source).
    pub pricing_source: PathBuf,
    pub pricing_period: Duration,
    pub clock: Arc<dyn Clock>,
}

/// Builds the inputs from their sources, now. The same function serves the
/// start call and every monitor period, so both read the inputs the same
/// way. A restart builds them under the [`RemoteAgent`] write lock, so an
/// older snapshot cannot be applied after a newer one.
pub(crate) type MakeInputs = Arc<dyn Fn() -> Result<Inputs, String> + Send + Sync>;

struct Running {
    agent: Agent,
    inputs: Inputs,
    digest: String,
    /// Replaced by a start with unchanged inputs, which holds only the read
    /// lock.
    make: Mutex<MakeInputs>,
    /// Process-wide start counter; a restart gets a new one. Tests read it
    /// to tell a restart from a no-op.
    #[cfg(test)]
    epoch: u64,
}

#[derive(Default)]
struct Claims {
    next: u64,
    open: BTreeMap<u64, Claimed>,
    /// Kept for the life of the process: `PairingClient::claim` needs the
    /// attempts of earlier calls for the same offer.
    attempts: ClaimAttempts,
}

/// One embedded agent, the receiver's claims in progress, and the monitor
/// thread (started with the first agent, ended when this is dropped).
#[derive(Default)]
pub(crate) struct RemoteAgent {
    /// Read: every call that uses the running agent, including a producer
    /// pull for `remote_pages`, which holds it for the whole fetch. Write:
    /// only what replaces or removes the agent (a start or monitor period
    /// whose inputs changed, `stop`). A pull begun on one agent therefore ends
    /// before that agent is replaced, so it never writes into the next one;
    /// the cost is that a restart or stop waits for an in-flight fetch (at
    /// most `FETCH_DEADLINE`), and calls made while it waits queue behind it.
    running: RwLock<Option<Running>>,
    /// Serializes `listen_configure`, which sends the frozen listen command,
    /// reads the stored address back and writes it again with the label.
    /// Under the shared `running` lock two such calls could interleave and
    /// leave the stored address different from the bound one. A separate
    /// mutex, so the call does not wait behind a producer pull.
    configuring: Mutex<()>,
    claims: Mutex<Claims>,
    monitor: AtomicBool,
    /// Unix seconds of the last fresh pull, by producer and query
    /// ([`last_success_key`]). This process only: after a restart of the
    /// process a cached body has no known age.
    last_success: Mutex<HashMap<String, i64>>,
    /// Test seam: the next monitor spawn fails as if the OS refused a thread.
    #[cfg(test)]
    fail_monitor_spawn: AtomicBool,
    /// Test seam: runs inside `listen_configure` after the stored address is
    /// read and before it is written back, the window the `configuring` lock
    /// closes.
    #[cfg(test)]
    listen_pause: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Test seam: runs after every `Runtime::pull` in [`Self::pull_peer`]
    /// (counts the pulls; can revoke the grant between a code-2 refusal and
    /// its Grant status).
    #[cfg(test)]
    pub(crate) after_pull: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// The process's agent, behind the `tb_remote_*` entry points.
pub(crate) static AGENT: LazyLock<Arc<RemoteAgent>> = LazyLock::new(Default::default);

/// An entry point body: the existing `guarded` boundary, with any panic
/// inside the agent answered by the fixed class `panic` (no panic text,
/// which `guarded` would put into `err` and Swift would log).
pub(crate) fn ffi(name: &str, body: impl FnOnce() -> Reply) -> *mut c_char {
    crate::guarded(name, || {
        crate::envelope(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(body))
                .unwrap_or_else(|_| Err("panic".into())),
        )
    })
}

#[cfg(test)]
use std::sync::atomic::AtomicU64;
#[cfg(test)]
static EPOCH: AtomicU64 = AtomicU64::new(0);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

/// The running agent already serves these inputs: the same root and the same
/// owner-inputs digest.
fn unchanged(current: &Running, inputs: &Inputs) -> bool {
    current.inputs.home == inputs.home
        && current.inputs.state_suffix == inputs.state_suffix
        && digest_for(inputs, current.agent.source().source_cache_dir()).as_deref()
            == Some(current.digest.as_str())
}

/// Makes `running` an agent over the inputs `make` builds now. Running with
/// the same home and the same owner-inputs digest: kept (with `make` as its
/// source from now on). Otherwise the old agent is stopped and one is started
/// over the new inputs, so a scan input the owner removed is no longer
/// shared (the new digest has no approved scope until the owner approves it
/// again). An error from `make` leaves `running` as it was; an error after
/// that leaves it empty.
fn ensure(running: &mut Option<Running>, make: MakeInputs) -> Result<(), String> {
    let inputs = make()?;
    if let Some(current) = running.as_mut() {
        if unchanged(current, &inputs) {
            *lock(&current.make) = make;
            return Ok(());
        }
    }
    // Drop (stop) the old agent before the new one takes the owner lock.
    *running = None;
    let agent = start_agent(&inputs)?;
    let digest = digest_for(&inputs, agent.source().source_cache_dir())
        .ok_or_else(|| "invalid".to_string())?;
    sync_pricing(&inputs.pricing_source, agent.pricing_dir());
    *running = Some(Running {
        agent,
        inputs,
        digest,
        make: Mutex::new(make),
        #[cfg(test)]
        epoch: EPOCH.fetch_add(1, Ordering::Relaxed) + 1,
    });
    Ok(())
}

impl RemoteAgent {
    /// Starts the agent over the inputs `make` builds (see [`ensure`]), then
    /// the monitor if it does not run yet. Returns the status.
    pub(crate) fn start(self: &Arc<Self>, make: MakeInputs) -> Reply {
        // Unchanged inputs need no restart: answered under the read lock, so
        // a repeated start does not wait behind an in-flight pull. A running
        // agent always has its monitor (a start that cannot spawn one stops
        // the agent it started). Inputs that cannot be built any more stop
        // the running agent, as `tick` does: an error caused by the inputs
        // leaves no agent running. An error from reading the status below is
        // not about the inputs and leaves the agent as it was.
        let inputs_failed = {
            let running = read(&self.running);
            match running.as_ref() {
                Some(current) => match make() {
                    Ok(inputs) if unchanged(current, &inputs) => {
                        *lock(&current.make) = make;
                        return status_of(current);
                    }
                    Ok(_) => None,
                    Err(error) => Some(error),
                },
                None => None,
            }
        };
        if let Some(error) = inputs_failed {
            // The old agent is dropped outside the write guard, as in `stop`.
            let old = write(&self.running).take();
            drop(old);
            return Err(error);
        }
        let mut running = write(&self.running);
        if let Err(error) = ensure(&mut running, make) {
            // `make` failed (the agent is still there) or the new agent could
            // not start (nothing is): either way none is left running.
            let old = running.take();
            drop(running);
            drop(old);
            return Err(error);
        }
        let current = running.as_ref().ok_or("internal")?;
        let period = current.inputs.pricing_period;
        let status = status_of(current);
        // Without the monitor a later input change would never be applied,
        // so an agent without one is not left running. The lock stays held
        // until the monitor has started or failed, so a failure stops the
        // agent this call started and not one a concurrent start put there.
        // The monitor sleeps a period before its first tick, so it does not
        // wait on this lock.
        if self.spawn_monitor(period).is_err() {
            *running = None;
            return Err("internal".into());
        }
        status
    }

    /// One thread per `RemoteAgent`, holding it weakly: each period it runs
    /// [`tick`](Self::tick); once the `RemoteAgent` is gone it ends. Already
    /// running: `Ok`. The thread could not be spawned: `Err`, and the next
    /// start tries again.
    fn spawn_monitor(self: &Arc<Self>, period: Duration) -> Result<(), ()> {
        if self.monitor.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        #[cfg(test)]
        if self.fail_monitor_spawn.swap(false, Ordering::SeqCst) {
            self.monitor.store(false, Ordering::SeqCst);
            return Err(());
        }
        let agent = Arc::downgrade(self);
        let spawned = thread::Builder::new()
            .name("tb-remote-monitor".into())
            .spawn(move || loop {
                thread::sleep(period);
                match agent.upgrade() {
                    // A panicking period must not end the monitor: the agent
                    // would keep sharing under its old scope for good.
                    Some(agent) => {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            agent.tick()
                        }));
                    }
                    None => break,
                }
            });
        if spawned.is_err() {
            self.monitor.store(false, Ordering::SeqCst);
            return Err(());
        }
        Ok(())
    }

    /// One monitor period: the scope re-check, then the pricing copy. Only a
    /// changed (or unreadable) input takes the write lock; an unchanged one
    /// is checked under the read lock, beside any pull in flight.
    fn tick(&self) {
        let restart = {
            let running = read(&self.running);
            let Some(current) = running.as_ref() else {
                return;
            };
            let make = Arc::clone(&lock(&current.make));
            match make() {
                Ok(inputs) if unchanged(current, &inputs) => {
                    sync_pricing(&current.inputs.pricing_source, current.agent.pricing_dir());
                    false
                }
                _ => true,
            }
        };
        if restart {
            let mut running = write(&self.running);
            recheck(&mut running);
            if let Some(current) = running.as_ref() {
                sync_pricing(&current.inputs.pricing_source, current.agent.pricing_dir());
            }
        }
    }

    /// `Runtime::stop` (by dropping the agent). Stopped already: the same
    /// answer.
    pub(crate) fn stop(&self) -> Reply {
        let old = write(&self.running).take();
        drop(old);
        Ok(json!({"running": false}))
    }

    /// Control `status` (its `scopeApproved` is the agent's own
    /// `Agent::scope_approved`, through the control server's provider) plus
    /// `running`, `listening` and the identity's short fingerprint;
    /// `{"running":false}` when stopped.
    pub(crate) fn status(&self) -> Reply {
        match read(&self.running).as_ref() {
            Some(current) => status_of(current),
            None => Ok(json!({"running": false})),
        }
    }

    /// `Runtime::enable_sharing` / `disable_sharing` only. Errors: the enable
    /// gate's `Busy` is `busy`; enabling while on is `invalid`; disabling with
    /// nothing to end is `ok`.
    pub(crate) fn sharing_set(&self, enabled: bool) -> Reply {
        self.with(|current| {
            let runtime = current.agent.runtime();
            let result = if enabled {
                runtime.enable_sharing()
            } else {
                runtime.disable_sharing()
            };
            result.map(|()| Value::Null).map_err(storage_class)
        })
    }

    /// The frozen `listenConfigure`, then the node label written with the
    /// host and port that command stored. Returns the status.
    ///
    /// The agent refuses a changed label that fails `valid_node_label` (after
    /// its own NFC step, which this crate cannot repeat: `unicode-normalization`
    /// is not a direct dependency). That refusal would come at the second step,
    /// after the address had already moved, so a changed label is first
    /// written alone, with the stored host and port: the agent's own check,
    /// before anything else changes. If the address step then fails, the old
    /// label is put back.
    pub(crate) fn listen_configure(&self, host: &str, port: u16, label: Option<String>) -> Reply {
        if label
            .as_ref()
            .is_some_and(|label| label.len() > NODE_LABEL_MAX_BYTES)
        {
            return Err("invalid".into());
        }
        let _one_at_a_time = self
            .configuring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.with(|current| {
            let store = current.agent.runtime().store();
            let before = store.state().map_err(storage_class)?.config;
            let changed = label != before.node_label;
            if changed {
                store
                    .set_listen_config(before.bind_host.clone(), before.bind_port, label.clone())
                    .map_err(storage_class)?;
            }
            if let Err(error) = call(
                current,
                control::LISTEN_CONFIGURE,
                json!({"bindHost": host, "bindPort": port}),
            ) {
                if changed {
                    // Best effort: the old label may itself predate the rule.
                    let _ = store.set_listen_config(
                        before.bind_host,
                        before.bind_port,
                        before.node_label,
                    );
                }
                return Err(error);
            }
            let config = store.state().map_err(storage_class)?.config;
            #[cfg(test)]
            {
                let pause = lock(&self.listen_pause).clone();
                if let Some(pause) = pause {
                    pause();
                }
            }
            store
                .set_listen_config(config.bind_host, config.bind_port, label)
                .map_err(storage_class)?;
            status_of(current)
        })
    }

    /// What the running agent scans, from the inputs it was started with, and
    /// their `ownerInputsSha256`. `envRoots` lists the per-client root
    /// variables set in this process: the local pages follow them, the
    /// shared source does not.
    pub(crate) fn scope_disclosure(&self) -> Reply {
        self.with(|current| {
            let inputs = &current.inputs;
            let text = |path: &Path| path.to_string_lossy().into_owned();
            let map = |paths: &std::collections::BTreeMap<String, Vec<PathBuf>>| {
                paths
                    .iter()
                    .map(|(client, paths)| {
                        (client.clone(), paths.iter().map(|p| text(p)).collect::<Vec<_>>())
                    })
                    .collect::<BTreeMap<_, _>>()
            };
            let env_roots = env_roots();
            Ok(json!({
                "home": text(&inputs.home),
                "configDir": text(&inputs.config_dir),
                "dataDir": text(&inputs.data_dir),
                "extraScanPaths": map(&inputs.settings.extra_scan_paths),
                "excludedScanPaths": map(&inputs.settings.excluded_scan_paths),
                "opencodeDbPaths": inputs.settings.opencode_db_paths.iter().map(|p| text(p)).collect::<Vec<_>>(),
                "clients": tokscale_core::ClientId::iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                "ownerInputsSha256": current.digest,
                "envRootsSet": !env_roots.is_empty(),
                "envRoots": env_roots,
            }))
        })
    }

    /// Owner consent to the disclosed scope: refused (`invalid`, nothing
    /// written) unless `owner_inputs_sha256` is the running agent's digest,
    /// so the consent binds to what the owner was shown.
    pub(crate) fn scope_approve(&self, owner_inputs_sha256: &str) -> Reply {
        self.with(|current| {
            if owner_inputs_sha256 != current.digest {
                return Err("invalid".into());
            }
            current
                .agent
                .approve_scope()
                .map(|()| Value::Null)
                .map_err(storage_class)
        })
    }

    /// The frozen `offerCreate`: `{expiresAt, offerId, pairUrl}`.
    pub(crate) fn offer_create(&self, ttl_seconds: i64) -> Reply {
        self.with(|current| {
            call(
                current,
                control::OFFER_CREATE,
                json!({"ttlSeconds": ttl_seconds}),
            )
        })
    }

    pub(crate) fn offer_cancel(&self, offer_id: &str) -> Reply {
        self.with(|current| call(current, control::OFFER_CANCEL, json!({"offerId": offer_id})))
    }

    /// The frozen `pendingList`: `[{expiresAt, pendingId, sasCode}]`.
    pub(crate) fn pending_list(&self) -> Reply {
        self.with(|current| call(current, control::PENDING_LIST, json!({})))
    }

    /// The frozen `approve` or `reject`.
    pub(crate) fn decide(&self, approve: bool, pending_id: &str, sas_generation: i64) -> Reply {
        let id = if approve {
            control::APPROVE
        } else {
            control::REJECT
        };
        self.with(|current| {
            call(
                current,
                id,
                json!({"pendingId": pending_id, "sasGeneration": sas_generation}),
            )
        })
    }

    /// The producer's grants, read from the state store.
    pub(crate) fn grants(&self) -> Reply {
        self.with(|current| {
            let state = current
                .agent
                .runtime()
                .store()
                .state()
                .map_err(storage_class)?;
            Ok(Value::Array(
                state
                    .reference
                    .grants
                    .iter()
                    .map(|grant| {
                        json!({
                            "grantId": hex_encode(&grant.grant_id),
                            "peerFingerprint": fingerprint(&grant.initiator_static),
                            "createdAt": grant.created_at_ms,
                            "expiresAt": grant.expires_at_ms,
                            // A stored `Active` grant stops authorizing when
                            // a scope approval moves the generation and
                            // raises the deny floor (`security::authorize`);
                            // the record itself is not rewritten. Listed as
                            // `active` it would show a device that can no
                            // longer read as one that can.
                            "state": match grant.state {
                                GrantState::Active
                                    if grant.auth_epoch <= state.reference.deny_floor
                                        || grant.source_scope_generation
                                            != state.reference.source_scope_generation =>
                                {
                                    "superseded"
                                }
                                GrantState::Active => "active",
                                GrantState::Revoked => "revoked",
                                GrantState::Expired => "expired",
                            },
                        })
                    })
                    .collect(),
            ))
        })
    }

    /// The frozen `revoke`.
    pub(crate) fn revoke(&self, grant_id: &str) -> Reply {
        self.with(|current| call(current, control::REVOKE, json!({"grantId": grant_id})))
    }

    /// Receiver: Pair claim. Returns a handle for [`pair_poll`] and the SAS
    /// to compare with the producer's. The URL is never kept or formatted.
    pub(crate) fn pair_claim(&self, pair_url: &str) -> Reply {
        let (identity, now_ms, clock) = self.with(|current| {
            let state = current
                .agent
                .runtime()
                .store()
                .state()
                .map_err(storage_class)?;
            let identity = StaticKey::from_state(&state).map_err(storage_class)?;
            let now_ms = effective_now_ms(current, &state)?;
            Ok((identity, now_ms, Arc::clone(&current.inputs.clock)))
        })?;
        let ledger = MemoryLedger::default();
        let client = PairingClient {
            identity: &identity,
            ledger: &ledger,
            clock: &*clock,
        };
        let mut claims = lock(&self.claims);
        let claimed = client
            .claim(pair_url, now_ms, &mut claims.attempts)
            .map_err(client_class)?;
        claims.next += 1;
        let handle = claims.next;
        let reply = json!({
            "handle": handle,
            "sas": claimed.sas,
            "expiresAt": claimed.expires_at_ms,
            "producerFingerprint": fingerprint(&claimed.responder_static),
        });
        claims.open.insert(handle, claimed);
        Ok(reply)
    }

    /// Receiver: where a Pair URL would connect, `{host, port}`, so the
    /// owner sees it before [`pair_claim`] connects. The same effective now
    /// and the same frozen `parse_pair_url` as the claim; no connection, and
    /// the URL and the offer (which holds the secret) are neither kept,
    /// formatted nor logged.
    pub(crate) fn pair_destination(&self, pair_url: &str) -> Reply {
        let now_ms = self.with(|current| {
            let state = current
                .agent
                .runtime()
                .store()
                .state()
                .map_err(storage_class)?;
            effective_now_ms(current, &state)
        })?;
        let offer = parse_pair_url(pair_url, now_ms).map_err(|error| match error {
            SecurityError::Expired => "expired",
            _ => "invalidOffer",
        })?;
        Ok(json!({"host": offer.host, "port": offer.port}))
    }

    /// Receiver: the same Pair URL with its host forced to `127.0.0.1` and its
    /// port set to `local_port` (1024..=65535), `{pairUrl}`. Parsed with the
    /// claim's effective now and re-encoded by the agent's own `pair_url`, so
    /// the result passes `parse_pair_url`'s verbatim re-encode check; every
    /// other field is carried over unchanged. No connection; the URL and the
    /// offer (which holds the secret) are neither kept, formatted nor logged.
    pub(crate) fn pair_url_rehost(&self, pair_url_text: &str, local_port: i64) -> Reply {
        let port = u16::try_from(local_port)
            .ok()
            .filter(|port| *port >= 1024)
            .ok_or("invalid")?;
        let now_ms = self.with(|current| {
            let state = current
                .agent
                .runtime()
                .store()
                .state()
                .map_err(storage_class)?;
            effective_now_ms(current, &state)
        })?;
        let mut offer = parse_pair_url(pair_url_text, now_ms).map_err(|error| match error {
            SecurityError::Expired => "expired",
            _ => "invalidOffer",
        })?;
        offer.host = "127.0.0.1".into();
        offer.port = port;
        let rewritten = pair_url(&offer).map_err(|_| "invalidOffer")?;
        Ok(json!({"pairUrl": rewritten}))
    }

    /// Receiver: waits (blocking, up to the frozen poll window) for the
    /// producer's approval; on success the producer is written to
    /// `peers.json`. The handle ends with any answer.
    pub(crate) fn pair_poll(&self, handle: u64) -> Reply {
        let claimed = lock(&self.claims)
            .open
            .get(&handle)
            .cloned()
            .ok_or("invalid")?;
        let (identity, clock) = self.with(|current| {
            let state = current
                .agent
                .runtime()
                .store()
                .state()
                .map_err(storage_class)?;
            let identity = StaticKey::from_state(&state).map_err(storage_class)?;
            Ok((identity, Arc::clone(&current.inputs.clock)))
        })?;
        let ledger = MemoryLedger::default();
        let client = PairingClient {
            identity: &identity,
            ledger: &ledger,
            clock: &*clock,
        };
        // No lock is held while this waits.
        let result = client.poll(&claimed);
        lock(&self.claims).open.remove(&handle);
        let confirmed = result.map_err(client_class)?;
        self.with(|current| {
            // The agent may have been restarted on another home while this
            // waited: the grant belongs to the identity that claimed it, and
            // goes into no other agent's peer store.
            let identity = current
                .agent
                .runtime()
                .store()
                .state()
                .and_then(|state| state.identity_public())
                .map_err(storage_class)?;
            if identity != confirmed.initiator_static {
                return Err("identityChanged".into());
            }
            let now_ms = current
                .inputs
                .clock
                .os_now_seconds()
                .map_err(storage_class)?
                .saturating_mul(1_000);
            current
                .agent
                .runtime()
                .peers()
                .upsert(PeerRecord::from_confirmed(&confirmed, None, now_ms))
                .map_err(storage_class)?;
            Ok(json!({
                "producerStatic": hex_encode(&confirmed.responder_static),
                "fingerprint": fingerprint(&confirmed.responder_static),
                "expiresAt": confirmed.expires_at_ms,
            }))
        })
    }

    /// Receiver: the paired producers.
    pub(crate) fn peers(&self) -> Reply {
        self.with(|current| {
            let peers = current
                .agent
                .runtime()
                .peers()
                .peers()
                .map_err(storage_class)?;
            Ok(Value::Array(
                peers
                    .iter()
                    .map(|peer| {
                        json!({
                            "producerStatic": hex_encode(&peer.responder_static),
                            "fingerprint": fingerprint(&peer.responder_static),
                            "nodeLabel": peer.node_label,
                            "host": peer.host,
                            "port": peer.port,
                            "createdAt": peer.created_at_ms,
                            "expiresAt": peer.expires_at_ms,
                            "state": match peer.state {
                                PeerState::Active => "active",
                                PeerState::Revoked => "revoked",
                                PeerState::Expired => "expired",
                            },
                        })
                    })
                    .collect(),
            ))
        })
    }

    /// Receiver: forgets one producer (`producerStatic`, 64 lowercase hex)
    /// and deletes its receiver cache entries (`Runtime::remove_peer`).
    pub(crate) fn peer_remove(&self, producer_static: &str) -> Reply {
        let key = decode_fixed_hex::<32>(producer_static).map_err(|_| "invalid")?;
        self.with(|current| {
            current
                .agent
                .runtime()
                .remove_peer(&key)
                .map(|()| Value::Null)
                .map_err(storage_class)
        })
    }

    fn with<T>(&self, body: impl FnOnce(&Running) -> Result<T, String>) -> Result<T, String> {
        match read(&self.running).as_ref() {
            Some(current) => body(current),
            None => Err("notRunning".into()),
        }
    }

    // ------------------------------------------- for `remote_pages` ---

    /// Receiver: every record of `peers.json`. `notRunning`, or the storage
    /// class when the file cannot be read.
    pub(crate) fn peer_records(&self) -> Result<Vec<PeerRecord>, String> {
        self.with(|current| {
            current
                .agent
                .runtime()
                .peers()
                .peers()
                .map_err(storage_class)
        })
    }

    /// `Runtime::pull` of one producer, under the agent's read lock for the
    /// whole fetch: other calls go on beside it, and a restart (write lock)
    /// waits until it ends, so it never writes into a newer agent. A fresh
    /// pull stamps [`last_success_at`]. A refusal with error code 2
    /// (`CheckGrantStatus`) asks Grant status once and stores the answer
    /// ([`check_grant`]). Only when that answer was `active` and stored
    /// (`PeerStore::update_grant` succeeded) is the pull retried, once, with
    /// the refreshed record, under the same read lock; the retry's result is
    /// returned, a second code 2 included, as is. A code-2 refusal takes no
    /// token from the producer's per-grant limit (`spec/report-peer-v1.md`,
    /// "Limits"), so the retry is not refused as `busy` for it. Since DR-3a
    /// every approval that revokes renumbers the other devices' grants, so
    /// without the retry each of them showed "stopped" until the next poll.
    /// `None`: no agent runs.
    pub(crate) fn pull_peer(
        &self,
        producer: &[u8; 32],
        query: &ReportQuery,
    ) -> Option<Result<Fetched, PullError>> {
        let running = read(&self.running);
        let current = running.as_ref()?;
        let runtime = current.agent.runtime();
        let pull = || {
            let result = runtime.pull(producer, query);
            #[cfg(test)]
            {
                let hook = lock(&self.after_pull).clone();
                if let Some(hook) = hook {
                    hook();
                }
            }
            result
        };
        let mut result = pull();
        if matches!(result, Err(PullError::Fetch(FetchError::CheckGrantStatus)))
            && check_grant(current, producer)
        {
            result = pull();
        }
        if result.is_ok() {
            if let Ok(now) = current.inputs.clock.os_now_seconds() {
                lock(&self.last_success).insert(last_success_key(producer, query), now);
            }
        }
        Some(result)
    }

    /// `Runtime::last_good` of one producer; `None` for no agent, no body or
    /// a storage error.
    pub(crate) fn last_good_peer(
        &self,
        producer: &[u8; 32],
        query: &ReportQuery,
    ) -> Option<CachedBody> {
        let running = read(&self.running);
        let current = running.as_ref()?;
        current
            .agent
            .runtime()
            .last_good(producer, query)
            .ok()
            .flatten()
    }

    /// Test access to the running agent (its peer store and identity).
    #[cfg(test)]
    pub(crate) fn with_agent<T>(&self, body: impl FnOnce(&Agent) -> T) -> Option<T> {
        read(&self.running)
            .as_ref()
            .map(|current| body(&current.agent))
    }

    /// `Runtime::ever_answered`: the producer ever gave this receiver a body
    /// (`false` too when no agent runs).
    pub(crate) fn ever_answered(&self, producer: &[u8; 32]) -> bool {
        read(&self.running)
            .as_ref()
            .is_some_and(|current| current.agent.runtime().ever_answered(producer))
    }

    /// The Unix seconds of the last fresh [`pull_peer`] of this query from
    /// this producer in this process.
    pub(crate) fn last_success_at(&self, producer: &[u8; 32], query: &ReportQuery) -> Option<i64> {
        lock(&self.last_success)
            .get(&last_success_key(producer, query))
            .copied()
    }
}

fn last_success_key(producer: &[u8; 32], query: &ReportQuery) -> String {
    format!(
        "{}\0{}\0{}\0{}\0{}\0{}",
        hex_encode(producer),
        u16::from(query.endpoint),
        query.start_date,
        query.end_date_exclusive,
        query.timezone,
        query.clients.join("\0")
    )
}

/// Deferred item (4): one Grant status request for the producer's record,
/// built from that record (host, port, responder static), and the answer
/// stored. Any failure changes nothing. True only when the answer was
/// `active` and `update_grant` stored it: the record now carries the
/// grant's current `authEpoch`, so a pull is worth retrying.
fn check_grant(current: &Running, producer: &[u8; 32]) -> bool {
    let runtime = current.agent.runtime();
    let Some(record) = runtime.peers().peers().ok().and_then(|peers| {
        peers
            .into_iter()
            .find(|peer| peer.responder_static == *producer)
    }) else {
        return false;
    };
    let Ok(identity) = runtime
        .store()
        .state()
        .and_then(|state| StaticKey::from_state(&state))
    else {
        return false;
    };
    let ledger = MemoryLedger::default();
    let client = PairingClient {
        identity: &identity,
        ledger: &ledger,
        clock: &*current.inputs.clock,
    };
    // Grant status reads only the host, port and responder static.
    let claimed = Claimed {
        offer_id: [0; 16],
        responder_static: record.responder_static,
        host: record.host.clone(),
        port: record.port,
        pending_id: record.pending_id,
        sas: String::new(),
        expires_at_ms: record.expires_at_ms,
        claimed_at: Duration::ZERO,
    };
    let Ok(answer) = client.grant_status(&claimed, record.grant_id) else {
        return false;
    };
    let peers = runtime.peers();
    match answer.state {
        GrantStatus::Revoked => {
            let _ = peers.set_state(producer, &record.grant_id, PeerState::Revoked);
            false
        }
        GrantStatus::Expired => {
            let _ = peers.set_state(producer, &record.grant_id, PeerState::Expired);
            false
        }
        GrantStatus::Active => peers
            .update_grant(
                producer,
                &record.grant_id,
                answer.auth_epoch,
                answer.source_scope_generation,
                answer.expires_at_ms,
            )
            .is_ok(),
    }
}

fn start_agent(inputs: &Inputs) -> Result<Agent, String> {
    let mut config = AgentConfig::new(
        inputs.home.clone(),
        inputs.config_dir.clone(),
        inputs.data_dir.clone(),
        inputs.settings.clone(),
    );
    config.state_suffix = inputs.state_suffix;
    config.options = Options {
        clock: Arc::clone(&inputs.clock),
        ..Options::default()
    };
    let mut tries = 0;
    loop {
        match Agent::start(config.clone()) {
            Ok(agent) => return Ok(agent),
            // A just-dropped agent can hold the owner lock for a moment.
            Err(AgentError::Storage(StorageError::Busy))
            | Err(AgentError::Runtime(RuntimeError::Store(StorageError::Busy)))
                if tries < BUSY_RETRIES =>
            {
                tries += 1;
                thread::sleep(BUSY_PAUSE);
            }
            Err(error) => return Err(agent_class(error)),
        }
    }
}

fn digest_for(inputs: &Inputs, source_cache_dir: &Path) -> Option<String> {
    owner_inputs_sha256(
        &inputs.home,
        &inputs.config_dir,
        &inputs.data_dir,
        source_cache_dir,
        &inputs.settings,
    )
}

fn status_of(current: &Running) -> Reply {
    let mut data = call(current, control::STATUS, json!({}))?;
    let runtime = current.agent.runtime();
    let identity = runtime
        .store()
        .state()
        .and_then(|state| state.identity_public())
        .map_err(storage_class)?;
    let object = data.as_object_mut().ok_or("internal")?;
    object.insert("running".into(), Value::Bool(true));
    object.insert(
        "listening".into(),
        Value::Bool(runtime.listener_addr().is_some()),
    );
    object.insert(
        "identityFingerprint".into(),
        Value::String(fingerprint(&identity)),
    );
    Ok(data)
}

/// One frozen control command over the agent's own socket. The token is read
/// from the state store for this call and dropped with the client.
fn call(current: &Running, id: u16, body: Value) -> Reply {
    let runtime = current.agent.runtime();
    let state = runtime.store().state().map_err(storage_class)?;
    let client = Client::new(
        Secret32::new(*state.control_token.expose()),
        runtime.socket_path().to_path_buf(),
    );
    let response = client.call(&Command { id, body }).map_err(control_class)?;
    if response.code == control::OK {
        Ok(response.data)
    } else {
        Err(code_class(response.code).into())
    }
}

/// First 8 bytes of SHA-256 of a static key, lowercase hex: for people to
/// compare, not an identifier.
fn fingerprint(key: &[u8; 32]) -> String {
    hex_encode(&Sha256::digest(key)[..8])
}

/// `{client, variable}` for each per-client root variable set (non-empty) in
/// this process.
fn env_roots() -> Vec<Value> {
    use tokscale_core::PathRoot;
    tokscale_core::ClientId::iter()
        .flat_map(|client| {
            let variables: Vec<&'static str> = match client.data().root {
                PathRoot::EnvVar { var, .. } => vec![var],
                PathRoot::ReasonixHome => vec!["REASONIX_STATE_HOME", "REASONIX_HOME"],
                PathRoot::XdgData => vec!["XDG_DATA_HOME"],
                PathRoot::Config => vec!["TOKSCALE_CONFIG_DIR"],
                PathRoot::Home => vec![],
            };
            variables
                .into_iter()
                .filter(|var| std::env::var_os(var).is_some_and(|value| !value.is_empty()))
                .map(move |var| json!({"client": client.as_str(), "variable": var}))
        })
        .collect()
}

/// The receiver's effective now in milliseconds: the OS clock, never below
/// the last accepted wall time in `state` (`clock_status`). Pair claim and
/// the destination preview read it the same way.
fn effective_now_ms(current: &Running, state: &StoredState) -> Result<i64, String> {
    let os_now = current
        .inputs
        .clock
        .os_now_seconds()
        .map_err(storage_class)?;
    let now = clock_status(os_now, state.reference.last_accepted_wall_unix_seconds());
    now.effective_now
        .checked_mul(1_000)
        .ok_or_else(|| "invalid".into())
}

fn storage_class(error: StorageError) -> String {
    match error {
        StorageError::Refused(SecurityError::Unauthorized) => "unauthorized",
        StorageError::Refused(SecurityError::Expired) => "expired",
        StorageError::Refused(_) => "invalid",
        StorageError::Busy => "busy",
        StorageError::UnsafeState => "unsafeState",
        _ => "internal",
    }
    .into()
}

fn agent_class(error: AgentError) -> String {
    match error {
        AgentError::Unsupported => "unsupported".into(),
        AgentError::Storage(error) | AgentError::Runtime(RuntimeError::Store(error)) => {
            storage_class(error)
        }
        AgentError::Runtime(RuntimeError::Control(error)) => control_class(error),
        AgentError::Runtime(RuntimeError::Thread) | AgentError::Install(_) => "internal".into(),
    }
}

fn control_class(error: ControlError) -> String {
    match error {
        ControlError::Unsupported => "unsupported",
        ControlError::PathTooLong => "pathTooLong",
        ControlError::UnsafeSocket => "unsafeSocket",
        _ => "control",
    }
    .into()
}

fn code_class(code: u16) -> &'static str {
    match code {
        control::INVALID => "invalid",
        control::UNAUTHORIZED => "unauthorized",
        control::EXPIRED => "expired",
        control::BUSY => "busy",
        control::UNSAFE_STATE => "unsafeState",
        _ => "internal",
    }
}

fn client_class(error: ClientError) -> String {
    match error {
        ClientError::SelfPairing => "selfPairing",
        ClientError::InvalidOffer => "invalidOffer",
        ClientError::OfferUnusable => "offerUnusable",
        ClientError::LostAttempt => "lostAttempt",
        ClientError::Code(PeerCode::Busy) => "busy",
        ClientError::Code(PeerCode::Invalid) => "invalid",
        ClientError::Code(PeerCode::Unauthorized) => "unauthorized",
        ClientError::Code(PeerCode::Incompatible) => "incompatible",
        ClientError::Code(PeerCode::Internal) => "internal",
        ClientError::Rejected => "rejected",
        ClientError::Expired => "expired",
        ClientError::Revoked => "revoked",
        ClientError::Aborted => "aborted",
        ClientError::PollLimit => "pollLimit",
        ClientError::Transport(_) => "transport",
    }
    .into()
}

/// The monitor's re-check: the running agent's own `make` again, exactly as
/// a start call. Same digest: nothing happens. Changed: restarted over the
/// new inputs. Inputs that cannot be built any more: stopped, so a scope
/// that can no longer be read is not served.
fn recheck(running: &mut Option<Running>) {
    let Some(make) = running
        .as_ref()
        .map(|current| Arc::clone(&lock(&current.make)))
    else {
        return;
    };
    if ensure(running, make).is_err() {
        *running = None;
    }
}

// ------------------------------------------------------------- pricing ---

/// Copies each pricing file whose source is newer than its copy (or has no
/// copy yet). A missing source is skipped; a failed copy is retried next
/// period.
fn sync_pricing(source: &Path, destination: &Path) {
    for name in PRICING_FILES {
        let Ok(modified) = fs::metadata(source.join(name)).and_then(|m| m.modified()) else {
            continue;
        };
        let stale = fs::metadata(destination.join(name))
            .and_then(|m| m.modified())
            .map_or(true, |copied| modified > copied);
        if stale {
            let _ = copy_atomic(&source.join(name), destination, name);
        }
    }
}

/// A `0600` temp file created exclusively in `directory`, synced, renamed
/// over `name`.
fn copy_atomic(source: &Path, directory: &Path, name: &str) -> std::io::Result<()> {
    let bytes = fs::read(source)?;
    let temp = directory.join(format!(".{name}.tmp"));
    let _ = fs::remove_file(&temp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&temp, directory.join(name))
}

// ---------------------------------------------------------- app inputs ---

/// Where the inputs come from: the scanner-settings context (registry,
/// OpenCode DBs, Cursor takeover), the pricing copy source, the monitor
/// period and the clock. The app passes [`Sources::app`]; tests pass
/// fixtures.
pub(crate) struct Sources {
    pub context: crate::LocalSourceContext,
    pub pricing_source: PathBuf,
    pub period: Duration,
    pub clock: Arc<dyn Clock>,
}

impl Sources {
    /// The app's own: `LocalSourceContext::current()` and the engine's
    /// pricing cache.
    pub(crate) fn app() -> Self {
        Self {
            context: crate::LocalSourceContext::current(),
            pricing_source: tokscale_core::pricing::cache::get_cache_dir(),
            period: PRICING_PERIOD,
            clock: Arc::new(syrtis_agent::pairing::SystemClock),
        }
    }
}

/// The app's [`MakeInputs`] for `tb_remote_start`.
pub(crate) fn app_make_inputs(home_override: Option<PathBuf>) -> MakeInputs {
    let sources = Sources::app();
    Arc::new(move || inputs_from(home_override.as_deref(), &sources))
}

/// The inputs from `sources`, read now: the home and its config and data
/// directories, `context.scanner_settings()`, and the pricing source.
/// `home_override` `None` is the directory-service home and the frozen root;
/// a test build refuses it (`homeRequired`), so no test opens the real root.
///
/// The config and data directories are `home/.config` and
/// `home/.local/share` in both branches, from
/// `syrtis_agent::cli::default_dirs` (the standalone agent's own function, so
/// both assemblers compute the same owner inputs). They depend on the trusted
/// or override home alone, never on `$HOME` or another variable. The engine
/// takes the data dir as the XDG data root and `<config dir>/tokscale` as its
/// config root; `Library/Application Support` there missed every client the
/// local report finds under `.local/share` or `.config/tokscale` (DR-1e).
pub(crate) fn inputs_from(
    home_override: Option<&Path>,
    sources: &Sources,
) -> Result<Inputs, String> {
    let (home, state_suffix) = match home_override {
        Some(home) => {
            prepare_override_home(home)?;
            (home.to_path_buf(), OVERRIDE_SUFFIX)
        }
        None => product_roots()?,
    };
    let (config_dir, data_dir) = syrtis_agent::cli::default_dirs(&home);
    Ok(Inputs {
        home,
        state_suffix,
        config_dir,
        data_dir,
        settings: sources.context.scanner_settings(),
        pricing_source: sources.pricing_source.clone(),
        pricing_period: sources.period,
        clock: Arc::clone(&sources.clock),
    })
}

type Roots = (PathBuf, &'static [&'static str]);

#[cfg(not(test))]
fn product_roots() -> Result<Roots, String> {
    let home = syrtis_agent::secure_fs::trusted_home().map_err(storage_class)?;
    Ok((home, syrtis_agent::secure_fs::STATE_SUFFIX))
}

#[cfg(test)]
fn product_roots() -> Result<Roots, String> {
    Err("homeRequired".into())
}

/// RAII buffer wrapper that zeroes its bytes with volatile writes and a
/// compiler fence on drop, so transient `state.json` bytes (which contain
/// private identity key and control token material) do not linger in memory
/// along any exit path.
struct ZeroizingBytes<B: AsMut<[u8]> = Vec<u8>>(B);

impl<B: AsMut<[u8]>> ZeroizingBytes<B> {
    fn as_slice(&self) -> &[u8]
    where
        B: AsRef<[u8]>,
    {
        self.0.as_ref()
    }
}

impl<B: AsMut<[u8]>> Drop for ZeroizingBytes<B> {
    fn drop(&mut self) {
        for byte in self.0.as_mut() {
            // SAFETY: `byte` is a valid, initialized mutable reference within `self.0`.
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
    }
}

/// Read-only launch preflight deciding whether the embedded agent needs to
/// start automatically. Creates no directories, writes no files, and acquires
/// no locks.
///
/// Returns `Ok(false)` ONLY when:
/// - the override home or state root does not exist, OR
/// - `state.json` (if present) and `peers.json` (if present) pass strict
///   `SecureRoot::open_read_only` + canonical decoding and satisfy ALL of:
///   `sharing_enabled == false`, `bind_host.is_none()`, `grants.is_empty()`,
///   `offers.is_empty()`, `pending.is_empty()`, `terminal.is_empty()`, and
///   `peers.is_empty()`.
///
/// Every other condition (relative/non-directory/symlink/foreign-owned
/// override home, unsafe root, permission/ACL/symlink error, read error,
/// decode error, or any non-empty field) fails safe to `Ok(true)`.
///
/// In `#[cfg(test)]`, `home_override == None` still returns
/// `Err("homeRequired")` via `product_roots()` so tests never touch the real
/// user agent root.
pub(crate) fn needs_autostart(home_override: Option<&Path>) -> Result<bool, String> {
    let (home, state_suffix) = match home_override {
        Some(home) => {
            if !home.is_absolute() {
                return Ok(true);
            }
            let meta = match fs::symlink_metadata(home) {
                Ok(meta) => meta,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(_) => return Ok(true),
            };
            let uid = crate::cursor_desktop::current_uid();
            // `SecureRoot::open_read_only` opens `home` without `O_NOFOLLOW`,
            // so reject symlinks (dangling or pointing to a valid 0700 dir),
            // non-directories, foreign owners, and untrusted parents first.
            if !meta.is_dir() || meta.uid() != uid {
                return Ok(true);
            }
            let Some(parent) = home.parent() else {
                return Ok(true);
            };
            let Ok(parent_meta) = fs::metadata(parent) else {
                return Ok(true);
            };
            if !parent_meta.is_dir() || (parent_meta.uid() != uid && parent_meta.uid() != 0) {
                return Ok(true);
            }
            (home.to_path_buf(), OVERRIDE_SUFFIX)
        }
        None => match product_roots() {
            Ok(roots) => roots,
            #[cfg(test)]
            Err(error) => return Err(error),
            #[cfg(not(test))]
            Err(_) => return Ok(true),
        },
    };

    let root = match SecureRoot::open_read_only(&home, state_suffix) {
        Ok(Some(root)) => root,
        Ok(None) => return Ok(false),
        Err(_) => return Ok(true),
    };

    match root.read_file(STATE_FILE, STATE_FILE_MAX_BYTES) {
        Ok(Some(bytes)) => {
            let bytes = ZeroizingBytes(bytes);
            let Ok(state) = decode_state(bytes.as_slice()) else {
                return Ok(true);
            };
            if state.reference.sharing_enabled
                || state.config.bind_host.is_some()
                || !state.reference.grants.is_empty()
                || !state.reference.offers.is_empty()
                || !state.reference.pending.is_empty()
                || !state.reference.terminal.is_empty()
            {
                return Ok(true);
            }
        }
        Ok(None) => {}
        Err(_) => return Ok(true),
    }

    match root.read_file(PEERS_FILE, PEERS_FILE_MAX_BYTES) {
        Ok(Some(bytes)) => {
            let Ok(peers) = decode_peers(&bytes) else {
                return Ok(true);
            };
            if !peers.is_empty() {
                return Ok(true);
            }
        }
        Ok(None) => {}
        Err(_) => return Ok(true),
    }

    Ok(false)
}

// ------------------------------------------------------- override home ---

/// Creates a missing override home (and its parent) `0700`. The home must
/// then be a real directory (not a link) owned by this user, below a parent
/// owned by this user or root, so another local user cannot have planted
/// it. `SecureRoot::open_under` checks the rest.
pub(crate) fn prepare_override_home(home: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    let unsafe_state = || "unsafeState".to_string();
    if !home.is_absolute() {
        return Err("invalid".into());
    }
    let parent = home.parent().ok_or_else(|| "invalid".to_string())?;
    if !parent.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|_| unsafe_state())?;
    }
    let uid = crate::cursor_desktop::current_uid();
    let parent_meta = fs::metadata(parent).map_err(|_| unsafe_state())?;
    if !parent_meta.is_dir() || (parent_meta.uid() != uid && parent_meta.uid() != 0) {
        return Err(unsafe_state());
    }
    match fs::DirBuilder::new().mode(0o700).create(home) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(unsafe_state()),
    }
    let meta = fs::symlink_metadata(home).map_err(|_| unsafe_state())?;
    if !meta.is_dir() || meta.uid() != uid {
        return Err(unsafe_state());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Every agent here lives in a short temp home below `/tmp` that the test
    //! creates and removes by its exact path, so the control socket path fits
    //! `sun_path`. Nothing opens the real agent root (`inputs_from(None, _)`
    //! is `homeRequired` in a test build).
    //!
    //! Every input comes from the temp home or from fixtures the test writes.
    //! The direct tests build `Inputs` themselves. The tests that go through
    //! the app's own sources (`Sources::app`, `LocalSourceContext`) run in an
    //! env-cleared child process ([`in_child`]) whose `HOME` and
    //! `TOKSCALE_CONFIG_DIR` are inside a temp root, so the OpenCode
    //! `settings.json`, `OPENCODE_DB`, the Cursor and extra-root registries
    //! (empty in a new process) and the pricing cache are all fixtures.

    use super::*;
    use std::{
        ffi::{CStr, CString},
        net::{TcpListener, TcpStream},
        os::unix::fs::PermissionsExt,
        sync::atomic::{AtomicI64, AtomicUsize},
        time::{Instant, SystemTime, UNIX_EPOCH},
    };
    use syrtis_agent::report::Endpoint;

    /// Injected time from the real wall clock; `sleep` advances it, so the
    /// receiver's poll and the grant's rate tokens do not wait.
    struct TestClock {
        os: AtomicI64,
        mono: Mutex<Duration>,
    }

    impl TestClock {
        fn new() -> Arc<Self> {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            Arc::new(Self {
                os: AtomicI64::new(now as i64),
                mono: Mutex::new(Duration::ZERO),
            })
        }

        fn advance(&self, seconds: u64) {
            *lock(&self.mono) += Duration::from_secs(seconds);
            self.os.fetch_add(seconds as i64, Ordering::SeqCst);
        }
    }

    impl Clock for TestClock {
        fn monotonic(&self) -> Duration {
            *lock(&self.mono)
        }
        fn os_now_seconds(&self) -> Result<i64, StorageError> {
            Ok(self.os.load(Ordering::SeqCst))
        }
        fn sleep(&self, duration: Duration) {
            self.advance(duration.as_secs().max(1));
        }
    }

    /// A short temp home below the canonical `/tmp`; only it is removed.
    struct TempHome(PathBuf);

    impl TempHome {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = fs::canonicalize("/tmp").unwrap().join(format!(
                "sa3a-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            // Exclusive and 0700 from the start: an existing path (another
            // user's plant) fails the test instead of being written through.
            std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
                .create(&path)
                .unwrap();
            Self(path)
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const PERIOD: Duration = Duration::from_millis(100);

    fn inputs(home: &Path, clock: &Arc<TestClock>, settings: ScannerSettings) -> Inputs {
        inputs_with(home, Arc::clone(clock) as Arc<dyn Clock>, settings)
    }

    fn inputs_with(home: &Path, clock: Arc<dyn Clock>, settings: ScannerSettings) -> Inputs {
        Inputs {
            home: home.to_path_buf(),
            state_suffix: OVERRIDE_SUFFIX,
            config_dir: home.join(".config"),
            data_dir: home.join(".local/share"),
            settings,
            pricing_source: home.join("pricing-src"),
            pricing_period: PERIOD,
            clock,
        }
    }

    /// Starts `agent` over fixed inputs below `home`.
    fn start_at(
        agent: &Arc<RemoteAgent>,
        home: &Path,
        clock: &Arc<TestClock>,
        settings: ScannerSettings,
    ) -> Value {
        let (home, clock) = (home.to_path_buf(), Arc::clone(clock));
        agent
            .start(Arc::new(move || {
                Ok(inputs(&home, &clock, settings.clone()))
            }))
            .unwrap()
    }

    fn start(
        agent: &Arc<RemoteAgent>,
        home: &TempHome,
        clock: &Arc<TestClock>,
        settings: ScannerSettings,
    ) -> Value {
        start_at(agent, &home.0, clock, settings)
    }

    const CHILD_ROOT: &str = "TB_REMOTE_AGENT_CHILD_ROOT";

    /// In a child started by [`in_child`]: its temp root.
    fn child_root() -> Option<PathBuf> {
        std::env::var_os(CHILD_ROOT).map(PathBuf::from)
    }

    /// True in the child. In the parent, re-runs `test` in an env-cleared
    /// child whose `HOME` is `<root>/home` and `TOKSCALE_CONFIG_DIR` is
    /// `<root>/config` (`<root>` a temp home this removes), asserts that it
    /// passed, and returns false.
    fn in_child(test: &str) -> bool {
        if child_root().is_some() {
            return true;
        }
        let root = TempHome::new();
        fs::create_dir(root.0.join("home")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("remote_agent::tests::{test}"),
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env(CHILD_ROOT, &root.0)
            .env("HOME", root.0.join("home"))
            .env("TOKSCALE_CONFIG_DIR", root.0.join("config"))
            .env("TOKSCALE_PRICING_CACHE_ONLY", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "child failed: {}\n{stdout}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        false
    }

    /// `<root>/config/settings.json` listing `paths` as OpenCode DBs.
    fn write_settings(root: &Path, paths: &[&Path]) {
        let config = root.join("config");
        fs::create_dir_all(&config).unwrap();
        let body = json!({"scanner": {"opencodeDbPaths": paths}});
        fs::write(config.join("settings.json"), body.to_string()).unwrap();
    }

    fn touch_file(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
    }

    fn free_port() -> u16 {
        TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    fn listening(port: u16) -> bool {
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    }

    fn epoch(agent: &RemoteAgent) -> u64 {
        read(&agent.running).as_ref().unwrap().epoch
    }

    fn pull(receiver: &RemoteAgent, producer: &[u8; 32]) -> Result<(), PullError> {
        let query = ReportQuery {
            endpoint: Endpoint::Agents,
            start_date: "2040-01-01".into(),
            end_date_exclusive: "2040-01-02".into(),
            timezone: "UTC".into(),
            clients: Vec::new(),
        };
        let running = read(&receiver.running);
        running
            .as_ref()
            .unwrap()
            .agent
            .runtime()
            .pull(producer, &query)
            .map(drop)
    }

    fn claude_root(home: &TempHome) -> ScannerSettings {
        let root = home.0.join("extra/projects");
        fs::create_dir_all(&root).unwrap();
        ScannerSettings {
            extra_scan_paths: BTreeMap::from([("claude".to_string(), vec![root])]),
            ..ScannerSettings::default()
        }
    }

    /// Acceptance (1) and (3b), with two in-process agents (no global): offer
    /// → claim → SAS → approve → poll → peers → pull; then a changed scan
    /// input restarts the producer, its scope is no longer approved and the
    /// existing grant's report request is refused; then revoke.
    #[test]
    fn two_agents_pair_a_changed_scope_is_refused_and_revoke_ends_the_grant() {
        let clock = TestClock::new();
        let (producer_home, receiver_home) = (TempHome::new(), TempHome::new());
        let (producer, receiver) = (
            Arc::new(RemoteAgent::default()),
            Arc::new(RemoteAgent::default()),
        );
        start(
            &producer,
            &producer_home,
            &clock,
            ScannerSettings::default(),
        );
        let receiver_status = start(
            &receiver,
            &receiver_home,
            &clock,
            ScannerSettings::default(),
        );

        producer
            .listen_configure("127.0.0.1", free_port(), Some("desk".into()))
            .unwrap();
        let digest = producer.scope_disclosure().unwrap()["ownerInputsSha256"]
            .as_str()
            .unwrap()
            .to_owned();
        producer.scope_approve(&digest).unwrap();
        producer.sharing_set(true).unwrap();
        let producer_status = producer.status().unwrap();
        assert_eq!(producer_status["nodeLabel"], "desk");
        assert_eq!(producer_status["scopeApproved"], true);
        assert_eq!(producer_status["sharingEnabled"], true);

        let offer = producer.offer_create(600).unwrap();
        let claim = receiver
            .pair_claim(offer["pairUrl"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            claim["producerFingerprint"],
            producer_status["identityFingerprint"]
        );
        let pending = producer.pending_list().unwrap();
        let pending = &pending.as_array().unwrap()[0];
        assert_eq!(pending["sasCode"], claim["sas"], "both sides show one SAS");
        producer
            .decide(true, pending["pendingId"].as_str().unwrap(), 1)
            .unwrap();
        let paired = receiver
            .pair_poll(claim["handle"].as_u64().unwrap())
            .unwrap();
        let producer_static =
            decode_fixed_hex::<32>(paired["producerStatic"].as_str().unwrap()).unwrap();

        let peers = receiver.peers().unwrap();
        let peers = peers.as_array().unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(
            peers[0]["fingerprint"],
            producer_status["identityFingerprint"]
        );
        assert_eq!(peers[0]["state"], "active");
        let grants = producer.grants().unwrap();
        let grant = &grants.as_array().unwrap()[0];
        assert_eq!(grant["state"], "active");
        assert_eq!(
            grant["peerFingerprint"],
            receiver_status["identityFingerprint"]
        );

        clock.advance(61);
        assert_eq!(pull(&receiver, &producer_static), Ok(()));

        // (3b) The owner adds a scan root: the next start restarts the agent.
        let before = epoch(&producer);
        let restarted = start(
            &producer,
            &producer_home,
            &clock,
            claude_root(&producer_home),
        );
        assert_ne!(epoch(&producer), before, "changed inputs must restart");
        assert_eq!(restarted["scopeApproved"], false);
        clock.advance(61);
        assert_eq!(
            pull(&receiver, &producer_static),
            Err(PullError::Fetch(FetchError::Internal)),
            "the old grant must not read the new scope"
        );
        // The same inputs again: no restart.
        let same = epoch(&producer);
        start(
            &producer,
            &producer_home,
            &clock,
            claude_root(&producer_home),
        );
        assert_eq!(epoch(&producer), same, "unchanged inputs must not restart");

        // Approving the new scope moves the generation: the grant made under
        // the old one can never read again, and the list says so instead of
        // still calling it active.
        assert_eq!(producer.grants().unwrap()[0]["state"], "active");
        let digest = producer.scope_disclosure().unwrap()["ownerInputsSha256"]
            .as_str()
            .unwrap()
            .to_owned();
        producer.scope_approve(&digest).unwrap();
        assert_eq!(producer.grants().unwrap()[0]["state"], "superseded");

        producer.revoke(grant["grantId"].as_str().unwrap()).unwrap();
        assert_eq!(producer.grants().unwrap()[0]["state"], "revoked");
        clock.advance(61);
        assert_eq!(
            pull(&receiver, &producer_static),
            Err(PullError::Fetch(FetchError::Revoked))
        );
    }

    /// `SA-3c` acceptance (5): each `peers` row carries the record's `host`
    /// and `port` (the Devices page shows `host:port`).
    #[test]
    fn peers_rows_carry_the_record_host_and_port() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let agent = Arc::new(RemoteAgent::default());
        start(&agent, &home, &clock, ScannerSettings::default());
        agent
            .with(|current| {
                let runtime = current.agent.runtime();
                let identity = runtime
                    .store()
                    .state()
                    .and_then(|state| state.identity_public())
                    .map_err(storage_class)?;
                runtime
                    .peers()
                    .upsert(PeerRecord {
                        auth_epoch: 1,
                        created_at_ms: 1,
                        expires_at_ms: i64::MAX / 2,
                        grant_id: [7; 16],
                        host: "192.0.2.10".into(),
                        initiator_static: identity,
                        node_label: Some("desk".into()),
                        pending_id: [7; 16],
                        port: 48_123,
                        responder_static: [9; 32],
                        source_scope_generation: 1,
                        state: PeerState::Active,
                    })
                    .map_err(storage_class)
            })
            .unwrap();
        let peers = agent.peers().unwrap();
        let row = &peers.as_array().unwrap()[0];
        assert_eq!(row["host"], "192.0.2.10");
        assert_eq!(row["port"], 48_123);
        assert_eq!(row["nodeLabel"], "desk");
    }

    /// Acceptance (3c): the address goes through the frozen command; after a
    /// change the old port takes no connection.
    #[test]
    fn listen_configure_moves_the_listener_off_the_old_port() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let agent = Arc::new(RemoteAgent::default());
        start(&agent, &home, &clock, ScannerSettings::default());
        let (old, new) = (free_port(), free_port());
        let status = agent.listen_configure("127.0.0.1", old, None).unwrap();
        assert_eq!(status["listening"], true);
        assert!(listening(old));
        agent.listen_configure("127.0.0.1", new, None).unwrap();
        assert!(!listening(old), "the old port still accepts");
        assert!(listening(new));
        // A host the frozen validator refuses is the class, nothing else.
        assert_eq!(
            agent.listen_configure("not a host", new, None),
            Err("invalid".into())
        );
    }

    /// DR-2b2: a label the agent refuses (control or bidi character, blank,
    /// invisible only) is `invalid` before the address moves: the stored host,
    /// port and label, and the listener, stay as they were. A valid label
    /// moves the address and is stored in NFC; a failing address step puts
    /// the old label back.
    #[test]
    fn an_invalid_label_leaves_the_listen_address_and_label_unchanged() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let agent = Arc::new(RemoteAgent::default());
        start(&agent, &home, &clock, ScannerSettings::default());
        // `free_port` releases its listener, so two calls can return the same
        // port; the checks below need two different ones.
        let old = free_port();
        let new = std::iter::repeat_with(free_port)
            .find(|port| *port != old)
            .expect("an endless iterator");
        agent
            .listen_configure("127.0.0.1", old, Some("Desk".into()))
            .unwrap();
        let stored = || {
            let config = agent
                .with_agent(|a| a.runtime().store().state().unwrap().config)
                .unwrap();
            (config.bind_host, config.bind_port, config.node_label)
        };
        let before = stored();
        assert_eq!(before.1, old);
        for bad in [
            "Mac\u{202E}cod.exe",
            "tab\there",
            "line\u{2028}break",
            "   ",
            "\u{200B}",
            "",
        ] {
            assert_eq!(
                agent.listen_configure("127.0.0.1", new, Some(bad.into())),
                Err("invalid".into()),
                "{bad:?}"
            );
            assert_eq!(stored(), before, "{bad:?} changed the stored config");
            assert!(listening(old), "{bad:?} moved the listener");
            assert!(!listening(new), "{bad:?} moved the listener");
        }
        // Control: a valid label moves the address; NFD input is stored as NFC.
        agent
            .listen_configure("127.0.0.1", new, Some("Cafe\u{301}".into()))
            .unwrap();
        assert_eq!(stored().1, new);
        assert_eq!(stored().2.as_deref(), Some("Caf\u{e9}"));
        assert!(listening(new) && !listening(old));
        // A refused address after a label change restores the old label.
        assert_eq!(
            agent.listen_configure("not a host", new, Some("Other".into())),
            Err("invalid".into())
        );
        assert_eq!(stored().2.as_deref(), Some("Caf\u{e9}"));
        // The label alone may be cleared.
        agent.listen_configure("127.0.0.1", new, None).unwrap();
        assert_eq!(stored().2, None);
    }

    /// SA-3d deferred item 2: two overlapping `listen_configure` calls. The
    /// first is held between reading the stored address and writing it back;
    /// the second must wait for the `configuring` lock, so the stored address
    /// ends up the one the listener is bound to (the second call's).
    #[test]
    fn overlapping_listen_configure_calls_are_serialized() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let agent = Arc::new(RemoteAgent::default());
        start(&agent, &home, &clock, ScannerSettings::default());
        // `free_port` releases its listener, so two calls can return the same
        // port; the assertions below need two different ones.
        let first = free_port();
        let second = std::iter::repeat_with(free_port)
            .find(|port| *port != first)
            .expect("an endless iterator");
        let (paused, is_paused) = std::sync::mpsc::channel::<()>();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let once = AtomicBool::new(true);
        *lock(&agent.listen_pause) = Some(Arc::new(move || {
            if once.swap(false, Ordering::SeqCst) {
                paused.send(()).unwrap();
                let _ = lock(&released).recv_timeout(Duration::from_secs(30));
            }
        }));
        let one = Arc::clone(&agent);
        let a = thread::spawn(move || one.listen_configure("127.0.0.1", first, Some("a".into())));
        is_paused.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            agent.configuring.try_lock().is_err(),
            "the first call does not hold the configuring lock inside the window"
        );
        let two = Arc::clone(&agent);
        let b = thread::spawn(move || two.listen_configure("127.0.0.1", second, Some("b".into())));
        thread::sleep(Duration::from_millis(400));
        let early = b.is_finished();
        release.send(()).unwrap();
        a.join().unwrap().unwrap();
        b.join().unwrap().unwrap();
        assert!(!early, "the second call ran inside the first call's window");
        let stored = agent
            .with_agent(|a| a.runtime().store().state().unwrap().config)
            .unwrap();
        assert_eq!(
            stored.bind_port, second,
            "stored address is not the bound one"
        );
        assert!(listening(second));
        assert!(!listening(first));
    }

    /// Acceptance (4): both pricing files are copied at start (same bytes,
    /// 0600); a newer source is copied again within a period, no restart.
    #[test]
    fn pricing_is_copied_at_start_and_again_when_the_source_is_newer() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let source = home.0.join("pricing-src");
        fs::create_dir(&source).unwrap();
        for name in PRICING_FILES {
            fs::write(source.join(name), format!("{{\"{name}\":1}}")).unwrap();
        }
        let agent = Arc::new(RemoteAgent::default());
        start(&agent, &home, &clock, ScannerSettings::default());
        let destination = read(&agent.running)
            .as_ref()
            .unwrap()
            .agent
            .pricing_dir()
            .to_path_buf();
        for name in PRICING_FILES {
            assert_eq!(
                fs::read(destination.join(name)).unwrap(),
                fs::read(source.join(name)).unwrap()
            );
            let mode = fs::metadata(destination.join(name)).unwrap().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let started = epoch(&agent);

        let updated = source.join(PRICING_FILES[0]);
        fs::write(&updated, "{\"newer\":2}").unwrap();
        fs::File::options()
            .write(true)
            .open(&updated)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while fs::read(destination.join(PRICING_FILES[0])).unwrap() != b"{\"newer\":2}" {
            assert!(Instant::now() < deadline, "the newer source was not copied");
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(epoch(&agent), started);
    }

    /// A producer with an approved scope, sharing on and listening on
    /// loopback, paired to `receiver` through offer, claim, approve and
    /// poll. Returns the producer's static key.
    fn pair_two(producer: &RemoteAgent, receiver: &RemoteAgent) -> [u8; 32] {
        producer
            .listen_configure("127.0.0.1", free_port(), None)
            .unwrap();
        let digest = producer.scope_disclosure().unwrap()["ownerInputsSha256"]
            .as_str()
            .unwrap()
            .to_owned();
        producer.scope_approve(&digest).unwrap();
        producer.sharing_set(true).unwrap();
        let offer = producer.offer_create(600).unwrap();
        let claim = receiver
            .pair_claim(offer["pairUrl"].as_str().unwrap())
            .unwrap();
        let pending = producer.pending_list().unwrap();
        producer
            .decide(true, pending[0]["pendingId"].as_str().unwrap(), 1)
            .unwrap();
        let paired = receiver
            .pair_poll(claim["handle"].as_u64().unwrap())
            .unwrap();
        decode_fixed_hex::<32>(paired["producerStatic"].as_str().unwrap()).unwrap()
    }

    /// Receiver cache files (`rcache-*`) anywhere below `dir`.
    fn receiver_cache_files(dir: &Path) -> usize {
        fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| {
                        let path = entry.path();
                        if path.is_dir() && !path.is_symlink() {
                            receiver_cache_files(&path)
                        } else {
                            usize::from(entry.file_name().to_string_lossy().starts_with("rcache-"))
                        }
                    })
                    .sum()
            })
            .unwrap_or(0)
    }

    /// `SA-3e` B2: Remove deletes the producer's receiver cache entries at
    /// once (`Runtime::remove_peer`), not after their 30-day expiry. The
    /// entry comes from a real pull, so the count before is not vacuous.
    #[test]
    fn peer_remove_deletes_the_receiver_cache() {
        let clock = TestClock::new();
        let (producer_home, receiver_home) = (TempHome::new(), TempHome::new());
        let (producer, receiver) = (
            Arc::new(RemoteAgent::default()),
            Arc::new(RemoteAgent::default()),
        );
        start(
            &producer,
            &producer_home,
            &clock,
            ScannerSettings::default(),
        );
        start(
            &receiver,
            &receiver_home,
            &clock,
            ScannerSettings::default(),
        );
        let producer_static = pair_two(&producer, &receiver);
        clock.advance(61);
        assert_eq!(pull(&receiver, &producer_static), Ok(()));
        assert!(
            receiver_cache_files(&receiver_home.0) >= 1,
            "control: the pull must have written a receiver cache entry"
        );

        receiver.peer_remove(&hex_encode(&producer_static)).unwrap();
        assert_eq!(receiver_cache_files(&receiver_home.0), 0);
        assert_eq!(receiver.peers().unwrap(), json!([]));
    }

    /// A canonical Pair URL to `127.0.0.1:port` that expires `ttl_ms` after
    /// the clock's now, with a responder key that is not the receiver's.
    fn loopback_pair_url(clock: &TestClock, port: u16, ttl_ms: i64) -> String {
        let now_ms = clock.os_now_seconds().unwrap() * 1_000;
        syrtis_agent::security::pair_url(&syrtis_agent::security::PairOffer {
            expires_at: now_ms + ttl_ms,
            host: "127.0.0.1".into(),
            offer_id: hex_encode(&[3; 16]),
            port,
            responder_static: hex_encode(&[4; 32]),
            secret: hex_encode(&[5; 32]),
            version: syrtis_agent::security::PEER_PROTOCOL_VERSION,
        })
        .unwrap()
    }

    fn pair_url_with(host: &str, clock: &TestClock) -> String {
        let now_ms = clock.os_now_seconds().unwrap() * 1_000;
        syrtis_agent::security::pair_url(&syrtis_agent::security::PairOffer {
            expires_at: now_ms + 60_000,
            host: host.into(),
            offer_id: hex_encode(&[3; 16]),
            port: 40_000,
            responder_static: hex_encode(&[4; 32]),
            secret: hex_encode(&[5; 32]),
            version: syrtis_agent::security::PEER_PROTOCOL_VERSION,
        })
        .unwrap()
    }

    /// P1: the rewrite is accepted by `parse_pair_url`, keeps every other
    /// field, and forces the host whatever the URL carried.
    #[test]
    fn pair_url_rehost_forces_loopback_and_keeps_the_other_fields() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let receiver = Arc::new(RemoteAgent::default());
        start(&receiver, &home, &clock, ScannerSettings::default());
        let now_ms = clock.os_now_seconds().unwrap() * 1_000;
        for host in [
            "192.0.2.7",
            "workstation.example",
            "2001:db8::1",
            "127.0.0.1",
        ] {
            let original = pair_url_with(host, &clock);
            let reply = receiver.pair_url_rehost(&original, 51_234).unwrap();
            let url = reply["pairUrl"].as_str().unwrap();
            let before = syrtis_agent::security::parse_pair_url(&original, now_ms).unwrap();
            let after = syrtis_agent::security::parse_pair_url(url, now_ms).unwrap();
            assert_eq!((after.host.as_str(), after.port), ("127.0.0.1", 51_234));
            assert_eq!(after.responder_static, before.responder_static);
            assert_eq!(after.secret, before.secret);
            assert_eq!(after.offer_id, before.offer_id);
            assert_eq!(after.expires_at, before.expires_at);
            assert_eq!(after.version, before.version);
            assert_eq!(reply.as_object().unwrap().len(), 1);
        }
    }

    #[test]
    fn pair_url_rehost_refusals_are_classes_without_the_url() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let receiver = Arc::new(RemoteAgent::default());
        start(&receiver, &home, &clock, ScannerSettings::default());
        let url = pair_url_with("192.0.2.7", &clock);
        assert!(receiver.pair_url_rehost(&url, 1024).is_ok());
        assert!(receiver.pair_url_rehost(&url, 65_535).is_ok());
        for port in [-1, 0, 1023, 65_536, i64::MAX] {
            assert_eq!(receiver.pair_url_rehost(&url, port), Err("invalid".into()));
        }
        let secret = hex_encode(&[5; 32]);
        let mut tampered = url.clone();
        tampered.pop();
        tampered.push('0');
        for bad in ["not a pair url".to_string(), tampered, "x".repeat(20_000)] {
            let error = receiver.pair_url_rehost(&bad, 40_000).unwrap_err();
            assert_eq!(error, "invalidOffer");
            assert!(!error.contains(&secret) && !error.contains(&url));
        }
        clock.advance(120);
        assert_eq!(
            receiver.pair_url_rehost(&url, 40_000),
            Err("expired".into())
        );
    }

    /// `SA-3e` B2: the preview answers the offer's own host and port, the
    /// reply holds exactly `host` and `port` (no secret, no offer id), and
    /// it makes no claim.
    #[test]
    fn pair_destination_is_the_offer_address_and_nothing_more() {
        let clock = TestClock::new();
        let (producer_home, receiver_home) = (TempHome::new(), TempHome::new());
        let (producer, receiver) = (
            Arc::new(RemoteAgent::default()),
            Arc::new(RemoteAgent::default()),
        );
        start(
            &producer,
            &producer_home,
            &clock,
            ScannerSettings::default(),
        );
        let port = free_port();
        producer.listen_configure("127.0.0.1", port, None).unwrap();
        let digest = producer.scope_disclosure().unwrap()["ownerInputsSha256"]
            .as_str()
            .unwrap()
            .to_owned();
        producer.scope_approve(&digest).unwrap();
        producer.sharing_set(true).unwrap();
        let offer = producer.offer_create(600).unwrap();
        let pair_url = offer["pairUrl"].as_str().unwrap();
        let parsed = parse_pair_url(pair_url, clock.os_now_seconds().unwrap() * 1_000).unwrap();

        assert_eq!(
            receiver.pair_destination(pair_url),
            Err("notRunning".into())
        );
        start(
            &receiver,
            &receiver_home,
            &clock,
            ScannerSettings::default(),
        );
        let reply = receiver.pair_destination(pair_url).unwrap();
        assert_eq!(reply, json!({"host": "127.0.0.1", "port": port}));
        let keys: Vec<&String> = reply.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["host", "port"]);
        let text = reply.to_string();
        assert!(
            !text.contains(&parsed.secret),
            "the secret must not be answered"
        );
        assert!(!text.contains(offer["offerId"].as_str().unwrap()));
        assert!(!text.contains(&parsed.offer_id));
        assert!(
            lock(&receiver.claims).open.is_empty(),
            "a preview claims nothing"
        );
        assert!(
            producer
                .pending_list()
                .unwrap()
                .as_array()
                .unwrap()
                .is_empty(),
            "the producer saw no claim"
        );
    }

    /// `SA-3e` B2: expired, garbage and over-long URLs are their classes, and
    /// none of them makes a claim.
    #[test]
    fn pair_destination_refusals_are_their_classes() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let receiver = Arc::new(RemoteAgent::default());
        start(&receiver, &home, &clock, ScannerSettings::default());
        let expired = loopback_pair_url(&clock, 47_000, 60_000);
        assert!(receiver.pair_destination(&expired).is_ok(), "control");
        clock.advance(120);
        assert_eq!(receiver.pair_destination(&expired), Err("expired".into()));
        assert_eq!(
            receiver.pair_destination("not a pair url"),
            Err("invalidOffer".into())
        );
        let tampered = loopback_pair_url(&clock, 47_000, 60_000).replacen("7b", "7B", 1);
        assert_eq!(
            receiver.pair_destination(&tampered),
            Err("invalidOffer".into())
        );
        let long = format!(
            "syrtis://pair?offer={}",
            "0".repeat(syrtis_agent::security::PAIR_URL_RAW_MAX)
        );
        assert_eq!(receiver.pair_destination(&long), Err("invalidOffer".into()));
        let claims = lock(&receiver.claims);
        assert!(
            claims.open.is_empty() && claims.next == 0,
            "no claim was made"
        );
    }

    /// `SA-3e` B2: a preview of a URL to a live `127.0.0.1` listener makes
    /// no connection; control: `pair_claim` with the same URL connects.
    #[test]
    fn pair_destination_never_connects() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let receiver = Arc::new(RemoteAgent::default());
        start(&receiver, &home, &clock, ScannerSettings::default());
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let pair_url = loopback_pair_url(&clock, port, 600_000);

        receiver.pair_destination(&pair_url).unwrap();
        // A completed connect waits in the backlog whether or not it was
        // accepted, so a nonblocking accept sees any the preview made.
        assert_eq!(
            listener.accept().map(drop).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "the preview must not connect"
        );

        let accepted = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let acceptor = {
            let (accepted, done) = (Arc::clone(&accepted), Arc::clone(&done));
            thread::spawn(move || {
                while !done.load(Ordering::SeqCst) {
                    match listener.accept() {
                        // Dropped at once: the claim fails on its transport.
                        Ok(_) => {
                            accepted.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(_) => thread::sleep(Duration::from_millis(5)),
                    }
                }
            })
        };
        assert!(receiver.pair_claim(&pair_url).is_err());
        done.store(true, Ordering::SeqCst);
        acceptor.join().unwrap();
        assert!(
            accepted.load(Ordering::SeqCst) >= 1,
            "control: the claim with the same URL connects"
        );
    }

    /// A panic inside a `tb_remote_*` body is the fixed class, without its
    /// text.
    #[test]
    fn a_panic_is_the_fixed_class_without_its_text() {
        let raw = ffi("tb_remote_test", || panic!("/tmp/secret-path"));
        let reply = take(raw);
        assert_eq!(reply, json!({"ok": false, "err": "panic"}));
    }

    fn take(raw: *mut c_char) -> Value {
        let text = unsafe { CStr::from_ptr(raw) }.to_str().unwrap().to_owned();
        unsafe { crate::tb_free(raw) };
        serde_json::from_str(&text).unwrap()
    }

    fn c(text: &str) -> CString {
        CString::new(text).unwrap()
    }

    fn global_epoch() -> u64 {
        read(&AGENT.running).as_ref().unwrap().epoch
    }

    /// Acceptance (2), (2b), (3) and the input-change rule through the C entry
    /// points and the process-wide agent: a fresh `/tmp` home starts with
    /// sharing off, no listener and no approved scope; a second start does
    /// not restart; registered extra roots appear in the disclosure and the
    /// same inputs give the same digest across a stop and start; a wrong
    /// digest is refused; stop answers "not running"; an unsafe root is a
    /// class string without a path.
    #[test]
    fn ffi_lifecycle_disclosure_scope_approval_and_errors() {
        if !in_child("ffi_lifecycle_disclosure_scope_approval_and_errors") {
            return;
        }
        let _registry = lock(&crate::extra_scan_paths::TEST_LOCK);
        crate::extra_scan_paths::reset_for_test();
        let ffi = crate::remote_ffi::tb_remote_start;

        // (3) A root that is 0755: a class, no path.
        let unsafe_home = TempHome::new();
        fs::create_dir(unsafe_home.0.join("a")).unwrap();
        fs::set_permissions(unsafe_home.0.join("a"), fs::Permissions::from_mode(0o755)).unwrap();
        let path = c(unsafe_home.0.to_str().unwrap());
        assert_eq!(
            take(unsafe { ffi(path.as_ptr()) }),
            json!({"ok": false, "err": "unsafeState"})
        );
        // A test build never opens the real root.
        assert_eq!(
            take(unsafe { ffi(std::ptr::null()) }),
            json!({"ok": false, "err": "homeRequired"})
        );

        // (2) A fresh root.
        let home = TempHome::new();
        let path = c(home.0.to_str().unwrap());
        let started = take(unsafe { ffi(path.as_ptr()) });
        assert_eq!(started["ok"], true, "{started}");
        let data = &started["data"];
        assert_eq!(data["running"], true);
        assert_eq!(data["sharingEnabled"], false);
        assert_eq!(data["listening"], false);
        assert_eq!(data["bindHost"], Value::Null);
        assert_eq!(data["scopeApproved"], false);
        let first = global_epoch();
        let again = take(unsafe { ffi(path.as_ptr()) });
        assert_eq!(again["ok"], true);
        assert_eq!(global_epoch(), first, "a repeated start restarted");
        assert_eq!(
            take(crate::remote_ffi::tb_remote_status())["data"]["running"],
            true
        );

        // Extra roots set before a start are disclosed.
        let root = home.0.join("extra/projects");
        fs::create_dir_all(&root).unwrap();
        let registry = c(&json!({"claude": [root]}).to_string());
        assert_eq!(
            take(unsafe { crate::tb_set_extra_scan_paths(registry.as_ptr()) })["ok"],
            true
        );
        take(unsafe { ffi(path.as_ptr()) });
        assert_ne!(global_epoch(), first, "new inputs did not restart");
        let disclosure = take(crate::remote_ffi::tb_remote_scope_disclosure())["data"].clone();
        assert_eq!(disclosure["extraScanPaths"]["claude"], json!([root]));
        assert_eq!(disclosure["home"], json!(home.0));
        let digest = disclosure["ownerInputsSha256"].as_str().unwrap().to_owned();
        take(crate::remote_ffi::tb_remote_stop());
        take(unsafe { ffi(path.as_ptr()) });
        assert_eq!(
            take(crate::remote_ffi::tb_remote_scope_disclosure())["data"]["ownerInputsSha256"],
            digest,
            "the same inputs gave another digest"
        );

        // (2b) Consent binds to the disclosed digest.
        let wrong = c(&"0".repeat(64));
        assert_eq!(
            take(unsafe { crate::remote_ffi::tb_remote_scope_approve(wrong.as_ptr()) }),
            json!({"ok": false, "err": "invalid"})
        );
        assert_eq!(
            take(crate::remote_ffi::tb_remote_status())["data"]["scopeApproved"],
            false
        );
        let right = c(&digest);
        assert_eq!(
            take(unsafe { crate::remote_ffi::tb_remote_scope_approve(right.as_ptr()) })["ok"],
            true
        );
        assert_eq!(
            take(crate::remote_ffi::tb_remote_status())["data"]["scopeApproved"],
            true
        );

        assert_eq!(
            take(crate::remote_ffi::tb_remote_stop()),
            json!({"ok": true, "data": {"running": false}})
        );
        assert_eq!(
            take(crate::remote_ffi::tb_remote_status()),
            json!({"ok": true, "data": {"running": false}})
        );
        assert_eq!(
            take(crate::remote_ffi::tb_remote_pending_list()),
            json!({"ok": false, "err": "notRunning"})
        );
        crate::extra_scan_paths::reset_for_test();
    }

    /// Every string in `value`.
    fn strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
        match value {
            Value::String(text) => out.push(text),
            Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
            Value::Object(map) => map.values().for_each(|v| strings(v, out)),
            _ => {}
        }
    }

    /// Review fix 1, the regression check for hermetic inputs: through the C
    /// entry and the app's own sources, a sentinel OpenCode DB planted in the
    /// fixture `settings.json` is exactly the disclosed DB list, no disclosed
    /// path lies outside the temp root, and the pricing copy comes from the
    /// fixture cache.
    #[test]
    fn ffi_disclosure_holds_only_fixture_inputs() {
        if !in_child("ffi_disclosure_holds_only_fixture_inputs") {
            return;
        }
        let root = child_root().unwrap();
        let sentinel = root.join("sentinel/opencode.db");
        touch_file(&sentinel);
        write_settings(&root, &[&sentinel]);
        let cache = root.join("config/cache");
        fs::create_dir_all(&cache).unwrap();
        for name in PRICING_FILES {
            fs::write(cache.join(name), format!("fixture {name}")).unwrap();
        }

        let home = c(root.join("o").to_str().unwrap());
        let started = take(unsafe { crate::remote_ffi::tb_remote_start(home.as_ptr()) });
        assert_eq!(started["ok"], true, "{started}");
        let disclosure = take(crate::remote_ffi::tb_remote_scope_disclosure())["data"].clone();
        assert_eq!(disclosure["opencodeDbPaths"], json!([sentinel]));
        let mut all = Vec::new();
        strings(&disclosure, &mut all);
        let outside: Vec<_> = all
            .into_iter()
            .filter(|text| text.starts_with('/') && !Path::new(text).starts_with(&root))
            .collect();
        assert!(
            outside.is_empty(),
            "paths outside the temp root: {outside:?}"
        );
        let copied = read(&AGENT.running)
            .as_ref()
            .unwrap()
            .agent
            .pricing_dir()
            .to_path_buf();
        for name in PRICING_FILES {
            assert_eq!(
                fs::read_to_string(copied.join(name)).unwrap(),
                format!("fixture {name}")
            );
        }
        take(crate::remote_ffi::tb_remote_stop());
    }

    /// Review fix 2: a hand edit of the OpenCode list in `settings.json` (no
    /// setter calls start) restarts the agent within the monitor period;
    /// the scope then reads unapproved and the old grant's report request is
    /// refused. An unchanged file restarts nothing.
    #[test]
    fn a_hand_edit_of_the_opencode_list_restarts_within_one_period() {
        if !in_child("a_hand_edit_of_the_opencode_list_restarts_within_one_period") {
            return;
        }
        let root = child_root().unwrap();
        let clock = TestClock::new();
        let db = root.join("dbs/opencode.db");
        touch_file(&db);
        write_settings(&root, &[&db]);
        let sources = Sources {
            context: crate::LocalSourceContext::for_home(root.join("home")),
            pricing_source: root.join("config/cache"),
            period: PERIOD,
            clock: Arc::clone(&clock) as Arc<dyn Clock>,
        };
        let producer_home = root.join("p");
        let make: MakeInputs = Arc::new(move || inputs_from(Some(&producer_home), &sources));
        let producer = Arc::new(RemoteAgent::default());
        producer.start(make).unwrap();
        let disclosure = producer.scope_disclosure().unwrap();
        assert_eq!(disclosure["opencodeDbPaths"], json!([db]));
        producer
            .listen_configure("127.0.0.1", free_port(), None)
            .unwrap();
        producer
            .scope_approve(disclosure["ownerInputsSha256"].as_str().unwrap())
            .unwrap();
        producer.sharing_set(true).unwrap();

        let receiver = Arc::new(RemoteAgent::default());
        fs::create_dir(root.join("r")).unwrap();
        start_at(
            &receiver,
            &root.join("r"),
            &clock,
            ScannerSettings::default(),
        );
        let offer = producer.offer_create(600).unwrap();
        let claim = receiver
            .pair_claim(offer["pairUrl"].as_str().unwrap())
            .unwrap();
        let pending = producer.pending_list().unwrap()[0]["pendingId"]
            .as_str()
            .unwrap()
            .to_owned();
        producer.decide(true, &pending, 1).unwrap();
        let paired = receiver
            .pair_poll(claim["handle"].as_u64().unwrap())
            .unwrap();
        let producer_static =
            decode_fixed_hex::<32>(paired["producerStatic"].as_str().unwrap()).unwrap();
        clock.advance(61);
        assert_eq!(pull(&receiver, &producer_static), Ok(()));

        // Unchanged file: several periods, the same agent.
        let before = epoch(&producer);
        thread::sleep(PERIOD * 5);
        assert_eq!(epoch(&producer), before, "an unchanged input restarted");
        assert_eq!(producer.status().unwrap()["scopeApproved"], true);

        // The owner removes the DB by hand.
        write_settings(&root, &[]);
        let deadline = Instant::now() + PERIOD * 20;
        while epoch(&producer) == before {
            assert!(Instant::now() < deadline, "the edit was not picked up");
            thread::sleep(PERIOD / 4);
        }
        assert_eq!(producer.status().unwrap()["scopeApproved"], false);
        assert_eq!(
            producer.scope_disclosure().unwrap()["opencodeDbPaths"],
            json!([])
        );
        clock.advance(61);
        assert_eq!(
            pull(&receiver, &producer_static),
            Err(PullError::Fetch(FetchError::Internal)),
            "the old grant must not read the scope the owner removed"
        );
    }

    /// A panic in one monitor period must not end the monitor: a later
    /// input change is still noticed.
    #[test]
    fn the_monitor_survives_a_panicking_period() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let agent = Arc::new(RemoteAgent::default());
        let settings = Arc::new(Mutex::new(ScannerSettings::default()));
        let panic_next = Arc::new(AtomicBool::new(false));
        let (path, time) = (home.0.clone(), Arc::clone(&clock));
        let (shared, flag) = (Arc::clone(&settings), Arc::clone(&panic_next));
        agent
            .start(Arc::new(move || {
                if flag.swap(false, Ordering::SeqCst) {
                    panic!("injected inputs panic");
                }
                Ok(inputs(&path, &time, lock(&shared).clone()))
            }))
            .unwrap();
        let before = epoch(&agent);
        panic_next.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + PERIOD * 50;
        while panic_next.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "no period ran");
            thread::sleep(PERIOD / 4);
        }
        assert_eq!(epoch(&agent), before);
        // The owner changes a scan input after the panicked period.
        *lock(&settings) = claude_root(&home);
        let deadline = Instant::now() + PERIOD * 50;
        while epoch(&agent) == before {
            assert!(
                Instant::now() < deadline,
                "the monitor ended with the panic"
            );
            thread::sleep(PERIOD / 4);
        }
    }

    /// An error caused by the inputs leaves no agent running, on the fast
    /// path (running, `make` fails) as `tick` does.
    #[test]
    fn a_start_whose_inputs_fail_stops_the_running_agent() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let agent = Arc::new(RemoteAgent::default());
        start(&agent, &home, &clock, ScannerSettings::default());
        let port = free_port();
        agent.listen_configure("127.0.0.1", port, None).unwrap();
        assert!(listening(port));
        assert_eq!(
            agent.start(Arc::new(|| Err("invalid".into()))),
            Err("invalid".into())
        );
        assert_eq!(agent.status(), Ok(json!({"running": false})));
        assert!(!listening(port), "the stopped agent still accepts");
    }

    /// Review fix: a monitor that cannot be spawned leaves no agent running
    /// (a later input change would never be applied) and start answers a
    /// fixed class; the next start spawns it.
    #[test]
    fn a_monitor_that_cannot_start_stops_the_agent() {
        let clock = TestClock::new();
        let home = TempHome::new();
        let agent = Arc::new(RemoteAgent::default());
        agent.fail_monitor_spawn.store(true, Ordering::SeqCst);
        let (path, time) = (home.0.clone(), Arc::clone(&clock));
        assert_eq!(
            agent.start(Arc::new(move || Ok(inputs(
                &path,
                &time,
                ScannerSettings::default()
            )))),
            Err("internal".into())
        );
        assert_eq!(agent.status(), Ok(json!({"running": false})));
        assert_eq!(
            start(&agent, &home, &clock, ScannerSettings::default())["running"],
            true
        );
        assert!(agent.monitor.load(Ordering::SeqCst));
    }

    /// A clock whose next `sleep`, once armed, signals and then waits to be
    /// released: holds `pair_poll` inside its wait.
    struct GateClock {
        inner: Arc<TestClock>,
        armed: AtomicBool,
        entered: Mutex<std::sync::mpsc::Sender<()>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl Clock for GateClock {
        fn monotonic(&self) -> Duration {
            self.inner.monotonic()
        }
        fn os_now_seconds(&self) -> Result<i64, StorageError> {
            self.inner.os_now_seconds()
        }
        fn sleep(&self, duration: Duration) {
            if self.armed.swap(false, Ordering::SeqCst) {
                let _ = lock(&self.entered).send(());
                let _ = lock(&self.release).recv();
            }
            self.inner.sleep(duration);
        }
    }

    /// Review fix: the receiver is restarted on another home while
    /// `pair_poll` waits; the completed grant belongs to the identity that
    /// claimed it, so the poll answers `identityChanged` and the new home's
    /// peer store gets nothing.
    #[test]
    fn a_poll_that_ends_after_a_restart_on_another_home_writes_nothing() {
        let clock = TestClock::new();
        let (producer_home, first, second) = (TempHome::new(), TempHome::new(), TempHome::new());
        let producer = Arc::new(RemoteAgent::default());
        start(
            &producer,
            &producer_home,
            &clock,
            ScannerSettings::default(),
        );
        producer
            .listen_configure("127.0.0.1", free_port(), None)
            .unwrap();
        producer.sharing_set(true).unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let gate = Arc::new(GateClock {
            inner: Arc::clone(&clock),
            armed: AtomicBool::new(false),
            entered: Mutex::new(entered_tx),
            release: Mutex::new(release_rx),
        });
        let receiver = Arc::new(RemoteAgent::default());
        let on = |home: &TempHome| -> MakeInputs {
            let (home, gate) = (home.0.clone(), Arc::clone(&gate));
            Arc::new(move || {
                Ok(inputs_with(
                    &home,
                    Arc::clone(&gate) as Arc<dyn Clock>,
                    ScannerSettings::default(),
                ))
            })
        };
        receiver.start(on(&first)).unwrap();
        let first_identity = receiver.status().unwrap()["identityFingerprint"].clone();

        let offer = producer.offer_create(600).unwrap();
        let claim = receiver
            .pair_claim(offer["pairUrl"].as_str().unwrap())
            .unwrap();
        let pending = producer.pending_list().unwrap()[0]["pendingId"]
            .as_str()
            .unwrap()
            .to_owned();
        producer.decide(true, &pending, 1).unwrap();

        gate.armed.store(true, Ordering::SeqCst);
        let polling = Arc::clone(&receiver);
        let handle = claim["handle"].as_u64().unwrap();
        let poll = thread::spawn(move || polling.pair_poll(handle));
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the poll did not reach its wait");
        receiver.start(on(&second)).unwrap();
        assert_ne!(
            receiver.status().unwrap()["identityFingerprint"],
            first_identity
        );
        release_tx.send(()).unwrap();

        assert_eq!(poll.join().unwrap(), Err("identityChanged".into()));
        assert_eq!(
            receiver.peers(),
            Ok(json!([])),
            "the second home got the grant"
        );
    }

    // ----------------------------------------- S3b lazy-start preflight ---

    /// Writes `bytes` to `path` with exact `0600` permissions.
    fn write_private_file(path: &Path, bytes: &[u8]) {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        file.write_all(bytes).unwrap();
    }

    /// Creates `home/a` with `0700` permissions and returns its path.
    fn make_secure_root_dir(home: &Path) -> PathBuf {
        let root = home.join("a");
        std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
            .create(&root)
            .unwrap();
        root
    }

    /// Starts an agent briefly on a fresh `TempHome`, stops it, and returns
    /// its decoded initial `StoredState` (clean: sharing off, no bind_host,
    /// empty grants/offers/pending/terminal).
    fn fresh_clean_state(home: &TempHome) -> StoredState {
        let clock = TestClock::new();
        let agent = Arc::new(RemoteAgent::default());
        start(&agent, home, &clock, ScannerSettings::default());
        let state = agent
            .with_agent(|a| a.runtime().store().state().unwrap())
            .unwrap();
        agent.stop().unwrap();
        state
    }

    #[test]
    fn needs_autostart_none_returns_home_required_in_tests() {
        assert_eq!(needs_autostart(None), Err("homeRequired".into()));
        assert_eq!(
            take(unsafe { crate::remote_ffi::tb_remote_needs_autostart(std::ptr::null()) }),
            json!({"ok": false, "err": "homeRequired"})
        );
    }

    #[test]
    fn needs_autostart_absent_or_clean_homes_return_false_without_creating_anything() {
        // (b) Absent override home: Ok(false) and zero directories/files created.
        let base = TempHome::new();
        let absent = base.0.join("does-not-exist");
        assert!(fs::symlink_metadata(&absent).is_err());
        assert_eq!(needs_autostart(Some(&absent)), Ok(false));
        assert!(
            fs::symlink_metadata(&absent).is_err(),
            "absent override home must not be created"
        );
        let absent_c = c(absent.to_str().unwrap());
        assert_eq!(
            take(unsafe { crate::remote_ffi::tb_remote_needs_autostart(absent_c.as_ptr()) }),
            json!({"ok": true, "data": {"needsAutostart": false}})
        );
        assert!(fs::symlink_metadata(&absent).is_err());

        // (c) Existing clean home with no `a/` directory: Ok(false) and no `a/` created.
        let clean_no_root = TempHome::new();
        assert_eq!(needs_autostart(Some(&clean_no_root.0)), Ok(false));
        assert!(
            fs::symlink_metadata(clean_no_root.0.join("a")).is_err(),
            "missing state root `a/` must not be created"
        );

        // Existing `0700` `a/` directory with neither state.json nor peers.json: Ok(false).
        let empty_root_home = TempHome::new();
        let empty_root = make_secure_root_dir(&empty_root_home.0);
        assert_eq!(needs_autostart(Some(&empty_root_home.0)), Ok(false));
        assert!(fs::read_dir(&empty_root).unwrap().next().is_none());

        // (d) Clean decoded state.json (all fields clean/empty), with and without empty peers.json.
        let clean_state_home = TempHome::new();
        let state = fresh_clean_state(&clean_state_home);
        assert!(!state.reference.sharing_enabled);
        assert!(state.config.bind_host.is_none());
        assert!(state.reference.grants.is_empty());
        assert!(state.reference.offers.is_empty());
        assert!(state.reference.pending.is_empty());
        assert!(state.reference.terminal.is_empty());
        assert_eq!(needs_autostart(Some(&clean_state_home.0)), Ok(false));

        // Add an explicitly empty canonical peers.json: still Ok(false).
        let empty_peers = syrtis_agent::peer_store::encode_peers(&[]).unwrap();
        write_private_file(&clean_state_home.0.join("a").join(PEERS_FILE), &empty_peers);
        assert_eq!(needs_autostart(Some(&clean_state_home.0)), Ok(false));
        let clean_c = c(clean_state_home.0.to_str().unwrap());
        assert_eq!(
            take(unsafe { crate::remote_ffi::tb_remote_needs_autostart(clean_c.as_ptr()) }),
            json!({"ok": true, "data": {"needsAutostart": false}})
        );
    }

    #[test]
    fn needs_autostart_returns_true_for_every_non_empty_state_or_peers_field_in_isolation() {
        let seed_home = TempHome::new();
        let base_state = fresh_clean_state(&seed_home);

        // Helper: write a modified StoredState into a fresh 0700 home/a/state.json and verify
        // it decodes cleanly via syrtis_agent::state_store::decode_state (so `Ok(true)` comes
        // from the field check, not a corrupt-state fallback!).
        let check_state = |label: &str, mutate: fn(&mut StoredState)| {
            let home = TempHome::new();
            let root = make_secure_root_dir(&home.0);
            let mut state = base_state.clone();
            mutate(&mut state);
            let encoded = syrtis_agent::state_store::encode_state(&state).unwrap();
            assert!(
                decode_state(&encoded).is_ok(),
                "{label}: fixture must decode cleanly"
            );
            write_private_file(&root.join(STATE_FILE), &encoded);
            assert_eq!(
                needs_autostart(Some(&home.0)),
                Ok(true),
                "{label}: must require autostart"
            );
            let home_c = c(home.0.to_str().unwrap());
            assert_eq!(
                take(unsafe { crate::remote_ffi::tb_remote_needs_autostart(home_c.as_ptr()) }),
                json!({"ok": true, "data": {"needsAutostart": true}}),
                "{label}: FFI must return needsAutostart=true"
            );
        };

        // 1. sharing_enabled == true alone
        check_state("sharing_enabled", |s| {
            s.reference.sharing_enabled = true;
        });

        // 2. bind_host.is_some() alone
        check_state("bind_host", |s| {
            s.config.bind_host = Some("127.0.0.1".into());
        });

        // 3. offers non-empty alone
        check_state("offers", |s| {
            s.reference.offers.push(syrtis_agent::security::Offer {
                offer_id: [1; 16],
                secret_hash: [2; 32],
                created_at_ms: 1_700_000_000_000,
                expires_at_ms: 4_102_444_800_000,
                state: syrtis_agent::security::OfferState::Active,
            });
        });

        // 4. pending non-empty alone
        check_state("pending", |s| {
            s.reference.pending.push(syrtis_agent::security::Pending {
                pending_id: [3; 16],
                offer_id: [1; 16],
                initiator_static: [4; 32],
                sas_generation: 1,
                sas_code: "1234-5678".into(),
                created_at_ms: 1_700_000_000_000,
                expires_at_ms: 4_102_444_800_000,
                state: syrtis_agent::security::PendingState::AwaitingApproval,
            });
        });

        // 5. grants non-empty alone (including Revoked — needed for Grant status: revoked delivery)
        check_state("grants", |s| {
            let responder_static = s.identity_public().unwrap();
            s.reference.next_auth_epoch = 2;
            s.reference.grants.push(syrtis_agent::security::Grant {
                grant_id: [5; 16],
                initiator_static: [6; 32],
                responder_static,
                scope: syrtis_agent::security::CONSENT_SCOPE,
                endpoints: [1, 2, 3, 4],
                auth_epoch: 1,
                source_scope_generation: 0,
                created_at_ms: 1_700_000_000_000,
                expires_at_ms: 4_102_444_800_000,
                state: GrantState::Revoked,
            });
        });

        // 6. terminal non-empty alone (needed for SEC-SPLIT-02 housekeeping)
        check_state("terminal", |s| {
            s.reference.terminal.push(syrtis_agent::security::Terminal {
                record_id: [7; 16],
                kind: syrtis_agent::security::TerminalKind::Reset,
                auth_epoch: 1,
                terminal_at_ms: 1_700_000_000_000,
                cleanup_complete: false,
            });
        });

        // 7. peers non-empty alone (with clean state.json)
        let peers_home = TempHome::new();
        let peers_root = make_secure_root_dir(&peers_home.0);
        let clean_state_bytes = syrtis_agent::state_store::encode_state(&base_state).unwrap();
        write_private_file(&peers_root.join(STATE_FILE), &clean_state_bytes);
        let peers_bytes = syrtis_agent::peer_store::encode_peers(&[PeerRecord {
            auth_epoch: 1,
            created_at_ms: 1_700_000_000_000,
            expires_at_ms: 4_102_444_800_000,
            grant_id: [8; 16],
            host: "127.0.0.1".into(),
            initiator_static: base_state.identity_public().unwrap(),
            node_label: None,
            pending_id: [9; 16],
            port: 47_123,
            responder_static: [10; 32],
            source_scope_generation: 1,
            state: PeerState::Active,
        }])
        .unwrap();
        assert!(decode_peers(&peers_bytes).is_ok());
        write_private_file(&peers_root.join(PEERS_FILE), &peers_bytes);
        assert_eq!(needs_autostart(Some(&peers_home.0)), Ok(true));
    }

    #[test]
    fn needs_autostart_fails_safe_on_unsafe_or_corrupt_inputs_with_zero_writes() {
        use std::os::unix::fs::symlink;

        // 1. Relative path -> Ok(true), nothing created.
        let rel = Path::new("sa3b-relative-never-created");
        assert!(!rel.exists());
        assert_eq!(needs_autostart(Some(rel)), Ok(true));
        assert!(!rel.exists());
        assert_eq!(needs_autostart(Some(Path::new(""))), Ok(true));

        // 2. Dangling symlink home -> Ok(true), target not created.
        let base = TempHome::new();
        let dangling_target = base.0.join("dangling-target");
        let dangling_link = base.0.join("dangling-link");
        symlink(&dangling_target, &dangling_link).unwrap();
        assert_eq!(needs_autostart(Some(&dangling_link)), Ok(true));
        assert!(
            fs::symlink_metadata(&dangling_target).is_err(),
            "dangling symlink target must not be created"
        );

        // 3. Symlink pointing to an existing valid 0700 empty directory -> Ok(true),
        //    no `a/` created inside target.
        let valid_target = TempHome::new();
        let link_to_valid = base.0.join("link-to-valid");
        symlink(&valid_target.0, &link_to_valid).unwrap();
        assert_eq!(needs_autostart(Some(&link_to_valid)), Ok(true));
        assert!(
            fs::symlink_metadata(valid_target.0.join("a")).is_err(),
            "symlinked valid directory must not be traversed or mutated"
        );

        // 4. Non-directory regular file home -> Ok(true).
        let file_home = base.0.join("regular-file");
        fs::write(&file_home, b"not a dir").unwrap();
        assert_eq!(needs_autostart(Some(&file_home)), Ok(true));

        // 5. 0777 permissions on root `a/` -> Ok(true).
        let world_root_home = TempHome::new();
        let world_root = world_root_home.0.join("a");
        fs::create_dir(&world_root).unwrap();
        fs::set_permissions(&world_root, fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(needs_autostart(Some(&world_root_home.0)), Ok(true));

        // 6. 0777 permissions on home itself -> Ok(true).
        let world_home = TempHome::new();
        let _ = make_secure_root_dir(&world_home.0);
        fs::set_permissions(&world_home.0, fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(needs_autostart(Some(&world_home.0)), Ok(true));
        // Restore mode so TempHome Drop can remove it cleanly if needed.
        fs::set_permissions(&world_home.0, fs::Permissions::from_mode(0o700)).unwrap();

        // 7. 0644 permissions on state.json -> Ok(true).
        let bad_mode_home = TempHome::new();
        let clean_state = fresh_clean_state(&bad_mode_home);
        let state_path = bad_mode_home.0.join("a").join(STATE_FILE);
        assert_eq!(
            needs_autostart(Some(&bad_mode_home.0)),
            Ok(false),
            "control"
        );
        fs::set_permissions(&state_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(needs_autostart(Some(&bad_mode_home.0)), Ok(true));

        // 8. Corrupt JSON in state.json -> Ok(true).
        let corrupt_state_home = TempHome::new();
        let corrupt_root = make_secure_root_dir(&corrupt_state_home.0);
        write_private_file(&corrupt_root.join(STATE_FILE), b"{not valid json");
        assert_eq!(needs_autostart(Some(&corrupt_state_home.0)), Ok(true));

        // 9. Corrupt JSON in peers.json (beside clean state.json) -> Ok(true).
        let corrupt_peers_home = TempHome::new();
        let corrupt_peers_root = make_secure_root_dir(&corrupt_peers_home.0);
        let clean_bytes = syrtis_agent::state_store::encode_state(&clean_state).unwrap();
        write_private_file(&corrupt_peers_root.join(STATE_FILE), &clean_bytes);
        write_private_file(&corrupt_peers_root.join(PEERS_FILE), b"corrupt-peers");
        assert_eq!(needs_autostart(Some(&corrupt_peers_home.0)), Ok(true));
    }

    #[test]
    fn zeroizing_bytes_zeroes_buffer_on_drop() {
        let mut backing = b"sensitive-private-key-and-control-token".to_vec();
        {
            let guard = ZeroizingBytes(&mut backing[..]);
            assert_eq!(guard.0, b"sensitive-private-key-and-control-token");
        }
        assert!(
            backing.iter().all(|&byte| byte == 0),
            "ZeroizingBytes must zero every byte on drop"
        );
    }
}
