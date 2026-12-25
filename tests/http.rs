//! End-to-end HTTP tests over the axum router.
//!
//! Uses `tower::ServiceExt::oneshot` to drive the router directly,
//! avoiding a TCP listener.

use std::sync::{Arc, Mutex};

mod common;

use async_trait::async_trait;
use axum::{
    body::Bytes,
    body::{to_bytes, Body},
    extract::{RawQuery, State},
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use private_ai_gateway::aci::keys::{verify_receipt_signature, KeyProvider};
use private_ai_gateway::aci::receipt::{
    receipt_signing_input, ChannelBinding, SignedReceipt, UpstreamVerifiedEvent, VerificationResult,
};
use private_ai_gateway::aci::types::{ServiceCapabilities, TlsSpki};
use private_ai_gateway::aci::upstream::{
    PreparedUpstreamRequest, UpstreamBackend, UpstreamError, UpstreamRequest, UpstreamResponse,
    UpstreamStreamResponse,
};
use private_ai_gateway::aggregator::service::{
    AciService, AciServiceConfig, FixedClock, InMemoryReceiptStore, UpstreamVerificationRequest,
    UpstreamVerifier, TEST_NON_TEE_HOST,
};
use private_ai_gateway::aggregator::upstream_config::{
    UpstreamConfigManager, UpstreamRuntimeOptions, UpstreamVerifierMode,
};
use private_ai_gateway::http::{
    build_router, build_router_with_admin, build_router_with_admin_and_middleware,
};
use private_ai_gateway::middleware::{CacheSaltKey, Middleware, MiddlewareConfig, PrefixHashKey};
use serde_json::Value;
use tower::ServiceExt;

use common::{event_from_request, verified_event, StaticKeyProvider, StubQuoter};

const RESPONSE_BODY: &[u8] = br#"{"id":"chat-xyz","object":"chat.completion"}"#;

struct StubUpstream {
    body: Vec<u8>,
    received: Arc<Mutex<Option<Vec<u8>>>>,
}

impl StubUpstream {
    fn new(body: &[u8]) -> (Self, Arc<Mutex<Option<Vec<u8>>>>) {
        let received = Arc::new(Mutex::new(None));
        (
            StubUpstream {
                body: body.to_vec(),
                received: received.clone(),
            },
            received,
        )
    }
}

#[async_trait]
impl UpstreamBackend for StubUpstream {
    fn response_protocol(
        &self,
        _req: &private_ai_gateway::aci::upstream::PreparedUpstreamRequest,
        _operation: private_ai_gateway::middleware::request_transform::Endpoint,
    ) -> Option<private_ai_gateway::aci::upstream::SseProtocol> {
        None
    }

    fn name(&self) -> &str {
        "stub-upstream"
    }
    fn url_origin(&self) -> Option<&str> {
        Some("http://stub-upstream")
    }
    async fn forward(&self, req: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        *self.received.lock().unwrap() = Some(req.body.to_vec());
        let mut headers = std::collections::HashMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());
        Ok(UpstreamResponse {
            response_attestation: None,
            status_code: 200,
            body: self.body.clone(),
            headers,
            served_instance_id: None,
        })
    }

    /// Model `verified-only` stands for a provider that cannot be served
    /// without a verified binding (0G Private Computer).
    fn requires_verified_binding(&self, req: &PreparedUpstreamRequest) -> bool {
        req.model_id == "verified-only"
    }

    async fn forward_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        _event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamResponse, UpstreamError> {
        if req.model_id == "invalid-for-route" {
            return Err(UpstreamError::InvalidRequest(
                "request field \"zz\" is not supported".to_string(),
            ));
        }
        withheld(&req)?;
        self.forward(req.request).await
    }

    async fn forward_stream_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        _event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        withheld(&req)?;
        self.forward_stream_prepared(req).await
    }
}

/// Model `withheld-<status>` answers as an adapter that withholds an
/// unverified body (0G) does: the status alone.
fn withheld(req: &PreparedUpstreamRequest) -> Result<(), UpstreamError> {
    match req.model_id.strip_prefix("withheld-") {
        Some(status) => Err(UpstreamError::Upstream {
            status: status.parse().unwrap(),
        }),
        None => Ok(()),
    }
}

struct TestHarness {
    service: Arc<AciService>,
    received: Arc<Mutex<Option<Vec<u8>>>>,
    receipt_keys: Vec<private_ai_gateway::aci::types::KeyedPublicKey>,
}

fn make_harness() -> TestHarness {
    make_harness_with(None)
}

/// A harness whose service policy does not require upstream verification —
/// the forward-and-record-failed path (there is no per-request opt-out).
fn make_optional_verification_harness() -> TestHarness {
    make_harness_with(None)
}

fn make_harness_with_tls_public_keys(tls_public_keys: Option<Vec<TlsSpki>>) -> TestHarness {
    make_harness_with(tls_public_keys)
}

fn make_harness_with(tls_public_keys: Option<Vec<TlsSpki>>) -> TestHarness {
    let keys = Arc::new(StaticKeyProvider::default());
    let receipt_keys = keys.receipt_keys();
    let quoter = Arc::new(StubQuoter::default());
    let (upstream, received) = StubUpstream::new(RESPONSE_BODY);
    let upstream = Arc::new(upstream);
    let store = Arc::new(InMemoryReceiptStore::default());
    let mut cfg = AciServiceConfig::for_test();
    cfg.service_capabilities = ServiceCapabilities::default();
    cfg.tls_public_keys = tls_public_keys;
    let svc = AciService::new(
        keys,
        quoter,
        upstream,
        store,
        cfg,
        Arc::new(FixedClock(1_700_000_000)),
    )
    .unwrap();
    TestHarness {
        service: Arc::new(svc),
        received,
        receipt_keys,
    }
}

async fn body_bytes(b: Body) -> Vec<u8> {
    to_bytes(b, usize::MAX).await.unwrap().to_vec()
}

fn payload_event(receipt: &SignedReceipt, event_type: &str) -> Value {
    receipt.document_json().unwrap()["event_log"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == event_type)
        .unwrap_or_else(|| panic!("receipt must carry {event_type}"))
        .clone()
}

