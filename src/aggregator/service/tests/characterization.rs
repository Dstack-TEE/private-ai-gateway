//! Exact entity-byte and settlement snapshots, recorded against 0edde219.
//! Run with UPDATE_STREAMING_CORPUS=1 only when intentionally recording a baseline.
use super::common;

use super::support::{normalize_snapshot, normalize_wire, verify_e2ee_wire, verify_received_hash};

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use axum::{routing::post, Json, Router};
use bytes::Bytes;
use futures_util::{task::AtomicWaker, FutureExt, Stream, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use super::*;
use crate::aci::keys::verify_receipt_signature;
use crate::aci::receipt::receipt_signing_input;
use crate::aci::receipt::SignedReceipt;
use crate::aci::upstream::{
    ModelRoute, ModelRouterBackend, PreparedUpstreamRequest, SseProtocol, UpstreamError,
    UpstreamRequest, UpstreamResponse, UpstreamStreamResponse,
};
use crate::middleware::errors::Surface;
use crate::middleware::request_transform::Endpoint;
use crate::middleware::{
    CacheSaltKey, CompletionInput, Middleware, MiddlewareConfig, PrefixHashKey,
};

#[derive(Default)]
struct Gate {
    eof: AtomicBool,
    waker: AtomicWaker,
    headers: Notify,
    released: AtomicBool,
}

#[derive(Clone, Copy)]
enum ReadError {
    Reset,
    Timeout,
}

struct CheckpointStream {
    chunks: VecDeque<Bytes>,
    gate: Arc<Gate>,
    read_error: Option<ReadError>,
}
impl Drop for CheckpointStream {
    fn drop(&mut self) {
        self.gate.released.store(true, Ordering::Release);
    }
}

impl Stream for CheckpointStream {
    type Item = Result<Bytes, UpstreamError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(bytes) = self.chunks.pop_front() {
            return Poll::Ready(Some(Ok(bytes)));
        }
        self.gate.waker.register(cx.waker());
        if self.gate.eof.load(Ordering::Acquire) {
            if let Some(error) = self.read_error.take() {
                return Poll::Ready(Some(Err(match error {
                    ReadError::Reset => UpstreamError::Transport("fixture read failed".into()),
                    ReadError::Timeout => UpstreamError::Timeout("fixture read timed out".into()),
                })));
            }
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    }
}

#[derive(Default)]
struct TrackingSessions {
    inner: crate::aggregator::session_store::InMemorySessionStore,
    id: Mutex<Option<String>>,
    fail_retention: bool,
}

#[derive(Default)]
struct TrackingReceipts {
    inner: InMemoryReceiptStore,
    id: Mutex<Option<String>>,
    source: Arc<Mutex<CapturedSource>>,
    published_source: Mutex<Option<CapturedSource>>,
}
impl ReceiptStore for TrackingReceipts {
    fn put(&self, receipt: SignedReceipt, owner: Option<ReceiptOwner>, now: u64, expires_at: u64) {
        *self.id.lock().unwrap() = Some(receipt.receipt_id.clone());
        *self.published_source.lock().unwrap() = Some(self.source.lock().unwrap().clone());
        self.inner.put(receipt, owner, now, expires_at);
    }
    fn get_by_receipt_id(&self, id: &str, now: u64) -> Option<SignedReceipt> {
        self.inner.get_by_receipt_id(id, now)
    }
    fn get_by_chat_id(&self, id: &str, now: u64) -> Option<SignedReceipt> {
        self.inner.get_by_chat_id(id, now)
    }
    fn owner_of(&self, id: &str, now: u64) -> Option<ReceiptOwner> {
        self.inner.owner_of(id, now)
    }
}

#[derive(Clone, Default)]
struct CapturedSource {
    bytes: Vec<u8>,
    finished: bool,
    protocol: Option<SseProtocol>,
}

struct CapturingBackend {
    inner: Arc<dyn UpstreamBackend>,
    source: Arc<Mutex<CapturedSource>>,
}
impl CapturingBackend {
    fn capture_buffered(&self, response: UpstreamResponse) -> UpstreamResponse {
        let mut source = self.source.lock().unwrap();
        source.bytes = response.body.clone();
        source.finished = true;
        response
    }
    fn capture(&self, mut response: UpstreamStreamResponse) -> UpstreamStreamResponse {
        let mut body = response.body;
        let source = self.source.clone();
        response.body = Box::pin(futures_util::stream::poll_fn(move |cx| {
            let item = body.as_mut().poll_next(cx);
            match &item {
                Poll::Ready(Some(Ok(bytes))) => {
                    source.lock().unwrap().bytes.extend_from_slice(bytes)
                }
                Poll::Ready(None) => source.lock().unwrap().finished = true,
                _ => {}
            }
            item
        }));
        response
    }
}
#[async_trait]
impl UpstreamBackend for CapturingBackend {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn url_origin(&self) -> Option<&str> {
        self.inner.url_origin()
    }
    fn prepare(&self, req: UpstreamRequest) -> Result<PreparedUpstreamRequest, UpstreamError> {
        self.inner.prepare(req)
    }
    fn response_protocol(
        &self,
        req: &PreparedUpstreamRequest,
        operation: Endpoint,
    ) -> Option<SseProtocol> {
        let protocol = self.inner.response_protocol(req, operation);
        self.source.lock().unwrap().protocol = protocol;
        protocol
    }
    fn requires_verified_binding(&self, req: &PreparedUpstreamRequest) -> bool {
        self.inner.requires_verified_binding(req)
    }
    async fn forward(&self, req: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        self.inner
            .forward(req)
            .await
            .map(|response| self.capture_buffered(response))
    }
    async fn forward_prepared(
        &self,
        req: PreparedUpstreamRequest,
    ) -> Result<UpstreamResponse, UpstreamError> {
        self.inner
            .forward_prepared(req)
            .await
            .map(|response| self.capture_buffered(response))
    }
    async fn forward_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        event: &crate::aci::receipt::UpstreamVerifiedEvent,
    ) -> Result<UpstreamResponse, UpstreamError> {
        self.inner
            .forward_verified_prepared(req, event)
            .await
            .map(|response| self.capture_buffered(response))
    }
    async fn forward_stream_prepared(
        &self,
        req: PreparedUpstreamRequest,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        self.inner
            .forward_stream_prepared(req)
            .await
            .map(|response| self.capture(response))
    }
    async fn forward_stream_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        event: &crate::aci::receipt::UpstreamVerifiedEvent,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        self.inner
            .forward_stream_verified_prepared(req, event)
            .await
            .map(|response| self.capture(response))
    }
}
impl crate::aggregator::session_store::SessionStore for TrackingSessions {
    fn get_session(
        &self,
        id: &str,
        now: u64,
    ) -> Option<crate::aggregator::session::AttestedSession> {
        self.inner.get_session(id, now)
    }
    fn current_or_seal(
        &self,
        fingerprint: &str,
        retention_until: u64,
        now: u64,
        seal: &mut dyn FnMut() -> std::io::Result<crate::aggregator::session::AttestedSession>,
    ) -> std::io::Result<crate::aggregator::session_store::SessionLease> {
        let lease = self
            .inner
            .current_or_seal(fingerprint, retention_until, now, seal)?;
        *self.id.lock().unwrap() = Some(lease.session_id().to_string());
        Ok(lease)
    }
    fn extend_retention(
        &self,
        lease: &crate::aggregator::session_store::SessionLease,
        deadline: u64,
    ) -> std::io::Result<()> {
        if self.fail_retention {
            return Err(std::io::Error::other(
                "fixture retention persistence failed",
            ));
        }
        self.inner.extend_retention(lease, deadline)
    }
}

struct Backend {
    protocol: Option<SseProtocol>,
    source: Vec<u8>,
    content_type: &'static str,
    gate: Arc<Gate>,
    early: bool,
    chunk_size: usize,
    read_error: Option<ReadError>,
}

#[async_trait]
impl UpstreamBackend for Backend {
    fn name(&self) -> &str {
        "characterization"
    }
    fn url_origin(&self) -> Option<&str> {
        Some("https://upstream.test")
    }
    fn response_protocol(
        &self,
        _req: &PreparedUpstreamRequest,
        operation: Endpoint,
    ) -> Option<SseProtocol> {
        self.protocol.map(|protocol| match operation {
            Endpoint::Complete => SseProtocol::OpenaiChat,
            Endpoint::CreateModelResponse => SseProtocol::OpenaiResponses,
            _ => protocol,
        })
    }
    async fn forward(&self, _: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        Ok(UpstreamResponse {
            status_code: 200,
            body: self.source.clone(),
            headers: HashMap::from([("content-type".into(), self.content_type.into())]),
            served_instance_id: None,
            response_attestation: None,
        })
    }
    async fn forward_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        _: &crate::aci::receipt::UpstreamVerifiedEvent,
    ) -> Result<UpstreamResponse, UpstreamError> {
        self.forward_prepared(req).await
    }
    async fn forward_stream(
        &self,
        _: UpstreamRequest,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        self.stream().await
    }
    async fn forward_stream_verified_prepared(
        &self,
        _: PreparedUpstreamRequest,
        _: &crate::aci::receipt::UpstreamVerifiedEvent,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        self.stream().await
    }
}

impl Backend {
    async fn stream(&self) -> Result<UpstreamStreamResponse, UpstreamError> {
        if self.early {
            self.gate.headers.notified().await;
        }
        Ok(UpstreamStreamResponse {
            status_code: 200,
            headers: HashMap::from([("content-type".into(), self.content_type.into())]),
            body: Box::pin(CheckpointStream {
                chunks: self
                    .source
                    .chunks(if self.source.len() > 1024 * 1024 {
                        64 * 1024
                    } else {
                        self.chunk_size
                    })
                    .map(Bytes::copy_from_slice)
                    .collect(),
                gate: self.gate.clone(),
                read_error: self.read_error,
            }),
            served_instance_id: None,
        })
    }
}

struct Verifier;
#[async_trait]
impl UpstreamVerifier for Verifier {
    async fn verify(
        &self,
        req: UpstreamVerificationRequest,
    ) -> crate::aci::receipt::UpstreamVerifiedEvent {
        common::event_from_request(&req, crate::aci::receipt::VerificationResult::Verified)
    }
}

struct Case {
    name: String,
    endpoint: Endpoint,
    source: String,
    format: &'static str,
    buffered: bool,
    early: bool,
    disconnect: bool,
    e2ee: bool,
    non_sse: bool,
    lease_handoff: bool,
    fail_publish: bool,
    metrics: bool,
    chunk_size: usize,
    read_error: Option<ReadError>,
    direct_idle: bool,
    pricing: Value,
    direct: bool,
    drop_at_terminal: bool,
    eof_at_source_end: bool,
    upstream_path: Option<&'static str>,
    source_protocol: Option<SseProtocol>,
}

impl Case {
    fn new(name: &str, endpoint: Endpoint, source: &str, format: &'static str) -> Self {
        Self {
            name: name.into(),
            endpoint,
            source: source.into(),
            format,
            buffered: false,
            early: false,
            disconnect: false,
            e2ee: false,
            non_sse: false,
            lease_handoff: false,
            fail_publish: false,
            metrics: false,
            chunk_size: 7,
            read_error: None,
            direct_idle: false,
            pricing: json!({"inputCostPerToken":"1","outputCostPerToken":"2"}),
            direct: false,
            drop_at_terminal: false,
            eof_at_source_end: false,
            upstream_path: None,
            source_protocol: Some(if format == "anthropic" {
                SseProtocol::AnthropicMessages
            } else {
                SseProtocol::OpenaiChat
            }),
        }
    }
}

async fn capture(case: &Case) -> Value {
    capture_with_upstream(case, None).await
}

