//! OHTTP E2EE (v3) gateway: requests sealed with a standard OHTTP client and
//! served through the router (`spec/ohttp-e2ee.md`).

use std::collections::HashMap;
use std::io::{self, Cursor};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, UNIX_EPOCH};

mod common;

use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::State,
    http::{Request, StatusCode},
    routing, Json, Router,
};
use futures_util::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use futures_util::{StreamExt, TryStreamExt};
use private_ai_gateway::aci::ohttp::OHTTP_KEY_ALGO;
use private_ai_gateway::aci::receipt::{UpstreamVerifiedEvent, VerificationResult};
use private_ai_gateway::aci::upstream::{
    PreparedUpstreamRequest, SseProtocol, UpstreamBackend, UpstreamError, UpstreamRequest,
    UpstreamResponse, UpstreamStreamResponse,
};
use private_ai_gateway::aggregator::service::{
    AciService, AciServiceConfig, FixedClock, InMemoryReceiptStore, UpstreamVerificationRequest,
    UpstreamVerifier, TEST_NON_TEE_HOST,
};
use private_ai_gateway::aggregator::upstream_config::{
    UpstreamConfigManager, UpstreamRuntimeOptions, UpstreamVerifierMode,
};
use private_ai_gateway::http::{build_router, build_router_with_admin_and_middleware};
use private_ai_gateway::middleware::request_transform::Endpoint;
use private_ai_gateway::middleware::{CacheSaltKey, Middleware, MiddlewareConfig, PrefixHashKey};
use serde_json::{json, Value};
use sha2::Digest as _;
use tokio::sync::Notify;
use tower::ServiceExt;

use common::{event_from_request, StaticKeyProvider, StubQuoter};

const NOW: u64 = 1_700_000_000;
/// A TEE-only hostname: `AciServiceConfig::for_test` allows only `non-tee.test`.
const HOST: &str = "api.example.com";
const GATEWAY: &str = "/.well-known/ohttp-gateway";
const CHUNKED: &str = "message/ohttp-chunked-req";
const WHOLE: &str = "message/ohttp-req";
const CHAT: &[u8] = br#"{"id":"chat-1","object":"chat.completion","choices":[]}"#;
const FIRST_EVENT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n";
const LAST_EVENTS: &str =
    "data: {\"choices\":[{\"delta\":{\"content\":\"last\"}}]}\n\ndata: [DONE]\n\n";

/// Routes `tee/*` models to an attested upstream and anything else to a
/// non-TEE one; streams hold their second event until released.
struct Upstream {
    received: Arc<Mutex<Vec<Value>>>,
    release: Arc<Notify>,
}

#[async_trait]
impl UpstreamBackend for Upstream {
    fn name(&self) -> &str {
        "stub"
    }
    fn url_origin(&self) -> Option<&str> {
        Some("https://stub.example")
    }
    fn prepare(&self, req: UpstreamRequest) -> Result<PreparedUpstreamRequest, UpstreamError> {
        let body: Value = serde_json::from_slice(&req.body).unwrap_or_default();
        let model = body["model"].as_str().unwrap_or_default().to_string();
        Ok(PreparedUpstreamRequest {
            upstream_name: self.name().to_string(),
            url_origin: self.url_origin().map(str::to_string),
            is_tee: Some(model.starts_with("tee/")),
            route_id: Some(model.clone()),
            model_id: model,
            request: req,
        })
    }
    fn response_protocol(
        &self,
        _req: &PreparedUpstreamRequest,
        _operation: Endpoint,
    ) -> Option<SseProtocol> {
        None
    }
    async fn forward(&self, req: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        self.received
            .lock()
            .unwrap()
            .push(serde_json::from_slice(&req.body).unwrap());
        Ok(UpstreamResponse {
            status_code: 200,
            body: CHAT.to_vec(),
            headers: HashMap::from([("content-type".to_string(), "application/json".to_string())]),
            served_instance_id: None,
            response_attestation: None,
        })
    }
    async fn forward_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        _event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamResponse, UpstreamError> {
        self.forward(req.request).await
    }
    async fn forward_stream(
        &self,
        req: UpstreamRequest,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        self.received
            .lock()
            .unwrap()
            .push(serde_json::from_slice(&req.body).unwrap());
        let release = self.release.clone();
        let body =
            futures_util::stream::once(async { Ok(Bytes::from_static(FIRST_EVENT.as_bytes())) })
                .chain(futures_util::stream::once(async move {
                    release.notified().await;
                    Ok(Bytes::from_static(LAST_EVENTS.as_bytes()))
                }));
        Ok(UpstreamStreamResponse {
            status_code: 200,
            headers: HashMap::from([("content-type".to_string(), "text/event-stream".to_string())]),
            body: Box::pin(body),
            served_instance_id: None,
        })
    }
    async fn forward_stream_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        _event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        self.forward_stream(req.request).await
    }
    async fn models(&self) -> Result<UpstreamResponse, UpstreamError> {
        let list = json!({"object": "list", "data": [{"id": "tee/model"}, {"id": "plain/model"}]});
        Ok(UpstreamResponse {
            status_code: 200,
            body: serde_json::to_vec(&list).unwrap(),
            headers: HashMap::new(),
            served_instance_id: None,
            response_attestation: None,
        })
    }
}