#[tokio::test]
async fn health_endpoint_reports_ok() {
    let h = make_harness();
    let app = build_router(h.service.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert_eq!(body, serde_json::json!({ "status": "ok" }));
}

#[tokio::test]
async fn cors_exposes_charged_to_header_and_keeps_permissive_rules() {
    let h = make_harness();

    // Non-inference 2xx responses never carry the billing header, but do expose
    // all relied-upon gateway headers by name (works for credentialed browsers too).
    let resp = build_router(h.service.clone())
        .oneshot(
            Request::builder()
                .uri("/health")
                .header("origin", "https://app.example")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!resp.headers().contains_key("x-phala-charged-to"));
    assert_eq!(resp.headers()["access-control-allow-origin"], "*");
    let expose: Vec<String> = resp.headers()["access-control-expose-headers"]
        .to_str()
        .unwrap()
        .split(',')
        .map(|part| part.trim().to_ascii_lowercase())
        .collect();
    for expected in [
        "x-phala-charged-to",
        "x-receipt-id",
        "x-aci-keyset-digest",
        "x-aci-version",
        "x-request-id",
        "request-id",
        "x-typesafe-request-id",
        "x-e2ee-applied",
        "x-e2ee-version",
        "x-e2ee-algo",
        "retry-after",
        "x-ratelimit-limit",
        "x-ratelimit-remaining",
        "x-ratelimit-reset",
    ] {
        assert!(
            expose.contains(&expected.to_string()),
            "missing {expected} in {expose:?}"
        );
    }

    // Preflight stays permissive on origin, methods, and headers.
    let resp = build_router(h.service.clone())
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/v1/chat/completions")
                .header("origin", "https://app.example")
                .header("access-control-request-method", "POST")
                .header(
                    "access-control-request-headers",
                    "authorization,content-type",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["access-control-allow-origin"], "*");
    assert_eq!(resp.headers()["access-control-allow-methods"], "*");
    assert_eq!(resp.headers()["access-control-allow-headers"], "*");
}

#[tokio::test]
async fn attestation_report_endpoint_shape() {
    let h = make_harness();
    let app = build_router(h.service.clone());
    let nonce = "cd20088d763605cf78564e5b35524ad52715419624b76e029582a3652758708d";
    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!("/v1/attestation/report?nonce={nonce}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert_eq!(body.get("api_version").unwrap(), "aci/1");
    assert_eq!(
        body.get("workload_keyset_digest")
            .unwrap()
            .as_str()
            .unwrap(),
        &h.service.workload_keyset_digest()
    );
    assert!(body
        .get("attestation")
        .unwrap()
        .get("report_data")
        .unwrap()
        .is_string());
    assert!(body
        .get("attestation")
        .unwrap()
        .get("workload_keyset")
        .unwrap()
        .is_object());
    // The capability advertisement is empty by default; no E2EE
    // version is wired.
    assert_eq!(
        body.get("service_capabilities")
            .unwrap()
            .get("supported_e2ee_versions")
            .unwrap(),
        &serde_json::Value::Array(vec![])
    );

    // Legacy dstack-vllm-proxy compatibility fields are injected at the top
    // level (and mirrored into each all_attestations entry).
    let quote = body["attestation"]["evidence"]["quote"].as_str().unwrap();
    assert_eq!(body["intel_quote"].as_str().unwrap(), quote);
    let nvidia_payload: serde_json::Value =
        serde_json::from_str(body["nvidia_payload"].as_str().unwrap()).unwrap();
    assert_eq!(nvidia_payload["nonce"], nonce);
    assert_eq!(nvidia_payload["arch"], "HOPPER");
    // No model / no upstream configured → empty GPU evidence placeholder.
    assert_eq!(nvidia_payload["evidence_list"], serde_json::json!([]));
    let first = &body["all_attestations"][0];
    assert_eq!(first["intel_quote"].as_str().unwrap(), quote);

    // The quote binds the legacy report_data layout the old verifier parses:
    // signing_address(20) ‖ zeros(12) ‖ nonce(32). With a 32-byte hex nonce the
    // trailing field is the raw nonce bytes.
    let signing_address = body["signing_address"]
        .as_str()
        .unwrap()
        .trim_start_matches("0x");
    let report_data = body["attestation"]["evidence"]["quote_report_data"]
        .as_str()
        .unwrap();
    assert_eq!(&report_data[0..40], signing_address);
    assert_eq!(&report_data[40..64], &"00".repeat(12));
    assert_eq!(&report_data[64..128], nonce);
}

#[tokio::test]
async fn attestation_report_ed25519_binds_pubkey_identity() {
    // v1 + ed25519: report_data identity is the 32-byte ed25519 public key
    // (not a 20-byte address), then the raw nonce.
    let h = make_harness();
    let app = build_router(h.service.clone());
    let nonce = "cd20088d763605cf78564e5b35524ad52715419624b76e029582a3652758708d";
    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/v1/attestation/report?nonce={nonce}&signing_algo=ed25519"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert_eq!(body["signing_algo"], "ed25519");
    let signing_address = body["signing_address"].as_str().unwrap();
    let report_data = body["attestation"]["evidence"]["quote_report_data"]
        .as_str()
        .unwrap();
    assert_eq!(&report_data[0..64], signing_address);
    assert_eq!(&report_data[64..128], nonce);
}

#[tokio::test]
async fn attestation_report_v2_binds_sha256_of_address_and_tls_spki() {
    // v2: report_data identity is SHA256(signing_key ‖ TLS SPKI fingerprint).
    let spki = "aa".repeat(32);
    let h = make_harness_with_tls_public_keys(Some(vec![TlsSpki {
        domain: Some("api.example.com".to_string()),
        spki_sha256_hex: spki.clone(),
    }]));
    let app = build_router(h.service.clone());
    let nonce = "cd20088d763605cf78564e5b35524ad52715419624b76e029582a3652758708d";
    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/v1/attestation/report?nonce={nonce}&signing_algo=ecdsa&version=2"
                ))
                .header("host", "api.example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    let signing_address = body["signing_address"]
        .as_str()
        .unwrap()
        .trim_start_matches("0x");
    let report_data = body["attestation"]["evidence"]["quote_report_data"]
        .as_str()
        .unwrap();
    let mut preimage = hex::decode(signing_address).unwrap();
    preimage.extend(hex::decode(&spki).unwrap());
    let expected = private_ai_gateway::aci::digest::sha256_hex(&preimage);
    let expected = expected.trim_start_matches("sha256:");
    assert_eq!(&report_data[0..64], expected);
    assert_eq!(&report_data[64..128], nonce);
}

#[tokio::test]
async fn attestation_report_selects_domain_tls_binding_from_host_header() {
    let h = make_harness_with_tls_public_keys(Some(vec![
        TlsSpki {
            domain: Some("api.example.com".to_string()),
            spki_sha256_hex: "aa".repeat(32),
        },
        TlsSpki {
            domain: Some("chat.example.com".to_string()),
            spki_sha256_hex: "bb".repeat(32),
        },
    ]));
    let app = build_router(h.service.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/attestation/report?nonce=abcd")
                .header("host", "Api.Example.COM:443")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    let keyset = body["attestation"]["workload_keyset"].clone();
    let tls_keys = keyset["tls_public_keys"].as_array().unwrap();
    assert_eq!(tls_keys.len(), 2);
    assert_eq!(tls_keys[0]["domain"], "api.example.com");
    assert_eq!(tls_keys[0]["spki_sha256"], "aa".repeat(32));
    assert_eq!(
        body["attestation"]["evidence"]["downstream_tls_binding"],
        serde_json::json!({
            "domain": "api.example.com",
            "spki_sha256": "aa".repeat(32),
        })
    );
}

#[tokio::test]
async fn attestation_report_rejects_unconfigured_domain_tls_binding_host() {
    let h = make_harness_with_tls_public_keys(Some(vec![TlsSpki {
        domain: Some("api.example.com".to_string()),
        spki_sha256_hex: "aa".repeat(32),
    }]));
    let app = build_router(h.service.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/attestation/report?nonce=abcd")
                .header("host", "other.example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert_eq!(body["error"]["type"], "not_found");
}

#[tokio::test]
async fn attestation_report_nonce_null_when_absent() {
    let h = make_harness();
    let app = build_router(h.service.clone());
    // The canonical ACI endpoint binds the statement digest as report_data; the
    // legacy endpoint instead binds the old signing_address ‖ nonce layout.
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/aci/attestation")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();

    // Re-derive report_data with nonce=None and confirm match.
    let stmt = private_ai_gateway::aci::identity::attestation_statement(
        &h.service.workload_keyset_digest(),
        None,
    )
    .unwrap();
    let expected_hex = hex::encode(private_ai_gateway::aci::identity::report_data(&stmt));
    assert_eq!(
        body.get("attestation")
            .unwrap()
            .get("report_data")
            .unwrap()
            .as_str()
            .unwrap(),
        expected_hex
    );
}

#[tokio::test]
async fn chat_default_required_fails_closed_without_verifier() {
    let h = make_harness();
    let app = build_router(h.service.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    br#"{"model":"x","messages":[],"provider":{"aci_verified":true}}"#.to_vec(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    // The refusal is receipt-backed (§7.5): the error carries X-Receipt-Id.
    let receipt_id = resp
        .headers()
        .get("x-receipt-id")
        .expect("refusal must carry X-Receipt-Id")
        .to_str()
        .unwrap()
        .to_string();
    let body = body_bytes(resp.into_body()).await;
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json.get("error")
            .unwrap()
            .get("type")
            .unwrap()
            .as_str()
            .unwrap(),
        "upstream_verification_failed"
    );
    // Upstream MUST NOT have been called.
    assert!(h.received.lock().unwrap().is_none());
    // The refusal receipt hashes the exact error body served.
    let receipt = h.service.get_receipt_by_receipt_id(&receipt_id).unwrap();
    assert_eq!(
        payload_event(&receipt, "response.returned")["body_hash"],
        private_ai_gateway::aci::digest::sha256_hex(&body)
    );
}

#[tokio::test]
async fn direct_messages_image_fetch_5xx_returns_anthropic_400() {
    // Direct path (no control middleware) on the Anthropic surface: an upstream 5xx
    // caused by a client image URL becomes a 400 in the *Anthropic* error envelope,
    // and the classification survives the buffered path (Findings: surface-aware
    // envelope + classify on the cleartext body).
    struct ErrUpstream;
    #[async_trait]
    impl UpstreamBackend for ErrUpstream {
        fn response_protocol(
            &self,
            _req: &private_ai_gateway::aci::upstream::PreparedUpstreamRequest,
            _operation: private_ai_gateway::middleware::request_transform::Endpoint,
        ) -> Option<private_ai_gateway::aci::upstream::SseProtocol> {
            None
        }

        fn name(&self) -> &str {
            "err-upstream"
        }
        fn url_origin(&self) -> Option<&str> {
            Some("http://err-upstream")
        }
        async fn forward(&self, _req: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
            let mut headers = std::collections::HashMap::new();
            headers.insert("content-type".to_string(), "application/json".to_string());
            Ok(UpstreamResponse { response_attestation: None,
                status_code: 500,
                body: br#"{"error":{"message":"403, message='Forbidden', url='https://img.example/x.jpg'","type":"InternalServerError"}}"#.to_vec(),
                headers,
                served_instance_id: None,
            })
        }
        async fn forward_verified_prepared(
            &self,
            req: PreparedUpstreamRequest,
            _event: &UpstreamVerifiedEvent,
        ) -> Result<UpstreamResponse, UpstreamError> {
            self.forward(req.request).await
        }
    }

    let mut cfg = AciServiceConfig::for_test();
    cfg.service_capabilities = ServiceCapabilities::default();
    // Forward-and-record: verification is not required by policy here.
    let svc = Arc::new(
        AciService::new(
            Arc::new(StaticKeyProvider::default()),
            Arc::new(StubQuoter::default()),
            Arc::new(ErrUpstream),
            Arc::new(InMemoryReceiptStore::default()),
            cfg,
            Arc::new(FixedClock(1_700_000_000)),
        )
        .unwrap(),
    );
    let app = build_router(svc.clone());

    let body = serde_json::json!({
        "model": "claude-x",
        "messages": [{ "role": "user", "content": [
            { "type": "image", "source": { "type": "url", "url": "https://img.example/x.jpg" } }
        ]}]
    });
    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .method("POST")
                .uri("/v1/messages")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    // The 400 is receipt-backed (the remap happens in the service before finalize),
    // so it carries an x-receipt-id and the receipt is retrievable — the response is
    // still provable, unlike a header-less body swapped in after signing.
    let receipt_id = resp
        .headers()
        .get("x-receipt-id")
        .expect("image-input 400 must still carry a receipt id")
        .to_str()
        .unwrap()
        .to_string();
    assert!(svc.get_receipt_by_receipt_id(&receipt_id).is_some());
    let json: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    // Anthropic envelope shape (not OpenAI): top-level "type":"error".
    assert_eq!(json["type"], serde_json::json!("error"));
    assert_eq!(
        json["error"]["type"],
        serde_json::json!("invalid_request_error")
    );
    assert!(json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("https://img.example/x.jpg"));
}

/// Every answer, an error included, names the gateway's own request id in the
/// header the surface's SDK reads, so a caller can quote it.
#[tokio::test]
async fn responses_carry_the_gateway_request_id_per_surface() {
    let h = make_harness();
    let routed = r#"{"model":"verified-only","max_tokens":1,"messages":[]}"#;
    let e2ee = ("x-e2ee-version", "2");
    let auth = ("authorization", "Bearer k");
    let provider = ("x-aci-provider", "{}");
    let oversize = ("content-length", "33554433");
    let openai = "x-request-id";
    // (path, request headers, body, status, request-id header)
    type Case<'a> = (
        &'static str,
        &'a [(&'static str, &'static str)],
        &'static str,
        u16,
        &'static str,
    );
    let cases: &[Case] = &[
        ("/v1/chat/completions", &[], routed, 503, openai),
        ("/v1/completions", &[provider], "{}", 400, openai),
        ("/v1/embeddings", &[oversize], "", 413, openai),
        ("/v1/messages", &[], routed, 503, "request-id"),
        ("/v1/responses", &[e2ee], "{}", 400, openai),
        ("/v1/systemone", &[e2ee], "{}", 400, "x-typesafe-request-id"),
        ("/v1/images/generations", &[], "{}", 401, openai),
        ("/v1/audio/transcriptions", &[], "", 401, openai),
        ("/v1/rerank", &[auth, provider], "{}", 400, openai),
    ];
    for (path, headers, body, status, header) in cases {
        let mut request = Request::builder()
            .method("POST")
            .uri(*path)
            .header("content-type", "application/json");
        for (name, value) in *headers {
            request = request.header(*name, *value);
        }
        let resp = build_router(h.service.clone())
            .oneshot(request.body(Body::from(*body)).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), *status, "{path} {headers:?}");
        let id = resp.headers()[*header].to_str().unwrap().to_string();
        assert!(id.starts_with("req_"), "{path}: {id}");
        // An error envelope that carries the id carries the same one.
        let json: Value =
            serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap_or(Value::Null);
        if let Some(in_body) = json["request_id"].as_str() {
            assert_eq!(in_body, id, "{path}");
        }
    }
}

async fn post_chat(h: &TestHarness, body: &str) -> (StatusCode, bool, serde_json::Value) {
    let resp = build_router(h.service.clone())
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let has_receipt = resp.headers().contains_key("x-receipt-id");
    let body = body_bytes(resp.into_body()).await;
    (status, has_receipt, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn chat_route_that_needs_verification_is_refused_when_unverified() {
    // The caller did not ask for verification, but the route cannot be served
    // unverified, so it gets the same receipt-backed refusal.
    let h = make_harness();
    let (status, has_receipt, json) =
        post_chat(&h, r#"{"model":"verified-only","messages":[]}"#).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(has_receipt);
    assert_eq!(json["error"]["type"], "upstream_verification_failed");
    assert!(h.received.lock().unwrap().is_none());
}

#[tokio::test]
async fn chat_request_the_route_cannot_carry_is_a_400() {
    let h = make_harness();
    let (status, _, json) = post_chat(&h, r#"{"model":"invalid-for-route","messages":[]}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"]["type"], "invalid_request_error");
}

/// A withheld upstream status reaches a direct caller, buffered or streamed,
/// as the gateway normalizes that status: the provider's auth and billing
/// refusals are not the caller's, a 2xx without a verifiable body is no
/// success, and a 429 stays a 429.
#[tokio::test]
async fn chat_withheld_upstream_status_is_normalized() {
    let h = make_harness();
    for stream in [false, true] {
        for (upstream, client) in [(401, 502), (402, 502), (403, 502), (204, 502), (429, 429)] {
            let body =
                format!(r#"{{"model":"withheld-{upstream}","messages":[],"stream":{stream}}}"#);
            let (status, _, json) = post_chat(&h, &body).await;
            assert_eq!(
                status.as_u16(),
                client,
                "stream={stream} {upstream}: {json}"
            );
            assert!(
                json["error"]["type"].is_string(),
                "stream={stream} {upstream}: {json}"
            );
        }
    }
    let (_, _, json) = post_chat(&h, r#"{"model":"withheld-429","messages":[]}"#).await;
    assert_eq!(json["error"]["type"], "rate_limit_error");
}

#[tokio::test]
async fn chat_optional_verification_forwards_and_signs_receipt_with_failed_event() {
    let h = make_optional_verification_harness();
    let app = build_router(h.service.clone());

    let request_bytes = br#"{"model":"x","messages":[]}"#.to_vec();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(request_bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let receipt_id = resp
        .headers()
        .get("x-receipt-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(
        resp.headers()
            .get("x-aci-keyset-digest")
            .unwrap()
            .to_str()
            .unwrap(),
        &h.service.workload_keyset_digest()
    );

    let receipt = h
        .service
        .get_receipt_by_receipt_id(&receipt_id)
        .expect("receipt should be retained");

    // Aggregator receipt: upstream.verified must be present even when
    // verification is not required, recorded as failed/no-verifier.
    let uv = payload_event(&receipt, "upstream.verified");
    assert_eq!(uv["result"], "failed");
    assert_eq!(uv["required"], false);

    // request.received body_hash matches the bytes the launcher received.
    let received = payload_event(&receipt, "request.received");
    let expected = private_ai_gateway::aci::digest::sha256_hex(&request_bytes);
    assert_eq!(received["body_hash"].as_str().unwrap(), expected);

    // The signature covers JCS(document minus `signature`) (§7.2).
    let sig = hex::decode(&receipt.signature_hex).unwrap();
    assert!(verify_receipt_signature(
        &h.receipt_keys[0],
        &receipt_signing_input(&receipt.document_json().unwrap()).unwrap(),
        &sig
    ));
}

#[tokio::test]
async fn chat_x_request_hash_is_ignored() {
    let h = make_optional_verification_harness();
    let app = build_router(h.service.clone());

    let request_bytes = br#"{"model":"x","messages":[]}"#.to_vec();
    let attacker_hash = format!("sha256:{}", "00".repeat(32));
    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("x-request-hash", attacker_hash.clone())
                .body(Body::from(request_bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let receipt_id = resp
        .headers()
        .get("x-receipt-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let receipt = h.service.get_receipt_by_receipt_id(&receipt_id).unwrap();
    let received = payload_event(&receipt, "request.received");
    let actual = received["body_hash"].as_str().unwrap().to_string();
    let actual = actual.as_str();
    assert_ne!(
        actual, attacker_hash,
        "the launcher MUST NOT use client-supplied X-Request-Hash"
    );
    let expected = private_ai_gateway::aci::digest::sha256_hex(&request_bytes);
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn attested_session_lookup_returns_audit_record() {
    let h = make_harness();
    let event = UpstreamVerifiedEvent {
        url_origin: Some("https://stub-upstream".to_string()),
        verifier_id: "stub-verifier-1".to_string(),
        evidence: Some(serde_json::json!({
            "digest": "sha256:c66545694666be261c5babe518913c3536f26b1dd34c5f14de71dd7ad1968c1a",
            "data": "data:application/json;base64,eyJmaXh0dXJlIjoic3R1Yi11cHN0cmVhbS1hdHRlc3RhdGlvbiJ9",
        })),
        channel_bindings: vec![ChannelBinding::TlsSpkiSha256 {
            origin: "https://stub-upstream".to_string(),
            spki_sha256: "aa".repeat(32),
        }],
        ..verified_event("stub-upstream", "x")
    };
    let result = h
        .service
        .forward_chat_completion(br#"{"model":"x","messages":[]}"#, None, false, Some(event))
        .await
        .unwrap();
    let session_id = payload_event(&result.receipt, "upstream.verified")["session_id"]
        .as_str()
        .expect("receipt should reference session")
        .to_string();

    let app = build_router(h.service.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!("/v1/aci/sessions/{session_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = body_bytes(resp.into_body()).await;
    // The endpoint serves the exact sealed bytes (§8): their hash IS the id,
    // and the id is not inside the document.
    assert_eq!(
        session_id,
        hex::encode(private_ai_gateway::aci::digest::sha256_raw(&raw))
    );
    let body: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(body["api_version"], "aci/1");
    assert!(body.get("session_id").is_none());
    assert_eq!(body["upstream_name"], "stub-upstream");
    assert_eq!(body["endpoint"], "https://stub-upstream");
    assert_eq!(body["verifier_id"], "stub-verifier-1");
    assert_eq!(body["channel_binding"][0]["type"], "tls_spki_sha256");
    // The by-id record serves the full evidence bundle, including the data-URI.
    assert!(body["evidence"]["data"].is_string());

    // The path takes the 64-hex id exactly as receipts cite it (§8.1); a
    // digest-style `sha256:`-prefixed string is not a session id.
    let app = build_router(h.service.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!("/v1/aci/sessions/sha256:{session_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // Canonical receipt endpoint returns the bare signed receipt (no legacy
    // signature wrapper), addressable by the gateway receipt_id.
    let receipt_id = result.receipt.receipt_id.clone();
    let app = build_router(h.service.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!("/v1/aci/receipts/{receipt_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    // The canonical receipt endpoint serves the §7.2 receipt document.
    assert_eq!(body["api_version"], "aci/1");
    assert!(body["event_log"].is_array());
    assert!(
        body.get("signature").is_some() && body.get("text").is_none(),
        "canonical receipt is the document, not the legacy signature wrapper"
    );

    // Sessions list, filtered by upstream_name.
    let app = build_router(h.service.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/aci/sessions?upstream_name=stub-upstream")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert_eq!(body["api_version"], "aci/1");
    assert!(
        body["sessions"].as_array().unwrap().is_empty(),
        "a router without upstream config lists no sessions"
    );

    // Legacy alias still returns the dstack-vllm-proxy signature wrapper.
    let app = build_router(h.service.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!("/v1/signature/{receipt_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert!(
        body.get("signing_address").is_some() && body.get("receipt").is_some(),
        "legacy alias keeps the signature-wrapper shape"
    );
}

#[tokio::test]
async fn chat_invalid_json_returns_400_before_forwarding() {
    let h = make_harness();
    let app = build_router(h.service.clone());

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from("not json".as_bytes().to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(h.received.lock().unwrap().is_none());
}

#[tokio::test]
async fn receipt_lookup_by_chat_id() {
    let h = make_optional_verification_harness();
    let app = build_router(h.service.clone());

    // Issue a chat completion (opt-out).
    app.clone()
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(br#"{"model":"x","messages":[]}"#.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();

    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .uri("/v1/signature/chat-xyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert_eq!(body.get("api_version").unwrap(), "aci/1");
    assert!(body.get("signature").unwrap().is_string());
    // The embedded receipt is the §7.2 document; it names the chat id.
    assert_eq!(body["receipt"]["chat_id"], "chat-xyz");
}

#[tokio::test]
async fn receipt_lookup_unknown_chat_id_returns_404() {
    let h = make_harness();
    let app = build_router(h.service.clone());

    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/signature/nope")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body: serde_json::Value =
        serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert_eq!(
        body.get("error")
            .unwrap()
            .get("type")
            .unwrap()
            .as_str()
            .unwrap(),
        "not_found"
    );
}

// ---- Model-scoped attestation report (upstream GPU evidence) ----

fn upstream_runtime_options() -> UpstreamRuntimeOptions {
    UpstreamRuntimeOptions {
        max_buffered_response_bytes:
            private_ai_gateway::aci::upstream::MAX_BUFFERED_UPSTREAM_RESPONSE_BYTES,
        verifier_mode: UpstreamVerifierMode::Preverified,
        accepted_subjects: vec![],
        accepted_image_digests: vec![],
        accepted_dstack_kms_root_public_keys: vec![],
        pccs_url: None,
        verifier_cache_seconds: 300,
        connect_timeout_seconds: 10,
        read_timeout_seconds: 30,
        verifier_request_timeout_seconds: 30,
        privatemode_proxy: None,
        allow_stale_tcb: false,
        accepted_dstack_kms_root_ca_public_keys: Vec::new(),
        accepted_dstack_app_ids: None,
    }
}

const TEE_HOST: &str = "tee.example.com";

/// A stub control plane whose TEE catalog lists the test models and one alias.
async fn serve_stub_catalog() -> String {
    let catalog = Router::new().route(
        "/models",
        get(|RawQuery(query): RawQuery| async move {
            let ids: &[&str] = match query.as_deref() {
                Some("tee=true") => &["near/glm", "phala/gemma", "aci/model", "chutes/m"],
                _ => &[],
            };
            let mut data: Vec<Value> = ids
                .iter()
                .map(|id| serde_json::json!({ "id": id }))
                .collect();
            if !data.is_empty() {
                data.push(serde_json::json!({
                    "id": "phala/gemma-latest",
                    "alias_target": { "slug": "phala/gemma", "name": "Gemma" },
                }));
            }
            Json(serde_json::json!({ "object": "list", "data": data }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, catalog).await.unwrap() });
    format!("http://{addr}")
}

/// A router in middleware mode, backed by [`serve_stub_catalog`].
async fn setup_with_config(config_json: &str) -> (tempfile::TempDir, Arc<AciService>, Router) {
    setup_with_control(config_json, serve_stub_catalog().await)
}

/// Holds a verified session with every configured upstream.
struct AlwaysCachedVerifier;

#[async_trait]
impl UpstreamVerifier for AlwaysCachedVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.cached(&request).unwrap()
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        Some(UpstreamVerifiedEvent {
            channel_bindings: vec![ChannelBinding::TlsSpkiSha256 {
                origin: request.url_origin.clone().unwrap(),
                spki_sha256: "11".repeat(32),
            }],
            ..event_from_request(request, VerificationResult::Verified)
        })
    }
}

/// A service routing by `config_json`, and the upstream manager behind it.
fn service_with_config(
    config_json: &str,
) -> (
    tempfile::TempDir,
    Arc<UpstreamConfigManager>,
    Arc<AciService>,
) {
    service_with_verifier(config_json, None)
}

/// [`service_with_config`], with `verifier` in place of the configured one.
fn service_with_verifier(
    config_json: &str,
    verifier: Option<Arc<dyn UpstreamVerifier>>,
) -> (
    tempfile::TempDir,
    Arc<UpstreamConfigManager>,
    Arc<AciService>,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("upstreams.json");
    std::fs::write(&path, config_json).unwrap();
    let manager = Arc::new(UpstreamConfigManager::load(&path, upstream_runtime_options()).unwrap());
    let service = Arc::new(
        AciService::new_with_upstream_verifier(
            Arc::new(StaticKeyProvider::default()),
            Arc::new(StubQuoter::default()),
            manager.backend(),
            verifier.unwrap_or_else(|| manager.verifier()),
            Arc::new(InMemoryReceiptStore::default()),
            AciServiceConfig::for_test(),
            Arc::new(FixedClock(1_700_000_000)),
        )
        .unwrap(),
    );
    (directory, manager, service)
}

fn setup_with_control(
    config_json: &str,
    control_url: String,
) -> (tempfile::TempDir, Arc<AciService>, Router) {
    let (directory, manager, service) = service_with_config(config_json);
    let app = middleware_router(service.clone(), manager, control_url);
    (directory, service, app)
}

fn middleware_router(
    service: Arc<AciService>,
    manager: Arc<UpstreamConfigManager>,
    control_url: String,
) -> Router {
    let middleware = Middleware::new(
        PrefixHashKey::new([7; 32]),
        CacheSaltKey::new([8; 32]),
        &MiddlewareConfig {
            control_url,
            control_token: None,
            control_timeout_ms: Some(2_000),
            control_post_timeout_ms: Some(2_000),
            sse_keepalive_ms: None,
            send_request_features: None,
            provider_names: Default::default(),
        },
    )
    .unwrap();
    build_router_with_admin_and_middleware(service, manager, None, Arc::new(middleware))
}

/// Records the query string and `Authorization` header the stub received.
type CapturedRequest = Arc<Mutex<Option<(String, Option<String>)>>>;

#[derive(Clone)]
struct PhalaStubState {
    captured: CapturedRequest,
    nvidia_payload: Option<String>,
}

async fn phala_attest_handler(
    State(s): State<PhalaStubState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    *s.captured.lock().unwrap() = Some((query.unwrap_or_default(), auth));
    match s.nvidia_payload {
        Some(payload) => Json(serde_json::json!({ "nvidia_payload": payload })).into_response(),
        None => (StatusCode::INTERNAL_SERVER_ERROR, "boom").into_response(),
    }
}

async fn serve_phala_stub(nvidia_payload: Option<String>) -> (String, CapturedRequest) {
    let captured = Arc::new(Mutex::new(None));
    let app = Router::new()
        .route("/v1/attestation/report", get(phala_attest_handler))
        .with_state(PhalaStubState {
            captured: captured.clone(),
            nvidia_payload,
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), captured)
}

const TEST_NONCE: &str = "cd20088d763605cf78564e5b35524ad52715419624b76e029582a3652758708d";

// Decoy entry first, so the test proves matching by model_name (not the first
// entry, not a top-level field).
async fn nearai_attest_handler() -> Response {
    Json(serde_json::json!({
        "gateway_attestation": {},
        "model_attestations": [
            {"model_name": "zai-org/DECOY", "nvidia_payload": "{\"evidence_list\":[\"wrong\"]}"},
            {
                "model_name": "zai-org/GLM-X",
                "nvidia_payload":
                    r#"{"nonce":"x","evidence_list":[{"certificate":"c","evidence":"e"}],"arch":"HOPPER"}"#,
            },
        ],
    }))
    .into_response()
}

#[tokio::test]
async fn attestation_report_extracts_nearai_nvidia_payload_by_model_name() {
    let base = {
        let app = Router::new().route("/v1/attestation/report", get(nearai_attest_handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    };
    let config = format!(
        r#"[{{"name":"nearai-a","provider":"near-ai","base_url":"{base}","models":{{"near/glm":"zai-org/GLM-X"}},"bearer_token":"tok"}}]"#
    );
    let (_directory, _svc, app) = setup_with_config(&config).await;
    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEE_HOST)
                .uri(format!(
                    "/v1/attestation/report?model=near/glm&nonce={TEST_NONCE}&signing_algo=ecdsa"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    // The matching model's nested nvidia_payload is merged at the top level — not
    // the decoy that comes first.
    let nv: Value = serde_json::from_str(body["nvidia_payload"].as_str().unwrap()).unwrap();
    assert_eq!(
        nv["evidence_list"],
        serde_json::json!([{"certificate": "c", "evidence": "e"}])
    );
}

#[tokio::test]
async fn attestation_report_omits_oversized_upstream_evidence_without_reading_body() {
    let upstream = Router::new().route(
        "/v1/attestation/report",
        get(|| async {
            Response::builder()
                .header("content-length", 64 * 1024 * 1024 + 1)
                .body(Body::from_stream(futures_util::stream::pending::<
                    Result<Bytes, std::io::Error>,
                >()))
                .unwrap()
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let config = format!(
        r#"[{{"name":"phala-a","provider":"phala-direct","base_url":"http://{address}","models":{{"phala/gemma":"gemma-up"}}}}]"#
    );
    let (_directory, _svc, app) = setup_with_config(&config).await;
    let response = tokio::time::timeout(std::time::Duration::from_secs(2), app.oneshot(
        Request::builder().header("host", TEE_HOST)
            .uri(format!("/v1/attestation/report?model=phala/gemma&nonce={TEST_NONCE}&signing_algo=ecdsa"))
            .body(Body::empty()).unwrap()
    )).await;
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    let response = response
        .expect("reject oversized evidence from headers")
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(response.into_body()).await).unwrap();
    let nvidia: Value = serde_json::from_str(body["nvidia_payload"].as_str().unwrap()).unwrap();
    assert_eq!(nvidia["evidence_list"], serde_json::json!([]));
    assert_eq!(nvidia["nonce"], TEST_NONCE);
}

#[tokio::test]
async fn attestation_report_merges_upstream_nvidia_payload() {
    let nvidia_payload =
        r#"{"nonce":"x","evidence_list":[{"certificate":"c","evidence":"e"}],"arch":"HOPPER"}"#
            .to_string();
    let (base, captured) = serve_phala_stub(Some(nvidia_payload.clone())).await;
    let config = format!(
        r#"[{{"name":"phala-a","provider":"phala-direct","base_url":"{base}","models":{{"phala/gemma":"gemma-up"}},"bearer_token":"tok"}}]"#
    );
    let (_directory, _svc, app) = setup_with_config(&config).await;

    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEE_HOST)
                .uri(format!(
                    "/v1/attestation/report?model=phala/gemma&nonce={TEST_NONCE}&signing_algo=ecdsa"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();

    // The upstream's real nvidia_payload is merged at the top level and mirrored.
    assert_eq!(body["nvidia_payload"].as_str().unwrap(), nvidia_payload);
    assert_eq!(
        body["all_attestations"][0]["nvidia_payload"]
            .as_str()
            .unwrap(),
        nvidia_payload
    );
    // The gateway's own report fields are untouched.
    let quote = body["attestation"]["evidence"]["quote"].as_str().unwrap();
    assert_eq!(body["intel_quote"].as_str().unwrap(), quote);
    assert!(body["signing_address"].is_string());

    // The upstream was queried with the client nonce, version=2, and the bearer.
    let (query, auth) = captured.lock().unwrap().clone().unwrap();
    assert!(
        query.contains(&format!("nonce={TEST_NONCE}")),
        "query: {query}"
    );
    assert!(query.contains("version=2"), "query: {query}");
    assert_eq!(auth.as_deref(), Some("Bearer tok"));
}

// Upstreams are configured under canonical ids only, so an alias the control
// plane lists must reach the same upstream evidence as the model it points to.
#[tokio::test]
async fn attestation_report_under_an_alias_carries_the_target_models_gpu_evidence() {
    let nvidia_payload = r#"{"nonce":"x","evidence_list":[{"certificate":"c"}],"arch":"HOPPER"}"#;
    let (base, captured) = serve_phala_stub(Some(nvidia_payload.to_string())).await;
    let config = format!(
        r#"[{{"name":"phala-a","provider":"phala-direct","base_url":"{base}","models":{{"phala/gemma":"gemma-up"}}}}]"#
    );
    let (_directory, _svc, app) = setup_with_config(&config).await;
    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEE_HOST)
                .uri(format!(
                    "/v1/attestation/report?model=phala/gemma-latest&nonce={TEST_NONCE}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert_eq!(body["nvidia_payload"], nvidia_payload);
    let (query, _) = captured.lock().unwrap().clone().unwrap();
    assert!(query.contains(TEST_NONCE), "{query}");
}

#[tokio::test]
async fn session_list_resolves_an_alias_to_the_target_models_upstreams() {
    let config = r#"[
        {"name":"gemma-up","provider":"tinfoil","base_url":"https://gemma.example","models":{"phala/gemma":"gemma"}},
        {"name":"other-up","provider":"tinfoil","base_url":"https://other.example","models":{"phala/other":"other"}}
    ]"#;
    let list = |app: Router, host: &'static str, model: &'static str| async move {
        let request = Request::builder()
            .header("host", host)
            .uri(format!("/v1/aci/sessions?model={model}"))
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(request).await.unwrap();
        let status = resp.status();
        let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
        let names: Vec<String> = body["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|session| session["upstream_name"].as_str().unwrap().to_string())
            .collect();
        (status, names)
    };
    let gemma = (StatusCode::OK, vec!["gemma-up".to_string()]);

    let (_directory, manager, service) =
        service_with_verifier(config, Some(Arc::new(AlwaysCachedVerifier)));
    let app = middleware_router(service.clone(), manager.clone(), serve_stub_catalog().await);
    assert_eq!(list(app.clone(), TEE_HOST, "phala/gemma").await, gemma);
    assert_eq!(
        list(app.clone(), TEE_HOST, "phala/gemma-latest").await,
        gemma
    );
    // Not configured and not listed by this host's catalog.
    for (host, model) in [
        (TEE_HOST, "does/not-exist"),
        (TEST_NON_TEE_HOST, "phala/gemma-latest"),
    ] {
        assert_eq!(
            list(app.clone(), host, model).await,
            (StatusCode::OK, vec![]),
            "{host} {model}"
        );
    }

    // Control plane unreachable: a configured id needs no catalog; a name that
    // does is an error, not an empty list.
    let app = middleware_router(service, manager, "http://127.0.0.1:1".into());
    assert_eq!(list(app.clone(), TEE_HOST, "phala/gemma").await, gemma);
    let (status, _) = list(app, TEE_HOST, "phala/gemma-latest").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn attestation_report_plumbs_nvidia_payload_through_aci_service_upstream() {
    // The upstream is another ACI service; this gateway must pass its GPU evidence
    // through verbatim, bound to the client nonce, so the caller still gets GPU
    // attestation from a Phala-direct node further down the chain.
    let nvidia_payload = format!(
        r#"{{"nonce":"{TEST_NONCE}","evidence_list":[{{"certificate":"gpu","evidence":"cc"}}],"arch":"HOPPER"}}"#
    );
    // The phala stub stands in for the upstream aggregator's legacy report.
    let (base, captured) = serve_phala_stub(Some(nvidia_payload.clone())).await;
    // aci-service builds a native verifier eagerly, so a policy is required here
    // (KMS root = secp256k1 generator point) though this path never uses it.
    let config = format!(
        r#"[{{"name":"aci-2","provider":"aci-service","base_url":"{base}","models":{{"aci/model":"aci-up-model"}},"bearer_token":"tok","accepted_subjects":["app-id:0xtest"],"accepted_dstack_kms_root_public_keys":["0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798"]}}]"#
    );
    let (_directory, _svc, app) = setup_with_config(&config).await;

    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEE_HOST)
                .uri(format!(
                    "/v1/attestation/report?model=aci/model&nonce={TEST_NONCE}&signing_algo=ecdsa"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();

    // Plumbed through verbatim, not the empty placeholder.
    assert_eq!(body["nvidia_payload"].as_str().unwrap(), nvidia_payload);

    // Queried with the upstream's own model id and the client nonce.
    let (query, auth) = captured.lock().unwrap().clone().unwrap();
    assert!(query.contains("model=aci-up-model"), "query: {query}");
    assert!(
        query.contains(&format!("nonce={TEST_NONCE}")),
        "query: {query}"
    );
    assert_eq!(auth.as_deref(), Some("Bearer tok"));
}

#[tokio::test]
async fn attestation_report_stops_aci_service_forwarding_at_depth_zero() {
    // Cycle guard: at depth zero the gateway must not fetch the upstream again,
    // degrading to the empty placeholder instead of recursing.
    let (base, captured) =
        serve_phala_stub(Some("{\"evidence_list\":[\"unreached\"]}".to_string())).await;
    let config = format!(
        r#"[{{"name":"aci-2","provider":"aci-service","base_url":"{base}","models":{{"aci/model":"aci-up-model"}},"bearer_token":"tok","accepted_subjects":["app-id:0xtest"],"accepted_dstack_kms_root_public_keys":["0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798"]}}]"#
    );
    let (_directory, _svc, app) = setup_with_config(&config).await;

    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEE_HOST)
                .uri(format!(
                    "/v1/attestation/report?model=aci/model&nonce={TEST_NONCE}"
                ))
                .header("x-aci-forward-depth", "0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();

    // Upstream never queried; report carries the empty placeholder.
    assert!(
        captured.lock().unwrap().is_none(),
        "upstream must not be fetched at depth 0"
    );
    let nv: Value = serde_json::from_str(body["nvidia_payload"].as_str().unwrap()).unwrap();
    assert_eq!(nv["evidence_list"], serde_json::json!([]));
}

#[tokio::test]
async fn attestation_report_generates_nonce_and_merges_when_client_omits_nonce() {
    // No client nonce: the gateway generates one (like dstack-vllm-proxy) and
    // still fetches/merges the upstream GPU evidence, rather than returning an
    // empty placeholder.
    let nvidia_payload =
        r#"{"nonce":"x","evidence_list":[{"certificate":"c","evidence":"e"}],"arch":"HOPPER"}"#
            .to_string();
    let (base, captured) = serve_phala_stub(Some(nvidia_payload.clone())).await;
    let config = format!(
        r#"[{{"name":"phala-a","provider":"phala-direct","base_url":"{base}","models":{{"phala/gemma":"gemma-up"}},"bearer_token":"tok"}}]"#
    );
    let (_directory, _svc, app) = setup_with_config(&config).await;

    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEE_HOST)
                .uri("/v1/attestation/report?model=phala/gemma")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();

    // Real evidence merged (not the empty placeholder).
    assert_eq!(body["nvidia_payload"].as_str().unwrap(), nvidia_payload);
    // The gateway generated a 32-byte hex nonce and queried the upstream with it.
    let (query, _auth) = captured.lock().unwrap().clone().unwrap();
    let generated = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("nonce="))
        .expect("upstream query carries a nonce");
    assert_eq!(generated.len(), 64);
    assert!(generated.chars().all(|c| c.is_ascii_hexdigit()));
}

#[tokio::test]
async fn attestation_report_degrades_to_empty_nvidia_on_upstream_error() {
    let (base, _captured) = serve_phala_stub(None).await; // upstream returns 500
    let config = format!(
        r#"[{{"name":"phala-a","provider":"phala-direct","base_url":"{base}","models":{{"phala/gemma":"gemma-up"}},"bearer_token":"tok"}}]"#
    );
    let (_directory, _svc, app) = setup_with_config(&config).await;

    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEE_HOST)
                .uri(format!(
                    "/v1/attestation/report?model=phala/gemma&nonce={TEST_NONCE}&signing_algo=ecdsa"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    let nvidia: Value = serde_json::from_str(body["nvidia_payload"].as_str().unwrap()).unwrap();
    assert_eq!(nvidia["evidence_list"], serde_json::json!([]));
    assert_eq!(nvidia["nonce"], TEST_NONCE);
}

async fn chutes_instances_handler() -> Json<Value> {
    Json(serde_json::json!({
        "instances": [
            {"instance_id": "inst-1", "e2e_pubkey": "pk-1", "nonces": ["n1"], "config_id": "cfg-1"},
            {"instance_id": "inst-2", "e2e_pubkey": "pk-2", "nonces": ["n2"], "config_id": "cfg-2"},
        ],
        "nonce_expires_in": 60,
    }))
}

// Its config_id differs from the listed one, so the report must take each from its own source.
fn chutes_workload() -> Value {
    serde_json::json!({
        "image_digest": format!("sha256:{}", "ab".repeat(32)),
        "chute_id": "00000000-0000-0000-0000-0000000c1234",
        "config_id": "cfg-other",
    })
}

async fn chutes_evidence_handler() -> Json<Value> {
    Json(serde_json::json!({
        "evidence": [{
            "instance_id": "inst-1",
            "quote": "cXVvdGUtYjY0",
            "gpu_evidence": [{"arch": "HOPPER"}],
        }, {
            "instance_id": "inst-2",
            "quote": "cXVvdGUtYjY0",
            "gpu_evidence": [{"arch": "BLACKWELL"}],
            "workload": chutes_workload(),
            "gpu_evidence_raw": "[{\"arch\": \"BLACKWELL\"}]",
            "nvswitch_evidence_raw": "[]",
        }]
    }))
}

async fn serve_chutes_stub() -> String {
    let app = Router::new()
        .route("/e2e/instances/:chute_id", get(chutes_instances_handler))
        .route("/chutes/:chute_id/evidence", get(chutes_evidence_handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn attestation_report_chutes_multi_instance_shape() {
    let base = serve_chutes_stub().await;
    let config = format!(
        r#"[{{"name":"chutes-a","provider":"chutes","base_url":"{base}","models":{{"chutes/m":"m-up"}},"bearer_token":"tok","chutes_e2ee_api_base":"{base}","chutes_chute_ids":{{"m-up":"00000000-0000-0000-0000-0000000c1234"}}}}]"#
    );
    let (_directory, _svc, app) = setup_with_config(&config).await;

    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEE_HOST)
                .uri("/v1/attestation/report?model=chutes/m")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();

    assert_eq!(body["attestation_type"], "chutes");
    let nonce = body["nonce"].as_str().unwrap();
    let entries = body["all_attestations"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["instance_id"], "inst-1");
    assert_eq!(entries[0]["e2e_pubkey"], "pk-1");
    assert_eq!(entries[0]["nonce"].as_str().unwrap(), nonce);
    assert_eq!(entries[0]["intel_quote"], "cXVvdGUtYjY0");
    assert!(entries[0]["gpu_evidence"].is_array());
    // Before VM image 1.6.0 the entry keeps its original shape.
    assert_eq!(entries[0].as_object().unwrap().len(), 5);

    // From 1.6.0 it carries every other input of the quote's report_data, byte for byte.
    assert_eq!(entries[1]["workload"], chutes_workload());
    assert_eq!(entries[1]["config_id"], "cfg-2");
    assert_eq!(entries[1]["gpu_evidence_raw"], r#"[{"arch": "BLACKWELL"}]"#);
    assert_eq!(entries[1]["nvswitch_evidence_raw"], "[]");
}

// A model-scoped report claims the model runs in a TEE, so it answers only on a
// TEE-only host for a model that host's catalog lists, and fails closed when the
// catalog cannot be read.
#[tokio::test]
async fn attestation_report_refuses_models_the_tee_host_does_not_serve() {
    let config = r#"[{"name":"phala-a","provider":"phala-direct","base_url":"http://127.0.0.1:1","models":{"phala/gemma":"gemma-up","phala/other":"other-up"}}]"#;
    let request = |host: &str, model: &str| {
        Request::builder()
            .header("host", host)
            .uri(format!("/v1/attestation/report?model={model}"))
            .body(Body::empty())
            .unwrap()
    };
    let (_directory, _svc, app) = setup_with_config(config).await;
    // Unknown, and routed by config but not in the host's TEE catalog.
    for model in ["does/not-exist", "phala/other"] {
        let resp = app.clone().oneshot(request(TEE_HOST, model)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{model}");
        let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
        assert_eq!(body["error"]["type"], "not_found");
    }
    // A served model on a host that allows non-TEE.
    let resp = app
        .oneshot(request(TEST_NON_TEE_HOST, "phala/gemma"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // Control plane unreachable: no catalog, no report.
    let (_directory, _svc, app) = setup_with_control(config, "http://127.0.0.1:1".into());
    let resp = app.oneshot(request(TEE_HOST, "phala/gemma")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
}

// Without middleware, a TEE-only host's catalog keeps only models whose upstream
// has a TEE verifier, the legacy report follows that catalog, and the ACI report
// states the host's policy.
#[tokio::test]
async fn direct_mode_tee_only_host_serves_only_tee_models() {
    let config = r#"[
        {"name":"plain","provider":"openai-compatible","base_url":"http://127.0.0.1:1","models":{"plain/model":"m"}},
        {"name":"phala-a","provider":"phala-direct","base_url":"http://127.0.0.1:1","models":{"phala/gemma":"gemma-up"}}
    ]"#;
    let (_directory, manager, service) = service_with_config(config);
    let app = build_router_with_admin(service, manager, None);
    let get = |host: &str, uri: &str| {
        let request = Request::builder()
            .header("host", host)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let app = app.clone();
        async move {
            let resp = app.oneshot(request).await.unwrap();
            let status = resp.status();
            let body = body_bytes(resp.into_body()).await;
            (status, serde_json::from_slice::<Value>(&body).unwrap())
        }
    };
    let ids = |catalog: Value| -> Vec<String> {
        catalog["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["id"].as_str().unwrap().to_string())
            .collect()
    };

    let (_, catalog) = get(TEE_HOST, "/v1/models").await;
    assert_eq!(ids(catalog), ["phala/gemma"]);
    let (_, catalog) = get(TEST_NON_TEE_HOST, "/v1/models").await;
    assert_eq!(ids(catalog), ["plain/model", "phala/gemma"]);

    let (status, _) = get(TEE_HOST, "/v1/attestation/report?model=plain/model").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = get(TEE_HOST, "/v1/attestation/report?model=phala/gemma").await;
    assert_eq!(status, StatusCode::OK);

    for (host, tee_only) in [(TEE_HOST, true), (TEST_NON_TEE_HOST, false)] {
        let (_, report) = get(host, "/v1/aci/attestation").await;
        assert_eq!(
            report["service_capabilities"]["tee_only"], tee_only,
            "{host}"
        );
    }
}

#[test]
fn legacy_ecdsa_signature_uses_the_e2ee_signing_address() {
    // Regression: the legacy ECDSA signature must actually be produced by the
    // E2EE key (the attestation signing_address), not the receipt key. We
    // recover the signer from the signature itself — asserting only the
    // returned signing_address field would still pass if the code signed with
    // the wrong key and merely relabeled the field.
    use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
    use private_ai_gateway::aci::e2ee::E2EE_ALGO_LEGACY_ECDSA;
    use private_ai_gateway::aci::keys::{
        ethereum_address_from_uncompressed_public_key, LEGACY_ALGO_ECDSA,
    };
    use sha3::{Digest, Keccak256};

    let keys = StaticKeyProvider::default();
    let e2ee = keys
        .legacy_e2ee_keys()
        .into_iter()
        .find(|k| k.algo == E2EE_ALGO_LEGACY_ECDSA)
        .expect("legacy secp256k1 e2ee key");
    let expected = ethereum_address_from_uncompressed_public_key(&e2ee.public_key_hex).unwrap();

    let text = "hello";
    let sig = keys.sign_legacy_message(LEGACY_ALGO_ECDSA, text).unwrap();
    assert_eq!(sig.signing_address.to_lowercase(), expected.to_lowercase());

    // Recover the actual signer from `signature` over the Ethereum
    // personal-message hash and confirm it is the E2EE key.
    let sig_bytes = hex::decode(sig.signature.trim_start_matches("0x")).unwrap();
    assert_eq!(sig_bytes.len(), 65, "r || s || v");
    let recid = RecoveryId::from_byte(sig_bytes[64] - 27).expect("recovery id");
    let signature = Signature::from_slice(&sig_bytes[..64]).unwrap();
    let prehash =
        Keccak256::digest(format!("\x19Ethereum Signed Message:\n{}{text}", text.len()).as_bytes());
    let recovered = VerifyingKey::recover_from_prehash(&prehash, &signature, recid).unwrap();
    let recovered_addr = ethereum_address_from_uncompressed_public_key(&hex::encode(
        recovered.to_sec1_point(false).as_bytes(),
    ))
    .unwrap();
    assert_eq!(
        recovered_addr.to_lowercase(),
        expected.to_lowercase(),
        "legacy ecdsa signature must recover to the E2EE signing_address"
    );
}

// --- restored from main (#102 retirement, §5.3 constraint validation) ---

#[tokio::test]
async fn retired_x_upstream_verification_header_is_rejected() {
    let h = make_harness();
    let app = build_router(h.service.clone());

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("x-upstream-verification", "required")
                .body(Body::from(br#"{"model":"x","messages":[]}"#.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("provider.aci_verified"));
    assert!(h.received.lock().unwrap().is_none());
}

#[tokio::test]
async fn provider_aci_block_is_validated_fail_closed_and_not_forwarded() {
    // This harness has no route classed as attested, so the prompt must not
    // forward.
    let h = make_harness();
    let app = build_router(h.service.clone());

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    br#"{"model":"x","messages":[],"provider":{"aci_verified":true}}"#.to_vec(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(h.received.lock().unwrap().is_none());

    // Malformed or contradictory constraints are 400s; none may silently
    // downgrade to unrestricted routing.
    for body in [
        br#"{"model":"x","messages":[],"provider":{"aci_verified":"yes"}}"#.as_slice(),
        br#"{"model":"x","messages":[],"provider":{"aci_session_ids":[]}}"#.as_slice(),
        br#"{"model":"x","messages":[],"provider":{"aci_verified":false,"aci_session_ids":["as_one"]}}"#.as_slice(),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder().header("host", TEST_NON_TEE_HOST)
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_vec()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
    assert!(h.received.lock().unwrap().is_none());

    // These controls belong to the gateway, not the provider protocol. On a
    // non-restricting request they are removed while unrelated provider fields
    // are preserved for a direct upstream.
    let resp = app
        .oneshot(
            Request::builder().header("host", TEST_NON_TEE_HOST)
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    br#"{"model":"x","messages":[],"provider":{"aci_verified":false,"custom":"keep"}}"#.to_vec(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let forwarded: Value = serde_json::from_slice(
        h.received
            .lock()
            .unwrap()
            .as_deref()
            .expect("request should reach the direct upstream"),
    )
    .unwrap();
    assert!(forwarded["provider"].get("aci_verified").is_none());
    assert_eq!(forwarded["provider"]["custom"], "keep");
}

#[tokio::test]
async fn chat_unconstrained_forwards_and_signs_receipt_with_failed_event() {
    let h = make_harness();
    let app = build_router(h.service.clone());

    let request_bytes = br#"{"model":"x","messages":[]}"#.to_vec();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(request_bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let receipt_id = resp
        .headers()
        .get("x-receipt-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let receipt = h
        .service
        .get_receipt_by_receipt_id(&receipt_id)
        .expect("receipt should be retained");

    // An aggregator receipt always carries `upstream.verified`. For an
    // unconstrained request it records the honest state — failed, and not
    // required — rather than omitting the event.
    let uv = payload_event(&receipt, "upstream.verified");
    assert_eq!(uv["result"], "failed");
    assert_eq!(uv["required"], false);

    assert_eq!(
        payload_event(&receipt, "request.received")["body_hash"],
        private_ai_gateway::aci::digest::sha256_hex(&request_bytes)
    );
}

#[tokio::test]
async fn oversized_body_is_a_json_413() {
    // A body past the 32 MiB inference limit must be a proper JSON 413, not
    // the extractor's bare connection reset. (The OpenAI envelope shape carries
    // no request id by design; the /v1/messages test below covers the id.)
    let h = make_harness();
    let app = build_router(h.service.clone());
    let oversize = vec![b'a'; 33 * 1024 * 1024];
    let len = oversize.len();
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("content-length", len.to_string())
                .body(Body::from(oversize))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let body = body_bytes(resp.into_body()).await;
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["error"]["type"], "invalid_request_error");
    assert!(value["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("32 MiB"));
}

#[tokio::test]
async fn oversized_chunked_body_without_content_length_is_still_a_413() {
    // No content-length: the fast reject cannot fire, so this exercises the
    // limited read itself — the error must be recognized as the length limit
    // wherever it sits in the wrapper chain, not fall back to a 400.
    let h = make_harness();
    let app = build_router(h.service.clone());
    let chunks: Vec<Result<Bytes, std::io::Error>> = (0..33)
        .map(|_| Ok(Bytes::from(vec![b'a'; 1024 * 1024])))
        .collect();
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from_stream(futures_util::stream::iter(chunks)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let value: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert_eq!(value["error"]["type"], "invalid_request_error");
}

/// An upstream whose forward always reports the gateway client's own deadline.
struct TimingOutStubUpstream;

#[async_trait]
impl UpstreamBackend for TimingOutStubUpstream {
    fn response_protocol(
        &self,
        _req: &private_ai_gateway::aci::upstream::PreparedUpstreamRequest,
        _operation: private_ai_gateway::middleware::request_transform::Endpoint,
    ) -> Option<private_ai_gateway::aci::upstream::SseProtocol> {
        None
    }

    fn name(&self) -> &str {
        "stub-timeout-upstream"
    }
    fn url_origin(&self) -> Option<&str> {
        Some("http://stub-timeout-upstream")
    }
    async fn forward(&self, _req: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        Err(UpstreamError::Timeout("read timeout".to_string()))
    }
    async fn forward_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        _event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamResponse, UpstreamError> {
        self.forward(req.request).await
    }
}

#[tokio::test]
async fn direct_messages_timeout_is_an_anthropic_504() {
    // The /v1/messages surface answers in the Anthropic envelope shape — a
    // top-level "type":"error" carrying the request id — not the OpenAI shape.
    let keys = Arc::new(StaticKeyProvider::default());
    let svc = AciService::new(
        keys,
        Arc::new(StubQuoter::default()),
        Arc::new(TimingOutStubUpstream),
        Arc::new(InMemoryReceiptStore::default()),
        AciServiceConfig::for_test(),
        Arc::new(FixedClock(1_700_000_000)),
    )
    .unwrap();
    let app = build_router(Arc::new(svc));
    let resp = app
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .method("POST")
                .uri("/v1/messages")
                .header("content-type", "application/json")
                .body(Body::from(br#"{"model":"x","messages":[]}"#.to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
    let value: Value = serde_json::from_slice(&body_bytes(resp.into_body()).await).unwrap();
    assert_eq!(value["type"], "error");
    assert_eq!(value["error"]["type"], "timeout_error");
    assert!(value["request_id"]
        .as_str()
        .unwrap_or("")
        .starts_with("req_"));
}

#[tokio::test]
async fn configured_backend_publishes_receipt_before_terminal_then_pending_disconnect() {
    configured_backend_terminal_receipt("text/event-stream", false).await;
}

#[tokio::test]
async fn empty_content_type_uses_one_source_hash_writer_on_normal_and_early_streams() {
    for early in [false, true] {
        configured_backend_terminal_receipt("", early).await;
    }
}

async fn configured_backend_terminal_receipt(content_type: &'static str, early: bool) {
    use std::time::Duration;

    use axum::routing::post;
    use futures_util::StreamExt;
    use private_ai_gateway::http::build_router_with_admin_and_middleware;
    use private_ai_gateway::middleware::{
        CacheSaltKey, Middleware, MiddlewareConfig, PrefixHashKey,
    };
    use serde_json::json;

    const SOURCE: &[u8] = concat!(
        "data: {\"id\":\"configured-terminal\",\"model\":\"upstream\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5}}\n\n",
        "data: [DONE]\n\n"
    ).as_bytes();
    let (sent, mut reports) = tokio::sync::mpsc::unbounded_channel();
    let headers_ready = Arc::new(tokio::sync::Notify::new());
    let upstream_headers = headers_ready.clone();
    let fixture = Router::new()
        .route(
            "/v1/chat/completions",
            post(move || {
                let headers_ready = upstream_headers.clone();
                async move {
                    if early {
                        headers_ready.notified().await;
                    }
                    (
                        [("content-type", content_type)],
                        Body::from_stream(
                            futures_util::stream::once(async {
                                Ok::<_, std::io::Error>(Bytes::from_static(SOURCE))
                            })
                            .chain(futures_util::stream::pending()),
                        ),
                    )
                }
            }),
        )
        .route(
            "/consult/pre",
            post(|| async {
                Json(json!({"allow":true,"candidates":[{"routeId":"fixture:public","format":"openai"}]}))
            }),
        )
        .route(
            "/consult/post",
            post(move |Json(body): Json<Value>| {
                let sent = sent.clone();
                async move {
                    sent.send(body).unwrap();
                    StatusCode::OK
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, fixture).await.unwrap() });
    let manager = common::session_config(json!([{
        "name":"fixture", "provider":"openai-compatible",
        "base_url":format!("http://{address}"), "models":{"public":"upstream"}
    }]));
    let service = Arc::new(
        AciService::new(
            Arc::new(StaticKeyProvider::default()),
            Arc::new(StubQuoter::default()),
            manager.backend(),
            Arc::new(InMemoryReceiptStore::default()),
            AciServiceConfig::for_test(),
            Arc::new(FixedClock(1_700_000_000)),
        )
        .unwrap(),
    );
    let middleware = Arc::new(
        Middleware::new(
            PrefixHashKey::new([7; 32]),
            CacheSaltKey::new([8; 32]),
            &MiddlewareConfig {
                control_url: format!("http://{address}"),
                control_token: None,
                control_timeout_ms: Some(2_000),
                control_post_timeout_ms: Some(2_000),
                sse_keepalive_ms: Some(if early { 1 } else { 0 }),
                send_request_features: Some(false),
                provider_names: Default::default(),
            },
        )
        .unwrap(),
    );
    let app = build_router_with_admin_and_middleware(service.clone(), manager, None, middleware);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("authorization", "Bearer fixture-key")
                .body(Body::from(
                    r#"{"model":"public","messages":[],"stream":true}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let header_receipt_id = response
        .headers()
        .get("x-receipt-id")
        .map(|value| value.to_str().unwrap().to_owned());
    let mut body = response.into_body().into_data_stream();
    let mut wire = Vec::new();
    if early {
        wire.extend_from_slice(&body.next().await.unwrap().unwrap());
        assert_eq!(wire, b": PROCESSING\n\n");
        headers_ready.notify_one();
    }
    while !wire.ends_with(b"data: [DONE]\n\n") {
        wire.extend_from_slice(
            &tokio::time::timeout(Duration::from_secs(2), body.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
        );
    }
    // Early headers precede candidate selection and can have no reserved id.
    let response_id = std::str::from_utf8(&wire)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .find_map(|data| {
            serde_json::from_str::<Value>(data)
                .ok()
                .and_then(|value| value["id"].as_str().map(str::to_owned))
        })
        .unwrap();
    let receipt_id = service
        .get_receipt_by_chat_id(&response_id)
        .unwrap()
        .receipt_id;
    if let Some(header_receipt_id) = header_receipt_id {
        assert_eq!(header_receipt_id, receipt_id);
    }
    // No EOF has arrived and the client never polls the body after the terminal.
    let receipt = app
        .oneshot(
            Request::builder()
                .header("host", TEST_NON_TEE_HOST)
                .uri(format!("/v1/aci/receipts/{receipt_id}"))
                .header("authorization", "Bearer fixture-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(receipt.status(), StatusCode::OK);
    let document: Value = serde_json::from_slice(&body_bytes(receipt.into_body()).await).unwrap();
    let events = document["event_log"].as_array().unwrap();
    for (kind, bytes) in [
        ("response.received", SOURCE),
        ("response.returned", wire.as_slice()),
    ] {
        assert_eq!(
            events.iter().find(|event| event["type"] == kind).unwrap()["body_hash"],
            private_ai_gateway::aci::digest::sha256_hex(bytes),
            "{kind}: content_type={content_type:?}, early={early}"
        );
    }
    assert!(reports.try_recv().is_err());
    drop(body);
    let report = tokio::time::timeout(Duration::from_secs(2), reports.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report["status"], 200);
    assert_eq!(report["selectedRouteId"], "fixture:public");
    assert_eq!(
        report["usage"],
        json!({"prompt_tokens":2,"completion_tokens":3,"total_tokens":5})
    );
    assert!(reports.try_recv().is_err());
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn accepted_releases_endpoint_returns_404_when_unset_and_list_when_configured() {
    use private_ai_gateway::aggregator::accepted_releases::{
        AcceptedReleaseList, AcceptedReleases,
    };

    let (upstream, _) = StubUpstream::new(RESPONSE_BODY);
    let unconfigured = Arc::new(
        AciService::new(
            Arc::new(StaticKeyProvider::default()),
            Arc::new(StubQuoter::default()),
            Arc::new(upstream),
            Arc::new(InMemoryReceiptStore::default()),
            AciServiceConfig::for_test(),
            Arc::new(FixedClock(1_700_000_000)),
        )
        .unwrap(),
    );
    let response = build_router(unconfigured)
        .oneshot(
            Request::builder()
                .uri("/v1/accepted-releases")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let list_text = serde_json::json!({
        "schema": "accepted-releases/v1",
        "sequence": 4,
        "workloads": {
            "embed": {
                "models": ["org/embed"],
                "enforce": true,
                "releases": [{
                    "release": "embed/2026-01-01",
                    "apps": [{
                        "kms": "base",
                        "app_id": "0000000000000000000000000000000000000001",
                        "compose_hash": "11".repeat(32)
                    }]
                }]
            }
        }
    })
    .to_string();
    let (upstream, _) = StubUpstream::new(RESPONSE_BODY);
    let mut cfg = AciServiceConfig::for_test();
    cfg.accepted_releases = Some(Arc::new(AcceptedReleases::fixed(
        AcceptedReleaseList::parse(&list_text).unwrap(),
    )));
    let configured = Arc::new(
        AciService::new(
            Arc::new(StaticKeyProvider::default()),
            Arc::new(StubQuoter::default()),
            Arc::new(upstream),
            Arc::new(InMemoryReceiptStore::default()),
            cfg,
            Arc::new(FixedClock(1_700_000_000)),
        )
        .unwrap(),
    );
    let response = build_router(configured)
        .oneshot(
            Request::builder()
                .uri("/v1/accepted-releases")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_slice(&body_bytes(response.into_body()).await).unwrap();
    assert_eq!(body["sequence"], 4);
    assert_eq!(body["verified_at"], Value::Null);
    assert_eq!(body["sha256"].as_str().map(str::len), Some(64));
    assert_eq!(body["list"]["schema"], "accepted-releases/v1");
}