async fn capture_with_upstream(
    case: &Case,
    upstream: Option<(Arc<dyn UpstreamBackend>, Arc<dyn UpstreamVerifier>)>,
) -> Value {
    let (sent, mut reports) = tokio::sync::mpsc::unbounded_channel();
    let path = match case.endpoint {
        Endpoint::Messages => MESSAGES_PATH,
        Endpoint::CreateModelResponse => RESPONSES_PATH,
        Endpoint::Complete => COMPLETIONS_PATH,
        _ => CHAT_COMPLETIONS_PATH,
    };
    let candidate = if case.endpoint == Endpoint::CreateModelResponse
        && case.name.starts_with("native_responses")
    {
        json!({"routeId":"fixture:model", "format":case.format, "supportedEndpoints":[RESPONSES_PATH]})
    } else {
        json!({"routeId":"fixture:model", "format":case.format})
    };
    let pre = json!({"allow":true,"candidates":[candidate],"pricing":case.pricing});
    let app = Router::new()
        .route(
            "/consult/pre",
            post(move || {
                let pre = pre.clone();
                async move { Json(pre) }
            }),
        )
        .route(
            "/consult/post",
            post(move |Json(body): Json<Value>| {
                let sent = sent.clone();
                async move {
                    sent.send(body).unwrap();
                    axum::http::StatusCode::OK
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let gate = Arc::new(Gate::default());
    gate.eof.store(case.eof_at_source_end, Ordering::Release);
    let sessions = Arc::new(TrackingSessions {
        fail_retention: case.fail_publish,
        ..TrackingSessions::default()
    });
    let receipts = Arc::new(TrackingReceipts::default());
    let clock = Arc::new(common::TestClock(std::sync::atomic::AtomicU64::new(
        1_700_000_000,
    )));
    let fixture_backend = upstream.is_none();
    let (backend, verifier) =
        upstream.unwrap_or_else(|| {
            let mut router = ModelRouterBackend::new("characterization-router");
            router
                .add_route(
                    ModelRoute::new(
                        "fixture-model",
                        "fixture-model",
                        Arc::new(Backend {
                            protocol: case.source_protocol,
                            source: case.source.as_bytes().to_vec(),
                            content_type: if case.non_sse || case.buffered {
                                "application/json"
                            } else {
                                "text/event-stream"
                            },
                            gate: gate.clone(),
                            early: case.early,
                            chunk_size: case.chunk_size,
                            read_error: case.read_error,
                        }),
                        "fixture:model",
                    )
                    .unwrap()
                    .with_path(case.upstream_path.map(str::to_string).or_else(|| {
                        (case.format == "anthropic").then(|| MESSAGES_PATH.to_string())
                    })),
                )
                .unwrap();
            (Arc::new(router), Arc::new(Verifier))
        });
    let service = Arc::new(
        AciService::new_with_upstream_verifier(
            Arc::new(common::StaticKeyProvider::default()),
            Arc::new(common::StubQuoter),
            Arc::new(CapturingBackend {
                inner: backend,
                source: receipts.source.clone(),
            }),
            verifier,
            receipts.clone(),
            AciServiceConfig::for_test(),
            clock.clone(),
        )
        .unwrap()
        .with_session_store(sessions.clone()),
    );
    let stored_receipt = || {
        receipts
            .id
            .lock()
            .unwrap()
            .as_deref()
            .and_then(|id| service.get_receipt_by_receipt_id(id))
    };
    let config = MiddlewareConfig {
        control_url: format!("http://{addr}"),
        control_token: None,
        control_timeout_ms: Some(2_000),
        control_post_timeout_ms: Some(2_000),
        sse_keepalive_ms: Some(if case.early { 1 } else { 0 }),
        send_request_features: Some(false),
        provider_names: Default::default(),
    };
    let mw = Middleware::new(
        PrefixHashKey::new([7; 32]),
        CacheSaltKey::new([8; 32]),
        &config,
    )
    .unwrap();
    let params = match case.endpoint {
        Endpoint::CreateModelResponse => {
            json!({"model":"fixture-model","input":"hi","stream":!case.buffered})
        }
        Endpoint::Complete => {
            json!({"model":"fixture-model","prompt":"hi","stream":!case.buffered})
        }
        _ => {
            json!({"model":"fixture-model","messages":[{"role":"user","content":"hi"}],"max_tokens":16,"stream":!case.buffered})
        }
    };
    let e2ee = case.e2ee.then(|| E2eeRequestContext {
        version: "2".into(),
        algo: crate::aci::e2ee::E2EE_ALGO_X25519_AESGCM.into(),
        aad_mode: wire::E2eeAadMode::AciV2,
        request_model: "fixture-model".into(),
        client_public_key_hex: crate::aci::e2ee::x25519_public_key_hex(
            &crate::aci::e2ee::x25519_secret_key_from_bytes(&[0x37; 32]).unwrap(),
        ),
        nonce: Some("01".repeat(32)),
        timestamp: Some(1_700_000_000),
        request_secret: None,
    });
    let response = if case.direct_idle || case.direct {
        let StreamingForwardResult::Stream(forward) = service
            .forward_chat_completion_stream_request(ChatCompletionRequest {
                form: None,
                endpoint_path: path,
                received_body: &serde_json::to_vec(&params).unwrap(),
                forwarded_body: None,
                aci_required: false,
                aci_session_ids: vec![],
                upstream_verification_event: None,
                requester: None,
                e2ee: e2ee.clone(),
                context: GatewayRequestContext {
                    request_id: "req-fixture".into(),
                    user_model: Some("fixture-model".into()),
                    ..Default::default()
                },
            })
            .await
            .unwrap()
        else {
            panic!("fixture must stream")
        };
        axum::response::Response::new(axum::body::Body::from_stream(forward.body))
    } else {
        mw.handle_completion(
            &service,
            CompletionInput {
                form: None,
                upload_permit: None,
                endpoint: case.endpoint,
                endpoint_path: path,
                surface: if case.endpoint == Endpoint::Messages {
                    Surface::Anthropic
                } else {
                    Surface::Openai
                },
                received_body: serde_json::to_vec(&params).unwrap().into(),
                params,
                api_key_hash: Some("fixture-key-hash".into()),
                requester: None,
                e2ee,
                aci_required: false,
                aci_session_ids: vec![],
                request_id: "req-fixture".into(),
                user_model: Some("fixture-model".into()),
                stream: !case.buffered,
                tee_only: false,
                seen_request: None,
                relay: None,
            },
        )
        .await
    };
    let status = response.status().as_u16();
    let mut body = Some(response.into_body().into_data_stream());
    let mut wire = Vec::new();
    if case.early {
        // The initial comment is emitted before forwarding resolves.
        wire.extend_from_slice(&body.as_mut().unwrap().next().await.unwrap().unwrap());
        gate.headers.notify_one();
    }
    let mut terminal_returned = false;
    while let Some(chunk) = if case.drop_at_terminal {
        tokio::time::timeout(Duration::from_secs(3), body.as_mut().unwrap().next())
            .await
            .expect("terminal must arrive without waiting for source EOF")
    } else {
        body.as_mut().unwrap().next().now_or_never().flatten()
    } {
        let chunk = chunk.unwrap();
        wire.extend_from_slice(&chunk);
        if case.drop_at_terminal {
            let records =
                crate::sse::decode_buffered(chunk, Some(Endpoint::from_path(path).into())).unwrap();
            if records
                .iter()
                .any(|r| r.event().is_some_and(|e| e.meaning.terminal.is_some()))
            {
                // No further body poll: the receipt must already be published.
                // The source stays owned until EOF or the body is dropped.
                let receipt = stored_receipt().unwrap_or_else(|| panic!("{}", case.name));
                if let Some(id) = &receipt.chat_id {
                    assert_eq!(
                        service.get_receipt_by_chat_id(id).unwrap().receipt_id,
                        receipt.receipt_id
                    );
                }
                if fixture_backend && !case.eof_at_source_end {
                    assert!(!gate.released.load(Ordering::Acquire), "{}", case.name);
                }
                terminal_returned = true;
                drop(body.take());
                if fixture_backend {
                    assert!(gate.released.load(Ordering::Acquire), "{}", case.name);
                }
                break;
            }
        }
    }
    if case.direct_idle {
        tokio::time::sleep(Duration::from_millis(5_010)).await;
        while let Some(Some(chunk)) = body.as_mut().unwrap().next().now_or_never() {
            wire.extend_from_slice(&chunk.unwrap());
        }
    }
    if case.drop_at_terminal {
        assert!(
            terminal_returned,
            "{} did not produce a terminal",
            case.name
        );
    }
    let checkpoint_report = if case.direct_idle || case.direct {
        None
    } else if case.buffered {
        Some(
            tokio::time::timeout(Duration::from_secs(3), reports.recv())
                .await
                .unwrap()
                .unwrap(),
        )
    } else {
        // Give the real control-plane report channel a chance to receive any
        // premature settlement while the upstream EOF gate is still closed.
        tokio::time::timeout(Duration::from_millis(50), reports.recv())
            .await
            .ok()
            .flatten()
    };
    if case.lease_handoff {
        clock.set(if stored_receipt().is_some() {
            1_700_003_599
        } else {
            1_700_003_601
        });
        assert!(
            service
                .get_attested_session(sessions.id.lock().unwrap().as_deref().unwrap())
                .is_some(),
            "in-flight source must own its lease"
        );
    }
    let before = json!({"receipt":stored_receipt().is_some(),"report":checkpoint_report.is_some()});
    if case.disconnect || case.drop_at_terminal {
        drop(body);
    } else {
        gate.eof.store(true, Ordering::Release);
        gate.waker.wake();
        while let Some(chunk) = body.as_mut().unwrap().next().await {
            wire.extend_from_slice(&chunk.unwrap());
        }
    }
    let mut all_reports: Vec<_> = checkpoint_report.into_iter().collect();
    if !case.direct_idle && !case.direct {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !all_reports.last().is_some_and(|r| r["terminal"] == true) {
                all_reports.push(reports.recv().await.unwrap());
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{}: terminal report missing: {all_reports:?}", case.name));
    }
    while let Ok(report) = reports.try_recv() {
        all_reports.push(report);
    }
    if case.drop_at_terminal && !case.direct {
        if let Ok(Some(report)) =
            tokio::time::timeout(Duration::from_millis(20), reports.recv()).await
        {
            all_reports.push(report);
        }
    }
    if case.e2ee && (200..300).contains(&status) {
        verify_e2ee_wire(std::str::from_utf8(&wire).unwrap(), &case.source);
    }
    if case.lease_handoff {
        assert!(
            service
                .get_attested_session(sessions.id.lock().unwrap().as_deref().unwrap())
                .is_some(),
            "receipt handoff extends the lease retention"
        );
    }
    let receipt = stored_receipt();
    let (receipt, signature_valid) = receipt.map_or((Value::Null, false), |r| {
        let value = r.document_json().unwrap();
        let key = service
            .keyset()
            .receipt_signing_keys
            .into_iter()
            .find(|k| k.key_id == r.key_id)
            .unwrap();
        let valid = verify_receipt_signature(
            &key,
            &receipt_signing_input(&value).unwrap(),
            &hex::decode(r.signature_hex).unwrap(),
        );
        assert!(valid);
        (value, valid)
    });
    server.abort();
    let _ = server.await;
    // Project newer report fields out of the historical corpus after checking
    // terminal ordering on the live reports.
    let report_count = all_reports.len();
    for (index, report) in all_reports.iter_mut().enumerate() {
        let report = report.as_object_mut().unwrap();
        assert_eq!(
            report.remove("terminal"),
            Some(json!(index + 1 == report_count)),
            "{}: {report:?}",
            case.name
        );
        report.remove("upstreamRequestId");
    }
    let mut snapshot = json!({"name":case.name,"wire":String::from_utf8(wire.clone()).unwrap(),"wire_hash":crate::aci::digest::sha256_hex(&wire),"source_hash":crate::aci::digest::sha256_hex(case.source.as_bytes()),"status":status,"before_eof":before,"receipt":receipt,"signature_valid":signature_valid,"reports":all_reports});
    if case.fail_publish || case.metrics {
        snapshot["metrics"] = String::from_utf8(service.metrics().unwrap().body)
            .unwrap()
            .into();
    }
    let published_source = receipts.published_source.lock().unwrap().clone();
    if let Some(source) = published_source.filter(|_| !case.direct && !case.direct_idle) {
        verify_received_hash(
            &snapshot,
            &source.bytes,
            source.protocol.filter(|_| !source.finished),
        )
        .await;
    }
    normalize_snapshot(&mut snapshot);
    snapshot
}

async fn capture_buffered_sse(source: &str, encrypted: bool) -> Value {
    let service = AciService::new(
        Arc::new(common::StaticKeyProvider::default()),
        Arc::new(common::StubQuoter),
        Arc::new(Backend {
            protocol: None,
            source: vec![],
            content_type: "text/event-stream",
            gate: Arc::new(Gate::default()),
            early: false,
            chunk_size: 7,
            read_error: None,
        }),
        Arc::new(InMemoryReceiptStore::default()),
        AciServiceConfig::for_test(),
        Arc::new(FixedClock(1_700_000_000)),
    )
    .unwrap();
    let mut builder = crate::aci::receipt::ReceiptBuilder::new(
        "rcpt-characterization".into(),
        None,
        Some("fixture-model".into()),
        service.workload_keyset_digest(),
        CHAT_COMPLETIONS_PATH.into(),
        "POST".into(),
        1_700_000_000,
    );
    builder.add_request_received(b"{}").unwrap();
    builder.add_request_forwarded(b"{}").unwrap();
    builder.add_response_received(source.as_bytes()).unwrap();
    let draft = MiddlewareReceiptDraft {
        session_lease: None,
        receipt_id: "rcpt-characterization".into(),
        builder,
        endpoint_path: CHAT_COMPLETIONS_PATH.into(),
        request_mode: crate::aggregator::metrics::RequestMode::Buffered,
        response_model: Default::default(),
    };
    let ctx = encrypted.then(|| E2eeRequestContext {
        version: "2".into(),
        algo: crate::aci::e2ee::E2EE_ALGO_X25519_AESGCM.into(),
        aad_mode: wire::E2eeAadMode::AciV2,
        request_model: "fixture-model".into(),
        client_public_key_hex: crate::aci::e2ee::x25519_public_key_hex(
            &crate::aci::e2ee::x25519_secret_key_from_bytes(&[0x37; 32]).unwrap(),
        ),
        nonce: Some("01".repeat(32)),
        timestamp: Some(1_700_000_000),
        request_secret: None,
    });
    let result = service
        .finalize_middleware_receipt(
            draft,
            source.as_bytes().to_vec(),
            Some("text/event-stream"),
            None,
            ctx,
        )
        .unwrap();
    let receipt = result.receipt.document_json().unwrap();
    let signature_valid = verify_receipt_signature(
        &service.keyset().receipt_signing_keys[0],
        &receipt_signing_input(&receipt).unwrap(),
        &hex::decode(result.receipt.signature_hex).unwrap(),
    );
    assert!(signature_valid);
    if encrypted {
        verify_e2ee_wire(std::str::from_utf8(&result.wire_body).unwrap(), source);
    }
    let mut snapshot = json!({"name":if encrypted {"buffered_sse_e2ee"} else {"buffered_sse"},"source_hash":crate::aci::digest::sha256_hex(source.as_bytes()),"wire_hash":crate::aci::digest::sha256_hex(&result.wire_body),"wire":String::from_utf8(result.wire_body).unwrap(),"receipt":receipt,"signature_valid":signature_valid});
    verify_received_hash(&snapshot, source.as_bytes(), None).await;
    normalize_snapshot(&mut snapshot);
    snapshot
}

fn rate_limit_cases() -> Vec<Case> {
    let chat = concat!(
        "data: {\"error\":{\"code\":429,\"type\":\"rate_limit_error\",\"message\":\"Too many requests\"}}\n\n",
        "data: [DONE]\n\n"
    );
    [
        ("rate_limit_native_chat", Endpoint::ChatComplete, chat, "openai"),
        ("rate_limit_native_messages", Endpoint::Messages,
         "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Too many requests\"}}\n\n", "anthropic"),
        ("native_responses_rate_limit_error", Endpoint::CreateModelResponse,
         "event: response.error\ndata: {\"type\":\"response.error\",\"sequence_number\":2,\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"Too many requests\"}}\n\n", "openai"),
        ("native_responses_rate_limit_failed", Endpoint::CreateModelResponse,
         "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"status\":\"failed\",\"output\":[],\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"Too many requests\"},\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5}}}\n\n", "openai"),
        ("rate_limit_chat_messages", Endpoint::Messages, chat, "openai"),
    ]
    .into_iter()
    .map(|(name, endpoint, source, format)| Case::new(name, endpoint, source, format))
    .collect()
}

fn failed_usage_case() -> Case {
    Case::new(
        "failed_chat_usage_filter",
        Endpoint::ChatComplete,
        "data: {\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"},\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\ndata: [DONE]\n\n",
        "openai",
    )
}

fn usage_after_failure_case() -> Case {
    Case::new(
        "chat_usage_after_failure",
        Endpoint::ChatComplete,
        concat!(
            "data: {\"error\":{\"type\":\"api_error\",\"message\":\"Upstream failed\"}}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n",
            "data: [DONE]\n\n"
        ),
        "openai",
    )
}

fn native_failure_content_cases() -> Vec<Case> {
    [
        ("native_chat_failure_chunk", Endpoint::ChatComplete,
         "data: {\"id\":\"upstream-id\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"upstream-model\",\"error\":{\"code\":\"server_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"},\"choices\":[{\"index\":0,\"delta\":{\"content\":\"\"},\"finish_reason\":\"error\"}],\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}\n\ndata: [DONE]\n\n", "openai"),
        ("native_chat_failure_finish_only", Endpoint::ChatComplete,
         "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"error\"}]}\n\ndata: [DONE]\n\n", "openai"),
        ("native_messages_failure_content", Endpoint::Messages,
         "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"},\"content\":[{\"type\":\"text\",\"text\":\"partial\"}],\"delta\":{\"text\":\"extra\"},\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}\n\n", "anthropic"),
        ("native_messages_failure_delta", Endpoint::Messages,
         "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"error\",\"text\":\"partial\"},\"usage\":{\"output_tokens\":3}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n", "anthropic"),
        ("native_responses_failure_content", Endpoint::CreateModelResponse,
         "event: response.failed\ndata: {\"type\":\"response.failed\",\"sequence_number\":4,\"item_id\":\"item-public\",\"delta\":\"partial\",\"response\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"status\":\"failed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"partial\"}]}],\"error\":{\"code\":\"server_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"},\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5},\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n", "openai"),
        ("native_responses_error_content", Endpoint::CreateModelResponse,
         "event: response.error\ndata: {\"type\":\"response.error\",\"sequence_number\":4,\"error\":{\"code\":\"server_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"},\"item_id\":\"item-public\",\"delta\":\"partial\",\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}\n\n", "openai"),
    ]
    .into_iter()
    .map(|(name, endpoint, source, format)| Case::new(name, endpoint, source, format))
    .collect()
}

