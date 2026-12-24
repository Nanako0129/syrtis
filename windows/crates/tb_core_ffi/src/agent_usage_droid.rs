//! The Droid card of the quota poll: `agent_factory`'s stored key and billing
//! response as one `PendingOutcome`. A child module of `agent_usage` (declared
//! there), so it uses that module's private types without widening them.

#[cfg(test)]
use super::kiro_deps::Enrich;
use super::kiro_deps::{ResolveCredential, ResolveHistoryScope};
use super::*;
use crate::agent_factory::{self, FactoryCredentialLoad};

type FactoryLoad = Pin<Box<dyn Future<Output = FactoryCredentialLoad>>>;

/// Everything `fetch_droid_pending_with` reaches outside itself. Outside
/// `#[cfg(test)]` the only constructor is `DroidDeps::system()`: the stored
/// key goes to `agent_factory::LIMITS_URL` and nowhere else, with no override
/// and no environment variable.
struct DroidDeps<'a> {
    load_credential: &'a dyn Fn() -> FactoryLoad,
    resolve_credential: &'a ResolveCredential,
    resolve_history_scope: &'a ResolveHistoryScope,
    limits_url: &'a str,
}

fn load_system_credential() -> FactoryLoad {
    Box::pin(agent_factory::factory_credential())
}

impl DroidDeps<'static> {
    fn system() -> Self {
        Self {
            load_credential: &load_system_credential,
            resolve_credential: &agent_account_scope::resolve_credential,
            resolve_history_scope: &agent_account_scope::resolve_history_scope,
            limits_url: agent_factory::LIMITS_URL,
        }
    }
}

pub(super) async fn fetch_droid_pending() -> PendingOutcome {
    fetch_droid_pending_with(&DroidDeps::system()).await
}

