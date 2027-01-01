use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tower::ServiceExt;

use super::{counting_provider_script, ExternalProviderVerifier};
use crate::aci::e2ee::E2EE_ALGO_X25519_AESGCM;
use crate::aci::keys::{KeyError, KeyProvider, Quote, Quoter, ALGO_ED25519};
use crate::aci::receipt::{ChannelBinding, UpstreamVerifiedEvent, VerificationResult};
use crate::aci::types::{KeyedPublicKey, TlsSpki};
use crate::aci::upstream::{
    ModelRoute, ModelRouterBackend, PreparedUpstreamRequest, UpstreamBackend, UpstreamError,
    UpstreamRequest, UpstreamResponse,
};
use crate::aci::verifier::{RoutingUpstreamVerifier, StaticUpstreamVerifier};
use crate::aggregator::service::{
    AciService, AciServiceConfig, FixedClock, InMemoryReceiptStore, UpstreamVerificationRequest,
    UpstreamVerifier,
};
use crate::aggregator::session::EvidenceRef;
use crate::aggregator::upstream_config::{
    AttestationScope, UpstreamConfigManager, UpstreamRuntimeOptions, UpstreamVerifierMode,
};
use crate::http::{build_router_with_admin, build_router_with_admin_and_middleware};
use crate::middleware::{Middleware, MiddlewareConfig, PrefixHashKey};

struct SessionKeys(SigningKey);

impl KeyProvider for SessionKeys {
    fn receipt_keys(&self) -> Vec<KeyedPublicKey> {
        vec![KeyedPublicKey {
            key_id: "receipt-fixture".to_string(),
            algo: ALGO_ED25519.to_string(),
            public_key_hex: hex::encode(self.0.verifying_key().as_bytes()),
        }]
    }

    fn sign_receipt(&self, key_id: &str, payload: &[u8]) -> Result<Vec<u8>, KeyError> {
        if key_id != "receipt-fixture" {
            return Err(KeyError::UnknownReceiptKeyId(key_id.to_string()));
        }
        Ok(self.0.sign(payload).to_bytes().to_vec())
    }

    fn e2ee_keys(&self) -> Vec<KeyedPublicKey> {
        let secret = x25519_dalek::StaticSecret::from([8; 32]);
        vec![KeyedPublicKey {
            key_id: "e2ee-fixture".to_string(),
            algo: E2EE_ALGO_X25519_AESGCM.to_string(),
            public_key_hex: hex::encode(x25519_dalek::PublicKey::from(&secret).as_bytes()),
        }]
    }

    fn tls_spkis(&self) -> Vec<TlsSpki> {
        Vec::new()
    }

    fn is_test_only(&self) -> bool {
        true
    }
}

struct UnusedQuoter;

#[async_trait]
impl Quoter for UnusedQuoter {
    async fn get_quote(&self, _report_data: [u8; 32]) -> Result<Quote, KeyError> {
        Err(KeyError::Quote(
            "session test does not request a quote".to_string(),
        ))
    }

    async fn get_quote_raw(&self, _report_data: [u8; 64]) -> Result<Quote, KeyError> {
        Err(KeyError::Quote(
            "session test does not request a quote".to_string(),
        ))
    }
}

struct ProcessVerifier(ExternalProviderVerifier);

#[async_trait]
impl UpstreamVerifier for ProcessVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.0.verify(request).await
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.0.cached(request)
    }

    fn invalidate_mismatch(
        &self,
        request: &UpstreamVerificationRequest,
        previous: &UpstreamVerifiedEvent,
    ) {
        self.0.invalidate_mismatch(request, previous);
    }

    async fn reverify_mismatch(
        &self,
        request: UpstreamVerificationRequest,
        previous: &UpstreamVerifiedEvent,
    ) -> UpstreamVerifiedEvent {
        self.0.reverify_mismatch(request, previous).await
    }
}