fn final_review_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (name, endpoint, source, format) in [
        ("native_responses_unknown_lifecycle", Endpoint::CreateModelResponse, "event: response.queued\ndata: {\"type\":\"response.queued\",\"response\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"status\":\"queued\",\"output\":[],\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n", "openai"),
        ("native_responses_extension_identity", Endpoint::CreateModelResponse, "event: lifecycle\ndata: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"status\":\"in_progress\",\"output\":[],\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n", "openai"),
        ("messages_extension_identity", Endpoint::Messages, "event: start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":2}}}\n\n", "anthropic"),
        ("native_responses_missing_type", Endpoint::CreateModelResponse, "data: {\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"status\":\"completed\",\"output\":[],\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\",\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n", "openai"),
        ("malformed_chat_messages", Endpoint::Messages, "data: not JSON\n\n", "openai"),
        ("malformed_messages_chat", Endpoint::ChatComplete, "data: not JSON\n\n", "anthropic"),
        ("malformed_after_chat_terminal", Endpoint::Messages, "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\ndata: not JSON\n\n", "openai"),
        ("malformed_after_messages_terminal", Endpoint::ChatComplete, "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\ndata: not JSON\n\n", "anthropic"),
    ] {
        cases.push(Case::new(name, endpoint, source, format));
    }
    let mut direct = Case::new(
        "direct_idle_heartbeat",
        Endpoint::ChatComplete,
        ": upstream thinking\n\n",
        "openai",
    );
    direct.direct_idle = true;
    cases.push(direct);
    cases
}

mod terminal;

fn eof_and_reset_cases() -> Vec<Case> {
    let chat = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
    let messages = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n";
    let responses = "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"sequence_number\":0,\"delta\":\"hi\"}\n\n";
    let mut cases = Vec::new();
    for (path, endpoint, source, format) in [
        ("chat_chat", Endpoint::ChatComplete, chat, "openai"),
        ("chat_messages", Endpoint::Messages, chat, "openai"),
        (
            "chat_responses",
            Endpoint::CreateModelResponse,
            chat,
            "openai",
        ),
        (
            "messages_chat",
            Endpoint::ChatComplete,
            messages,
            "anthropic",
        ),
        (
            "messages_messages",
            Endpoint::Messages,
            messages,
            "anthropic",
        ),
        (
            "messages_responses",
            Endpoint::CreateModelResponse,
            messages,
            "anthropic",
        ),
        (
            "native_responses_reset",
            Endpoint::CreateModelResponse,
            responses,
            "openai",
        ),
    ] {
        for reset in [false, true] {
            let name = format!(
                "{path}_{}",
                if reset {
                    "mid_event_reset"
                } else {
                    "truncated_eof"
                }
            );
            let mut case = Case::new(
                &name,
                endpoint,
                &format!("{source}data: {{\"unfinished\":"),
                format,
            );
            case.read_error = reset.then_some(ReadError::Reset);
            cases.push(case);
        }
    }
    cases.push(Case::new(
        "chat_complete_line_eof",
        Endpoint::ChatComplete,
        "data: [DONE]\n",
        "openai",
    ));
    cases.push(Case::new(
        "messages_complete_line_eof",
        Endpoint::Messages,
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n",
        "anthropic",
    ));
    cases
}