struct Verifier;

#[async_trait]
impl UpstreamVerifier for Verifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        event_from_request(&request, VerificationResult::Verified)
    }
}

struct Harness {
    service: Arc<AciService>,
    app: Router,
    received: Arc<Mutex<Vec<Value>>>,
    release: Arc<Notify>,
}

fn service() -> (Arc<AciService>, Arc<Mutex<Vec<Value>>>, Arc<Notify>) {
    let received = Arc::new(Mutex::new(Vec::new()));
    let release = Arc::new(Notify::new());
    let mut config = AciServiceConfig::for_test();
    config.service_capabilities.supported_e2ee_versions =
        vec!["2".to_string(), "2.1".to_string(), "3".to_string()];
    let service = AciService::new_with_upstream_verifier(
        Arc::new(StaticKeyProvider::default()),
        Arc::new(StubQuoter::default()),
        Arc::new(Upstream {
            received: received.clone(),
            release: release.clone(),
        }),
        Arc::new(Verifier),
        Arc::new(InMemoryReceiptStore::default()),
        config,
        Arc::new(FixedClock(NOW)),
    )
    .unwrap();
    (Arc::new(service), received, release)
}

fn harness() -> Harness {
    let (service, received, release) = service();
    Harness {
        app: build_router(service.clone()),
        service,
        received,
        release,
    }
}

type Log = Arc<Mutex<Vec<Value>>>;

/// The bodies a control plane received at `POST /seen-requests` and
/// `POST /consult/pre`.
#[derive(Clone, Default)]
struct ControlLog {
    seen: Log,
    pre: Log,
}

/// A middleware-mode router whose control plane answers `POST /seen-requests`
/// with `seen_status`, and `POST /consult/pre` with `pre_status`, admitting
/// the request to its model on `200`.
async fn harness_with_control(seen_status: u16, pre_status: u16) -> (Harness, ControlLog) {
    let log = ControlLog::default();
    let control = Router::new()
        .route(
            "/seen-requests",
            routing::post(
                move |State(log): State<ControlLog>, Json(body): Json<Value>| async move {
                    log.seen.lock().unwrap().push(body);
                    StatusCode::from_u16(seen_status).unwrap()
                },
            ),
        )
        .route(
            "/consult/pre",
            routing::post(
                move |State(log): State<ControlLog>, Json(body): Json<Value>| async move {
                    log.pre.lock().unwrap().push(body);
                    let admit = json!({
                        "allow": true,
                        "candidates": [{"routeId": "tee/model", "format": "openai"}],
                    });
                    (StatusCode::from_u16(pre_status).unwrap(), Json(admit))
                },
            ),
        )
        .route("/consult/post", routing::post(|| async { StatusCode::OK }))
        .with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, control).await.unwrap() });
    (middleware_harness(control_url), log)
}