struct FixtureBackend(&'static str, Mutex<Vec<String>>);

#[async_trait]
impl UpstreamBackend for FixtureBackend {
    fn response_protocol(
        &self,
        _req: &crate::aci::upstream::PreparedUpstreamRequest,
        _operation: crate::middleware::request_transform::Endpoint,
    ) -> Option<crate::aci::upstream::SseProtocol> {
        None
    }

    fn name(&self) -> &str {
        self.0
    }

    fn url_origin(&self) -> Option<&str> {
        Some("https://provider.example")
    }

    async fn forward(&self, request: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        self.1
            .lock()
            .unwrap()
            .push(body["model"].as_str().unwrap().to_string());
        Ok(UpstreamResponse {
            status_code: 200,
            body: br#"{"id":"chat-router-cache","choices":[]}"#.to_vec(),
            headers: HashMap::new(),
            served_instance_id: None,
            response_attestation: None,
        })
    }

    async fn forward_verified_prepared(
        &self,
        request: PreparedUpstreamRequest,
        event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamResponse, UpstreamError> {
        assert_eq!(
            event.channel_bindings,
            vec![ChannelBinding::TlsSpkiSha256 {
                origin: "https://provider.example".to_string(),
                spki_sha256: "aa".repeat(32),
            }]
        );
        self.forward(request.request).await
    }
}

fn manager(config: Value) -> (tempfile::TempDir, Arc<UpstreamConfigManager>) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("upstreams.json");
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let manager = UpstreamConfigManager::load(
        &path,
        UpstreamRuntimeOptions {
            max_buffered_response_bytes: crate::aci::upstream::MAX_BUFFERED_UPSTREAM_RESPONSE_BYTES,
            verifier_mode: UpstreamVerifierMode::None,
            accepted_subjects: Vec::new(),
            accepted_image_digests: Vec::new(),
            accepted_dstack_kms_root_public_keys: Vec::new(),
            pccs_url: None,
            verifier_cache_seconds: 300,
            connect_timeout_seconds: 10,
            read_timeout_seconds: 600,
            verifier_request_timeout_seconds: 60,
            privatemode_proxy: None,
            allow_stale_tcb: false,
            accepted_dstack_kms_root_ca_public_keys: Vec::new(),
            accepted_dstack_app_ids: None,
        },
    )
    .unwrap();
    (directory, Arc::new(manager))
}

fn service(backend: ModelRouterBackend, verifier: RoutingUpstreamVerifier) -> Arc<AciService> {
    Arc::new(
        AciService::new_with_upstream_verifier(
            Arc::new(SessionKeys(SigningKey::from_bytes(&[7; 32]))),
            Arc::new(UnusedQuoter),
            Arc::new(backend),
            Arc::new(verifier),
            Arc::new(InMemoryReceiptStore::default()),
            AciServiceConfig::for_test(),
            Arc::new(FixedClock(1_700_000_000)),
        )
        .unwrap(),
    )
}

async fn list(app: axum::Router, query: &str) -> Vec<Value> {
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/v1/aci/sessions?{query}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    body["sessions"].as_array().unwrap().clone()
}

async fn pin(app: axum::Router, service: &AciService, model: &str, id: &str) -> Value {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "model": model, "messages": [], "provider": {"aci_session_ids": [id]},
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let receipt = service
        .get_receipt_by_receipt_id(response.headers()["x-receipt-id"].to_str().unwrap())
        .unwrap()
        .document_json()
        .unwrap();
    let verified = receipt["event_log"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["type"] == "upstream.verified")
        .unwrap()
        .clone();
    assert_eq!(verified["session_id"], id);
    to_bytes(response.into_body(), usize::MAX).await.unwrap();
    verified
}

#[tokio::test]
async fn session_listing_matches_pin_gate_across_routes() {
    let (directory, manager) = manager(json!([
        {"name":"a", "provider":"tinfoil", "base_url":"https://provider.example", "models":{"a":"provider-model", "shared":"x"}},
        {"name":"b", "provider":"tinfoil", "base_url":"https://provider.example", "models":{"provider-model":"y", "shared":"z"}},
    ]));
    let counter = directory.path().join("counter");
    let process = Arc::new(ProcessVerifier(ExternalProviderVerifier::with_command_and_cache(
        "tinfoil", AttestationScope::PerRouter,
        counting_provider_script(&counter, "tinfoil", "tinfoil/session-test/v1", json!({
            "type": "tls_spki_sha256", "origin": "https://provider.example", "spki_sha256": "AA".repeat(32),
        })), 5, 300,
    ).unwrap()));
    let representative = manager
        .current_verification_requests(Some("a"), None, false)
        .remove(0);
    assert_eq!(representative.model_id, "provider-model");
    assert_eq!(
        process.verify(representative).await.result,
        VerificationResult::Verified
    );
    let verifier = RoutingUpstreamVerifier::new()
        .add_route("a", "https://provider.example", process)
        .add_route(
            "b",
            "https://provider.example",
            Arc::new(StaticUpstreamVerifier::new(UpstreamVerifiedEvent {
                result: VerificationResult::Verified,
                channel_bindings: vec![ChannelBinding::TlsSpkiSha256 {
                    origin: "https://provider.example".to_string(),
                    spki_sha256: "aa".repeat(32),
                }],
                evidence: Some(
                    serde_json::to_value(EvidenceRef::from_bytes("application/json", b"{}"))
                        .unwrap(),
                ),
                ..Default::default()
            })),
        );
    let a = Arc::new(FixtureBackend("a", Mutex::new(Vec::new())));
    let b = Arc::new(FixtureBackend("b", Mutex::new(Vec::new())));
    let mut backend = ModelRouterBackend::new("fixture");
    for (name, routes, upstream) in [
        ("a", [("a", "provider-model"), ("shared", "x")], a.clone()),
        ("b", [("provider-model", "y"), ("shared", "z")], b.clone()),
    ] {
        for (public, model) in routes {
            backend
                .add_route(
                    ModelRoute::new(public, model, upstream.clone(), format!("{name}:{public}"))
                        .unwrap()
                        .with_is_tee(Some(true)),
                )
                .unwrap();
        }
    }
    let service = service(backend, verifier);
    let plain = build_router_with_admin(service.clone(), manager.clone(), None);
    let listed = list(plain.clone(), "model=a").await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["upstream_name"], "a");
    let id = listed[0]["session_id"].as_str().unwrap();
    let verified = pin(plain.clone(), &service, "shared", id).await;
    assert_eq!(verified["model_id"], "x");
    assert_eq!(*a.1.lock().unwrap(), ["x"]);
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap(),
        "1",
        "cross-model pin must reuse the real verifier cache"
    );
    let alias = list(plain.clone(), "model=provider-model").await;
    assert_eq!(alias.len(), 1);
    assert_eq!(
        alias[0]["upstream_name"], "b",
        "upstream IDs cannot shadow public aliases"
    );
    pin(
        plain.clone(),
        &service,
        "provider-model",
        alias[0]["session_id"].as_str().unwrap(),
    )
    .await;
    assert!(list(plain.clone(), "model=unknown").await.is_empty());
    assert!(list(plain, "model=shared&upstream_name=b").await.is_empty());
    a.1.lock().unwrap().clear();
    b.1.lock().unwrap().clear();
    let control = axum::Router::new().route("/consult/pre", axum::routing::post(|| async { axum::Json(json!({
        "allow":true, "candidates":[{"routeId":"a:shared","format":"openai"},{"routeId":"b:shared","format":"openai"}]
    })) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, control).await.unwrap();
    });
    let middleware = Arc::new(
        Middleware::new(
            PrefixHashKey::new([7; 32]),
            crate::middleware::CacheSaltKey::new([8; 32]),
            &MiddlewareConfig {
                control_url: format!("http://{address}"),
                control_token: None,
                control_timeout_ms: None,
                control_post_timeout_ms: None,
                sse_keepalive_ms: None,
                send_request_features: Some(false),
                provider_names: Default::default(),
            },
        )
        .unwrap(),
    );
    let app = build_router_with_admin_and_middleware(service.clone(), manager, None, middleware);
    let listed = list(app.clone(), "model=shared").await;
    assert_eq!(listed.len(), 2);
    let id = listed
        .iter()
        .find(|session| session["upstream_name"] == "b")
        .unwrap()["session_id"]
        .as_str()
        .unwrap();
    pin(app, &service, "shared", id).await;
    assert!(
        a.1.lock().unwrap().is_empty(),
        "pin-mismatched A must be skipped"
    );
    assert_eq!(*b.1.lock().unwrap(), ["z"]);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