async fn fetch_droid_pending_with(deps: &DroidDeps<'_>) -> PendingOutcome {
    let now = Utc::now();
    let outcome = match (deps.load_credential)().await {
        FactoryCredentialLoad::Absent => ProviderFetchOutcome::Absent,
        FactoryCredentialLoad::Terminal(display) => {
            ProviderFetchOutcome::Failure(ProviderFetchFailure::terminal(display))
        }
        FactoryCredentialLoad::Present(credential) => {
            match agent_factory::fetch(credential, deps.limits_url, deps.resolve_credential).await {
                Ok(data) => ProviderFetchOutcome::Success {
                    cache_binding: Some(data.cache_binding),
                    snapshot: AgentUsageSnapshot {
                        account_key: None,
                        merge_scope: None,
                        agy_login_marker: None,
                        // Factory's quota attaches to the existing `droid` usage
                        // tab, the way OpenCode Go attaches to `opencode`.
                        client_id: "droid".to_string(),
                        source: "api".to_string(),
                        updated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
                        identity: data.identity,
                        account_scope: data.account_scope,
                        // The billing response carries no authoritative owner ID.
                        history_scope: (deps.resolve_history_scope)("factory", None),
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
    // Same as the other providers: the clock is read after the outcome.
    PendingOutcome::new("droid", None, "api", outcome)
}

/// The Droid card through its production entry. The key is a fixture, the
/// account-scope rows go to a `TestRefreshScope` temp root, history goes to a
/// recorder that opens no store, and the request goes to a loopback mock.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_account_scope::test_support::TestRefreshScope;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const SENTINEL_KEY: &str = "fk-droid-sentinel-key-3c81af";
    const LIMITS_OK: &str = r#"{
        "hasActiveSubscription": true,
        "limits": {
            "standard": {
                "fiveHour": {"usedPercent": 30, "windowEnd": "2099-01-01T05:00:00Z"},
                "weekly":   {"usedPercent": 15, "windowEnd": "2099-01-07T00:00:00Z"}
            },
            "core": {"monthly": {"usedPercent": 60, "windowEnd": "2099-02-01T00:00:00Z"}}
        }
    }"#;
    const RETRYING: &str = "Factory usage request failed. Retrying automatically.";

    struct Harness {
        scope: Arc<TestRefreshScope>,
        cache: Mutex<ProviderLastGoodCache>,
        recorded: Arc<AtomicUsize>,
        load: Box<dyn Fn() -> FactoryLoad>,
        resolve_credential: Box<ResolveCredential>,
        resolve_history: Box<ResolveHistoryScope>,
        enrich: Box<Enrich>,
        url: String,
    }

    impl Harness {
        fn new(tag: &str, url: String, load: fn() -> FactoryCredentialLoad) -> Self {
            let scope = Arc::new(TestRefreshScope::new("factory", tag));
            let recorded = Arc::new(AtomicUsize::new(0));
            let (credential_scope, history_scope) = (Arc::clone(&scope), Arc::clone(&scope));
            let observed = Arc::clone(&recorded);
            Self {
                cache: Mutex::new(ProviderLastGoodCache::default()),
                recorded,
                load: Box::new(move || Box::pin(async move { load() })),
                resolve_credential: Box::new(move |provider, source, location, marker| {
                    assert_eq!(provider, "factory");
                    credential_scope.resolve_current(source, location, marker)
                }),
                resolve_history: Box::new(move |provider, authoritative| {
                    history_scope.resolve_history(provider, authoritative)
                }),
                enrich: Box::new(move |snapshot, now| {
                    enrich_snapshot_with(snapshot, now, |_, observations, _| {
                        observed.fetch_add(observations.len(), Ordering::SeqCst);
                        Ok(vec![])
                    });
                }),
                scope,
                url,
            }
        }

        fn signed_in(tag: &str, url: String) -> Self {
            Self::new(tag, url, || {
                FactoryCredentialLoad::Present(agent_factory::FactoryCredential::for_test(
                    SENTINEL_KEY,
                ))
            })
        }

        async fn fetch(&self) -> Option<AgentUsageSnapshot> {
            let pending = fetch_droid_pending_with(&DroidDeps {
                load_credential: &*self.load,
                resolve_credential: &*self.resolve_credential,
                resolve_history_scope: &*self.resolve_history,
                limits_url: &self.url,
            })
            .await;
            apply_provider_outcome_with(
                &self.cache,
                pending.client_id,
                pending.failure_source,
                pending.now,
                pending.outcome,
                |snapshot| (self.enrich)(snapshot, pending.now.timestamp()),
            )
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.scope.cleanup();
        }
    }

    /// Answers one connection per entry of `responses` (status, one extra
    /// header line or "", body) and returns every request head it saw,
    /// including any connection beyond the scripted ones.
    async fn limits_mock(
        responses: Vec<(u16, String, &'static str)>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn read_head(stream: &mut tokio::net::TcpStream) -> String {
            let mut head = Vec::new();
            let mut buf = [0_u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut buf).await.unwrap();
                if read == 0 {
                    break;
                }
                head.extend_from_slice(&buf[..read]);
            }
            String::from_utf8(head).unwrap()
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/api/billing/limits",
            listener.local_addr().unwrap()
        );
        let server = tokio::spawn(async move {
            let mut heads = Vec::new();
            for (status, header, body) in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                heads.push(read_head(&mut stream).await);
                let response = format!(
                    "HTTP/1.1 {status} Fixture\r\n{header}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            if let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(std::time::Duration::from_millis(300), listener.accept()).await
            {
                heads.push(read_head(&mut stream).await);
            }
            heads
        });
        (url, server)
    }

    fn plain(status: u16, body: &'static str) -> (u16, String, &'static str) {
        (status, String::new(), body)
    }

    #[test]
    fn production_sends_the_key_to_factorys_api_only() {
        assert_eq!(
            DroidDeps::system().limits_url,
            "https://api.factory.ai/api/billing/limits"
        );
    }

    #[tokio::test]
    async fn a_stored_key_makes_one_request_and_one_droid_card() {
        let (url, server) = limits_mock(vec![plain(200, LIMITS_OK)]).await;
        let harness = Harness::signed_in("droid-ok", url);
        let snapshot = harness.fetch().await.expect("a stored key yields a card");
        assert_eq!(snapshot.client_id, "droid");
        assert_eq!(snapshot.source, "api");
        assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
        let labels: Vec<_> = snapshot
            .windows
            .iter()
            .map(|w| w.label_for_test())
            .collect();
        assert_eq!(labels, ["Standard 5h", "Standard Weekly", "Core Monthly"]);
        assert!(snapshot.account_scope.is_ok());
        assert_eq!(
            snapshot.history_scope.as_ref().ok(),
            harness.scope.resolve_history("factory", None).as_ref().ok()
        );
        assert_eq!(harness.recorded.load(Ordering::SeqCst), 3);

        let heads = server.await.unwrap();
        assert_eq!(heads.len(), 1, "exactly one request");
        assert_eq!(
            heads[0].lines().next().unwrap(),
            "GET /api/billing/limits HTTP/1.1"
        );
        assert_eq!(heads[0].matches(SENTINEL_KEY).count(), 1);
        assert!(heads[0].contains(&format!("authorization: Bearer {SENTINEL_KEY}")));
        let metadata = harness.scope.metadata_bytes();
        assert!(!String::from_utf8_lossy(&metadata).contains(SENTINEL_KEY));
    }

    #[tokio::test]
    async fn no_stored_key_means_no_card_and_no_request() {
        let (url, server) = limits_mock(vec![]).await;
        let harness = Harness::new("droid-absent", url, || FactoryCredentialLoad::Absent);
        assert!(harness.fetch().await.is_none());
        assert!(server.await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unreadable_key_is_an_error_card_and_no_request() {
        let (url, server) = limits_mock(vec![]).await;
        let harness = Harness::new("droid-unreadable", url, || {
            FactoryCredentialLoad::Terminal("fixture reason".to_string())
        });
        let snapshot = harness.fetch().await.unwrap();
        assert_eq!(snapshot.error.as_deref(), Some("fixture reason"));
        assert!(snapshot.windows.is_empty());
        assert!(server.await.unwrap().is_empty());
    }

    /// Fails if `usable_success` does not admit "droid".
    #[tokio::test]
    async fn a_transient_failure_keeps_the_last_good_windows() {
        let (url, server) = limits_mock(vec![plain(200, LIMITS_OK), plain(503, "")]).await;
        let harness = Harness::signed_in("droid-transient", url);
        assert!(harness.fetch().await.unwrap().error.is_none());
        let fallback = harness.fetch().await.unwrap();
        assert_eq!(fallback.windows.len(), 3);
        assert_eq!(fallback.error.as_deref(), Some(RETRYING));
        assert_eq!(server.await.unwrap().len(), 2);
    }

    /// The error texts are fixed: neither the key nor a response body that
    /// repeats it reaches the snapshot.
    #[tokio::test]
    async fn failures_name_the_cause_and_never_the_key() {
        const ECHO: &str = r#"{"error":"fk-droid-sentinel-key-3c81af"}"#;
        let (url, server) = limits_mock(vec![
            plain(200, LIMITS_OK),
            plain(401, ECHO),
            plain(403, ECHO),
            plain(404, ECHO),
            plain(503, ECHO),
            plain(200, ECHO),
        ])
        .await;
        let harness = Harness::signed_in("droid-errors", url);
        let mut errors = Vec::new();
        for _ in 0..6 {
            let snapshot = harness.fetch().await.unwrap();
            let json = serde_json::to_string(&snapshot).unwrap();
            assert!(!json.contains(SENTINEL_KEY), "{json}");
            errors.push(snapshot.error);
        }
        assert_eq!(
            errors.iter().map(Option::as_deref).collect::<Vec<_>>(),
            [
                None,
                Some("Factory API key is invalid or lacks access."),
                Some("Factory API key is invalid or lacks access."),
                Some("Factory billing API rejected the request (status 404)."),
                Some(RETRYING),
                Some("Factory billing API returned no usable quota windows."),
            ]
        );
        assert_eq!(server.await.unwrap().len(), 6);
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let (elsewhere, other) = limits_mock(vec![]).await;
        let (url, server) =
            limits_mock(vec![(302, format!("location: {elsewhere}\r\n"), "")]).await;
        let harness = Harness::signed_in("droid-redirect", url);
        let snapshot = harness.fetch().await.unwrap();
        assert_eq!(
            snapshot.error.as_deref(),
            Some("Factory billing API rejected the request (status 302).")
        );
        assert_eq!(server.await.unwrap().len(), 1);
        assert!(
            other.await.unwrap().is_empty(),
            "nothing else was contacted"
        );
    }
}