/// A middleware-mode router whose control plane is at `control_url`.
fn middleware_harness(control_url: String) -> Harness {
    let (service, received, release) = service();
    let directory = tempfile::tempdir().unwrap();
    let manager = Arc::new(
        UpstreamConfigManager::load(directory.path().join("upstreams.json"), runtime_options())
            .unwrap(),
    );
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
    let app = build_router_with_admin_and_middleware(
        service.clone(),
        manager,
        None,
        Arc::new(middleware),
    );
    Harness {
        service,
        app,
        received,
        release,
    }
}

fn runtime_options() -> UpstreamRuntimeOptions {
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

fn http_date(secs: u64) -> String {
    httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(secs))
}

/// The Binary HTTP request a client seals.
struct Inner<'a> {
    method: &'a str,
    authority: &'a str,
    path: &'a str,
    headers: Vec<(&'a str, String)>,
    body: &'a [u8],
    mode: bhttp::Mode,
}

impl<'a> Inner<'a> {
    fn new(method: &'a str, path: &'a str) -> Self {
        Self {
            method,
            authority: HOST,
            path,
            headers: vec![("date", http_date(NOW))],
            body: b"",
            mode: bhttp::Mode::KnownLength,
        }
    }

    fn post_json(path: &'a str, body: &'a [u8]) -> Self {
        let mut inner = Self::new("POST", path);
        inner
            .headers
            .push(("content-type", "application/json".to_string()));
        inner.body = body;
        inner
    }