/// Chutes discovery that samples only instance `b`. The first attempt for `a`
/// waits for `release` before it reports its mismatch.
struct SampledBackend {
    attempts_for_a: AtomicUsize,
    release: Notify,
}

#[async_trait]
impl UpstreamBackend for SampledBackend {
    fn response_protocol(
        &self,
        _req: &PreparedUpstreamRequest,
        _operation: crate::middleware::request_transform::Endpoint,
    ) -> Option<crate::aci::upstream::SseProtocol> {
        None
    }

    fn name(&self) -> &str {
        "chutes"
    }

    fn url_origin(&self) -> Option<&str> {
        Some("https://provider.example")
    }

    async fn forward(&self, _request: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        panic!("Chutes must forward over a verified binding");
    }

    async fn forward_verified_prepared(
        &self,
        _request: PreparedUpstreamRequest,
        event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamResponse, UpstreamError> {
        if event.channel_bindings.contains(&chutes_binding("b")) {
            return Ok(UpstreamResponse {
                status_code: 200,
                body: br#"{"id":"chat-b","choices":[]}"#.to_vec(),
                headers: HashMap::new(),
                served_instance_id: Some("b".to_string()),
                response_attestation: None,
            });
        }
        if self.attempts_for_a.fetch_add(1, Ordering::SeqCst) == 0 {
            self.release.notified().await;
        }
        Err(UpstreamError::ChannelBindingMismatch(
            "instance a was not sampled".to_string(),
        ))
    }
}

fn chutes_binding(instance: &str) -> ChannelBinding {
    ChannelBinding::E2eePublicKeySha256 {
        provider: "chutes".to_string(),
        key_id: Some(instance.to_string()),
        algorithm: "chutes-ml-kem-768".to_string(),
        public_key_sha256: "aa".repeat(32),
    }
}

/// The bridge verifies `instances` once, then cannot fetch evidence again.
fn sampled_chutes(
    instances: &[&str],
) -> (
    tempfile::TempDir,
    axum::Router,
    Arc<SampledBackend>,
    std::path::PathBuf,
) {
    let (directory, manager) = manager(json!([{
        "name": "chutes", "provider": "chutes",
        "base_url": "https://provider.example", "models": {"model": "model"},
    }]));
    let runs = directory.path().join("runs");
    let verified = json!({
        "result": "verified",
        "attested_scope": "instance",
        "evidence": EvidenceRef::from_bytes("text/plain", b"evidence"),
        "channel_bindings": instances.iter().map(|id| chutes_binding(id)).collect::<Vec<_>>(),
    });
    let script = r#"cat >/dev/null
printf '1' >> "$1"
if [ "$(cat "$1")" = 1 ]; then
    printf '%s' "$2"
else
    printf '%s' '{"result":"failed","failure":"evidence_unavailable"}'
fi"#;
    let verifier = ExternalProviderVerifier::with_command_and_cache(
        "chutes",
        AttestationScope::PerInstance,
        vec![
            "/bin/sh".into(),
            "-c".into(),
            script.into(),
            "chutes-mismatch-test".into(),
            runs.display().to_string(),
            verified.to_string(),
        ],
        5,
        300,
    )
    .unwrap()
    .with_unavailable_ttl(std::time::Duration::from_secs(60));
    let upstream = Arc::new(SampledBackend {
        attempts_for_a: AtomicUsize::new(0),
        release: Notify::new(),
    });
    let mut backend = ModelRouterBackend::new("fixture");
    backend
        .add_route(
            ModelRoute::new("model", "model", upstream.clone(), "chutes:model")
                .unwrap()
                .with_is_tee(Some(true)),
        )
        .unwrap();
    let service = service(
        backend,
        RoutingUpstreamVerifier::new().add_route(
            "chutes",
            "https://provider.example",
            Arc::new(ProcessVerifier(verifier)),
        ),
    );
    let app = build_router_with_admin(service, manager, None);
    (directory, app, upstream, runs)
}

async fn chat(app: axum::Router, provider: Value) -> (StatusCode, Value) {
    let body = json!({"model": "model", "messages": [], "provider": provider});
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn chutes_mismatch_on_one_instance_keeps_its_verified_sibling() {
    let (_directory, app, upstream, runs) = sampled_chutes(&["a", "b"]);
    upstream.release.notify_one();
    assert_eq!(
        chat(app.clone(), json!({"aci_verified": true})).await.0,
        StatusCode::OK
    );
    let sessions = list(app.clone(), "model=model").await;
    let pin_to_a = sessions
        .iter()
        .find(|session| session["channel_binding"][0]["key_id"] == "a")
        .map(|session| json!({"aci_session_ids": [session["session_id"]]}))
        .unwrap();

    let (status, body) = chat(app.clone(), pin_to_a.clone()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "evidence_unavailable");

    // B stays verified, and A is refused without another bridge run.
    let (status, body) = chat(app.clone(), json!({"aci_verified": true})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(chat(app, pin_to_a).await.0, StatusCode::PRECONDITION_FAILED);
    assert_eq!(std::fs::read_to_string(runs).unwrap(), "11");
}

#[tokio::test]
async fn delayed_chutes_mismatch_keeps_the_cached_failure() {
    let (_directory, app, upstream, runs) = sampled_chutes(&["a"]);
    let request = json!({"aci_verified": true});
    let mut delayed = Box::pin(chat(app.clone(), request.clone()));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while upstream.attempts_for_a.load(Ordering::SeqCst) == 0 {
            assert!(futures_util::poll!(&mut delayed).is_pending());
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the first request must reach the backend");

    // This mismatch runs the bridge, which caches the failure.
    assert_eq!(chat(app, request).await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(std::fs::read_to_string(&runs).unwrap(), "11");

    upstream.release.notify_one();
    let (status, body) = delayed.await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "evidence_unavailable");
    assert_eq!(std::fs::read_to_string(runs).unwrap(), "11");
}

/// Exercise production projection, sealing and store reuse with native events.
pub(in crate::aci::verifier) fn material_service(
    event: UpstreamVerifiedEvent,
    now: u64,
    store: Arc<dyn crate::aggregator::session_store::SessionStore>,
) -> AciService {
    AciService::new_with_upstream_verifier(
        Arc::new(SessionKeys(SigningKey::from_bytes(&[7; 32]))),
        Arc::new(UnusedQuoter),
        Arc::new(FixtureBackend("aci", Mutex::new(Vec::new()))),
        Arc::new(StaticUpstreamVerifier::new(event)),
        Arc::new(InMemoryReceiptStore::default()),
        AciServiceConfig::for_test(),
        Arc::new(FixedClock(now)),
    )
    .unwrap()
    .with_session_store(store)
}