fn wire_regression_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    {
        let mut case = Case::new("diff_chat_chat_conflicting_types_1", Endpoint::ChatComplete, "event: message_stop\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"private\"}}\n\ndata: [DONE]\n\n", "openai");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_chat_messages_error_middle_1", Endpoint::Messages, "data: {\"id\":\"upstream-id\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"upstream-model\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"},\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}\n\ndata: {\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"},\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\ndata: [DONE]\n\n", "openai");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_chat_responses_valid_1", Endpoint::CreateModelResponse, "data: {\"id\":\"upstream-id\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"},\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}\n\ndata: [DONE]\n\n", "openai");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_chat_responses_error_middle_1", Endpoint::CreateModelResponse, "data: {\"id\":\"upstream-id\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"upstream-model\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"},\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}\n\ndata: {\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"},\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\ndata: [DONE]\n\n", "openai");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_chat_complete_error_after_terminal_1", Endpoint::Complete, "data: {\"id\":\"upstream-id\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"},\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}\n\ndata: [DONE]\n\ndata: {\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"},\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n", "openai");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_chat_complete_usage_after_error_1", Endpoint::Complete, "data: {\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"},\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\ndata: [DONE]\n\n", "openai");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_messages_chat_unknown_name_1", Endpoint::ChatComplete, "event: start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":2}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_messages_chat_missing_type_1", Endpoint::ChatComplete, "event: message_start\ndata: {\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":2}}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_messages_chat_conflicting_types_1", Endpoint::ChatComplete, "event: message_stop\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":2}}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_messages_chat_usage_after_error_1", Endpoint::ChatComplete, "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_messages_messages_multiline_1", Endpoint::Messages, "data: {\"usage\":\ndata: {\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_messages_responses_error_middle_1", Endpoint::CreateModelResponse, "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":2}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\nevent: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_messages_responses_usage_after_error_1", Endpoint::CreateModelResponse, "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_legacy_complete_usage_after_terminal_1", Endpoint::Complete, "data: {\"completion\":\"hi\",\"model\":\"upstream-model\",\"log_id\":\"upstream-id\",\"stop_reason\":\"stop_sequence\"}\n\ndata: [DONE]\n\ndata: {\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_legacy_complete_terminal_transport_1", Endpoint::Complete, "data: {\"completion\":\"hi\",\"model\":\"upstream-model\",\"log_id\":\"upstream-id\",\"stop_reason\":\"stop_sequence\"}\n\ndata: [DONE]\n\n", "anthropic");
        case.chunk_size = 1;
        case.read_error = Some(ReadError::Reset);
        cases.push(case);
    }
    {
        let mut case = Case::new("native_responses_diff_responses_responses_conflicting_types_1", Endpoint::CreateModelResponse, "event: response.in_progress\ndata: {\"type\":\"response.completed\",\"sequence_number\":3,\"response\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"},\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"sequence_number\":3,\"response\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"},\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n", "openai");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_chat_responses_multiline_1", Endpoint::CreateModelResponse, "data: {\"usage\":\ndata: {\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\ndata: [DONE]\n\n", "openai");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_messages_chat_error_after_terminal_1", Endpoint::ChatComplete, "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":2}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\nevent: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_legacy_complete_error_after_terminal_1", Endpoint::Complete, "data: {\"completion\":\"hi\",\"model\":\"upstream-model\",\"log_id\":\"upstream-id\",\"stop_reason\":\"stop_sequence\"}\n\ndata: [DONE]\n\nevent: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    {
        let mut case = Case::new("diff_legacy_complete_usage_after_error_1", Endpoint::Complete, "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\ndata: {\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\ndata: [DONE]\n\n", "anthropic");
        case.chunk_size = 1;
        cases.push(case);
    }
    cases
}

fn review_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for early in [false, true] {
        let source = "x".repeat(16 * 1024 * 1024 + 1);
        let mut case = Case::new(
            if early {
                "early_non_sse_over_cap"
            } else {
                "non_sse_over_cap"
            },
            Endpoint::ChatComplete,
            &source,
            "openai",
        );
        case.non_sse = true;
        case.early = early;
        cases.push(case);
    }
    cases.push(Case::new("late_filtered_failure", Endpoint::ChatComplete,
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\nevent: ping\ndata: {\"type\":\"ping\",\"error\":{\"type\":\"api_error\",\"message\":\"failure\"}}\n\n", "anthropic"));
    cases.push(Case::new("native_post_terminal_usage", Endpoint::ChatComplete,
        "data: [DONE]\n\ndata: {\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5}}\n\n", "openai"));
    cases.push(Case::new("anthropic_post_terminal_usage", Endpoint::ChatComplete,
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":1}}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n", "anthropic"));
    let chat_error = "data: {\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\ndata: [DONE]\n\n";
    let messages_error = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n";
    for (name, endpoint, source, format) in [
        ("failure_native_chat", Endpoint::ChatComplete, chat_error, "openai"),
        ("failure_native_messages", Endpoint::Messages, messages_error, "anthropic"),
        ("native_responses_failure", Endpoint::CreateModelResponse, "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"status\":\"failed\",\"output\":[],\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"},\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5}}}\n\n", "openai"),
        ("native_responses_error", Endpoint::CreateModelResponse, "event: response.error\ndata: {\"type\":\"response.error\",\"sequence_number\":2,\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n", "openai"),
        ("failure_messages_chat", Endpoint::ChatComplete, messages_error, "anthropic"),
        ("failure_chat_messages", Endpoint::Messages, chat_error, "openai"),
        ("failure_chat_responses", Endpoint::CreateModelResponse, chat_error, "openai"),
        ("failure_messages_responses", Endpoint::CreateModelResponse, messages_error, "anthropic"),
        ("failure_legacy_completion", Endpoint::Complete, messages_error, "anthropic"),
    ] {
        cases.push(Case::new(name, endpoint, source, format));
    }

    cases
}

fn failed_bridge_accounting_cases() -> Vec<Case> {
    let error = "data: {\"error\":{\"message\":\"private\"}}\n\n";
    let usage = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5}}\n\n";
    let mut cases = Vec::new();
    for (destination, endpoint) in [
        ("messages", Endpoint::Messages),
        ("responses", Endpoint::CreateModelResponse),
    ] {
        for (ending, continuation) in [
            ("terminal", "data: [DONE]\n\n"),
            ("malformed", "data: not JSON\n\n"),
        ] {
            cases.push(Case::new(
                &format!("failed_chat_{destination}_usage_after_{ending}"),
                endpoint,
                &format!("{error}{continuation}{usage}"),
                "openai",
            ));
        }
        cases.push(Case::new(
            &format!("failed_chat_{destination}_preserves_usage_before_terminal"),
            endpoint,
            &format!("{error}{usage}data: [DONE]\n\ndata: {{\"usage\":{{\"prompt_tokens\":9,\"completion_tokens\":9,\"total_tokens\":18}}}}\n\n"),
            "openai",
        ));
    }
    cases.push(Case::new(
        "failed_messages_chat_usage_after_malformed",
        Endpoint::ChatComplete,
        concat!(
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"private\"}}\n\n",
            "data: not JSON\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ),
        "anthropic",
    ));
    let mut reset = Case::new(
        "native_chat_inband_error_then_reset",
        Endpoint::ChatComplete,
        &format!("{usage}{error}"),
        "openai",
    );
    reset.read_error = Some(ReadError::Reset);
    cases.push(reset);
    cases
}

fn inband_timeout_cases() -> Vec<Case> {
    let chat = concat!(
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5}}\n\n",
        "data: {\"error\":{\"type\":\"api_error\",\"message\":\"private\"}}\n\n",
    );
    let messages = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":2}}}\n\n",
        "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"private\"}}\n\n",
    );
    let mut cases = Vec::new();
    for (name, endpoint, source, format) in [
        ("native_chat_inband_error_then_timeout", Endpoint::ChatComplete, chat, "openai"),
        ("chat_messages_inband_error_then_timeout", Endpoint::Messages, chat, "openai"),
        ("chat_responses_inband_error_then_timeout", Endpoint::CreateModelResponse, chat, "openai"),
        ("native_messages_error_terminal_then_timeout", Endpoint::Messages, messages, "anthropic"),
        ("messages_chat_inband_error_then_timeout", Endpoint::ChatComplete, messages, "anthropic"),
        ("messages_responses_inband_error_then_timeout", Endpoint::CreateModelResponse, messages, "anthropic"),
        ("native_responses_error_terminal_then_timeout", Endpoint::CreateModelResponse, "event: response.error\ndata: {\"type\":\"response.error\",\"error\":{\"type\":\"api_error\",\"message\":\"failed\"}}\n\n", "openai"),
        ("native_responses_failed_terminal_then_timeout", Endpoint::CreateModelResponse, "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"status\":\"failed\",\"output\":[],\"error\":{\"type\":\"api_error\",\"message\":\"private\"},\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5}}}\n\n", "openai"),
        ("native_messages_failed_delta_then_timeout", Endpoint::Messages, "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":2}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"error\"},\"usage\":{\"output_tokens\":3}}\n\n", "anthropic"),
    ] {
        let mut case = Case::new(name, endpoint, source, format);
        case.read_error = Some(ReadError::Timeout);
        cases.push(case);
    }
    cases
}

fn source_billing_cases() -> Vec<Case> {
    let chat_usage = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n";
    let chat_content = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
    let messages_start = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"usage\":{\"input_tokens\":2}}}\n\n";
    let messages_delta = "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n";
    let mut cases = vec![Case::new(
        "billing_chat_cumulative_duplicates", Endpoint::ChatComplete,
        &format!("data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":2,\"completion_tokens\":1}}}}\n\n{chat_usage}{chat_usage}data: [DONE]\n\n"), "openai",
    )];
    for (name, endpoint) in [
        ("chat", Endpoint::ChatComplete),
        ("messages", Endpoint::Messages),
        ("responses", Endpoint::CreateModelResponse),
    ] {
        cases.push(Case::new(
            &format!("billing_chat_{name}_usage_after_terminal"),
            endpoint,
            &format!("{chat_content}data: [DONE]\n\n{chat_usage}"),
            "openai",
        ));
        if endpoint != Endpoint::ChatComplete {
            cases.push(Case::new(
                &format!("billing_chat_{name}_usage_after_malformed"),
                endpoint,
                &format!("{chat_content}data: not JSON\n\n{chat_usage}data: [DONE]\n\n"),
                "openai",
            ));
        }
        let name = if endpoint == Endpoint::Messages {
            "native_messages_billing_usage_after_malformed".to_string()
        } else {
            format!("billing_messages_{name}_usage_after_malformed")
        };
        cases.push(Case::new(&name, endpoint,
            &format!("{messages_start}data: not JSON\n\n{messages_delta}event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"), "anthropic"));
    }
    cases.push(Case::new("native_messages_billing_allowlist_merge", Endpoint::Messages,
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":2,\"cache_creation_input_tokens\":4,\"cache_read_input_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":3,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n", "anthropic"));
    for (name, endpoint, source, format) in [
        ("billing_buffered_chat_filter", Endpoint::ChatComplete, "{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"choices\":[{\"message\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}", "openai"),
        ("billing_buffered_chat_messages_source", Endpoint::Messages, "{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"choices\":[{\"message\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}", "openai"),
        ("billing_buffered_chat_responses_source", Endpoint::CreateModelResponse, "{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"choices\":[{\"message\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}", "openai"),
        ("billing_buffered_messages_filter", Endpoint::Messages, "{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"type\":\"message\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}],\"stop_reason\":\"end_turn\",\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}", "anthropic"),
        ("billing_buffered_messages_chat_source", Endpoint::ChatComplete, "{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"type\":\"message\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}],\"stop_reason\":\"end_turn\",\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}", "anthropic"),
        ("billing_buffered_messages_responses_source", Endpoint::CreateModelResponse, "{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"type\":\"message\",\"content\":[{\"type\":\"text\",\"text\":\"hi\"}],\"stop_reason\":\"end_turn\",\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}", "anthropic"),
        ("native_responses_billing_buffered_filter", Endpoint::CreateModelResponse, "{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"object\":\"response\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}", "openai"),
    ] {
        let mut case = Case::new(name, endpoint, source, format);
        case.buffered = true;
        cases.push(case);
    }
    let mut malformed = Case::new("billing_buffered_conversion_failure", Endpoint::Messages,
        "{\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"provider_trace\":\"PRIVATE_UPSTREAM_DETAIL\"}}", "openai");
    malformed.buffered = true;
    cases.push(malformed);
    cases
}

fn cache_billing_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (destination, endpoint) in [
        ("chat", Endpoint::ChatComplete),
        ("messages", Endpoint::Messages),
        ("responses", Endpoint::CreateModelResponse),
    ] {
        let mut cache = Case::new(&format!("billing_cache_write_chat_{destination}"), endpoint,
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":5,\"prompt_tokens_details\":{\"cached_tokens\":40,\"cache_write_tokens\":30}}}\n\ndata: [DONE]\n\n", "openai");
        cache.pricing = json!({"inputCostPerToken":"1","outputCostPerToken":"2","cacheReadCostPerToken":"0.1","cacheCreationCostPerToken":"1.25"});
        cases.push(cache);
        cases.push(Case::new(&format!("billing_numeric_strings_chat_{destination}"), endpoint,
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":\"2\",\"completion_tokens\":\"3\"}}\n\ndata: [DONE]\n\n", "openai"));
        let start = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"role\":\"assistant\",\"content\":[],\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}}\n\n";
        for disconnect in [false, true] {
            let ending = if disconnect { "disconnect" } else { "eof" };
            let mut case = Case::new(
                &format!("billing_start_only_messages_{destination}_{ending}"),
                endpoint,
                start,
                "anthropic",
            );
            case.disconnect = disconnect;
            cases.push(case);
        }
        cases.push(Case::new(&format!("billing_larger_delta_messages_{destination}"), endpoint,
            &format!("{start}event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"input_tokens\":5,\"output_tokens\":3}}}}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"), "anthropic"));
    }
    for (name, extra, write) in [
        ("billing_cache_write_inconsistent_ignored", "", 61),
        (
            "billing_cache_write_top_level_zero_wins",
            ",\"cache_creation_input_tokens\":0",
            30,
        ),
    ] {
        let mut case = Case::new(name, Endpoint::ChatComplete,
            &format!("data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":100,\"completion_tokens\":5{extra},\"prompt_tokens_details\":{{\"cached_tokens\":40,\"cache_write_tokens\":{write}}}}}}}\n\ndata: [DONE]\n\n"), "openai");
        case.pricing = json!({"inputCostPerToken":"1","outputCostPerToken":"2","cacheReadCostPerToken":"0.1","cacheCreationCostPerToken":"1.25"});
        cases.push(case);
    }
    for case in &mut cases {
        if case.format == "openai" {
            case.source.insert_str(0, "data: {\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":null}]}\n\n");
        }
    }
    cases
}
#[derive(Clone, Copy)]
enum FixtureProjection {
    Raw,
    Normalized,
}