    fn encode(&self) -> Vec<u8> {
        let mut message = bhttp::Message::request(
            self.method.as_bytes().to_vec(),
            b"https".to_vec(),
            self.authority.as_bytes().to_vec(),
            self.path.as_bytes().to_vec(),
        );
        for (name, value) in &self.headers {
            message.put_header(*name, value.as_str());
        }
        if !self.body.is_empty() {
            message.write_content(self.body);
        }
        let mut out = Vec::new();
        message.write_bhttp(self.mode, &mut out).unwrap();
        out
    }
}

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl Buf {
    fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl AsyncWrite for Buf {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, b: &[u8]) -> Poll<io::Result<usize>> {
        self.0.lock().unwrap().extend_from_slice(b);
        Poll::Ready(Ok(b.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// A chunked request sealed with the standard client, and the client state
/// that opens its response.
struct Sealed {
    bytes: Vec<u8>,
    client: ohttp::stream::ClientRequest<Buf>,
}

async fn key_list(app: &Router) -> Vec<u8> {
    let response = app
        .clone()
        .oneshot(Request::get(GATEWAY).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

async fn seal(app: &Router, inner: &[u8]) -> Sealed {
    let sink = Buf::default();
    let mut client = ohttp::ClientRequest::from_encoded_config_list(&key_list(app).await)
        .unwrap()
        .encapsulate_stream(sink.clone())
        .unwrap();
    // Several writes, so the request arrives in several chunks.
    for piece in inner.chunks(64) {
        client.write_all(piece).await.unwrap();
    }
    client.close().await.unwrap();
    Sealed {
        bytes: sink.take(),
        client,
    }
}

async fn post(
    app: &Router,
    host: &str,
    content_type: &str,
    body: Vec<u8>,
) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::post(GATEWAY)
                .header("host", host)
                .header("content-type", content_type)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// The inner response a client reads from a sealed exchange.
struct Opened {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Opened {
    fn parse(plain: &[u8]) -> Self {
        let message = bhttp::Message::read_bhttp(&mut Cursor::new(plain)).unwrap();
        Self {
            status: message.control().status().unwrap().code(),
            headers: message
                .header()
                .fields()
                .iter()
                .map(|field| {
                    (
                        String::from_utf8(field.name().to_vec()).unwrap(),
                        String::from_utf8(field.value().to_vec()).unwrap(),
                    )
                })
                .collect(),
            body: message.content().to_vec(),
        }
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// Open a whole chunked response; succeeds only when the final chunk authenticates.
async fn open(
    client: &ohttp::stream::ClientRequest<Buf>,
    response: axum::response::Response,
) -> Opened {
    let wire = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let mut plain = Vec::new();
    client
        .response(&wire[..])
        .unwrap()
        .read_to_end(&mut plain)
        .await
        .unwrap();
    Opened::parse(&plain)
}

/// Seal `inner` in the chunked form, post it to `host`, and open the response.
async fn exchange_on(app: &Router, host: &str, inner: &Inner<'_>) -> Opened {
    let sealed = seal(app, &inner.encode()).await;
    let response = post(app, host, CHUNKED, sealed.bytes).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        "message/ohttp-chunked-res"
    );
    assert_eq!(response.headers()["incremental"], "?1");
    open(&sealed.client, response).await
}

async fn exchange(app: &Router, inner: &Inner<'_>) -> Opened {
    exchange_on(app, HOST, inner).await
}

/// Seal an encoded inner request in the non-chunked form, post it, and open
/// the response.
async fn exchange_whole(app: &Router, inner: Vec<u8>) -> Opened {
    let (sealed, client) = ohttp::ClientRequest::from_encoded_config_list(&key_list(app).await)
        .unwrap()
        .encapsulate(&inner)
        .unwrap();
    drop(inner);
    let response = post(app, HOST, WHOLE, sealed).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "message/ohttp-res");
    let wire = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Opened::parse(&client.decapsulate(&wire).unwrap())
}

fn receipt_event(service: &AciService, receipt_id: &str, kind: &str) -> Value {
    service
        .get_receipt_by_receipt_id(receipt_id)
        .unwrap()
        .document_json()
        .unwrap()["event_log"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["type"] == kind)
        .unwrap()
        .clone()
}

#[tokio::test]
async fn gateway_key_is_listed_advertised_and_served() {
    let h = harness();
    let list = key_list(&h.app).await;
    assert_eq!(ohttp::KeyConfig::decode_list(&list).unwrap().len(), 1);
    let config = &list[2..];

    let response = h
        .app
        .clone()
        .oneshot(
            Request::get("/v1/aci/attestation")
                .header("host", HOST)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let report: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(
        report["service_capabilities"]["supported_e2ee_versions"],
        json!(["2", "2.1", "3"])
    );
    let keys = report["attestation"]["workload_keyset"]["e2ee_public_keys"]
        .as_array()
        .unwrap();
    let entry = keys
        .iter()
        .find(|key| key["algo"] == OHTTP_KEY_ALGO)
        .unwrap();
    assert_eq!(entry["key_id"], "static-e2ee-ohttp-key");
    assert_eq!(entry["public_key"], hex::encode(config));
}

#[tokio::test]
async fn gateway_is_absent_without_v3() {
    let mut config = AciServiceConfig::for_test();
    config.service_capabilities.supported_e2ee_versions = vec!["2".to_string()];
    let service = AciService::new(
        Arc::new(StaticKeyProvider::default()),
        Arc::new(StubQuoter::default()),
        Arc::new(Upstream {
            received: Arc::default(),
            release: Arc::default(),
        }),
        Arc::new(InMemoryReceiptStore::default()),
        config,
        Arc::new(FixedClock(NOW)),
    )
    .unwrap();
    assert!(!service
        .keyset()
        .e2ee_public_keys
        .iter()
        .any(|key| key.algo == OHTTP_KEY_ALGO));
    let response = build_router(Arc::new(service))
        .oneshot(Request::get(GATEWAY).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn buffered_chat_round_trips_with_its_receipt_inside_the_seal() {
    let h = harness();
    let body = br#"{"model":"tee/model","messages":[{"role":"user","content":"hi"}]}"#;
    let opened = exchange(&h.app, &Inner::post_json("/v1/chat/completions", body)).await;
    assert_eq!(opened.status, 200);
    assert_eq!(opened.headers["content-type"], "application/json");
    assert_eq!(opened.headers["x-aci-version"], "aci/1");
    assert!(opened.headers["x-request-id"].starts_with("req_"));
    assert_eq!(opened.body, CHAT);
    assert_eq!(
        h.received.lock().unwrap().as_slice(),
        [serde_json::from_slice::<Value>(body).unwrap()]
    );

    // Receipts hash the bodies inside the seal, as for a plaintext request.
    let receipt_id = &opened.headers["x-receipt-id"];
    let received = receipt_event(&h.service, receipt_id, "request.received");
    assert_eq!(
        received["body_hash"],
        private_ai_gateway::aci::digest::sha256_hex(body)
    );
    let returned = receipt_event(&h.service, receipt_id, "response.returned");
    assert_eq!(
        returned["body_hash"],
        private_ai_gateway::aci::digest::sha256_hex(&opened.body)
    );
}

#[tokio::test]
async fn streamed_chat_events_arrive_as_they_are_produced() {
    let h = harness();
    let body = br#"{"model":"tee/model","stream":true,"messages":[]}"#;
    let mut inner = Inner::post_json("/v1/chat/completions", body);
    inner.mode = bhttp::Mode::IndeterminateLength;
    let sealed = seal(&h.app, &inner.encode()).await;
    let response = post(&h.app, HOST, CHUNKED, sealed.bytes).await;
    assert_eq!(response.status(), StatusCode::OK);
    let source = response
        .into_body()
        .into_data_stream()
        .map_err(io::Error::other)
        .into_async_read();
    let mut reader = sealed.client.response(source).unwrap();

    // The first event opens while the upstream still holds the second.
    let mut plain = Vec::new();
    let mut buf = vec![0; 64 * 1024];
    tokio::time::timeout(Duration::from_secs(5), async {
        while !String::from_utf8_lossy(&plain).contains("first") {
            let n = reader.read(&mut buf).await.unwrap();
            assert_ne!(n, 0, "the response ended before the first event");
            plain.extend_from_slice(&buf[..n]);
        }
    })
    .await
    .expect("the first event was not sent before the stream ended");
    assert!(!String::from_utf8_lossy(&plain).contains("last"));
    h.release.notify_one();
    reader.read_to_end(&mut plain).await.unwrap();

    let opened = Opened::parse(&plain);
    assert_eq!(opened.status, 200);
    assert!(opened.headers["content-type"].starts_with("text/event-stream"));
    let text = String::from_utf8(opened.body.clone()).unwrap();
    assert!(text.contains("first") && text.contains("last") && text.contains("[DONE]"));
}

#[tokio::test]
async fn date_outside_the_window_or_missing_is_a_sealed_date_problem() {
    let h = harness();
    let late = http_date(NOW + 301);
    let early = http_date(NOW - 301);
    for date in [
        Some(late.as_str()),
        Some(early.as_str()),
        None,
        Some("yesterday"),
    ] {
        let mut inner = Inner::new("GET", "/v1/models");
        inner.headers = date.map(|d| ("date", d.to_string())).into_iter().collect();
        let opened = exchange(&h.app, &inner).await;
        assert_eq!(opened.status, 400, "{date:?}");
        assert_eq!(opened.headers["content-type"], "application/problem+json");
        assert_eq!(opened.headers["date"], http_date(NOW));
        assert!(opened.headers["x-request-id"].starts_with("req_"));
        assert_eq!(
            opened.json()["type"],
            "https://iana.org/assignments/http-problem-types#date"
        );
    }
    // The window is inclusive.
    let mut inner = Inner::new("GET", "/v1/models");
    inner.headers = vec![("date", http_date(NOW - 300))];
    assert_eq!(exchange(&h.app, &inner).await.status, 200);
}

#[tokio::test]
async fn a_replayed_request_is_refused() {
    let h = harness();
    let body = br#"{"model":"tee/model","messages":[]}"#;
    let sealed = seal(
        &h.app,
        &Inner::post_json("/v1/chat/completions", body).encode(),
    )
    .await;
    let first = post(&h.app, HOST, CHUNKED, sealed.bytes.clone()).await;
    assert_eq!(open(&sealed.client, first).await.status, 200);
    let replay = post(&h.app, HOST, CHUNKED, sealed.bytes).await;
    let opened = open(&sealed.client, replay).await;
    assert_eq!(opened.status, 400);
    assert_eq!(opened.json()["error"]["type"], "e2ee_replay_detected");
    assert_eq!(h.received.lock().unwrap().len(), 1);
}

/// The record the control plane receives for a sealed request.
fn seen_request(sealed: &[u8]) -> Value {
    let enc = &sealed[7..7 + 1120];
    let id = hex::encode(sha2::Sha256::digest([&sealed[..1], enc].concat()));
    json!({"id": id, "expiresAt": NOW + 300})
}

#[tokio::test]
async fn the_control_plane_shares_the_replay_record() {
    let (h, log) = harness_with_control(200, 200).await;
    let inner = Inner::new("GET", "/v1/aci/attestation");
    let sealed = seal(&h.app, &inner.encode()).await;
    let expected = seen_request(&sealed.bytes);
    let response = post(&h.app, HOST, CHUNKED, sealed.bytes).await;
    assert_eq!(open(&sealed.client, response).await.status, 200);
    assert_eq!(log.seen.lock().unwrap().as_slice(), [expected]);
    assert!(log.pre.lock().unwrap().is_empty());

    let (h, _) = harness_with_control(409, 200).await;
    let opened = exchange(&h.app, &Inner::new("GET", "/v1/aci/attestation")).await;
    assert_eq!(opened.status, 400);
    assert_eq!(opened.json()["error"]["type"], "e2ee_replay_detected");

    // Anything but 200 or 409 fails closed.
    let (h, _) = harness_with_control(500, 200).await;
    let opened = exchange(&h.app, &Inner::new("GET", "/v1/aci/attestation")).await;
    assert_eq!(opened.status, 503);
    assert_eq!(opened.json()["error"]["type"], "service_unavailable");
}

#[tokio::test]
async fn a_sealed_inference_request_is_recorded_by_its_pre_consult() {
    let body = br#"{"model":"tee/model","messages":[]}"#;
    let inner = Inner::post_json("/v1/chat/completions", body).encode();

    let (h, log) = harness_with_control(200, 200).await;
    let sealed = seal(&h.app, &inner).await;
    let expected = seen_request(&sealed.bytes);
    let response = post(&h.app, HOST, CHUNKED, sealed.bytes).await;
    assert_eq!(open(&sealed.client, response).await.status, 200);
    assert!(log.seen.lock().unwrap().is_empty());
    let pre = log.pre.lock().unwrap().clone();
    assert_eq!(pre.len(), 1);
    assert_eq!(pre[0]["seenRequest"], expected);
    assert_eq!(h.received.lock().unwrap().len(), 1);

    let (h, log) = harness_with_control(200, 409).await;
    let opened = exchange_whole(&h.app, inner.clone()).await;
    assert_eq!(opened.status, 400);
    assert_eq!(opened.json()["error"]["type"], "e2ee_replay_detected");
    assert!(log.seen.lock().unwrap().is_empty());
    assert!(h.received.lock().unwrap().is_empty());

    let (h, _) = harness_with_control(200, 500).await;
    let opened = exchange_whole(&h.app, inner).await;
    assert_eq!(opened.status, 503);
    assert_eq!(opened.json()["error"]["type"], "service_unavailable");
    assert!(h.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_pre_consult_that_records_a_sealed_request_is_not_retried() {
    // A control plane that closes every connection without answering, which
    // the gateway retries once when nothing is recorded.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let control_url = format!("http://{}", listener.local_addr().unwrap());
    let consults = Arc::new(Mutex::new(0));
    let counted = consults.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let counted = counted.clone();
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt as _;
                let mut head = Vec::new();
                let mut buf = [0; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => head.extend_from_slice(&buf[..n]),
                    }
                }
                if head.starts_with(b"POST /consult/pre ") {
                    *counted.lock().unwrap() += 1;
                }
            });
        }
    });
    let h = middleware_harness(control_url);
    let body = br#"{"model":"tee/model","messages":[]}"#;

    let plain = Request::post("/v1/chat/completions")
        .header("host", HOST)
        .header("content-type", "application/json")
        .body(Body::from(&body[..]))
        .unwrap();
    let response = h.app.clone().oneshot(plain).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(*consults.lock().unwrap(), 2);

    *consults.lock().unwrap() = 0;
    let opened = exchange(&h.app, &Inner::post_json("/v1/chat/completions", body)).await;
    assert_eq!(opened.status, 503);
    assert_eq!(*consults.lock().unwrap(), 1);
    assert!(h.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn requests_that_do_not_open_get_plain_errors() {
    let h = harness();
    let inner = Inner::new("GET", "/v1/models").encode();

    // Another key identifier, or bytes that do not decrypt, in either form:
    // the ohttp-key problem.
    let mut other_key = seal(&h.app, &inner).await.bytes;
    other_key[0] ^= 1;
    let mut tampered = seal(&h.app, &inner).await.bytes;
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    let mut garbage = tampered[..7].to_vec();
    garbage.extend_from_slice(&[0xab; 2000]);
    for (content_type, body) in [
        (CHUNKED, other_key),
        (CHUNKED, tampered),
        (CHUNKED, garbage.clone()),
        (WHOLE, garbage),
    ] {
        let response = post(&h.app, HOST, content_type, body).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.headers()["content-type"],
            "application/problem+json"
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let problem: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            problem["type"],
            "https://iana.org/assignments/http-problem-types#ohttp-key"
        );
    }

    // Too short to hold the OHTTP header: a plain 400 with no detail.
    let response = post(&h.app, HOST, CHUNKED, b"short".to_vec()).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .is_empty());

    let sealed = seal(&h.app, &inner).await.bytes;
    let response = post(&h.app, HOST, "application/octet-stream", sealed.clone()).await;
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // A relay that holds the API key is not served yet.
    let response = h
        .app
        .clone()
        .oneshot(
            Request::post(GATEWAY)
                .header("host", HOST)
                .header("content-type", CHUNKED)
                .header("authorization", "Bearer relay-key")
                .body(Body::from(sealed))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn sealed_requests_outside_the_profile_are_refused_inside_the_seal() {
    let h = harness();
    let mut other_host = Inner::new("GET", "/v1/models");
    other_host.authority = "other.example.com";
    let nested = Inner::new("GET", GATEWAY);
    let mut v2_header = Inner::post_json(
        "/v1/chat/completions",
        br#"{"model":"tee/model","messages":[]}"#,
    );
    v2_header.headers.push(("x-e2ee-version", "2".to_string()));
    let mut signing_algo = Inner::new("GET", "/v1/models");
    signing_algo
        .headers
        .push(("x-signing-algo", "ecdsa".to_string()));
    for inner in [other_host, nested, v2_header, signing_algo] {
        let opened = exchange(&h.app, &inner).await;
        assert_eq!(opened.status, 400, "{}", inner.path);
        assert_eq!(opened.json()["error"]["type"], "e2ee_invalid_request");
        assert!(opened.headers["x-request-id"].starts_with("req_"));
    }
    assert!(h.received.lock().unwrap().is_empty());

    // The authority matches the outer host whatever its port.
    let mut with_port = Inner::new("GET", "/v1/models");
    with_port.authority = "api.example.com:443";
    assert_eq!(exchange(&h.app, &with_port).await.status, 200);
}

#[tokio::test]
async fn sealed_connection_fields_and_content_length_are_ignored() {
    let h = harness();
    let body = br#"{"model":"tee/model","messages":[{"role":"user","content":"hi"}]}"#;
    let mut inner = Inner::post_json("/v1/chat/completions", body);
    // `Connection` nominates `x-aci-provider`, which the API refuses on a
    // JSON request; the declared length is past every body limit.
    inner.headers.extend([
        ("connection", "keep-alive, x-aci-provider".to_string()),
        ("keep-alive", "timeout=5".to_string()),
        ("transfer-encoding", "chunked".to_string()),
        ("x-aci-provider", "stub".to_string()),
        ("content-length", "1000000000".to_string()),
    ]);
    let opened = exchange(&h.app, &inner).await;
    assert_eq!(opened.status, 200);
    assert_eq!(opened.body, CHAT);
    assert_eq!(
        h.received.lock().unwrap().as_slice(),
        [serde_json::from_slice::<Value>(body).unwrap()]
    );
}

#[tokio::test]
async fn each_endpoint_keeps_its_own_body_limit_through_the_gateway() {
    const MIB: usize = 1024 * 1024;
    const LARGEST: usize = private_ai_gateway::middleware::image_edits::MAX_BODY_BYTES;
    let h = harness();

    // A body exactly at the largest plaintext limit passes the gateway's cap
    // with its sealing overhead and meets the chat endpoint's own 32 MiB
    // limit: a 413 inside the seal.
    let body = vec![b' '; LARGEST];
    let inner = Inner::post_json("/v1/chat/completions", &body).encode();
    drop(body);
    let opened = exchange_whole(&h.app, inner).await;
    assert_eq!(opened.status, 413);
    assert!(opened.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("32 MiB"));
    assert!(h.received.lock().unwrap().is_empty());

    // Well past the cap: a plain 413 before decryption. Streamed, not held.
    let zeros = Bytes::from(vec![0; MIB]);
    let chunks = (0..2 * LARGEST / MIB).map(move |_| Ok::<_, io::Error>(zeros.clone()));
    let response = h
        .app
        .clone()
        .oneshot(
            Request::post(GATEWAY)
                .header("host", HOST)
                .header("content-type", WHOLE)
                .body(Body::from_stream(futures_util::stream::iter(chunks)))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn requests_through_the_gateway_are_tee_only_on_any_hostname() {
    let h = harness();
    let on_non_tee_host = |inner: Inner<'static>| {
        let app = h.app.clone();
        async move {
            let mut inner = inner;
            inner.authority = TEST_NON_TEE_HOST;
            exchange_on(&app, TEST_NON_TEE_HOST, &inner).await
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

    // In plaintext, this hostname lists and serves non-TEE models.
    let plain_get = |uri: &'static str| {
        let app = h.app.clone();
        async move {
            let response = app
                .oneshot(
                    Request::get(uri)
                        .header("host", TEST_NON_TEE_HOST)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            serde_json::from_slice::<Value>(
                &to_bytes(response.into_body(), usize::MAX).await.unwrap(),
            )
            .unwrap()
        }
    };
    assert_eq!(
        ids(plain_get("/v1/models").await),
        ["tee/model", "plain/model"]
    );
    assert_eq!(
        plain_get("/v1/aci/attestation").await["service_capabilities"]["tee_only"],
        false
    );

    // Through the gateway, the same hostname is TEE-only.
    let catalog = on_non_tee_host(Inner::new("GET", "/v1/models")).await;
    assert_eq!(ids(catalog.json()), ["tee/model"]);
    let report = on_non_tee_host(Inner::new("GET", "/v1/aci/attestation")).await;
    assert_eq!(report.json()["service_capabilities"]["tee_only"], true);
    let refused = on_non_tee_host(Inner::post_json(
        "/v1/chat/completions",
        br#"{"model":"plain/model","messages":[]}"#,
    ))
    .await;
    assert_eq!(refused.status, 503);
    assert_eq!(
        refused.json()["error"]["type"],
        "upstream_verification_failed"
    );
    assert!(h.received.lock().unwrap().is_empty());
}