fn read_json_lines(input: &str, projection: FixtureProjection) -> Vec<Value> {
    input
        .lines()
        .map(|line| {
            let mut value: Value = serde_json::from_str(line).unwrap();
            if matches!(projection, FixtureProjection::Raw) {
                return value;
            }
            if let Some(expected) = value.get_mut("expected") {
                normalize_snapshot(expected);
                let encrypted = matches!(
                    expected["name"].as_str(),
                    Some("e2ee_chat" | "buffered_sse_e2ee")
                );
                value["baseline_wire"] =
                    normalize_wire(value["baseline_wire"].as_str().unwrap(), encrypted).into();
            } else {
                normalize_snapshot(&mut value);
            }
            value
        })
        .collect()
}

fn corpus_corrections(projection: FixtureProjection) -> HashMap<String, Value> {
    read_json_lines(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/streaming_corrections.jsonl"
        )),
        projection,
    )
    .into_iter()
    .map(|correction| {
        (
            correction["expected"]["name"].as_str().unwrap().to_string(),
            correction,
        )
    })
    .collect()
}

#[tokio::test]
async fn exact_wire_characterization_corpus() {
    const CHAT:&str="data: {\"id\":\"upstream-id\",\"created\":1700000000,\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5}}\n\ndata: [DONE]\n\n";
    let mut cases = vec![
        Case::new("native_chat", Endpoint::ChatComplete, CHAT, "openai"),
        Case::new("chat_messages", Endpoint::Messages, CHAT, "openai"),
        Case::new(
            "chat_responses",
            Endpoint::CreateModelResponse,
            CHAT,
            "openai",
        ),
    ];
    let mut lease = Case::new("lease_handoff", Endpoint::ChatComplete, CHAT, "openai");
    lease.lease_handoff = true;
    cases.push(lease);
    let mut e2ee = Case::new("e2ee_chat", Endpoint::ChatComplete, CHAT, "openai");
    e2ee.e2ee = true;
    cases.push(e2ee);
    let mut early = Case::new("early_commit", Endpoint::ChatComplete, CHAT, "openai");
    early.early = true;
    cases.push(early);
    let mut disconnect = Case::new(
        "partial_usage_disconnect",
        Endpoint::ChatComplete,
        CHAT,
        "openai",
    );
    disconnect.disconnect = true;
    cases.push(disconnect);
    let mut buffered = Case::new(
        "buffered_json",
        Endpoint::ChatComplete,
        r#"{"id":"upstream-id","model":"upstream-model","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}}"#,
        "openai",
    );
    buffered.buffered = true;
    cases.push(buffered);
    let mut non_sse = Case::new(
        "declared_non_sse",
        Endpoint::ChatComplete,
        r#"{"id":"upstream-id","model":"upstream-model","choices":[],"usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}}"#,
        "openai",
    );
    non_sse.non_sse = true;
    cases.push(non_sse);
    for (name, source) in [
        ("declared_non_sse_invalid", "not JSON"),
        ("declared_non_sse_array", "[1, 2]"),
        (
            "early_declared_non_sse",
            r#"{"id":"upstream-id","model":"upstream-model","choices":[],"usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}}"#,
        ),
    ] {
        let mut case = Case::new(name, Endpoint::ChatComplete, source, "openai");
        case.non_sse = true;
        case.early = name == "early_declared_non_sse";
        cases.push(case);
    }
    let messages="event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"role\":\"assistant\",\"content\":[],\"usage\":{\"input_tokens\":2}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    for (name, endpoint) in [
        ("native_messages", Endpoint::Messages),
        ("messages_chat", Endpoint::ChatComplete),
        ("messages_responses", Endpoint::CreateModelResponse),
    ] {
        cases.push(Case::new(name, endpoint, messages, "anthropic"));
    }
    cases.push(Case::new("legacy_completion",Endpoint::Complete,"data: {\"log_id\":\"upstream-id\",\"model\":\"upstream-model\",\"completion\":\"hi\",\"stop_reason\":\"stop_sequence\"}\n\ndata: [DONE]\n\n","anthropic"));
    cases.push(Case::new("native_responses",Endpoint::CreateModelResponse,"event: response.completed\ndata: {\"type\":\"response.completed\",\"sequence_number\":0,\"response\":{\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5}}}\n\n","openai"));
    for (name, source) in crate::aci::upstream::tests::characterization_provider_sources().await {
        cases.push(Case::new(name, Endpoint::ChatComplete, &source, "openai"));
    }
    cases.extend(review_cases());
    cases.extend(rate_limit_cases());
    cases.push(failed_usage_case());
    cases.push(usage_after_failure_case());
    cases.extend(native_failure_content_cases());
    cases.extend(final_review_cases());
    cases.extend(wire_regression_cases());
    cases.extend(eof_and_reset_cases());
    cases.extend(failed_bridge_accounting_cases());
    cases.extend(inband_timeout_cases());
    cases.extend(source_billing_cases());
    cases.extend(cache_billing_cases());
    let mut actual = Vec::new();
    for case in cases {
        actual.push(capture(&case).await);
    }
    actual.push(capture_buffered_sse(CHAT, false).await);
    actual.push(capture_buffered_sse(CHAT, true).await);
    actual.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    let lines = actual
        .iter()
        .map(|case| serde_json::to_string(case).unwrap() + "\n")
        .collect::<String>();
    if std::env::var_os("RECORD_STREAMING_ACTUAL").is_some() {
        let directory =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/terminal-review");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("corpus.jsonl"), &lines).unwrap();
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/streaming_wire.jsonl");
    if std::env::var_os("UPDATE_STREAMING_CORPUS").is_some() {
        std::fs::write(path, lines).unwrap();
    } else {
        let expected = read_json_lines(
            &std::fs::read_to_string(path).unwrap(),
            FixtureProjection::Raw,
        );
        let corrections = corpus_corrections(FixtureProjection::Raw);
        let mut terminal_changes = 0;
        for (actual, baseline) in actual.iter().zip(&expected) {
            let name = actual["name"].as_str().unwrap();
            let expected = if let Some(correction) = corrections.get(name) {
                assert_eq!(
                    correction["baseline_wire"], baseline["wire"],
                    "original baseline for {name}"
                );
                assert!(!correction["reason"].as_str().unwrap().is_empty());
                &correction["expected"]
            } else {
                baseline
            };
            let terminal_expected = terminal::expected(name, expected);
            let mut expected = expected.clone();
            normalize_snapshot(&mut expected);
            // Terminal publication must never change billing. Compare directly
            // with #563 rather than allowing terminal patches to mask it.
            assert_eq!(
                actual["reports"].as_array().map(Vec::len),
                expected["reports"].as_array().map(Vec::len),
                "report count {name}"
            );
            if let Some(reports) = actual["reports"].as_array() {
                for (index, report) in reports.iter().enumerate() {
                    if name == "partial_usage_disconnect" {
                        // A published success terminal changes only the later
                        // disconnect outcome; all billing inputs stay identical.
                        assert_eq!(expected["reports"][index]["status"], 499);
                        assert_eq!(report["status"], 200);
                    } else {
                        assert_eq!(
                            report["status"], expected["reports"][index]["status"],
                            "report status {name} report {index}"
                        );
                    }
                    for field in ["usage", "pricing"] {
                        assert_eq!(
                            report[field], expected["reports"][index][field],
                            "billing {name} report {index} {field}"
                        );
                    }
                    let prior = &expected["reports"][index];
                    assert_eq!(
                        crate::middleware::pricing::compute_cost(
                            &report["usage"],
                            &report["pricing"]
                        ),
                        crate::middleware::pricing::compute_cost(
                            &prior["usage"],
                            &prior["pricing"]
                        ),
                        "billing {name} report {index} cost"
                    );
                }
            }
            terminal_changes += usize::from(terminal_expected != expected);
            assert_eq!(actual, &terminal_expected, "case {name}");
        }
        assert_eq!(actual.len(), expected.len());
        assert_eq!(terminal_changes, terminal::patch_count());
        eprintln!("corpus: {} cases, {} unchanged from #563, {terminal_changes} approved terminal changes", actual.len(), actual.len() - terminal_changes);
    }
}

#[tokio::test]
async fn receipt_retention_failure_settles_once_with_usage_and_preserves_metrics() {
    let mut case = Case::new("receipt_failure", Endpoint::ChatComplete,
        "data: {\"id\":\"upstream-id\",\"model\":\"upstream-model\",\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5}}\n\ndata: [DONE]\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":8,\"total_tokens\":15}}\n\n", "openai");
    case.fail_publish = true;
    let snapshot = capture(&case).await;
    assert_eq!(
        snapshot["before_eof"],
        json!({"receipt":false,"report":false})
    );
    assert!(snapshot["receipt"].is_null());
    let wire = snapshot["wire"].as_str().unwrap();
    assert!(wire.contains("\"cost\":8"), "{wire}");
    assert!(!wire.contains("[DONE]"));
    let reports = snapshot["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["status"], 502);
    assert_eq!(reports[0]["errorSource"], "gateway");
    assert_eq!(reports[0]["errorMessage"], "downstream_finalizer_failed");
    assert_eq!(reports[0]["usage"]["prompt_tokens"], 7);
    assert_eq!(reports[0]["usage"]["completion_tokens"], 8);
    assert!(reports[0]["usage"].get("cost").is_none());
    let metrics = snapshot["metrics"].as_str().unwrap();
    // Publication failure keeps source observation through genuine EOF, as #563
    // does for encoding failures; the upstream-response metric records that EOF.
    let upstream: Vec<_> = metrics
        .lines()
        .filter(|line| line.starts_with("private_ai_gateway_upstream_responses_total{"))
        .collect();
    assert_eq!(upstream.len(), 1, "{metrics}");
    assert!(
        upstream[0].contains("model_id=\"upstream-model\""),
        "{metrics}"
    );
    assert!(upstream[0].ends_with(" 1"), "{metrics}");
    let series: Vec<_> = metrics
        .lines()
        .filter(|line| line.starts_with("private_ai_gateway_stream_errors_total{"))
        .collect();
    assert_eq!(series.len(), 1, "{metrics}");
    assert!(series[0].contains("kind=\"receipt_finalize\""), "{metrics}");
    assert!(series[0].ends_with(" 1"), "{metrics}");
    assert!(!metrics
        .lines()
        .any(|line| line.starts_with("private_ai_gateway_receipts_issued_total{")));
}

#[tokio::test]
async fn early_declared_non_sse_opaque_bodies_use_unbilled_byte_path() {
    for source in ["not JSON", "[1, 2]"] {
        let mut case = Case::new("early_opaque", Endpoint::ChatComplete, source, "openai");
        case.early = true;
        case.non_sse = true;
        let snapshot = capture(&case).await;
        assert_eq!(snapshot["wire"], format!(": PROCESSING\n\n{source}"));
        assert_eq!(
            snapshot["before_eof"],
            json!({"receipt":false,"report":false})
        );
        assert!(snapshot["signature_valid"].as_bool().unwrap());
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["status"], 200);
        assert!(reports[0]["usage"].is_null());
        assert!(reports[0]["errorMessage"].is_null());
    }
}

#[tokio::test]
async fn declared_non_sse_json_observes_filtered_source_usage_without_changing_bytes() {
    for early in [false, true] {
        for (endpoint, format, source, expected) in [
            (
                Endpoint::ChatComplete,
                "openai",
                json!({"choices":[],"usage":{"prompt_tokens":2,"completion_tokens":3,"provider_trace":"PRIVATE_UPSTREAM_DETAIL"}}),
                json!({"prompt_tokens":2,"completion_tokens":3}),
            ),
            (
                Endpoint::Messages,
                "anthropic",
                json!({"type":"message","content":[],"usage":{"input_tokens":2,"output_tokens":3,"provider_trace":"PRIVATE_UPSTREAM_DETAIL"}}),
                json!({"input_tokens":2,"output_tokens":3}),
            ),
            (
                Endpoint::CreateModelResponse,
                "openai",
                json!({"object":"response","output":[],"usage":{"input_tokens":2,"output_tokens":3,"provider_trace":"PRIVATE_UPSTREAM_DETAIL"}}),
                json!({"input_tokens":2,"output_tokens":3}),
            ),
        ] {
            let source = source.to_string();
            let mut case = Case::new(
                "native_responses_non_sse_source_usage",
                endpoint,
                &source,
                format,
            );
            case.non_sse = true;
            case.early = early;
            let snapshot = capture(&case).await;
            let wire = snapshot["wire"].as_str().unwrap();
            let wire = if early {
                wire.strip_prefix(": PROCESSING\n\n").unwrap()
            } else {
                wire
            };
            let body: Value = serde_json::from_str(wire).unwrap();
            assert!(!wire.ends_with('\n'));
            assert!(body["usage"].get("cost").is_none());
            let reports = snapshot["reports"].as_array().unwrap();
            assert_eq!(reports.len(), 1);
            assert_eq!(reports[0]["status"], 200);
            assert_eq!(reports[0]["usage"], expected);
            assert_eq!(
                crate::middleware::pricing::compute_cost(&expected, &reports[0]["pricing"])
                    .to_string(),
                "8"
            );
            assert!(reports[0]["errorMessage"].is_null());
        }
    }
}

#[tokio::test]
async fn e2ee_non_sse_refusal_produces_a_terminal_summary() {
    let mut case = Case::new(
        "e2ee_non_sse_refusal",
        Endpoint::ChatComplete,
        "{}",
        "openai",
    );
    case.e2ee = true;
    case.non_sse = true;
    let snapshot = capture(&case).await;
    assert_eq!(snapshot["status"], 400);
    let reports = snapshot["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["status"], 400);
    assert_eq!(reports[0]["errorSource"], "gateway");
    assert_eq!(reports[0]["errorMessage"], "e2ee_failed");
    assert!(reports[0]["selectedRouteId"].is_null());
    assert!(reports[0]["usage"].is_null());
}

#[tokio::test]
async fn over_cap_non_sse_matches_main_on_normal_and_early_paths() {
    let baselines = read_json_lines(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/streaming_wire.jsonl"
        )),
        FixtureProjection::Normalized,
    );
    let corrections = corpus_corrections(FixtureProjection::Normalized);
    for case in review_cases().into_iter().take(2) {
        let actual = capture(&case).await;
        let baseline = baselines
            .iter()
            .find(|value| value["name"] == case.name)
            .unwrap();
        let expected = corrections
            .get(&case.name)
            .map_or(baseline, |value| &value["expected"]);
        assert_eq!(&actual, expected);
        assert_eq!(actual["reports"].as_array().unwrap().len(), 1);
        assert_eq!(actual["reports"][0]["status"], 502);
        assert_eq!(actual["reports"][0]["errorMessage"], "upstream_transport");
        assert!(actual["reports"][0]["usage"].is_null());
        assert!(actual["reports"][0]["ttftMs"].is_null());
        assert!(actual["receipt"].is_null());
    }
}

#[tokio::test]
async fn native_messages_extension_failure_never_exposes_upstream_text() {
    let case = Case::new(
        "messages_extension_failure",
        Endpoint::Messages,
        "event: extension\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"PRIVATE_UPSTREAM_DETAIL\"}}\n\n",
        "anthropic",
    );
    let snapshot = capture(&case).await;
    assert_eq!(snapshot["wire"], "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"The upstream provider returned an error\"},\"request_id\":\"req-fixture\"}\n\n");
    let reports = snapshot["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["status"], 502);
    assert_eq!(reports[0]["errorMessage"], "stream_inband_error");
    assert!(reports[0]["errorSource"].is_null());
}

#[tokio::test]
async fn native_responses_extension_failure_keeps_usage_and_cost() {
    let case = Case::new(
        "native_responses_extension_failure",
        Endpoint::CreateModelResponse,
        "event: extension\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"message\":\"PRIVATE_UPSTREAM_DETAIL from https://provider.test\"},\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5}}}\n\n",
        "openai",
    );
    let snapshot = capture(&case).await;
    let wire = snapshot["wire"].as_str().unwrap();
    assert!(wire.starts_with("event: response.failed\n"));
    assert!(!wire.contains("PRIVATE_UPSTREAM_DETAIL"));
    let payload: Value =
        serde_json::from_str(wire.lines().nth(1).unwrap().strip_prefix("data: ").unwrap()).unwrap();
    assert_eq!(payload["response"]["status"], "failed");
    assert_eq!(
        payload["response"]["usage"],
        json!({"input_tokens":2,"output_tokens":3,"total_tokens":5,"cost":8})
    );
    let reports = snapshot["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["status"], 502);
    assert_eq!(reports[0]["errorMessage"], "stream_inband_error");
    assert!(reports[0]["errorSource"].is_null());
    assert_eq!(
        reports[0]["usage"],
        json!({"input_tokens":2,"output_tokens":3,"total_tokens":5})
    );
}

#[tokio::test]
async fn owner_preserves_sanitized_rate_limit_codes_and_failure_terminals() {
    for case in rate_limit_cases() {
        let snapshot = capture(&case).await;
        let wire = snapshot["wire"].as_str().unwrap();
        let error_line = wire
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        let payload: Value = serde_json::from_str(error_line).unwrap();
        let error = match case.endpoint {
            Endpoint::ChatComplete => {
                assert!(wire.ends_with("data: [DONE]\n\n"), "{wire}");
                assert_eq!(wire.matches("\n\n").count(), 2);
                assert_eq!(payload["error"]["code"], 429);
                &payload["error"]
            }
            Endpoint::Messages => {
                assert!(wire.starts_with("event: error\n"), "{wire}");
                &payload["error"]
            }
            Endpoint::CreateModelResponse if case.name.ends_with("failed") => {
                assert!(wire.starts_with("event: response.failed\n"), "{wire}");
                assert_eq!(payload["response"]["status"], "failed");
                &payload["response"]["error"]
            }
            Endpoint::CreateModelResponse => {
                assert!(wire.starts_with("event: error\n"), "{wire}");
                assert_eq!(payload["sequence_number"], 2);
                &payload
            }
            _ => panic!("unexpected rate-limit fixture {}", case.name),
        };
        if case.endpoint == Endpoint::CreateModelResponse {
            assert_eq!(error["code"], "rate_limit_exceeded");
        } else {
            assert_eq!(error["type"], "rate_limit_error");
        }
        if case.endpoint != Endpoint::ChatComplete {
            assert_eq!(wire.matches("\n\n").count(), 1);
        }
        assert_eq!(
            error["message"],
            "The model is at capacity right now. Please retry shortly."
        );
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["status"], 502);
        assert_eq!(reports[0]["errorMessage"], "stream_inband_error");
    }
}

#[tokio::test]
async fn owner_filters_failed_usage_before_reporting_and_pricing() {
    let snapshot = capture(&failed_usage_case()).await;
    let wire = snapshot["wire"].as_str().unwrap();
    assert!(wire.ends_with("data: [DONE]\n\n"), "{wire}");
    assert!(!wire.contains("PRIVATE_UPSTREAM_DETAIL"));
    assert!(wire.contains("\"cost\":8"), "{wire}");
    let reports = snapshot["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["status"], 502);
    assert_eq!(reports[0]["errorMessage"], "stream_inband_error");
    assert_eq!(
        reports[0]["usage"],
        json!({"prompt_tokens":2,"completion_tokens":3,"total_tokens":5})
    );
}

#[tokio::test]
async fn usage_after_native_chat_error_is_filtered_on_wire_and_in_report() {
    let snapshot = capture(&usage_after_failure_case()).await;
    assert_eq!(snapshot["wire"], concat!(
        "data: {\"error\":{\"message\":\"The upstream provider returned an error\",\"type\":\"upstream_error\",\"code\":502,\"param\":null}}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"cost\":8}}\n\n",
        "data: [DONE]\n\n",
    ));
    let reports = snapshot["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["status"], 502);
    assert_eq!(reports[0]["errorMessage"], "stream_inband_error");
    assert_eq!(
        reports[0]["usage"],
        json!({"prompt_tokens":2,"completion_tokens":3})
    );
}

#[tokio::test]
async fn native_failures_preserve_content_and_the_existing_sanitizer_contract() {
    let baselines = read_json_lines(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/streaming_wire.jsonl"
        )),
        FixtureProjection::Raw,
    );
    for case in native_failure_content_cases() {
        let snapshot = capture(&case).await;
        let baseline = baselines
            .iter()
            .find(|value| value["name"] == case.name)
            .unwrap();
        assert_eq!(
            &snapshot,
            &terminal::expected(&case.name, baseline),
            "{}",
            case.name
        );
        let wire = snapshot["wire"].as_str().unwrap();
        assert!(!wire.contains("PRIVATE_UPSTREAM_DETAIL"), "{wire}");
        let payload: Value = serde_json::from_str(
            wire.lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap(),
        )
        .unwrap();
        match case.name.as_str() {
            "native_chat_failure_chunk" => {
                assert_eq!(payload["id"], "req-fixture");
                assert_eq!(payload["object"], "chat.completion.chunk");
                assert_eq!(payload["created"], "<timestamp>");
                assert_eq!(payload["model"], "fixture-model");
                assert_eq!(payload["choices"][0]["delta"]["content"], "");
                assert_eq!(payload["choices"][0]["finish_reason"], "error");
                assert_eq!(payload["error"]["code"], 502);
                assert!(wire.ends_with("data: [DONE]\n\n"));
            }
            "native_chat_failure_finish_only" => {
                assert_eq!(payload["choices"][0]["delta"]["content"], "partial");
                assert_eq!(payload["choices"][0]["finish_reason"], "error");
                assert!(payload.get("error").is_none());
                assert!(wire.ends_with("data: [DONE]\n\n"));
            }
            "native_messages_failure_content" => {
                assert_eq!(payload["type"], "error");
                assert_eq!(payload["error"]["type"], "api_error");
                assert!(payload.get("content").is_none());
                assert!(payload.get("delta").is_none());
                assert_eq!(wire.matches("\n\n").count(), 1);
            }
            "native_messages_failure_delta" => {
                assert_eq!(payload["delta"]["text"], "partial");
                assert_eq!(payload["delta"]["stop_reason"], "error");
                assert_eq!(payload["usage"]["cost"], 6);
                assert!(payload.get("error").is_none());
                assert!(
                    wire.ends_with("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n")
                );
            }
            "native_responses_failure_content" => {
                assert_eq!(payload["type"], "response.failed");
                assert_eq!(payload["sequence_number"], 4);
                assert_eq!(payload["item_id"], "item-public");
                assert_eq!(payload["delta"], "partial");
                assert_eq!(
                    payload["response"]["output"][0]["content"][0]["text"],
                    "partial"
                );
                assert_eq!(payload["response"]["usage"]["cost"], 8);
                assert_eq!(wire.matches("\n\n").count(), 1);
            }
            "native_responses_error_content" => {
                assert_eq!(payload["type"], "error");
                assert_eq!(payload["code"], "server_error");
                assert_eq!(payload["sequence_number"], 4);
                assert!(payload.get("item_id").is_none());
                assert!(payload.get("delta").is_none());
                assert_eq!(wire.matches("\n\n").count(), 1);
            }
            _ => panic!("unexpected native failure fixture {}", case.name),
        }
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["status"], 502);
        assert_eq!(reports[0]["errorMessage"], "stream_inband_error");
    }
}

#[tokio::test]
async fn conversion_overflow_after_destination_terminal_preserves_accounting_failure() {
    let text = "x".repeat(crate::sse::MAX_EVENT_BYTES - 100);
    let event =
        format!("event: content_block_delta\ndata: {{\"delta\":{{\"text\":\"{text}\"}}}}\n\n");
    assert!(event.len() < crate::sse::MAX_EVENT_BYTES);
    let case = Case::new(
        "late_conversion_overflow",
        Endpoint::ChatComplete,
        &format!("event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n{event}"),
        "anthropic",
    );
    let snapshot = capture(&case).await;
    assert_eq!(snapshot["wire"], "data: [DONE]\n\n");
    let reports = snapshot["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["status"], 502);
    assert_eq!(reports[0]["errorSource"], "gateway");
    assert_eq!(snapshot["signature_valid"], true);
}

#[tokio::test]
async fn unknown_event_names_cannot_disable_payload_sanitation() {
    for case in final_review_cases().into_iter().take(4) {
        let snapshot = capture(&case).await;
        let wire = snapshot["wire"].as_str().unwrap();
        assert!(!wire.contains("upstream-id"), "{wire}");
        assert!(!wire.contains("upstream-model"), "{wire}");
        assert!(!wire.contains("PRIVATE_UPSTREAM_DETAIL"), "{wire}");
        assert!(wire.contains("req-fixture"), "{wire}");
        assert!(wire.contains("fixture-model"), "{wire}");
        assert_eq!(snapshot["reports"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["reports"][0]["status"], 200);
        assert_eq!(snapshot["before_eof"]["report"], false);
        assert_eq!(snapshot["signature_valid"], true);
    }
}

#[tokio::test]
async fn malformed_bridge_payload_is_an_upstream_read_failure() {
    for mut case in final_review_cases().into_iter().skip(4).take(4) {
        case.metrics = true;
        let snapshot = capture(&case).await;
        let wire = snapshot["wire"].as_str().unwrap();
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1);
        let after_terminal = case.name.contains("after_");
        assert_eq!(reports[0]["status"], if after_terminal { 200 } else { 502 });
        if after_terminal {
            assert!(
                !wire.contains("upstream provider returned an error"),
                "{wire}"
            );
        } else {
            assert_eq!(reports[0]["errorMessage"], "upstream_transport");
            assert!(reports[0].get("errorSource").is_none());
            assert!(wire.contains("The upstream provider returned an error"));
        }
        assert!(!wire.starts_with("\n\n"), "{wire}");
        let metrics = snapshot["metrics"].as_str().unwrap();
        if !after_terminal {
            assert!(
                metrics.lines().any(|line| line
                    .starts_with("private_ai_gateway_stream_errors_total{")
                    && line.contains("kind=\"upstream_read\"")
                    && line.ends_with(" 1")),
                "{metrics}"
            );
        }
        assert!(
            !metrics.lines().any(|line| line
                .starts_with("private_ai_gateway_stream_errors_total{")
                && line.contains("kind=\"transform\"")),
            "{metrics}"
        );
        if case.endpoint == Endpoint::ChatComplete {
            assert!(wire.ends_with("data: [DONE]\n\n"), "{wire}");
        } else if !after_terminal {
            assert!(wire.starts_with("event: error\n"), "{wire}");
        } else {
            assert!(
                wire.ends_with("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"),
                "{wire}"
            );
        }
    }
}

#[tokio::test]
async fn direct_idle_stream_emits_the_default_gateway_heartbeat() {
    let case = final_review_cases().pop().unwrap();
    let snapshot = capture(&case).await;
    assert_eq!(snapshot["wire"], ": PROCESSING\n\ndata: [DONE]\n\n");
    assert_eq!(
        snapshot["before_eof"],
        json!({"receipt":false,"report":false})
    );
    assert_eq!(snapshot["reports"], json!([]));
    assert_eq!(snapshot["signature_valid"], true);
}

#[tokio::test]
async fn bridge_failures_close_existing_content_and_preserve_later_usage() {
    for case in wire_regression_cases().into_iter().filter(|case| {
        case.name.contains("error_middle") || case.name.contains("usage_after_error")
    }) {
        let snapshot = capture(&case).await;
        let wire = snapshot["wire"].as_str().unwrap();
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["status"], 502);
        assert_eq!(reports[0]["errorMessage"], "stream_inband_error");
        if case.endpoint == Endpoint::ChatComplete || case.endpoint == Endpoint::Complete {
            assert_eq!(wire.matches("data: [DONE]").count(), 1, "{wire}");
        }
        assert!(!wire.contains("PRIVATE_UPSTREAM_DETAIL"), "{wire}");
        assert!(!reports[0].to_string().contains("PRIVATE_UPSTREAM_DETAIL"));
        if case.name.contains("error_middle") {
            let stop = if case.endpoint == Endpoint::Messages {
                "content_block_stop"
            } else {
                "response.output_item.done"
            };
            assert!(
                wire.find(stop).unwrap()
                    < wire
                        .find("The upstream provider returned an error")
                        .unwrap(),
                "{wire}"
            );
            if case.endpoint == Endpoint::CreateModelResponse {
                assert!(wire.contains("\"text\":\"hi\""), "{wire}");
                assert!(wire.ends_with("\"sequence_number\":8}\n\n"), "{wire}");
            }
        } else if case.name.contains("messages_responses") {
            assert_eq!(reports[0]["usage"]["output_tokens"], 3);
        } else if case.name.contains("messages_chat") {
            assert!(reports[0]["usage"].get("prompt_tokens").is_none());
            assert_eq!(reports[0]["usage"]["output_tokens"], 3);
            assert!(wire.ends_with("data: [DONE]\n\n"), "{wire}");
            assert!(!wire.contains("\"usage\""), "{wire}");
        } else if case.format == "anthropic" {
            assert_eq!(reports[0]["usage"]["completion_tokens"], 3);
        } else {
            assert!(wire.contains("\"choices\":[],\"usage\":"), "{wire}");
        }
    }
}

#[tokio::test]
async fn failure_terminal_stops_output_while_source_billing_continues() {
    let chat = concat!(
        "data: {\"error\":{\"message\":\"private\"}}\n\n",
        "data: [DONE]\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"AFTER_FAILURE\"}}],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3,\"total_tokens\":5}}\n\n",
    );
    let messages = concat!(
        "event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"private\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"text\":\"AFTER_FAILURE\",\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let responses = concat!(
        "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"message\":\"private\"}}}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"AFTER_FAILURE\",\"response\":{\"usage\":{\"input_tokens\":2,\"output_tokens\":3,\"total_tokens\":5}}}\n\n",
    );
    let messages_with_start = format!(
        "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"usage\":{{\"input_tokens\":2}}}}}}\n\n{messages}"
    );
    let chat_with_disallowed_usage = concat!(
        "data: {\"error\":{\"message\":\"private\"}}\n\n",
        "data: [DONE]\n\n",
        "data: {\"response\":{\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}},\"delta\":\"AFTER_FAILURE\"}\n\n",
    );
    for (name, endpoint, source, format, tokens) in [
        (
            "native_chat",
            Endpoint::ChatComplete,
            chat,
            "openai",
            Some(("completion_tokens", 3)),
        ),
        (
            "chat_messages",
            Endpoint::Messages,
            chat,
            "openai",
            Some(("completion_tokens", 3)),
        ),
        (
            "native_chat_disallowed_usage",
            Endpoint::ChatComplete,
            chat_with_disallowed_usage,
            "openai",
            None,
        ),
        (
            "chat_responses",
            Endpoint::CreateModelResponse,
            chat,
            "openai",
            Some(("completion_tokens", 3)),
        ),
        (
            "native_messages",
            Endpoint::Messages,
            messages,
            "anthropic",
            Some(("output_tokens", 3)),
        ),
        (
            "messages_chat",
            Endpoint::ChatComplete,
            messages,
            "anthropic",
            Some(("output_tokens", 3)),
        ),
        (
            "messages_responses",
            Endpoint::CreateModelResponse,
            messages,
            "anthropic",
            Some(("output_tokens", 3)),
        ),
        (
            "messages_chat_with_start",
            Endpoint::ChatComplete,
            messages_with_start.as_str(),
            "anthropic",
            Some(("output_tokens", 3)),
        ),
        (
            "legacy",
            Endpoint::Complete,
            chat,
            "anthropic",
            Some(("completion_tokens", 3)),
        ),
        (
            "native_responses",
            Endpoint::CreateModelResponse,
            responses,
            "openai",
            Some(("output_tokens", 3)),
        ),
    ] {
        let case = Case::new(name, endpoint, source, format);
        let snapshot = capture(&case).await;
        let wire = snapshot["wire"].as_str().unwrap();
        assert!(!wire.contains("AFTER_FAILURE"), "{name}: {wire}");
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1, "{name}");
        assert_eq!(reports[0]["status"], 502, "{name}");
        assert_eq!(reports[0]["errorMessage"], "stream_inband_error", "{name}");
        assert!(reports[0]["errorSource"].is_null(), "{name}");
        if let Some((field, count)) = tokens {
            assert_eq!(reports[0]["usage"][field], count, "{name}");
            if name == "messages_chat_with_start" {
                assert_eq!(reports[0]["usage"]["input_tokens"], 2);
                assert!(reports[0]["usage"].get("total_tokens").is_none());
            }
        } else {
            assert!(reports[0]["usage"].is_null(), "{name}");
        }
        let early_receipt = name.starts_with("native_") || name.starts_with("messages_");
        assert_eq!(
            snapshot["before_eof"],
            json!({"receipt":early_receipt,"report":false}),
            "{name}"
        );
        let received = if name.starts_with("native_chat") {
            &source[..source.find("data: [DONE]\n\n").unwrap() + "data: [DONE]\n\n".len()]
        } else if name == "native_responses" {
            source.split_inclusive("\n\n").next().unwrap()
        } else if early_receipt {
            source.split_once("event: message_delta").unwrap().0
        } else {
            source
        };
        assert_eq!(
            snapshot["source_hash"],
            crate::aci::digest::sha256_hex(source.as_bytes())
        );
        assert_eq!(snapshot["signature_valid"], true, "{name}");
        assert!(
            snapshot["receipt"]["event_log"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| {
                    event["type"] == "response.received"
                        && event["body_hash"] == crate::aci::digest::sha256_hex(received.as_bytes())
                }),
            "{name}"
        );
    }
}

#[tokio::test]
async fn incomplete_events_end_with_protocol_error_tails_and_one_failure_report() {
    for case in eof_and_reset_cases() {
        let snapshot = capture(&case).await;
        let wire = snapshot["wire"].as_str().unwrap();
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1, "{}", case.name);
        assert_eq!(
            snapshot["before_eof"],
            json!({"receipt":false,"report":false})
        );
        if case.name.contains("complete_line_eof") {
            assert_eq!(reports[0]["status"], 200);
            assert!(!wire.contains("\"error\""));
            continue;
        }
        assert_eq!(reports[0]["status"], 502, "{}", case.name);
        assert_eq!(
            reports[0]["errorMessage"],
            if case.read_error.is_some() {
                "upstream_transport"
            } else {
                "stream_truncated"
            }
        );
        assert!(reports[0]["errorSource"].is_null());
        assert!(!wire.contains("unfinished"), "{wire}");
        if case.endpoint == Endpoint::ChatComplete {
            assert!(
                wire.contains("\"error\":{\"message\":\"The upstream provider returned an error\""),
                "{wire}"
            );
            assert!(wire.ends_with("data: [DONE]\n\n"), "{wire}");
            assert_eq!(wire.matches("data: [DONE]").count(), 1);
        } else {
            assert_eq!(wire.matches("event: error\n").count(), 1, "{wire}");
            assert!(
                wire.contains("The upstream provider returned an error"),
                "{wire}"
            );
            assert!(wire.ends_with("}\n\n"));
        }
    }
}

#[tokio::test]
async fn failed_bridge_accounting_observes_source_usage_past_stop_boundaries() {
    let baselines = read_json_lines(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/streaming_wire.jsonl"
        )),
        FixtureProjection::Normalized,
    );
    for case in failed_bridge_accounting_cases() {
        let snapshot = capture(&case).await;
        let baseline = baselines.iter().find(|v| v["name"] == case.name).unwrap();
        assert_report_outcomes(&snapshot, baseline);
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1, "{}", case.name);
        let report = &reports[0];
        assert_eq!(report["status"], 502);
        assert!(report["errorSource"].is_null());
        let transport = case.read_error.is_some() || case.source.contains("not JSON");
        assert_eq!(
            report["errorMessage"],
            if transport {
                "upstream_transport"
            } else {
                "stream_inband_error"
            }
        );
        let usage = &report["usage"];
        let field = if case.format == "anthropic" {
            "output_tokens"
        } else {
            "completion_tokens"
        };
        assert_eq!(
            usage[field],
            if case.name.contains("preserves_usage") {
                9
            } else {
                3
            },
            "{}",
            case.name
        );
        assert!(usage.get("cost").is_none());
        let wire = snapshot["wire"].as_str().unwrap();
        assert!(!wire.contains("not JSON"));
        assert!(!wire.contains("\"prompt_tokens\":9"));
        assert_eq!(
            snapshot["before_eof"],
            json!({"receipt":case.format == "anthropic","report":false})
        );
        if case.read_error.is_some() {
            assert_eq!(snapshot["wire"], baseline["wire"]);
            assert!(!wire.contains("[DONE]"));
        } else {
            let terminal = match case.endpoint {
                Endpoint::Messages => "event: error\n",
                Endpoint::CreateModelResponse => "event: response.failed\n",
                _ => "data: [DONE]\n\n",
            };
            assert_eq!(wire.matches(terminal).count(), 1, "{}: {wire}", case.name);
        }
        assert!(wire.ends_with("\n\n"));
    }
}

#[tokio::test]
async fn inband_timeout_reports_match_main_on_native_and_bridged_paths() {
    let baselines = read_json_lines(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/streaming_wire.jsonl"
        )),
        FixtureProjection::Raw,
    );
    let corrections = corpus_corrections(FixtureProjection::Raw);
    for case in inband_timeout_cases() {
        let snapshot = capture(&case).await;
        let baseline = baselines.iter().find(|v| v["name"] == case.name).unwrap();
        let mut normalized_baseline = baseline.clone();
        normalize_snapshot(&mut normalized_baseline);
        assert_report_outcomes(&snapshot, &normalized_baseline);
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["status"], 504);
        assert_eq!(reports[0]["errorMessage"], "upstream_timeout");
        assert!(reports[0]["errorSource"].is_null());
        // The accepted failure terminal can publish a receipt before the read
        // timeout, but it must not settle or mask that later upstream failure.
        let published = matches!(
            case.name.as_str(),
            "native_messages_error_terminal_then_timeout"
                | "messages_chat_inband_error_then_timeout"
                | "messages_responses_inband_error_then_timeout"
                | "native_responses_error_terminal_then_timeout"
                | "native_responses_failed_terminal_then_timeout"
        );
        assert_eq!(
            snapshot["before_eof"],
            json!({"receipt":published,"report":false}),
            "{}",
            case.name
        );
        assert_eq!(snapshot["signature_valid"], published, "{}", case.name);
        let expected = corrections
            .get(&case.name)
            .map_or(baseline, |c| &c["expected"]);
        assert_eq!(
            snapshot,
            terminal::expected(&case.name, expected),
            "{}",
            case.name
        );
    }
}

// Billing corrections may change usage only; outcome and attribution stay main's.
fn assert_report_outcomes(snapshot: &Value, baseline: &Value) {
    let strip = |value: &Value| {
        value["reports"]
            .as_array()
            .unwrap()
            .iter()
            .map(|report| {
                let mut report = report.clone();
                report.as_object_mut().unwrap().remove("usage");
                report
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(strip(snapshot), strip(baseline), "{}", snapshot["name"]);
}

#[tokio::test]
async fn source_billing_is_filtered_cumulative_and_independent_of_bridge_or_position() {
    let baselines = read_json_lines(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/streaming_wire.jsonl"
        )),
        FixtureProjection::Normalized,
    );
    for case in source_billing_cases() {
        let snapshot = capture(&case).await;
        let baseline = baselines.iter().find(|v| v["name"] == case.name).unwrap();
        assert_report_outcomes(&snapshot, baseline);
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1, "{}", case.name);
        let usage = &reports[0]["usage"];
        assert!(
            !usage.to_string().contains("PRIVATE_UPSTREAM_DETAIL"),
            "{}: {usage}",
            case.name
        );
        let messages = case.format == "anthropic";
        let responses = case.name.starts_with("native_responses");
        let (input, output) = if messages || responses {
            ("input_tokens", "output_tokens")
        } else {
            ("prompt_tokens", "completion_tokens")
        };
        assert_eq!(usage[input], 2, "{}: {usage}", case.name);
        assert_eq!(usage[output], 3, "{}: {usage}", case.name);
        if case.name.contains("allowlist_merge") {
            assert_eq!(usage["cache_creation_input_tokens"], 4);
            assert_eq!(usage["cache_read_input_tokens"], 5);
        }
        assert!(usage.get("cost").is_none());
        let cost = crate::middleware::pricing::compute_cost(usage, &reports[0]["pricing"]);
        assert_eq!(
            cost.to_string(),
            if case.name.contains("allowlist_merge") {
                "17"
            } else {
                "8"
            },
            "{}",
            case.name
        );
        let malformed_bridge = case.name.contains("malformed")
            && ((messages && case.endpoint != Endpoint::Messages)
                || (!messages && case.endpoint != Endpoint::ChatComplete));
        if malformed_bridge {
            assert_eq!(reports[0]["status"], 502);
            assert_eq!(reports[0]["errorMessage"], "upstream_transport");
            assert!(snapshot["receipt"].is_null());
            assert_eq!(snapshot["before_eof"]["report"], false);
            assert_eq!(baseline["before_eof"]["report"], true);
            assert_eq!(
                snapshot["wire"].as_str().unwrap(),
                baseline["wire"]
                    .as_str()
                    .unwrap()
                    .replace("\n\n\n\n", "\n\n")
            );
        }
    }
}

#[tokio::test]
async fn source_billing_prices_cache_writes_strings_and_partial_messages_on_every_bridge() {
    let baselines = read_json_lines(
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/streaming_wire.jsonl"
        )),
        FixtureProjection::Normalized,
    );
    for case in cache_billing_cases() {
        let snapshot = capture(&case).await;
        let baseline = baselines
            .iter()
            .find(|value| value["name"] == case.name)
            .unwrap();
        assert_report_outcomes(&snapshot, baseline);
        let reports = snapshot["reports"].as_array().unwrap();
        assert_eq!(reports.len(), 1, "{}", case.name);
        let usage = &reports[0]["usage"];
        let expected_cost = if case.name.contains("start_only") {
            assert_eq!(
                reports[0]["status"],
                if case.disconnect {
                    499
                } else {
                    baseline["reports"][0]["status"].as_u64().unwrap()
                }
            );
            assert_eq!(usage, &json!({"input_tokens":2,"output_tokens":1}));
            4.0
        } else if case.name.contains("larger_delta") {
            assert_eq!(usage, &json!({"input_tokens":5,"output_tokens":3}));
            11.0
        } else if case.name.contains("numeric_strings") {
            assert_eq!(usage, &json!({"prompt_tokens":"2","completion_tokens":"3"}));
            8.0
        } else if case.name.contains("ignored") || case.name.contains("zero_wins") {
            74.0
        } else {
            assert_eq!(usage["prompt_tokens"], 100);
            assert_eq!(usage["prompt_tokens_details"]["cache_write_tokens"], 30);
            assert!(usage.get("cache_creation_input_tokens").is_none());
            81.5
        };
        assert_eq!(
            crate::middleware::pricing::compute_cost(usage, &reports[0]["pricing"]),
            expected_cost,
            "{}",
            case.name
        );
        let mut costs = Vec::new();
        for value in snapshot["wire"]
            .as_str()
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line.strip_prefix("data: ")?).ok())
        {
            if let Some(cost) = value
                .get("usage")
                .or_else(|| value.get("response")?.get("usage"))
                .and_then(|usage| usage.get("cost"))
            {
                costs.push(cost.as_f64().unwrap());
            }
        }
        if !case.name.contains("start_only") {
            assert!(!costs.is_empty(), "{}: {}", case.name, snapshot["wire"]);
            assert!(
                costs.iter().all(|cost| *cost == expected_cost),
                "{}: {costs:?}",
                case.name
            );
        }
    }
}
