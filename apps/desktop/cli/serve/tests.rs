use super::audit::verify_exchange;
use super::control::json_response;
use super::managed::{managed_reporter, InProcessVerifierLauncher};
use super::report::{request_outcome_event, summarize};
use super::*;
use crate::checks::{parse_receipt_document, run_response_checks, UpstreamContext};
use crate::client::host_of;
use crate::spec_fixtures::{
    vector_receipt_envelope, vector_report, vector_session_bytes, KEYSET_NOT_AFTER, REQUEST_BODY,
    RESPONSE_BODY, SERVED_AT,
};
use crate::transcript::Transcript;
use agent_bridge::proxy::ProxyEvent;
use axum::routing::{get, post};
use axum::Json;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use tokio::sync::mpsc;

const AUDIO_PATH: &str = "/v1/audio/transcriptions";
const AUDIO_CONTENT_TYPE: &str = "multipart/form-data; boundary=audio-test";

fn audio_body(part: &str) -> Bytes {
    let mut body = format!("--audio-test\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nm\r\n--audio-test\r\nContent-Disposition: form-data; name=\"{part}\"; filename=\"provider.wav\"\r\nContent-Type: audio/wav\r\n\r\n").into_bytes();
    body.extend_from_slice(&[0, 255, 13, 10]);
    body.extend_from_slice(b"--audio-test--\r\n");
    body.into()
}

fn receipt_for_bodies(path: &str, request: &[u8], response: &[u8]) -> Value {
    use ed25519_dalek::Signer;
    let mut receipt = vector_receipt_envelope();
    receipt["endpoint"] = json!(path);
    if path != "/v1/chat/completions" {
        receipt["chat_id"] = Value::Null;
    }
    for event in receipt["event_log"].as_array_mut().unwrap() {
        match event["type"].as_str() {
            Some("request.received" | "request.forwarded") => {
                event["body_hash"] = json!(BodyDigest::of(request).sha256);
            }
            Some("response.returned") => {
                event["body_hash"] = json!(BodyDigest::of(response).sha256);
            }
            _ => {}
        }
    }
    let signing_input = crate::aci::receipt::receipt_signing_input(&receipt).unwrap();
    receipt["signature"] = json!(hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&[2; 32])
            .sign(&signing_input)
            .to_bytes()
    ));
    receipt
}

fn with_receipt_routes(router: Router, receipt: Value) -> Router {
    router
        .route(
            "/v1/aci/receipts/{id}",
            get(move || {
                let receipt = receipt.clone();
                async move { Json(receipt) }
            }),
        )
        .route(
            "/v1/aci/sessions/{id}",
            get(|| async {
                (
                    [("content-type", "application/json")],
                    vector_session_bytes(),
                )
            }),
        )
}

fn enable_multipart(state: &ProxyState) {
    Arc::make_mut(&mut state.trusted.lock().unwrap().current.report)
        .service_capabilities
        .supported_multipart_constraint_endpoints = vec![AUDIO_PATH.into()];
}

#[test]
fn recorded_ring_recovers_after_a_panic_in_a_request_handler() {
    let (tx, _outcomes) = mpsc::unbounded_channel();
    let state = state_over("http://127.0.0.1:9".to_string(), tx);
    let poisoned = state.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poisoned.recorded.lock().unwrap();
        panic!("test panic while recording");
    })
    .join();
    state.record(RecordedExchange {
        record_id: uuid::Uuid::new_v4(),
        receipt_id: "after-poison".into(),
        path: "/v1/responses".into(),
        status: 200,
        streamed: false,
        request: BodyDigest::of(REQUEST_BODY),
        response: BodyDigest::of(RESPONSE_BODY),
        delivery: ResponseDelivery::Complete,
        pinned_sessions: Vec::new(),
        requires_verified: false,
        at: 1,
        verified: None,
        context: None,
        local_policy_applied: false,
    });
    assert_eq!(
        state
            .recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len(),
        1
    );
}

/// The one-line summary over the self-consistent fixtures, without any
/// network: signature, wire hash, and the asserted upstream claim.
#[test]
fn summary_over_fixtures_reads_all_ok() {
    let report = vector_report();
    let identity = crate::checks::established_identity(&report).unwrap();
    let receipt = parse_receipt_document(vector_receipt_envelope()).unwrap();
    let session_bytes = vector_session_bytes();
    let mut transcript = Transcript::default();
    run_response_checks(
        &mut transcript,
        &receipt,
        &identity,
        Some(&BodyDigest::of(REQUEST_BODY)),
        Some(&BodyDigest::of(RESPONSE_BODY)),
        UpstreamContext {
            session_bytes: Some(&session_bytes),
            no_session_reason: "unused",
            pinned: None,
            requires_verified: true,
            serving: "aggregator",
            required_claims: &[],
        },
    );

    assert!(transcript.verified());
    let session: Value = serde_json::from_slice(&session_bytes).unwrap();
    let summary = summarize(&transcript, Some(&session), "upstream");
    assert_eq!(
        summary,
        "signature ok, wire hash ok, upstream tee_attested asserted (hardware_proven)"
    );

    // A failed session audit is named first, and the upstream is not presented
    // as verified.
    let upstream_2 = transcript
        .checks
        .iter_mut()
        .find(|check| check.def.id == "upstream-2")
        .unwrap();
    upstream_2.status = crate::transcript::Status::Fail;
    upstream_2.detail = "record carries no spec 8.2 evidence digest+data".into();
    assert!(!transcript.verified());
    assert_eq!(
        summarize(&transcript, Some(&session), "upstream"),
        "upstream-2 FAILED: record carries no spec 8.2 evidence digest+data, \
         signature ok, wire hash ok, upstream UNVERIFIED"
    );
    // A failed wire hash is named once, with its detail.
    let receipt_4 = transcript
        .checks
        .iter_mut()
        .find(|check| check.def.id == "receipt-4")
        .unwrap();
    receipt_4.status = crate::transcript::Status::Fail;
    receipt_4.detail = "response body_hash mismatch".into();
    let summary = summarize(&transcript, Some(&session), "upstream");
    assert!(summary.contains("receipt-4 FAILED: response body_hash mismatch"));
    assert!(!summary.contains("wire hash"), "{summary}");
}

/// A request that passed the entry checks but has not started sending is
/// refused with zero delivery when the identity is lost in between (as a
/// concurrent response's rotation gate would do).
#[tokio::test]
async fn blocked_after_entry_checks_delivers_nothing() {
    let delivered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = delivered.clone();
    let upstream = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Json(json!({ "ok": true })) }
        }),
    );
    let base = spawn_server(upstream).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let state = state_over(base, tx);
    state.ensure_unblocked().await.unwrap();
    let admitted = state.snapshot();
    state.snapshot().delivery.cancel();
    let response = proxy_inference(
        state,
        admitted,
        "/v1/chat/completions".parse().unwrap(),
        HeaderMap::new(),
        Bytes::from_static(br#"{"model":"m","messages":[]}"#),
        None,
    )
    .await;
    assert_eq!(response.status().as_u16(), 503);
    assert_eq!(delivered.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// Stopping an in-process verifier cancels the same delivery gate used for
/// identity loss, so admitted requests cannot outlive their owning task.
#[tokio::test]
async fn managed_shutdown_revokes_request_before_send() {
    let delivered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = delivered.clone();
    let upstream = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Json(json!({ "ok": true })) }
        }),
    );
    let base = spawn_server(upstream).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let state = state_over(base, tx);
    state.ensure_unblocked().await.unwrap();
    let admitted = state.snapshot();
    state.shutdown.cancel();
    let response = proxy_inference(
        state,
        admitted,
        "/v1/chat/completions".parse().unwrap(),
        HeaderMap::new(),
        Bytes::from_static(br#"{"model":"m","messages":[]}"#),
        None,
    )
    .await;
    assert_eq!(response.status().as_u16(), 503);
    assert_eq!(delivered.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn managed_shutdown_interrupts_passthrough_response() {
    let resume = Arc::new(tokio::sync::Notify::new());
    let upstream_resume = resume.clone();
    let upstream = Router::new().route(
        "/v1/models",
        get(move || {
            let resume = upstream_resume.clone();
            async move {
                let body = async_stream::stream! {
                    yield Ok::<Bytes, std::io::Error>(Bytes::from_static(b"first"));
                    resume.notified().await;
                    yield Ok::<Bytes, std::io::Error>(Bytes::from_static(b"second"));
                };
                Response::builder()
                    .body(Body::from_stream(body))
                    .expect("streaming response is valid")
            }
        }),
    );
    let base = spawn_server(upstream).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let state = state_over(base, tx);
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let response = reqwest::Client::new()
        .get(format!("{proxy}/v1/models"))
        .send()
        .await
        .unwrap();
    let mut body = response.bytes_stream();
    assert_eq!(body.next().await.unwrap().unwrap(), "first");

    state.shutdown.cancel();
    resume.notify_waiters();
    let interrupted = tokio::time::timeout(std::time::Duration::from_secs(1), body.next())
        .await
        .expect("managed shutdown should interrupt the response")
        .expect("the interrupted response should report an error");
    assert!(interrupted.is_err());
}

/// While blocked, every method is refused until re-verification succeeds;
/// here the upstream offers no attestation, so it cannot.
#[tokio::test]
async fn non_post_requests_are_refused_while_blocked() {
    let upstream = Router::new().route(
        "/v1/models",
        get(|| async { Json(json!({ "data": [{ "id": "demo-model" }] })) }),
    );
    let base = spawn_server(upstream).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let state = state_over(base, tx);
    state.snapshot().delivery.cancel();
    let proxy = spawn_server(build_proxy_router(state)).await;
    let resp = reqwest::Client::new()
        .get(format!("{proxy}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 503);
}

#[test]
fn connection_named_headers_are_stripped_in_both_directions() {
    let mut headers = HeaderMap::new();
    headers.insert("connection", "close, X-Private".parse().unwrap());
    headers.insert("x-private", "1".parse().unwrap());
    headers.insert("proxy-connection", "keep-alive".parse().unwrap());
    headers.insert("content-length", "1".parse().unwrap());
    let dropped = dropped_headers(&headers);
    assert!(dropped.contains("x-private"));
    assert!(dropped.contains("proxy-connection"));
    assert!(dropped.contains("content-length"));
    assert!(!dropped.contains("x-receipt-id"));
}

#[test]
fn request_outcome_event_is_stable_json() {
    let outcome = RequestOutcome {
        method: Method::POST,
        path: "/v1/messages".to_string(),
        status: 200,
        streamed: true,
        receipt_id: Some("rcpt-1".to_string()),
        receipt: None,
        verified: Some(true),
        response_interruption: None,
        detail: "receipt verified".to_string(),
        context: None,
        rewritten: Some(false),
        local_policy_applied: true,
    };
    let event = serde_json::to_value(request_outcome_event(outcome)).unwrap();
    assert_eq!(event["local_policy_applied"], true);

    assert_eq!(event["type"], "request_complete");
    assert_eq!(event["method"], "POST");
    assert_eq!(event["receipt_id"], "rcpt-1");
    assert_eq!(event["verified"], true);
}

#[tokio::test]
async fn keyset_change_and_verification_failure_have_distinct_events() {
    let upstream =
        spawn_server(Router::new().fallback(|| async { StatusCode::SERVICE_UNAVAILABLE })).await;
    let (outcomes, _) = mpsc::unbounded_channel();
    let mut state = state_over(upstream, outcomes);
    let (events, mut received) = mpsc::unbounded_channel();
    Arc::get_mut(&mut state).unwrap().event_sink = Arc::new(move |event| {
        let _ = events.send(event);
    });
    let previous = state.snapshot().delivery;
    let mut headers = HeaderMap::new();
    headers.insert("x-aci-keyset-digest", "new-keyset".parse().unwrap());
    rotation_gate(&state, &state.snapshot(), &headers);
    // A second response under the already-blocked identity reports nothing.
    rotation_gate(&state, &state.snapshot(), &headers);
    assert!(!previous.is_cancelled());
    assert!(state.is_blocked());
    assert!(received.try_recv().is_err());
    let proxy = spawn_server(build_proxy_router(state)).await;
    let response = reqwest::Client::new()
        .get(format!("{proxy}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(matches!(
        received.recv().await.unwrap(),
        VerifierEvent::Blocked { code: None, .. }
    ));
}

/// A replacement for the fixture identity, adopted as a concurrent
/// re-verification would.
fn adopt_fixture_identity(state: &ProxyState) {
    let report = vector_report();
    let identity = crate::checks::established_identity(&report).unwrap();
    state.adopt(report, identity);
}

/// Forwards under the current identity succeed without re-verification.
async fn assert_forwards_without_reverification(state: &Arc<ProxyState>) {
    assert!(!state.is_blocked());
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let client = reqwest::Client::new();
    for _ in 0..3 {
        let resp = client
            .get(format!("{proxy}/v1/models"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
    }
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 0);
}

/// A rotation observed under an identity that a concurrent re-verification
/// has since replaced neither blocks the new identity nor reports
/// `keyset_changed`, which would make the managed backend rebuild a session
/// that is already current.
#[tokio::test]
async fn a_rotation_observed_under_a_replaced_identity_is_ignored() {
    let upstream = spawn_server(Router::new().fallback(|| async { StatusCode::OK })).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(upstream, tx);
    let mut events = capture_events(&mut state);
    let observed = state.snapshot();
    adopt_fixture_identity(&state);
    let mut headers = HeaderMap::new();
    headers.insert("x-aci-keyset-digest", "rotated-keyset".parse().unwrap());
    rotation_gate(&state, &observed, &headers);

    assert!(!observed.delivery.is_cancelled());
    assert!(state.is_blocked());
    assert!(blocked_codes(&mut events).is_empty());
}

/// The expiry path: a request observes the old identity expired, another
/// request's re-verification adopts a new identity, and only then does the
/// first request act on its expired observation. That closes only the old
/// identity's gate; the request itself and later ones are served under the
/// new identity.
#[tokio::test]
async fn an_expiry_observed_under_a_replaced_identity_does_not_block_its_successor() {
    let upstream = spawn_server(Router::new().fallback(|| async { StatusCode::OK })).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let state = state_over(upstream, tx);
    Arc::get_mut(&mut state.trusted.lock().unwrap().current.identity)
        .unwrap()
        .keyset
        .not_after = 0;
    let expired = state.snapshot();
    adopt_fixture_identity(&state);

    let response = proxy_observed(
        state.clone(),
        expired.clone(),
        Method::GET,
        "/v1/models".parse().unwrap(),
        HeaderMap::new(),
        Bytes::new(),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!expired.delivery.is_cancelled());
    assert_forwards_without_reverification(&state).await;
}

#[test]
fn identity_event_carries_the_verified_workload_summary() {
    let report = vector_report();
    let identity = crate::checks::established_identity(&report).unwrap();
    let event = lifecycle_json(
        "ready",
        identity_event(
            &report,
            &identity,
            Some("sha256:observed"),
            json!({ "checks": [] }),
        ),
        Some(json!({
            "remote_url": "https://tee.example",
            "proxy_url": "http://127.0.0.1:4180",
            "control_url": "http://127.0.0.1:4183",
            "policy": {},
        })),
    );

    assert_eq!(event["type"], "ready");
    assert_eq!(event["tee_type"], "tdx");
    assert_eq!(event["keyset_digest"], report.workload_keyset_digest);
    assert_eq!(event["tls_spki"], "sha256:observed");
    assert_eq!(event["control_url"], "http://127.0.0.1:4183");
}

fn state_over(base_url: String, tx: mpsc::UnboundedSender<RequestOutcome>) -> Arc<ProxyState> {
    let host = host_of(&base_url).unwrap();
    // Byte-exact passthrough harness: enforcement off so fixture-pinned
    // request hashes hold; `apply_constraints` has its own unit test.
    let state = ProxyState::new(
        AciClient::new().unwrap(),
        base_url,
        host,
        false,
        VerifierPolicy::default(),
        Vec::new(),
        Vec::new(),
        vector_report(),
        crate::checks::established_identity(&vector_report()).unwrap(),
        Arc::new(move |outcome| {
            let _ = tx.send(outcome);
        }),
        Arc::new(|_| {}),
        tokio_util::sync::CancellationToken::new(),
    );
    Arc::new(at_fixture_time(state))
}

/// Run on the published fixtures' clock: their keyset's `not_after` is fixed
/// by the spec test vectors, so the system clock would expire it.
fn at_fixture_time(mut state: ProxyState) -> ProxyState {
    state.now_secs = || SERVED_AT;
    state
}

#[tokio::test]
async fn client_cancelled_stream_is_not_a_failed_proof() {
    let (tx, mut outcomes) = mpsc::unbounded_channel();
    let state = state_over("http://127.0.0.1:9".to_string(), tx);
    let exchange = RecordedExchange {
        record_id: uuid::Uuid::new_v4(),
        receipt_id: "rcpt-cancelled".to_string(),
        path: "/v1/responses".to_string(),
        status: 200,
        streamed: true,
        request: BodyDigest::of(REQUEST_BODY),
        response: BodyDigest::of(b"data: partial\n\n"),
        delivery: ResponseDelivery::Cancelled,
        pinned_sessions: Vec::new(),
        requires_verified: false,
        at: 1,
        verified: None,
        context: None,
        local_policy_applied: false,
    };
    let trusted = state.snapshot();

    audit_exchange(state, trusted, exchange, None);

    let outcome = outcomes.recv().await.expect("cancellation outcome");
    assert_eq!(outcome.verified, None);
    assert_eq!(
        outcome.response_interruption,
        Some(ResponseInterruption::ClientCancelled)
    );
}

#[tokio::test]
async fn audits_past_the_concurrency_limit_wait_instead_of_being_skipped() {
    // The receipt service answers only once more audits than may run at once
    // are waiting for it.
    let (open, opened) = tokio::sync::watch::channel(false);
    let receipt_calls = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new()
        .route(
            "/v1/aci/receipts/{id}",
            get({
                let calls = receipt_calls.clone();
                move || {
                    let (calls, mut opened) = (calls.clone(), opened.clone());
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        let _ = opened.wait_for(|open| *open).await;
                        json_response(StatusCode::OK, vector_receipt_envelope())
                    }
                }
            }),
        )
        .route(
            "/v1/aci/sessions/{id}",
            get(|| async {
                Response::builder()
                    .header("content-type", "application/json")
                    .body(Body::from(vector_session_bytes()))
                    .unwrap()
            }),
        );
    let base = spawn_server(upstream).await;
    let (tx, mut outcomes) = mpsc::unbounded_channel();
    let state = state_over(base, tx);
    let limit = state.audits.available_permits();
    let audits = limit + 4;
    let exchange = || RecordedExchange {
        record_id: uuid::Uuid::new_v4(),
        receipt_id: "rcpt-0001".to_string(),
        path: "/v1/chat/completions".to_string(),
        status: 200,
        streamed: true,
        request: BodyDigest::of(REQUEST_BODY),
        response: BodyDigest::of(RESPONSE_BODY),
        delivery: ResponseDelivery::Complete,
        pinned_sessions: Vec::new(),
        requires_verified: false,
        at: 1,
        verified: None,
        context: None,
        local_policy_applied: false,
    };
    let first = exchange();
    state.record(first.clone());
    audit_exchange(state.clone(), state.snapshot(), first, None);
    for _ in 1..audits {
        audit_exchange(state.clone(), state.snapshot(), exchange(), None);
    }
    wait_until(|| receipt_calls.load(Ordering::SeqCst) == limit).await;
    assert!(outcomes.try_recv().is_err(), "no audit is skipped");

    // A second response can cite the same receipt within the same second.
    // Its verdict must stay pending while the earlier audits finish.
    state.record(exchange());
    open.send(true).unwrap();
    for _ in 0..audits {
        let outcome = outcomes.recv().await.unwrap();
        assert_eq!(outcome.verified, Some(true), "{}", outcome.detail);
    }
    assert_eq!(receipt_calls.load(Ordering::SeqCst), audits);
    {
        let recorded = state.recorded.lock().unwrap();
        assert_eq!(recorded[0].verified, Some(true));
        assert_eq!(recorded[1].verified, None);
    }

    // One still queued when protection stops is reported as not audited,
    // not left pending.
    open.send(false).unwrap();
    for _ in 0..=limit {
        audit_exchange(state.clone(), state.snapshot(), exchange(), None);
    }
    wait_until(|| receipt_calls.load(Ordering::SeqCst) == audits + limit).await;
    state.shutdown.cancel();
    for _ in 0..=limit {
        let outcome = outcomes.recv().await.unwrap();
        assert_eq!(outcome.verified, None);
        assert!(outcome.detail.contains("before its receipt was audited"));
    }
}

#[tokio::test]
async fn standalone_control_lists_and_retries_recorded_exchanges() {
    let (tx, _outcomes) = mpsc::unbounded_channel();
    let state = state_over("http://127.0.0.1:9".to_string(), tx);
    state.record(RecordedExchange {
        record_id: uuid::Uuid::new_v4(),
        receipt_id: "rcpt-control".to_string(),
        path: "/v1/responses".to_string(),
        status: 200,
        streamed: true,
        request: BodyDigest::of(REQUEST_BODY),
        response: BodyDigest::of(b"partial"),
        delivery: ResponseDelivery::Cancelled,
        pinned_sessions: Vec::new(),
        requires_verified: false,
        at: 17,
        verified: None,
        context: None,
        local_policy_applied: false,
    });
    let control = spawn_server(build_control_router(state)).await;

    let listed: Value = reqwest::get(format!("{control}/receipts"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed[0]["receipt_id"], "rcpt-control");
    assert_eq!(listed[0]["cancelled"], true);

    let retried = reqwest::Client::new()
        .post(format!("{control}/receipts/rcpt-control/verify"))
        .send()
        .await
        .unwrap();
    assert_eq!(retried.status(), StatusCode::BAD_GATEWAY);
    let body: Value = retried.json().await.unwrap();
    assert!(body["error"].as_str().unwrap().contains("canceled"));
}

#[tokio::test]
async fn an_oversized_receipt_is_refused_once_and_not_kept() {
    let receipt_calls = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new().route(
        "/v1/aci/receipts/{id}",
        get({
            let calls = receipt_calls.clone();
            move || {
                let calls = calls.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let mut receipt = vector_receipt_envelope();
                    receipt["padding"] = json!("x".repeat(crate::client::MAX_RECEIPT_BYTES));
                    json_response(StatusCode::OK, receipt)
                }
            }
        }),
    );
    let base = spawn_server(upstream).await;
    let (tx, _outcomes) = mpsc::unbounded_channel();
    let state = state_over(base, tx);
    let exchange = RecordedExchange {
        record_id: uuid::Uuid::new_v4(),
        receipt_id: "rcpt-0001".to_string(),
        path: "/v1/chat/completions".to_string(),
        status: 200,
        streamed: true,
        request: BodyDigest::of(REQUEST_BODY),
        response: BodyDigest::of(RESPONSE_BODY),
        delivery: ResponseDelivery::Complete,
        pinned_sessions: Vec::new(),
        requires_verified: false,
        at: 1,
        verified: None,
        context: None,
        local_policy_applied: false,
    };

    let Err(error) = verify_exchange(&state, &state.snapshot(), &exchange, None).await else {
        panic!("an oversized receipt must not be checked");
    };

    assert!(error.contains("exceeds the 64 KiB limit"), "{error}");
    assert_eq!(receipt_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn transient_receipt_and_session_fetches_are_retried() {
    let receipt_calls = Arc::new(AtomicUsize::new(0));
    let session_calls = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new()
        .route(
            "/v1/aci/receipts/{id}",
            get({
                let calls = receipt_calls.clone();
                move || {
                    let calls = calls.clone();
                    async move {
                        if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                            return text_response(StatusCode::NOT_FOUND, "not ready");
                        }
                        json_response(StatusCode::OK, vector_receipt_envelope())
                    }
                }
            }),
        )
        .route(
            "/v1/aci/sessions/{id}",
            get({
                let calls = session_calls.clone();
                move || {
                    let calls = calls.clone();
                    async move {
                        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                            return text_response(StatusCode::SERVICE_UNAVAILABLE, "not ready");
                        }
                        Response::builder()
                            .header("content-type", "application/json")
                            .body(Body::from(vector_session_bytes()))
                            .unwrap()
                    }
                }
            }),
        );
    let base = spawn_server(upstream).await;
    let (tx, _outcomes) = mpsc::unbounded_channel();
    let state = state_over(base, tx);
    let exchange = RecordedExchange {
        record_id: uuid::Uuid::new_v4(),
        receipt_id: "rcpt-0001".to_string(),
        path: "/v1/chat/completions".to_string(),
        status: 200,
        streamed: true,
        request: BodyDigest::of(REQUEST_BODY),
        response: BodyDigest::of(RESPONSE_BODY),
        delivery: ResponseDelivery::Complete,
        pinned_sessions: Vec::new(),
        requires_verified: false,
        at: 1,
        verified: None,
        context: None,
        local_policy_applied: false,
    };

    let (transcript, _, receipt) = verify_exchange(&state, &state.snapshot(), &exchange, None)
        .await
        .unwrap();

    assert!(transcript.verified());
    // The checked document is kept exactly as the service served it.
    assert_eq!(receipt, Some(vector_receipt_envelope().to_string()));
    assert_eq!(receipt_calls.load(Ordering::SeqCst), 3);
    assert_eq!(session_calls.load(Ordering::SeqCst), 2);
}

async fn apply_constraints(
    body: Vec<u8>,
    enforce_verified: bool,
    pins: &[String],
) -> Result<Vec<u8>, String> {
    let mut headers = HeaderMap::new();
    headers.insert("content-type", "application/json".parse().unwrap());
    prepare_request(
        body.into(),
        &headers,
        "/v1/chat/completions",
        enforce_verified,
        pins,
        &Default::default(),
    )
    .await
    .map(|prepared| prepared.body.to_vec())
}

#[tokio::test]
async fn apply_constraints_tightens_plaintext_body() {
    // Plain body: the member is added.
    let out = apply_constraints(br#"{"model":"m","messages":[]}"#.to_vec(), true, &[])
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["provider"]["aci_verified"], true);
    assert_eq!(v["provider"].get("aci_session_ids"), None);

    // Existing routing members survive; an explicit `false` is tightened.
    let out = apply_constraints(
        br#"{"model":"m","provider":{"order":["x"],"aci_verified":false}}"#.to_vec(),
        true,
        &[],
    )
    .await
    .unwrap();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["provider"]["aci_verified"], true);
    assert_eq!(v["provider"]["order"][0], "x");

    // A pin set is injected — and implies verified serving.
    let pins = vec!["a".repeat(64)];
    let out = apply_constraints(br#"{"model":"m"}"#.to_vec(), false, &pins)
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["provider"]["aci_session_ids"][0], pins[0]);
    assert_eq!(v["provider"]["aci_verified"], true);

    // A null provider has the same gateway semantics as an absent provider.
    let out = apply_constraints(br#"{"model":"m","provider":null}"#.to_vec(), true, &[])
        .await
        .unwrap();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["provider"]["aci_verified"], true);

    // The client's own narrower set survives when local policy accepts it.
    let out = apply_constraints(
        format!(r#"{{"provider":{{"aci_session_ids":["{}"]}}}}"#, pins[0]).into_bytes(),
        true,
        &pins,
    )
    .await
    .unwrap();
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["provider"]["aci_session_ids"], json!(pins));

    // Disjoint client and local policies fail before network access.
    let disjoint = json!({
        "provider": { "aci_session_ids": ["b".repeat(64)] }
    });
    assert!(
        apply_constraints(serde_json::to_vec(&disjoint).unwrap(), true, &pins,)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn local_policy_applied_only_when_constraints_are_tightened() {
    let accepted = "a".repeat(64);
    let other = "b".repeat(64);
    for (provider, enforce_verified, pins, expected) in [
        // Caller pins already imply verification; normalization is not local policy.
        (
            json!({"aci_session_ids": [accepted, accepted]}),
            false,
            vec![],
            false,
        ),
        (
            json!({"aci_session_ids": [accepted]}),
            true,
            vec![accepted.clone(), other.clone()],
            false,
        ),
        (json!({"aci_verified": true}), true, vec![], false),
        // Local policy adds verification, adds pins, or narrows the caller's pins.
        (json!({}), true, vec![], true),
        (json!({"aci_verified": false}), true, vec![], true),
        (
            json!({"aci_verified": true}),
            false,
            vec![accepted.clone()],
            true,
        ),
        (
            json!({"aci_session_ids": [accepted, other]}),
            true,
            vec![accepted.clone()],
            true,
        ),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        let body = serde_json::to_vec(&json!({"provider": provider}))
            .unwrap()
            .into();
        let prepared = prepare_request(
            body,
            &headers,
            "/v1/chat/completions",
            enforce_verified,
            &pins,
            &Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            prepared.policy.local_policy_applied, expected,
            "provider={provider}, enforce_verified={enforce_verified}, pins={pins:?}",
        );
    }
}

#[tokio::test]
async fn malformed_constraint_shapes_return_the_reason_without_an_upstream_call() {
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new().fallback({
        let calls = calls.clone();
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { StatusCode::NO_CONTENT }
        }
    });
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(spawn_server(upstream).await, tx);
    Arc::get_mut(&mut state).unwrap().enforce_verified = true;
    let proxy = spawn_server(build_proxy_router(state)).await;
    let client = reqwest::Client::new();
    for (body, reason) in [
        ("[]", "JSON request body must have an object top level"),
        (
            r#"{"provider":[]}"#,
            "JSON request provider must be an object or null",
        ),
        (
            r#"{"provider":{"aci_session_ids":"not-an-array"}}"#,
            "provider.aci_session_ids must be an array of strings",
        ),
        (
            r#"{"provider":{"aci_session_ids":[1]}}"#,
            "provider.aci_session_ids must be an array of strings",
        ),
    ] {
        let response = client
            .post(format!("{proxy}/v1/chat/completions"))
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.text().await.unwrap(), format!("{reason}\n"));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn proxy_rejects_e2ee_request_headers_without_contacting_upstream() {
    let upstream_calls = Arc::new(AtomicUsize::new(0));
    let counted_calls = upstream_calls.clone();
    let upstream = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let counted_calls = counted_calls.clone();
            async move {
                counted_calls.fetch_add(1, Ordering::SeqCst);
                StatusCode::NO_CONTENT
            }
        }),
    );
    let base = spawn_server(upstream).await;

    let (tx, _rx) = mpsc::unbounded_channel();
    let proxy = spawn_server(build_proxy_router(state_over(base, tx))).await;
    let http = reqwest::Client::new();

    for header in E2EE_REQUEST_HEADERS {
        let resp = http
            .post(format!("{proxy}/v1/chat/completions"))
            .header(*header, "2")
            .header("content-type", "application/json")
            .body(REQUEST_BODY.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 400, "header {header}");
        assert!(
            resp.text()
                .await
                .unwrap()
                .contains("accepts plaintext requests only"),
            "header {header}"
        );
    }

    assert_eq!(upstream_calls.load(Ordering::SeqCst), 0);
}

/// Policy-pinned proxy against rotated sessions: the stale pin is
/// refused 412, the proxy re-derives the accepted set from the current
/// sessions (spec 9.2 audit + claims policy) and retries once.
#[tokio::test]
async fn a_412_refusal_refreshes_policy_pins_and_retries() {
    policy_412_refresh_case(false, false).await;
}

#[tokio::test]
async fn multipart_412_refreshes_header_pins_and_audit_policy() {
    policy_412_refresh_case(true, false).await;
}

#[tokio::test]
async fn multipart_caller_pins_are_never_replaced_on_412() {
    policy_412_refresh_case(true, true).await;
}

async fn policy_412_refresh_case(multipart: bool, caller_pinned: bool) {
    use axum::response::IntoResponse;

    // A currently-valid session: the fixture record with its validity
    // window moved to now (the id is content-addressed, so it changes).
    let mut record: Value = serde_json::from_slice(&vector_session_bytes()).unwrap();
    let now = desktop_core::now_secs();
    record["established_at"] = json!(now - 10);
    record["expires_at"] = json!(now + 3600);
    let session_bytes = crate::aci::digest::jcs_bytes(&record).unwrap();
    let current_id = crate::aci::digest::sha256_bare_hex(&session_bytes);
    let keyset_digest = vector_report().workload_keyset_digest;

    let path = if multipart {
        AUDIO_PATH
    } else {
        "/v1/chat/completions"
    };
    let sends = Arc::new(Mutex::new(Vec::new()));
    let observed = sends.clone();
    let sid = current_id.clone();
    let upstream = Router::new()
        .route(
            path,
            post(move |headers: HeaderMap, body: Bytes| {
                let sid = sid.clone();
                let keyset_digest = keyset_digest.clone();
                let observed = observed.clone();
                async move {
                    let provider: Value = if multipart {
                        serde_json::from_str(header_str(&headers, "x-aci-provider").unwrap())
                            .unwrap()
                    } else {
                        serde_json::from_slice::<Value>(&body).unwrap()["provider"].clone()
                    };
                    let pinned_current = provider["aci_session_ids"]
                        .as_array()
                        .is_some_and(|pins| pins.iter().any(|pin| pin == &json!(sid)));
                    observed
                        .lock()
                        .unwrap()
                        .push((provider["aci_session_ids"].clone(), body));
                    if pinned_current {
                        (
                            StatusCode::OK,
                            [
                                ("x-receipt-id", "rcpt-0002".to_string()),
                                ("x-aci-keyset-digest", keyset_digest),
                            ],
                            RESPONSE_BODY,
                        )
                            .into_response()
                    } else {
                        (StatusCode::PRECONDITION_FAILED, "session_not_accepted").into_response()
                    }
                }
            }),
        )
        .route(
            "/v1/aci/sessions",
            get({
                let sid = current_id.clone();
                move || {
                    let sid = sid.clone();
                    async move {
                        Json(json!({
                            "api_version": "aci/1",
                            "sessions": [{ "session_id": sid }],
                        }))
                    }
                }
            }),
        )
        .route(
            "/v1/aci/sessions/{id}",
            get({
                let session_bytes = session_bytes.clone();
                move || {
                    let session_bytes = session_bytes.clone();
                    async move { ([("content-type", "application/json")], session_bytes) }
                }
            }),
        );
    let base = spawn_server(upstream).await;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let host = host_of(&base).unwrap();
    let state = Arc::new(at_fixture_time(ProxyState::new(
        AciClient::new().unwrap(),
        base.clone(),
        host,
        true,
        VerifierPolicy::default(),
        Vec::new(),
        vec![crate::checks::RequiredClaim::parse("tee_attested").unwrap()],
        vector_report(),
        crate::checks::established_identity(&vector_report()).unwrap(),
        Arc::new(move |outcome| {
            let _ = tx.send(outcome);
        }),
        Arc::new(|_| {}),
        tokio_util::sync::CancellationToken::new(),
    )));
    // A stale pin, as if the pinned session was superseded after startup.
    *state.policy_pins.lock().unwrap() = vec!["f".repeat(64)];
    enable_multipart(&state);
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let request_body = if multipart {
        audio_body("file")
    } else {
        Bytes::from_static(br#"{"model":"m","messages":[]}"#)
    };
    let mut request = reqwest::Client::new()
        .post(format!("{proxy}{path}"))
        .header(
            "content-type",
            if multipart {
                AUDIO_CONTENT_TYPE
            } else {
                "application/json"
            },
        );
    if caller_pinned {
        request = request.header(
            "x-aci-provider",
            json!({"aci_session_ids": ["f".repeat(64)]}).to_string(),
        );
    }
    let resp = request.body(request_body.clone()).send().await.unwrap();
    if caller_pinned {
        assert_eq!(resp.status(), StatusCode::PRECONDITION_FAILED);
        assert_eq!(sends.lock().unwrap().len(), 1);
        assert_eq!(*state.policy_pins.lock().unwrap(), vec!["f".repeat(64)]);
        return;
    }
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), RESPONSE_BODY);

    let outcome = rx.recv().await.expect("retried outcome reported");
    assert_eq!(outcome.status, 200);
    assert_eq!(outcome.verified, None);
    assert!(
        outcome.detail.contains("audit pending"),
        "{}",
        outcome.detail
    );
    // The refreshed set replaced the stale pin.
    assert_eq!(*state.policy_pins.lock().unwrap(), vec![current_id.clone()]);
    let observed = sends.lock().unwrap();
    assert_eq!(observed.len(), 2);
    assert_eq!(observed[0].0, json!(["f".repeat(64)]));
    assert_eq!(observed[1].0, json!([current_id.clone()]));
    let recorded = state.recorded.lock().unwrap();
    let exchange = recorded.back().unwrap();
    assert_eq!(exchange.pinned_sessions, vec![current_id]);
    assert!(exchange.local_policy_applied);
    assert!(exchange.requires_verified);
    assert_eq!(
        exchange.request.sha256,
        BodyDigest::of(&observed[1].1).sha256
    );
    if multipart {
        assert_eq!(observed[0].1, request_body);
        assert_eq!(observed[1].1, request_body);
    }
}

async fn spawn_server(app: Router) -> String {
    crate::install_crypto_provider();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

/// Hermetic end-to-end: a mock upstream serving fixture artifacts, the
/// proxy in front of it. Asserts byte-exact passthrough, that any POST
/// path gets its exchange verified with the request's transient bearer
/// (an Anthropic-style `/v1/messages` included), and that a receiptless
/// 2xx POST fails loudly.
#[tokio::test]
async fn proxy_forwards_and_verifies_receipt() {
    let inference = || {
        let keyset_digest = vector_report().workload_keyset_digest;
        post(move || async move {
            (
                [
                    ("content-type", "application/json".to_string()),
                    ("x-receipt-id", "rcpt-0001".to_string()),
                    ("x-aci-keyset-digest", keyset_digest),
                ],
                RESPONSE_BODY,
            )
        })
    };
    let upstream = Router::new()
        .route("/v1/chat/completions", inference())
        .route("/v1/messages", inference())
        .route(
            "/v1/responses",
            post(|| async { Json(json!({ "ok": true })) }),
        )
        .route(
            "/v1/aci/receipts/{id}",
            get(|headers: HeaderMap| async move {
                assert_eq!(
                    header_str(&headers, "authorization"),
                    Some("Bearer test-key")
                );
                Json(vector_receipt_envelope())
            }),
        )
        .route(
            // Sessions are served as their exact sealed bytes (§8).
            "/v1/aci/sessions/{id}",
            get(|| async {
                (
                    [("content-type", "application/json")],
                    vector_session_bytes(),
                )
            }),
        )
        .route(
            "/v1/models",
            get(|| async { Json(json!({ "data": [{ "id": "demo-model" }] })) }),
        );
    let base = spawn_server(upstream).await;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let state = state_over(base.clone(), tx);
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    drop(state);

    let http = reqwest::Client::new();

    // Inference forward: byte-exact passthrough + receipt header surfaced;
    // the exchange is verified after the response completes.
    let resp = http
        .post(format!("{proxy}/v1/chat/completions"))
        .header("content-type", "application/json")
        .bearer_auth("test-key")
        .body(REQUEST_BODY.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(
        resp.headers()
            .get("x-receipt-id")
            .unwrap()
            .to_str()
            .unwrap(),
        "rcpt-0001"
    );
    assert_eq!(resp.bytes().await.unwrap().as_ref(), RESPONSE_BODY);

    let outcome = rx.recv().await.expect("inference outcome reported");
    assert_eq!(outcome.method, "POST");
    assert_eq!(outcome.path, "/v1/chat/completions");
    assert_eq!(outcome.receipt_id.as_deref(), Some("rcpt-0001"));
    assert_eq!(outcome.verified, None);
    let audited = rx.recv().await.expect("inference audit reported");
    assert_eq!(audited.path, "/v1/chat/completions");
    assert_eq!(audited.verified, Some(true));

    // Any POST path is inference-capable: an Anthropic-style /v1/messages
    // forward is recorded the same way without being enumerated.
    let resp = http
        .post(format!("{proxy}/v1/messages"))
        .header("content-type", "application/json")
        .bearer_auth("test-key")
        .body(REQUEST_BODY.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), RESPONSE_BODY);
    let outcome = rx.recv().await.expect("messages outcome reported");
    assert_eq!(outcome.path, "/v1/messages");
    assert_eq!(outcome.verified, None);
    let audited = rx.recv().await.expect("messages audit reported");
    assert_eq!(audited.path, "/v1/messages");
    assert_eq!(audited.verified, Some(true));

    // A 2xx POST response with no receipt header fails loudly (spec 5.2).
    let resp = http
        .post(format!("{proxy}/v1/responses"))
        .header("content-type", "application/json")
        .body(REQUEST_BODY.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    assert!(resp.text().await.unwrap().contains("\"ok\":true"));
    let outcome = rx.recv().await.expect("responses outcome reported");
    assert_eq!(outcome.verified, Some(false));
    assert!(
        outcome.detail.contains("no X-Receipt-Id"),
        "{}",
        outcome.detail
    );

    // GET passthrough routes and reports without a receipt check.
    let models = http.get(format!("{proxy}/v1/models")).send().await.unwrap();
    assert_eq!(models.status().as_u16(), 200);
    let models_outcome = rx.recv().await.expect("models outcome reported");
    assert_eq!(models_outcome.method, Method::GET);
    assert_eq!(models_outcome.verified, None);
}

#[tokio::test]
async fn client_drop_mid_stream_closes_upstream_and_records_cancellation() {
    const FIRST: &[u8] = b"data: first\n\n";
    let upstream_closed = CancellationToken::new();
    let upstream = Router::new().route(
        "/v1/chat/completions",
        post({
            let upstream_closed = upstream_closed.clone();
            move || async move {
                let closed = upstream_closed.drop_guard();
                let body = Body::from_stream(async_stream::stream! {
                    let _closed = closed;
                    yield Ok::<_, std::io::Error>(Bytes::from_static(FIRST));
                    std::future::pending::<()>().await;
                });
                (
                    [
                        ("content-type", "text/event-stream"),
                        ("x-receipt-id", "rcpt-0001"),
                    ],
                    body,
                )
            }
        }),
    );
    let (tx, mut outcomes) = mpsc::unbounded_channel();
    let state = state_over(spawn_server(upstream).await, tx);
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let response = reqwest::Client::new()
        .post(format!("{proxy}/v1/chat/completions"))
        .body(REQUEST_BODY.to_vec())
        .send()
        .await
        .unwrap();
    let mut body = response.bytes_stream();
    let first = tokio::time::timeout(Duration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.as_ref(), FIRST);
    drop(body);

    let outcome = tokio::time::timeout(DISCONNECT_DRAIN_GRACE + Duration::from_secs(2), async {
        upstream_closed.cancelled().await;
        outcomes.recv().await.unwrap()
    })
    .await
    .expect("upstream body should close and report cancellation within the grace period");
    assert_eq!(outcome.verified, None);
    assert_eq!(
        outcome.response_interruption,
        Some(ResponseInterruption::ClientCancelled)
    );
    let recorded = state.recorded.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert!(matches!(recorded[0].delivery, ResponseDelivery::Cancelled));
    assert_eq!(recorded[0].response, BodyDigest::of(FIRST));
}

#[tokio::test]
async fn client_drop_after_terminal_event_preserves_full_receipt_audit() {
    const TERMINAL: &[u8] = b"data: {\"choices\":[],\"id\":\"chatcmpl-123\"}\n\ndata: [DONE]\n\n";
    const TAIL: &[u8] = b": trailing comment\n\n";
    let finish_stream = Arc::new(tokio::sync::Notify::new());
    let upstream = Router::new().route(
        "/v1/chat/completions",
        post({
            let finish = finish_stream.clone();
            move || async move {
                let body = Body::from_stream(async_stream::stream! {
                    yield Ok::<_, std::io::Error>(Bytes::from_static(TERMINAL));
                    finish.notified().await;
                    yield Ok::<_, std::io::Error>(Bytes::from_static(TAIL));
                });
                (
                    [
                        ("content-type", "text/event-stream"),
                        ("x-receipt-id", "rcpt-0001"),
                    ],
                    body,
                )
            }
        }),
    );
    let receipt = receipt_for_bodies(
        "/v1/chat/completions",
        REQUEST_BODY,
        &[TERMINAL, TAIL].concat(),
    );
    let (tx, mut outcomes) = mpsc::unbounded_channel();
    let state = state_over(
        spawn_server(with_receipt_routes(upstream, receipt)).await,
        tx,
    );
    let response = proxy_request(
        state.clone(),
        Method::POST,
        "/v1/chat/completions".parse().unwrap(),
        HeaderMap::new(),
        Bytes::from_static(REQUEST_BODY),
        None,
    )
    .await;
    let mut body = response.into_body().into_data_stream();
    let terminal = tokio::time::timeout(Duration::from_secs(2), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(terminal.as_ref(), TERMINAL);
    // Drop the downstream receiver before making the trailing bytes available.
    drop(body);
    finish_stream.notify_one();
    let pending = tokio::time::timeout(Duration::from_secs(2), outcomes.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.verified, None);
    let audited = tokio::time::timeout(Duration::from_secs(5), outcomes.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(audited.verified, Some(true), "{}", audited.detail);
    let recorded = state.recorded.lock().unwrap();
    assert!(matches!(recorded[0].delivery, ResponseDelivery::Complete));
}

#[tokio::test]
async fn streaming_audit_does_not_gate_delivery_on_receipt_success() {
    use futures_util::StreamExt;
    for mode in ["valid", "tampered", "unavailable"] {
        let response_bytes: &'static [u8] = if mode == "valid" {
            RESPONSE_BODY
        } else {
            b"data: first\n\ndata: [DONE]\n\n"
        };
        let split = response_bytes.len() / 2;
        let finish_stream = Arc::new(tokio::sync::Notify::new());
        let audit_started = Arc::new(tokio::sync::Notify::new());
        let finish_audit = Arc::new(tokio::sync::Notify::new());
        let upstream = Router::new()
            .route("/v1/chat/completions", post({
                let finish = finish_stream.clone();
                move || {
                    let finish = finish.clone();
                    async move {
                        let body = Body::from_stream(async_stream::stream! {
                            yield Ok::<_, std::io::Error>(Bytes::from_static(&response_bytes[..split]));
                            finish.notified().await;
                            yield Ok::<_, std::io::Error>(Bytes::from_static(&response_bytes[split..]));
                        });
                        Response::builder().header("content-type", "text/event-stream")
                            .header("x-receipt-id", "rcpt-0001").body(body).unwrap()
                    }
                }
            }))
            .route("/v1/aci/receipts/{id}", get({
                let started = audit_started.clone();
                let finish = finish_audit.clone();
                move || {
                    let started = started.clone();
                    let finish = finish.clone();
                    async move {
                        started.notify_one();
                        if mode == "unavailable" {
                            return text_response(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
                        }
                        finish.notified().await;
                        json_response(StatusCode::OK, vector_receipt_envelope())
                    }
                }
            }))
            .route("/v1/aci/sessions/{id}", get(|| async {
                ([("content-type", "application/json")], vector_session_bytes())
            }));
        let (tx, mut outcomes) = mpsc::unbounded_channel();
        let state = state_over(spawn_server(upstream).await, tx);
        let proxy = spawn_server(build_proxy_router(state)).await;
        let response = reqwest::Client::new()
            .post(format!("{proxy}/v1/chat/completions"))
            .body(REQUEST_BODY.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut stream = response.bytes_stream();
        let first = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(first.as_ref(), &response_bytes[..split]);
        assert!(outcomes.try_recv().is_err());
        finish_stream.notify_one();
        let remaining = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let mut bytes = Vec::new();
            while let Some(chunk) = stream.next().await {
                bytes.extend_from_slice(&chunk.unwrap());
            }
            bytes
        })
        .await
        .unwrap();
        assert_eq!(remaining, &response_bytes[split..]);
        tokio::time::timeout(std::time::Duration::from_secs(2), audit_started.notified())
            .await
            .unwrap();
        assert_eq!(outcomes.recv().await.unwrap().verified, None);
        finish_audit.notify_one();
        let audited = tokio::time::timeout(std::time::Duration::from_secs(5), outcomes.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(audited.status, 200);
        assert_eq!(
            audited.verified,
            match mode {
                "valid" => Some(true),
                "tampered" => Some(false),
                _ => None,
            }
        );
    }
}

async fn terminated(receiver: &mut mpsc::UnboundedReceiver<VerifierEvent>) -> Option<String> {
    loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(2), receiver.recv())
            .await
            .expect("verifier termination event timed out")
            .expect("verifier event channel closed");
        if let VerifierEvent::Terminated { error } = event {
            return error;
        }
    }
}

fn test_launcher_events() -> (VerifierEventSink, mpsc::UnboundedReceiver<VerifierEvent>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    (
        Arc::new(move |event| {
            let _ = sender.send(event);
        }),
        receiver,
    )
}

#[tokio::test]
async fn in_process_launcher_reports_panics_as_failures() {
    let launcher = InProcessVerifierLauncher::new(tokio::runtime::Handle::current());
    let (events, mut received) = test_launcher_events();
    let _task = launcher.spawn_task(events, |_| async move {
        panic!("synthetic verifier panic");
        #[allow(unreachable_code)]
        Ok(())
    });

    assert!(terminated(&mut received).await.is_some());
}

#[tokio::test]
async fn in_process_launcher_explicit_stop_is_clean() {
    let launcher = InProcessVerifierLauncher::new(tokio::runtime::Handle::current());
    let (events, mut received) = test_launcher_events();
    let mut task = launcher.spawn_task(events, |cancelled| async move {
        cancelled.cancelled().await;
        Ok(())
    });

    task.stop().unwrap();
    assert_eq!(terminated(&mut received).await, None);
}

#[tokio::test]
async fn dropping_in_process_launcher_task_cancels_it_cleanly() {
    let launcher = InProcessVerifierLauncher::new(tokio::runtime::Handle::current());
    let (events, mut received) = test_launcher_events();
    let task = launcher.spawn_task(events, |cancelled| async move {
        cancelled.cancelled().await;
        Ok(())
    });

    drop(task);
    assert_eq!(terminated(&mut received).await, None);
}

fn proxy_event(generation: u64, request_id: &str) -> ProxyEvent {
    ProxyEvent {
        generation,
        request_id: request_id.to_string(),
        session_id: "session-1".to_string(),
        agent: None,
        method: "POST".to_string(),
        path: "/v1/responses".to_string(),
        model: None,
        status: 200,
        streamed: false,
        at: 1,
        left_device: true,
        ..ProxyEvent::default()
    }
}

#[tokio::test]
async fn managed_verdict_uses_its_reserved_slot_and_keeps_attribution() {
    let (events, mut received) = mpsc::channel(2);
    let verdict =
        agent_bridge::proxy::VerdictSlot::new(events.clone().try_reserve_owned().unwrap());
    events.send(proxy_event(0, "queue-filler")).await.unwrap();
    let reporter = managed_reporter(events);
    reporter(RequestOutcome {
        method: Method::POST,
        path: "/v1/responses".to_string(),
        status: 200,
        streamed: true,
        receipt_id: Some("rcpt-1".to_string()),
        receipt: None,
        verified: Some(false),
        response_interruption: None,
        detail: "receipt failed".to_string(),
        context: Some(ForwardContext {
            usage_epoch: 7,
            verdict,
            generation: 9,
            request_id: "request-9".to_string(),
            session_id: "session-9".to_string(),
            agent: "codex".to_string(),
            model: Some("test-model".to_string()),
            at: 42,
        }),
        rewritten: Some(false),
        local_policy_applied: true,
    });

    assert_eq!(received.recv().await.unwrap().request_id, "queue-filler");
    let verdict = tokio::time::timeout(std::time::Duration::from_secs(2), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(verdict.usage_epoch, 7);
    assert_eq!(verdict.generation, 9);
    assert_eq!(verdict.request_id, "request-9");
    assert_eq!(verdict.session_id, "session-9");
    assert_eq!(verdict.agent.as_deref(), Some("codex"));
    assert_eq!(verdict.model.as_deref(), Some("test-model"));
    assert_eq!(verdict.verified, Some(false));
}

#[tokio::test]
async fn stopping_during_post_stream_does_not_report_a_failed_verdict() {
    let finish = Arc::new(tokio::sync::Notify::new());
    let upstream_finish = finish.clone();
    let upstream = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let finish = upstream_finish.clone();
            async move {
                let body = Body::from_stream(async_stream::stream! {
                    yield Ok::<_, std::io::Error>(Bytes::from_static(b"first"));
                    finish.notified().await;
                    yield Ok::<_, std::io::Error>(Bytes::from_static(b"second"));
                });
                Response::builder()
                    .header("x-receipt-id", "rcpt-stopped")
                    .body(body)
                    .unwrap()
            }
        }),
    );
    let (sender, mut outcomes) = mpsc::unbounded_channel();
    let state = state_over(spawn_server(upstream).await, sender);
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let response = reqwest::Client::new()
        .post(format!("{proxy}/v1/chat/completions"))
        .body(REQUEST_BODY.to_vec())
        .send()
        .await
        .unwrap();
    let mut body = response.bytes_stream();
    assert_eq!(body.next().await.unwrap().unwrap(), "first");

    state.shutdown.cancel();
    finish.notify_waiters();
    let _ = body.next().await;
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), outcomes.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome.receipt_id.as_deref(), Some("rcpt-stopped"));
    assert_eq!(outcome.verified, None);
    assert_eq!(
        outcome.response_interruption,
        Some(ResponseInterruption::ProtectionRevoked)
    );
    assert!(outcome.detail.contains("protection stopped"));
    assert!(outcomes.try_recv().is_err());
}

#[test]
fn default_control_port_is_clear_of_the_desktop_listeners() {
    let port = DEFAULT_CONTROL
        .parse::<std::net::SocketAddr>()
        .unwrap()
        .port();
    assert_ne!(port, desktop_core::config::WEB_UI_DEFAULT_PORT);
}

/// A self-signed key for the local TLS upstream below, generated per test
/// run. It protects nothing: the tests only need handshakes a pin can accept
/// or refuse.
struct TestKey {
    config: Arc<rustls::ServerConfig>,
    spki: String,
}

impl TestKey {
    fn generate() -> Self {
        let provider = crate::aci::tls::crypto_provider().unwrap();
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(signing_key.serialize_der());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], key.into())
            .unwrap();
        Self {
            spki: crate::aci::tls::leaf_spki_sha256_hex(cert.der()).unwrap(),
            config: Arc::new(config),
        }
    }

    fn server_config(&self) -> Arc<rustls::ServerConfig> {
        self.config.clone()
    }

    fn spki(&self) -> String {
        self.spki.clone()
    }
}

/// The key the service rotated to: outside every pin set below.
static ROTATED_KEY: std::sync::LazyLock<TestKey> = std::sync::LazyLock::new(TestKey::generate);

/// The key a request was pinned to before the rotation.
static PINNED_KEY: std::sync::LazyLock<TestKey> = std::sync::LazyLock::new(TestKey::generate);

type TlsStream = rustls::StreamOwned<rustls::ServerConnection, std::net::TcpStream>;

/// A local TLS upstream: connection `n` presents `key_for(n)`; a handshake
/// the client completes is counted in `completed` and handed to `serve`, one
/// it aborts is counted in `aborted`.
struct TlsUpstream {
    base: String,
    completed: Arc<AtomicUsize>,
    aborted: Arc<AtomicUsize>,
}

fn spawn_tls_upstream(
    key_for: impl Fn(usize) -> &'static TestKey + Send + 'static,
    serve: impl Fn(usize, TlsStream) + Send + Sync + 'static,
) -> TlsUpstream {
    crate::install_crypto_provider();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let upstream = TlsUpstream {
        base: format!("https://{}", listener.local_addr().unwrap()),
        completed: Arc::new(AtomicUsize::new(0)),
        aborted: Arc::new(AtomicUsize::new(0)),
    };
    let (completed, aborted) = (upstream.completed.clone(), upstream.aborted.clone());
    let serve = Arc::new(serve);
    std::thread::spawn(move || {
        for (index, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else { continue };
            let config = key_for(index).server_config();
            let (serve, completed, aborted) = (serve.clone(), completed.clone(), aborted.clone());
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
                let mut conn = rustls::ServerConnection::new(config).unwrap();
                while conn.is_handshaking() {
                    if conn.complete_io(&mut stream).is_err() {
                        aborted.fetch_add(1, Ordering::SeqCst);
                        return;
                    }
                }
                completed.fetch_add(1, Ordering::SeqCst);
                serve(index, rustls::StreamOwned::new(conn, stream));
            });
        }
    });
    upstream
}

/// Read one request head (the tests only answer body-less requests);
/// `false` once the client closed the connection.
fn read_request_head(stream: &mut TlsStream) -> bool {
    use std::io::Read;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && matches!(stream.read(&mut byte), Ok(1)) {
        head.push(byte[0]);
    }
    !head.is_empty()
}

/// Answer one request with a 200 that is no attestation report, so a
/// re-verification against this upstream always fails.
fn reply_ok(mut stream: TlsStream) {
    use std::io::Write;
    read_request_head(&mut stream);
    let _ =
        stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok");
    stream.conn.send_close_notify();
    let _ = stream.flush();
}

/// An upstream presenting only the rotated key, answering after `hold` so
/// other requests can arrive while a re-verification is in flight.
fn unverifiable_upstream(hold: std::time::Duration) -> TlsUpstream {
    spawn_tls_upstream(
        |_| &ROTATED_KEY,
        move |_, stream| {
            std::thread::sleep(hold);
            reply_ok(stream);
        },
    )
}

/// A re-pin drops pooled connections: a keep-alive connection set up under
/// the old pin set is never reused once its key is no longer pinned.
#[tokio::test]
async fn a_repin_drops_connections_made_under_the_old_pin() {
    use std::io::Write;
    let upstream = spawn_tls_upstream(
        |_| &PINNED_KEY,
        |_, mut stream| {
            while read_request_head(&mut stream) {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok");
                let _ = stream.flush();
            }
        },
    );
    let client = AciClient::new().unwrap();
    let host = host_of(&upstream.base).unwrap();
    let url = format!("{}/v1/models", upstream.base);
    client.pin(&host, &[PINNED_KEY.spki()]).unwrap();
    for _ in 0..2 {
        assert_eq!(client.get(&url, None).await.unwrap().status, 200);
    }
    // Both requests rode one keep-alive connection.
    assert_eq!(upstream.completed.load(Ordering::SeqCst), 1);

    client.pin(&host, &[ROTATED_KEY.spki()]).unwrap();
    let refused = client
        .request(reqwest::Method::GET, &url)
        .send()
        .await
        .unwrap_err();
    assert!(crate::aci::tls::is_pin_mismatch(&refused), "{refused:?}");
}

#[tokio::test]
async fn verified_sessions_reject_rotated_listing_and_record_keys() {
    use std::io::Write;

    for rotate_at in [1, 2] {
        let upstream = spawn_tls_upstream(
            move |index| {
                if index < rotate_at {
                    &PINNED_KEY
                } else {
                    &ROTATED_KEY
                }
            },
            |index, mut stream| {
                read_request_head(&mut stream);
                let body = if index == 1 {
                    br#"{"sessions":[{"session_id":"test-session"}]}"#.to_vec()
                } else {
                    vector_session_bytes()
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            },
        );
        let client = AciClient::new().unwrap();
        let host = host_of(&upstream.base).unwrap();
        // Observe the original key as verification does, before sessions pins it.
        client.get(&upstream.base, None).await.unwrap();
        assert_eq!(client.observed_spki(&host), Some(PINNED_KEY.spki()));
        let mut transcript = Transcript::default();
        for check in [
            crate::transcript::ID_1,
            crate::transcript::ID_2,
            crate::transcript::ID_3,
            crate::transcript::ID_4,
            crate::transcript::ID_5,
            crate::transcript::ID_6,
        ] {
            transcript.pass(check, "verified service fixture");
        }
        let verification = ServiceVerification {
            transcript,
            report: vector_report(),
            identity: Some(crate::checks::established_identity(&vector_report()).unwrap()),
            client,
            base_url: upstream.base.clone(),
            host,
            observed_spki: Some(PINNED_KEY.spki()),
            tls_pins: vec![PINNED_KEY.spki()],
        };
        let args = crate::args::SessionsArgs {
            base_url: upstream.base.clone(),
            policy: Default::default(),
            model: None,
            require_claims: Vec::new(),
            json: true,
        };
        let result = crate::sessions::run_verified(args, verification).await;
        if rotate_at == 1 {
            let error = result.expect_err("rotated listing key was accepted");
            assert!(error.contains("PinMismatch"), "{error}");
        } else {
            assert_eq!(result.unwrap(), 1, "rotated record key was accepted");
        }
        assert_eq!(upstream.completed.load(Ordering::SeqCst), rotate_at);
    }
}

/// A base URL on a local port that refuses connections, with the socket
/// holding it: bound but never listening, so connecting is refused (RST) on
/// every platform, and no concurrent test can bind the port while the caller
/// keeps the socket alive. A dropped listener's port could be taken first.
fn refused_base(scheme: &str) -> (String, tokio::net::TcpSocket) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let base = format!("{scheme}://{}", socket.local_addr().unwrap());
    (base, socket)
}

fn capture_events(state: &mut Arc<ProxyState>) -> mpsc::UnboundedReceiver<VerifierEvent> {
    let (events, received) = mpsc::unbounded_channel();
    Arc::get_mut(state).unwrap().event_sink = Arc::new(move |event| {
        let _ = events.send(event);
    });
    received
}

/// The codes of the `Blocked` events received so far, in order.
fn blocked_codes(received: &mut mpsc::UnboundedReceiver<VerifierEvent>) -> Vec<Option<String>> {
    std::iter::from_fn(|| received.try_recv().ok())
        .filter_map(|event| match event {
            VerifierEvent::Blocked { code, .. } => Some(code),
            _ => None,
        })
        .collect()
}

async fn wait_until(condition: impl Fn() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !condition() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition not reached");
}

fn keyset_changed() -> Option<String> {
    Some("keyset_changed".to_string())
}

/// A connect failure on a host with no registered pin keeps the 502: there
/// is no pin that could be stale.
#[tokio::test]
async fn a_connect_failure_without_a_pin_keeps_the_502() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let (base, _refusing) = refused_base("http");
    let state = state_over(base, tx);
    assert!(state.client.pinned_spkis(&state.host).is_empty());

    let proxy = spawn_server(build_proxy_router(state)).await;
    let resp = reqwest::Client::new()
        .post(format!("{proxy}/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(REQUEST_BODY.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 502);
    assert!(resp
        .text()
        .await
        .unwrap()
        .contains("upstream connection failed"));
}

/// Only a handshake the pin refused heals: a refused port on a pinned host
/// is an ordinary outage and keeps the plain 502 with no re-attestation.
#[tokio::test]
async fn a_refused_port_on_a_pinned_host_does_not_reverify() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let (base, _refusing) = refused_base("https");
    let mut state = state_over(base, tx);
    let mut events = capture_events(&mut state);
    let pin = vec![PINNED_KEY.spki()];
    state.client.pin(&state.host, &pin).unwrap();

    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let resp = reqwest::Client::new()
        .get(format!("{proxy}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 502);
    assert!(!state.is_blocked());
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 0);
    assert!(blocked_codes(&mut events).is_empty());
    assert_eq!(state.client.pinned_spkis(&state.host), pin);
}

/// A POST that fails after its own handshake may already have reached the
/// service, so it is never healed or replayed — even when another request
/// on the same client was refused by the pin meanwhile.
#[tokio::test]
async fn a_post_failing_after_its_handshake_is_never_replayed() {
    let request_read = Arc::new(AtomicBool::new(false));
    let hang_up = Arc::new(AtomicBool::new(false));
    let (read, hung_up) = (request_read.clone(), hang_up.clone());
    let upstream = spawn_tls_upstream(
        |index| {
            if index == 0 {
                &PINNED_KEY
            } else {
                &ROTATED_KEY
            }
        },
        move |index, mut stream| {
            if index != 0 {
                return reply_ok(stream);
            }
            // Take the request, then drop the connection without answering.
            read_request_head(&mut stream);
            read.store(true, Ordering::SeqCst);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !hung_up.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        },
    );
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(upstream.base.clone(), tx);
    let mut events = capture_events(&mut state);
    state.client.pin(&state.host, &[PINNED_KEY.spki()]).unwrap();

    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let post = tokio::spawn(
        reqwest::Client::new()
            .post(format!("{proxy}/v1/chat/completions"))
            .header("content-type", "application/json")
            .body(REQUEST_BODY.to_vec())
            .send(),
    );
    wait_until(|| request_read.load(Ordering::SeqCst)).await;
    let refused = state
        .client
        .request(
            reqwest::Method::GET,
            &format!("{}/v1/models", upstream.base),
        )
        .send()
        .await
        .unwrap_err();
    assert!(is_pin_mismatch(&refused));
    hang_up.store(true, Ordering::SeqCst);

    assert_eq!(post.await.unwrap().unwrap().status().as_u16(), 502);
    assert!(blocked_codes(&mut events).is_empty());
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 0);
    // Only the POST's own connection completed a handshake: no re-verify
    // fetch and no replay.
    assert_eq!(upstream.completed.load(Ordering::SeqCst), 1);
}

/// The heal never widens trust: a pin refusal blocks like a keyset
/// rotation and re-verifies, but an upstream that cannot reach VERIFIED
/// keeps the stale pin and the 502 — no key is adopted on a failed verify.
#[tokio::test]
async fn a_refused_pin_on_an_unverifiable_host_fails_closed() {
    let upstream = unverifiable_upstream(std::time::Duration::ZERO);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(upstream.base.clone(), tx);
    let mut events = capture_events(&mut state);
    let stale = vec![PINNED_KEY.spki()];
    state.client.pin(&state.host, &stale).unwrap();

    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let resp = reqwest::Client::new()
        .get(format!("{proxy}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 502);
    assert!(resp
        .text()
        .await
        .unwrap()
        .contains("upstream connection failed"));
    // The refusal went through the rotation path (`keyset_changed`, one
    // re-verify attempt whose unpinned fetch completed a handshake), and its
    // failure is reported like any failed re-verification.
    assert_eq!(blocked_codes(&mut events), vec![keyset_changed(), None]);
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(upstream.completed.load(Ordering::SeqCst), 1);
    assert_eq!(state.client.pinned_spkis(&state.host), stale);
    assert!(state.is_blocked());
}

/// Single flight: requests that queue behind an in-flight heal share its
/// verdict — on both the POST and the passthrough path — instead of each
/// attesting the service again.
#[tokio::test]
async fn requests_queued_behind_a_heal_share_one_reverification() {
    const QUEUED: usize = 6;
    let upstream = unverifiable_upstream(std::time::Duration::from_millis(500));
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(upstream.base.clone(), tx);
    let mut events = capture_events(&mut state);
    state.client.pin(&state.host, &[PINNED_KEY.spki()]).unwrap();

    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let client = reqwest::Client::new();
    let first = tokio::spawn(client.get(format!("{proxy}/v1/models")).send());
    // The pin refusal blocked forwards; its re-verify is now in flight.
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(5), events.recv()).await,
        Ok(Some(VerifierEvent::Blocked { code: Some(code), .. })) if code == "keyset_changed"
    ));
    let queued = (0..QUEUED).map(|i| {
        let request = if i % 2 == 0 {
            client.get(format!("{proxy}/v1/models"))
        } else {
            client
                .post(format!("{proxy}/v1/chat/completions"))
                .header("content-type", "application/json")
                .body(REQUEST_BODY.to_vec())
        };
        async move { request.send().await.unwrap().status().as_u16() }
    });
    let queued = futures_util::future::join_all(queued).await;

    assert_eq!(first.await.unwrap().unwrap().status().as_u16(), 502);
    assert_eq!(queued, vec![503; QUEUED]);
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(upstream.completed.load(Ordering::SeqCst), 1);
    // The shared failure is reported once, by the request that ran it.
    assert_eq!(blocked_codes(&mut events), vec![None]);
}

#[tokio::test]
async fn timed_out_reverification_releases_waiters_and_keeps_old_pins() {
    let started = Arc::new(tokio::sync::Notify::new());
    let chunks = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new().route(
        "/v1/aci/attestation",
        get({
            let (started, chunks, calls) = (started.clone(), chunks.clone(), calls.clone());
            move || {
                let (started, chunks) = (started.clone(), chunks.clone());
                calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    let body = async_stream::stream! {
                        started.notify_one();
                        loop {
                            chunks.fetch_add(1, Ordering::SeqCst);
                            yield Ok::<_, std::convert::Infallible>(Bytes::from_static(b" "));
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                    };
                    Response::new(Body::from_stream(body))
                }
            }
        }),
    );
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(spawn_server(upstream).await, tx);
    state.client.pin(&state.host, &[PINNED_KEY.spki()]).unwrap();
    let stale = state.client.pinned_spkis(&state.host);
    Arc::get_mut(&mut state).unwrap().verify = Arc::new(|state| {
        Box::pin(crate::verify::verify_service_with_timeout(
            &state.base_url,
            None,
            &state.policy,
            false,
            std::time::Duration::from_millis(100),
        ))
    });
    let mut events = capture_events(&mut state);
    let observed = state.snapshot();
    state.block_for_keyset_change(&observed, "test rotation".to_string());

    let first = {
        let state = state.clone();
        tokio::spawn(async move { state.reverify_blocked(0, None).await })
    };
    tokio::time::timeout(std::time::Duration::from_secs(1), started.notified())
        .await
        .expect("attestation request did not start");
    let waiters = (0..6).map(|_| {
        let state = state.clone();
        async move { state.reverify_blocked(0, None).await }
    });
    let (first, waiters) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        tokio::join!(first, futures_util::future::join_all(waiters))
    })
    .await
    .expect("re-verification waiters did not complete");
    let failure = first.unwrap().unwrap_err();
    assert!(failure.contains("did not respond in time"), "{failure}");
    assert!(waiters
        .iter()
        .all(|result| result.as_ref().err() == Some(&failure)));
    assert!(
        state.reverify.try_lock().is_ok(),
        "reverify lock was not released"
    );
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        chunks.load(Ordering::SeqCst) > 1,
        "attestation did not trickle"
    );
    assert_eq!(state.client.pinned_spkis(&state.host), stale);
    assert_eq!(state.snapshot().current.digest(), observed.current.digest());
    assert!(state.is_blocked());
    assert_eq!(blocked_codes(&mut events), vec![keyset_changed(), None]);
}

/// A request refused by a pin that another request's heal is replacing
/// waits for that heal instead of starting its own. `identity_changed`
/// selects whether the heal adopted a new keyset digest.
async fn refused_while_another_heal_completes(
    identity_changed: bool,
) -> (u16, String, TlsUpstream, Vec<Option<String>>) {
    let upstream = spawn_tls_upstream(|_| &ROTATED_KEY, |_, stream| reply_ok(stream));
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(upstream.base.clone(), tx);
    let mut events = capture_events(&mut state);
    state.client.pin(&state.host, &[PINNED_KEY.spki()]).unwrap();
    let admitted = state.snapshot().delivery;

    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    // Another request's heal holds the re-verify funnel.
    let heal = state.reverify.lock().await;
    let request = tokio::spawn(
        reqwest::Client::new()
            .get(format!("{proxy}/v1/models"))
            .send(),
    );
    wait_until(|| upstream.aborted.load(Ordering::SeqCst) == 1).await;
    // That heal completes: the rotated key is pinned and a freshly verified
    // identity is adopted under a new delivery gate.
    state
        .client
        .pin(&state.host, &[ROTATED_KEY.spki()])
        .unwrap();
    let mut report = vector_report();
    if identity_changed {
        report.attestation.workload_keyset["receipt_signing_keys"][0]["public_key"] =
            json!("00".repeat(32));
    }
    let identity = crate::checks::established_identity(&report).unwrap();
    state.adopt(report, identity);
    drop(heal);

    let resp = request.await.unwrap().unwrap();
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap();
    assert!(admitted.is_cancelled() == identity_changed);
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 0);
    (status, body, upstream, blocked_codes(&mut events))
}

/// When the heal kept the identity, the request is sent once more — under
/// the current delivery token, since the one it was admitted with was
/// When the heal kept the identity, the request is sent once more — under
/// the current delivery token, since the one it was admitted with was
/// revoked.
#[tokio::test]
async fn a_request_whose_identity_changed_during_the_heal_is_retryable() {
    let (status, body, upstream, blocked) = refused_while_another_heal_completes(true).await;
    assert_eq!(status, 503);
    assert!(body.contains("identity changed"), "{body}");
    assert_eq!(upstream.completed.load(Ordering::SeqCst), 0);
    assert!(blocked.is_empty());
}

/// revoked.
#[tokio::test]
async fn a_request_whose_pin_was_healed_elsewhere_is_sent_once_more() {
    let (status, body, upstream, blocked) = refused_while_another_heal_completes(false).await;
    assert_eq!(status, 200);
    assert_eq!(body, "ok");
    assert_eq!(upstream.completed.load(Ordering::SeqCst), 1);
    assert!(blocked.is_empty());
}

/// In managed mode the backend answers `keyset_changed` by stopping this
/// verifier and rebuilding the session from a fresh one, so the request
/// that hit the stale pin is refused as retryable (503), not failed.
#[tokio::test]
async fn a_managed_pin_refusal_hands_off_to_the_session_rebuild() {
    let upstream = unverifiable_upstream(std::time::Duration::ZERO);
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(upstream.base.clone(), tx);
    let (events, mut received) = mpsc::unbounded_channel();
    let shutdown = state.shutdown.clone();
    Arc::get_mut(&mut state).unwrap().event_sink = Arc::new(move |event| {
        if matches!(&event, VerifierEvent::Blocked { code: Some(code), .. } if code == "keyset_changed")
        {
            shutdown.cancel();
        }
        let _ = events.send(event);
    });
    state.client.pin(&state.host, &[PINNED_KEY.spki()]).unwrap();

    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let resp = reqwest::Client::new()
        .post(format!("{proxy}/v1/chat/completions"))
        .header("content-type", "application/json")
        .body(REQUEST_BODY.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 503);
    assert_eq!(blocked_codes(&mut received), vec![keyset_changed()]);
}

/// A normal rotation in managed mode: a response advertises a new keyset,
/// the backend stops this verifier to rebuild the session, and requests
/// arriving meanwhile are refused as retryable. None of them may report a
/// verification failure: a `Blocked` without a code after `keyset_changed`
/// would turn the rebuild into a hard block with no reconnect.
#[tokio::test]
async fn a_managed_rotation_is_not_reported_as_a_failed_verification() {
    let upstream = spawn_server(Router::new().fallback(|| async { StatusCode::OK })).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(upstream, tx);
    let (events, mut received) = mpsc::unbounded_channel();
    let shutdown = state.shutdown.clone();
    Arc::get_mut(&mut state).unwrap().event_sink = Arc::new(move |event| {
        if matches!(&event, VerifierEvent::Blocked { code: Some(code), .. } if code == "keyset_changed")
        {
            shutdown.cancel();
        }
        let _ = events.send(event);
    });
    let mut report = vector_report();
    report.attestation.workload_keyset["receipt_signing_keys"][0]["public_key"] =
        json!("00".repeat(32));
    let identity = crate::checks::established_identity(&report).unwrap();
    state
        .apply_verified_identity(ServiceVerification {
            transcript: Transcript::default(),
            report,
            identity: Some(identity),
            client: AciClient::new().unwrap(),
            base_url: state.base_url.clone(),
            host: state.host.clone(),
            observed_spki: None,
            tls_pins: vec!["c0".repeat(32)],
        })
        .unwrap();

    let proxy = spawn_server(build_proxy_router(state)).await;
    let client = reqwest::Client::new();
    let requests = (0..4).map(|_| {
        let request = client.get(format!("{proxy}/v1/models"));
        async move {
            let resp = request.send().await.unwrap();
            (resp.status().as_u16(), resp.text().await.unwrap())
        }
    });
    let responses = futures_util::future::join_all(requests).await;
    for (status, body) in responses {
        assert_eq!(status, 503);
        assert!(
            body.contains("retry once the gateway is verified again"),
            "{body}"
        );
        assert!(!body.contains("re-verification failed"), "{body}");
    }
    assert_eq!(blocked_codes(&mut received), vec![keyset_changed()]);
}

/// A normal rotation in managed mode: a response advertises a new keyset,
/// the backend stops this verifier to rebuild the session, and requests
/// arriving meanwhile are refused as retryable. None of them may report a
/// verification failure: a `Blocked` without a code after `keyset_changed`
/// would turn the rebuild into a hard block with no reconnect.
#[tokio::test]
#[ignore]
async fn stale_pin_heals_against_live_service() {
    let base = "https://rapid.inference.phala.com";
    let (tx, _rx) = mpsc::unbounded_channel();
    let state = state_over(base.to_string(), tx);
    let stale = "00".repeat(32);
    state
        .client
        .pin(&state.host, std::slice::from_ref(&stale))
        .unwrap();

    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let client = reqwest::Client::new();
    let healing = client
        .get(format!("{proxy}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(healing.status().as_u16(), 503);
    let resp = client
        .get(format!("{proxy}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let observed = state.client.observed_spki(&state.host).expect("observed");
    // Only the entry the report declares for this host is pinned (spec 4.2).
    let pinned = state.client.pinned_spkis(&state.host);
    assert_eq!(pinned, vec![observed]);
}

#[test]
fn upstream_urls_keep_the_base_path_and_the_request_target() {
    let join = |base: &str, target: &str| {
        join_url(base, &target.parse::<Uri>().unwrap())
            .unwrap()
            .to_string()
    };
    assert_eq!(
        join("https://gateway.example", "/v1/models?limit=1"),
        "https://gateway.example/v1/models?limit=1"
    );
    assert_eq!(
        join("https://gateway.example/base/", "/v1/chat/completions"),
        "https://gateway.example/base/v1/chat/completions"
    );
    assert_eq!(
        join("https://gateway.example/base", "/v1/a%20b?q=%26"),
        "https://gateway.example/base/v1/a%20b?q=%26"
    );
    assert!(join_url("not a url", &Uri::from_static("/v1/models")).is_err());
}

#[tokio::test]
async fn standalone_listeners_require_network_access_opt_in() {
    for address in ["127.0.0.1:0", "[::1]:0", "localhost:0"] {
        assert!(
            listener_addresses(address, false).await.is_ok(),
            "{address}"
        );
    }
    for address in ["0.0.0.0:0", "[::]:0", "192.0.2.1:4180"] {
        assert!(listener_addresses(address, false)
            .await
            .unwrap_err()
            .contains("--allow-network-access"));
        assert!(listener_addresses(address, true).await.is_ok(), "{address}");
    }
}

#[test]
fn host_guard_refuses_missing_duplicate_and_malformed_hosts() {
    let mut headers = HeaderMap::new();
    assert!(!valid_host(&headers, true, &[]));
    for host in [
        "localhost:",
        "localhost:invalid",
        "127.0.0.1:65536",
        "user@127.0.0.1",
        "[::1]:invalid",
        "::1",
        "localhost.attacker.example",
    ] {
        headers.insert("host", host.parse().unwrap());
        assert!(!valid_host(&headers, true, &[]), "{host}");
    }
    headers.insert("host", "localhost".parse().unwrap());
    headers.append("host", "127.0.0.1".parse().unwrap());
    assert!(!valid_host(&headers, true, &[]));
}

#[tokio::test]
async fn both_standalone_listeners_refuse_rebindable_hosts_before_handling_requests() {
    let forwarded = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new().route(
        "/receipts",
        get({
            let forwarded = forwarded.clone();
            move || {
                forwarded.fetch_add(1, Ordering::SeqCst);
                async { "forwarded" }
            }
        }),
    );
    let (tx, _rx) = mpsc::unbounded_channel();
    let state = state_over(spawn_server(upstream).await, tx);
    let client = reqwest::Client::new();
    for loopback in [true, false] {
        for (router, proxy) in [
            (build_proxy_router(state.clone()), true),
            (build_control_router(state.clone()), false),
        ] {
            let client_hosts = vec!["docker.internal".to_string()];
            let listener = spawn_server(with_host_guard(router, loopback, &client_hosts)).await;
            for (host, accepted) in [
                ("127.0.0.1", true),
                ("127.0.0.1:4180", true),
                ("[::1]", true),
                ("[::1]:4180", true),
                ("192.0.2.1:4180", true),
                ("LOCALHOST:4180", loopback),
                ("docker.internal", true),
                ("DOCKER.INTERNAL:4180", true),
                ("attacker.example:4180", false),
                ("localhost.attacker.example", false),
            ] {
                let before = forwarded.load(Ordering::SeqCst);
                let response = client
                    .get(format!("{listener}/receipts"))
                    .header("host", host)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(
                    response.status(),
                    if accepted {
                        StatusCode::OK
                    } else {
                        StatusCode::FORBIDDEN
                    },
                    "{host} loopback={loopback} proxy={proxy}"
                );
                assert_eq!(
                    forwarded.load(Ordering::SeqCst),
                    before + usize::from(accepted && proxy)
                );
            }
        }
    }
}

#[tokio::test]
async fn failed_upstream_requests_never_put_query_credentials_in_events() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let (tx, mut outcomes) = mpsc::unbounded_channel();
    let state = state_over(base, tx);
    let response = proxy_request(
        state,
        Method::GET,
        "/v1/models?api_key=never-log-this".parse().unwrap(),
        HeaderMap::new(),
        Bytes::new(),
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let outcome = outcomes.recv().await.unwrap();
    assert!(outcome.detail.contains("upstream connection failed"));
    let event = request_outcome_event(outcome).to_string();
    assert!(!event.contains("never-log-this"), "{event}");
    assert!(!event.contains("api_key"), "{event}");
}

fn renewed_fixture_report() -> AttestationReport {
    let mut report = vector_report();
    report.attestation.workload_keyset["not_after"] = json!(KEYSET_NOT_AFTER + 86_400);
    report.workload_keyset_digest = crate::checks::established_identity(&report)
        .expect("renewed fixture keyset parses")
        .keyset_digest;
    report
}

fn verify_with_report(state: &mut Arc<ProxyState>, report: AttestationReport) {
    use crate::transcript::{ID_1, ID_2, ID_3, ID_4, ID_5, ID_6};

    Arc::get_mut(state).unwrap().verify = Arc::new(move |state| {
        let report = report.clone();
        Box::pin(async move {
            let mut transcript = Transcript::default();
            for check in [ID_1, ID_2, ID_3, ID_4, ID_5, ID_6] {
                transcript.pass(check, "freshly verified fixture");
            }
            Ok(ServiceVerification {
                transcript,
                identity: Some(crate::checks::established_identity(&report).unwrap()),
                report,
                client: AciClient::new().unwrap(),
                base_url: state.base_url.clone(),
                host: state.host.clone(),
                observed_spki: None,
                tls_pins: vec!["c0".repeat(32)],
            })
        })
    });
}

#[tokio::test]
async fn replica_b_hints_allow_sends_when_fresh_verification_keeps_landing_on_a() {
    let upstream = spawn_server(Router::new().fallback(|| async { StatusCode::OK })).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(upstream, tx);
    let admitted = state.snapshot();
    let digest_b = renewed_fixture_report().workload_keyset_digest;
    verify_with_report(&mut state, vector_report());
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    for _ in 0..3 {
        let mut headers = HeaderMap::new();
        headers.insert("x-aci-keyset-digest", digest_b.parse().unwrap());
        rotation_gate(&state, &admitted, &headers);
        assert_eq!(
            reqwest::get(format!("{proxy}/v1/models"))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert!(!state.is_blocked());
        assert!(!admitted.delivery.is_cancelled());
    }
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 3);
    assert!(state
        .receipt_identity(
            &admitted,
            &json!({
                "workload_keyset_digest": digest_b, "served_at": SERVED_AT,
            })
        )
        .is_none());
}

#[tokio::test]
async fn delayed_retired_digest_response_does_not_strand_admission() {
    let upstream = spawn_server(Router::new().fallback(|| async { StatusCode::OK })).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(upstream, tx);
    Arc::get_mut(&mut state).unwrap().now_secs = || KEYSET_NOT_AFTER;
    let admitted = state.snapshot();
    let renewed = renewed_fixture_report();
    state.adopt(
        renewed.clone(),
        crate::checks::established_identity(&renewed).unwrap(),
    );
    assert!(!state
        .snapshot()
        .members()
        .any(|entry| entry.digest() == admitted.current.digest()));
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-aci-keyset-digest",
        admitted.current.digest().parse().unwrap(),
    );
    rotation_gate(&state, &admitted, &headers);
    verify_with_report(&mut state, renewed);
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    assert_eq!(
        reqwest::get(format!("{proxy}/v1/models"))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(!state.is_blocked());
    assert!(!admitted.delivery.is_cancelled());
    assert!(
        state
            .receipt_identity(
                &admitted,
                &json!({
                    "workload_keyset_digest": admitted.current.digest(), "served_at": SERVED_AT,
                })
            )
            .is_some(),
        "the admission snapshot retains its historical receipt evidence"
    );
}

#[tokio::test]
async fn family_breaking_changes_cancel_delivery_and_refuse_the_pending_send() {
    let changes: [fn(&mut AttestationReport); 5] = [
        |report| report.attestation.workload_keyset["subject"] = json!("other"),
        |report| report.attestation.source_provenance.repo_commit = Some("other".into()),
        |report| {
            report.attestation.workload_keyset["e2ee_public_keys"][0]["public_key"] =
                json!("00".repeat(32))
        },
        |report| report.attestation.tee_type = "other".into(),
        |report| report.attestation.evidence["app_compose"] = json!("other"),
    ];
    for (change, mutate) in changes.into_iter().enumerate() {
        let upstream = spawn_server(Router::new().fallback(|| async { StatusCode::OK })).await;
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut state = state_over(upstream, tx);
        let mut events = capture_events(&mut state);
        let admitted = state.snapshot();
        let mut report = renewed_fixture_report();
        mutate(&mut report);
        report.workload_keyset_digest = crate::checks::established_identity(&report)
            .unwrap()
            .keyset_digest;
        state.require_reverification(&report.workload_keyset_digest);
        verify_with_report(&mut state, report);
        let proxy = spawn_server(build_proxy_router(state.clone())).await;
        assert_eq!(
            reqwest::get(format!("{proxy}/v1/models"))
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{change}"
        );
        assert!(admitted.delivery.is_cancelled(), "{change}");
        assert!(
            matches!(events.try_recv(), Ok(VerifierEvent::Blocked { code: Some(code), .. }) if code == "keyset_changed"),
            "{change}"
        );
    }
}

#[test]
fn a_failed_rotation_pin_preserves_the_previous_identity_and_gate() {
    let (tx, _) = mpsc::unbounded_channel();
    let mut state = state_over("http://127.0.0.1:9".to_string(), tx);
    let mut events = capture_events(&mut state);
    let previous = state.snapshot();
    let mut report = renewed_fixture_report();
    report.attestation.workload_keyset["subject"] = json!("other");
    let result = state.apply_verified_identity(ServiceVerification {
        identity: Some(crate::checks::established_identity(&report).unwrap()),
        report,
        transcript: Transcript::default(),
        client: AciClient::new().unwrap(),
        base_url: state.base_url.clone(),
        host: state.host.clone(),
        observed_spki: None,
        tls_pins: vec![],
    });
    assert!(result.unwrap_err().contains("no attested TLS key to pin"));
    assert_eq!(state.snapshot().current.digest(), previous.current.digest());
    assert!(!previous.delivery.is_cancelled());
    assert!(!state.is_blocked());
    assert!(events.try_recv().is_err());
}

#[test]
fn an_established_receipt_at_expiry_fails_receipt_two() {
    use ed25519_dalek::Signer;
    let (tx, _) = mpsc::unbounded_channel();
    let state = state_over("http://127.0.0.1:9".to_string(), tx);
    let mut receipt = vector_receipt_envelope();
    receipt["served_at"] = json!(KEYSET_NOT_AFTER);
    let input = crate::aci::receipt::receipt_signing_input(&receipt).unwrap();
    receipt["signature"] = json!(hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&[2; 32])
            .sign(&input)
            .to_bytes()
    ));
    let member = state
        .receipt_identity(&state.snapshot(), &receipt)
        .expect("an established digest must reach receipt-2");
    let mut transcript = Transcript::default();
    crate::checks::run_receipt_checks(
        &mut transcript,
        crate::checks::ReceiptContext::new(&receipt, &member.identity, None, None),
    );
    let signature = transcript
        .checks
        .iter()
        .find(|check| check.def.id == "receipt-1")
        .unwrap();
    assert_eq!(signature.status, crate::transcript::Status::Pass);
    let expiry = transcript
        .checks
        .iter()
        .find(|check| check.def.id == "receipt-2")
        .unwrap();
    assert_eq!(expiry.status, crate::transcript::Status::Fail);
    assert!(expiry.detail.contains("before not_after"));
}

#[test]
fn renewal_keeps_delivery_and_accepts_the_family_receipt() {
    let (tx, _) = mpsc::unbounded_channel();
    let state = state_over("http://127.0.0.1:9".to_string(), tx);
    let previous = state.snapshot();
    let renewed = renewed_fixture_report();
    let renewed_identity = crate::checks::established_identity(&renewed).unwrap();
    state.adopt(renewed, renewed_identity);

    assert!(!previous.delivery.is_cancelled());
    assert!(!state.is_blocked());
    let old_receipt = json!({
        "workload_keyset_digest": previous.current.digest(),
        "served_at": SERVED_AT,
    });
    assert!(state.receipt_identity(&previous, &old_receipt).is_some());
}

#[tokio::test]
async fn renewal_during_a_stream_keeps_delivery_and_emits_identity_renewed() {
    let resume = Arc::new(tokio::sync::Notify::new());
    let upstream_resume = resume.clone();
    let upstream = Router::new().route(
        "/v1/models",
        get(move || {
            let resume = upstream_resume.clone();
            async move {
                let body = async_stream::stream! {
                    yield Ok::<Bytes, std::io::Error>(Bytes::from_static(b"first"));
                    resume.notified().await;
                    yield Ok::<Bytes, std::io::Error>(Bytes::from_static(b"second"));
                };
                Response::new(Body::from_stream(body))
            }
        }),
    );
    let base = spawn_server(upstream).await;
    let (tx, _) = mpsc::unbounded_channel();
    let mut state = state_over(base, tx);
    let mut events = capture_events(&mut state);
    let report = renewed_fixture_report();
    let renewed_digest = report.workload_keyset_digest.clone();
    verify_with_report(&mut state, report);
    let previous = state.snapshot();
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let mut response = reqwest::get(format!("{proxy}/v1/models")).await.unwrap();
    assert_eq!(response.chunk().await.unwrap().unwrap(), "first");

    let mut headers = HeaderMap::new();
    headers.insert("x-aci-keyset-digest", renewed_digest.parse().unwrap());
    rotation_gate(&state, &state.snapshot(), &headers);
    assert!(state.is_blocked());
    // A new admission runs the pending single-flight re-verification while
    // the first response is still open.
    let admitted = reqwest::get(format!("{proxy}/v1/ping")).await.unwrap();
    assert_eq!(admitted.status(), StatusCode::NOT_FOUND);
    assert!(!previous.delivery.is_cancelled());
    assert!(matches!(
        events.try_recv(),
        Ok(VerifierEvent::IdentityRenewed { .. })
    ));
    assert!(events.try_recv().is_err());

    resume.notify_one();
    let mut body = b"first".to_vec();
    while let Some(chunk) = response.chunk().await.unwrap() {
        body.extend_from_slice(&chunk);
    }
    assert_eq!(body, b"firstsecond");
    state.shutdown.cancel();
}

#[tokio::test]
async fn expiry_reverification_adopts_a_renewal_without_leaving_pending_expired_digest() {
    let upstream = spawn_server(Router::new().fallback(|| async { StatusCode::OK })).await;
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(upstream, tx);
    Arc::get_mut(&mut state.trusted.lock().unwrap().current.identity)
        .unwrap()
        .keyset
        .not_after = SERVED_AT;

    verify_with_report(&mut state, renewed_fixture_report());

    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let client = reqwest::Client::new();
    for _ in 0..2 {
        let response = client
            .get(format!("{proxy}/v1/models"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 1);
    assert!(!state.is_blocked());
    assert!(state.snapshot().pending.is_none());
}

#[tokio::test]
async fn different_keys_cancel_delivery_and_report_rotation() {
    let (tx, _) = mpsc::unbounded_channel();
    let upstream = spawn_server(Router::new().fallback(|| async { StatusCode::OK })).await;
    let mut state = state_over(upstream, tx);
    let mut events = capture_events(&mut state);
    let previous = state.snapshot();
    let mut rotated = renewed_fixture_report();
    rotated.attestation.workload_keyset["receipt_signing_keys"][0]["public_key"] =
        json!("00".repeat(32));
    let rotated_digest = crate::checks::established_identity(&rotated)
        .unwrap()
        .keyset_digest;
    verify_with_report(&mut state, rotated);
    let mut headers = HeaderMap::new();
    headers.insert("x-aci-keyset-digest", rotated_digest.parse().unwrap());
    rotation_gate(&state, &state.snapshot(), &headers);
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let response = reqwest::get(format!("{proxy}/v1/models")).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(previous.delivery.is_cancelled());
    assert!(
        matches!(events.try_recv(), Ok(VerifierEvent::Blocked { code: Some(code), .. }) if code == "keyset_changed")
    );
}

#[tokio::test]
async fn unknown_receipt_digest_reverifies_once_then_audit_fails() {
    let mut receipt = vector_receipt_envelope();
    receipt["workload_keyset_digest"] = json!("unknown");
    let upstream = Router::new().route(
        "/v1/aci/receipts/rcpt-0001",
        get(move || {
            let receipt = receipt.clone();
            async move { json_response(StatusCode::OK, receipt) }
        }),
    );
    let base = spawn_server(upstream).await;
    let (tx, _) = mpsc::unbounded_channel();
    let mut state = state_over(base, tx);
    verify_with_report(&mut state, vector_report());
    let (outcomes, mut received) = mpsc::unbounded_channel();
    let state = {
        let mut state = state;
        Arc::get_mut(&mut state).unwrap().reporter = Arc::new(move |outcome| {
            let _ = outcomes.send(outcome);
        });
        state
    };
    let exchange = RecordedExchange {
        record_id: uuid::Uuid::new_v4(),
        receipt_id: "rcpt-0001".to_string(),
        path: "/v1/chat/completions".to_string(),
        status: 200,
        streamed: false,
        request: BodyDigest::of(REQUEST_BODY),
        response: BodyDigest::of(RESPONSE_BODY),
        delivery: ResponseDelivery::Complete,
        pinned_sessions: Vec::new(),
        requires_verified: false,
        at: SERVED_AT,
        verified: None,
        context: None,
        local_policy_applied: false,
    };
    audit_exchange(state.clone(), state.snapshot(), exchange, None);
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome.verified, None);
    assert!(outcome
        .detail
        .contains("receipt digest was not established"));
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 1);
    assert!(!state.is_blocked());
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    assert_eq!(
        reqwest::get(format!("{proxy}/v1/models"))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(state.reverify_attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn invalid_bodies_and_multipart_carriers_never_send_inference() {
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new().fallback({
        let calls = calls.clone();
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { StatusCode::NO_CONTENT }
        }
    });
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut state = state_over(spawn_server(upstream).await, tx);
    {
        let inner = Arc::get_mut(&mut state).unwrap();
        inner.enforce_verified = true;
        inner.fixed_pins = vec!["a".repeat(64)];
    }
    enable_multipart(&state);
    let proxy = spawn_server(build_proxy_router(state.clone())).await;
    let client = reqwest::Client::new();
    let mut cases = vec![
        (AUDIO_PATH, "application/json", "not json".into(), None),
        (AUDIO_PATH, "text/plain", "{}".into(), None),
        (
            AUDIO_PATH,
            "application/octet-stream",
            Bytes::from_static(&[0, 255]),
            None,
        ),
        (
            "/v1/chat/completions",
            AUDIO_CONTENT_TYPE,
            audio_body("file"),
            None,
        ),
        (AUDIO_PATH, AUDIO_CONTENT_TYPE, audio_body("provider"), None),
        (
            AUDIO_PATH,
            AUDIO_CONTENT_TYPE,
            "broken multipart".into(),
            None,
        ),
        (
            "/v1/chat/completions",
            "application/json",
            "{}".into(),
            Some("{}".to_string()),
        ),
    ];
    let mut text_provider = audio_body("file").to_vec();
    text_provider.truncate(text_provider.len() - b"--audio-test--\r\n".len());
    text_provider.extend_from_slice(b"--audio-test\r\nContent-Disposition: form-data; name=\"provider\"\r\n\r\n{}\r\n--audio-test--\r\n");
    cases.push((AUDIO_PATH, AUDIO_CONTENT_TYPE, text_provider.into(), None));
    for carrier in [
        "{",
        "null",
        "[]",
        "{}, {}",
        r#"{"order":["café"]}"#,
        r#"{"aci_future":true}"#,
        r#"{"aci_verified":"yes"}"#,
        r#"{"aci_session_ids":[]}"#,
        r#"{"aci_session_ids":["bad"]}"#,
    ] {
        cases.push((
            AUDIO_PATH,
            AUDIO_CONTENT_TYPE,
            audio_body("file"),
            Some(carrier.to_string()),
        ));
    }
    for carrier in [
        json!({"aci_session_ids": ["b".repeat(64)]}),
        json!({"aci_verified": false, "aci_session_ids": ["a".repeat(64)]}),
        json!({"padding": "a".repeat(8192)}),
    ] {
        cases.push((
            AUDIO_PATH,
            AUDIO_CONTENT_TYPE,
            audio_body("file"),
            Some(carrier.to_string()),
        ));
    }
    for (path, content_type, body, carrier) in cases {
        let mut request = client
            .post(format!("{proxy}{path}"))
            .header("content-type", content_type)
            .body(body);
        if let Some(carrier) = carrier {
            request = request.header("x-aci-provider", carrier);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
    let response = client
        .post(format!("{proxy}{AUDIO_PATH}"))
        .header("content-type", AUDIO_CONTENT_TYPE)
        .header("x-aci-provider", "{}")
        .header("x-aci-provider", "{}")
        .body(audio_body("file"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = client
        .post(format!("{proxy}{AUDIO_PATH}"))
        .header("content-type", AUDIO_CONTENT_TYPE)
        .header("connection", "x-aci-provider")
        .body(audio_body("file"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    Arc::make_mut(&mut state.trusted.lock().unwrap().current.report)
        .service_capabilities
        .supported_multipart_constraint_endpoints
        .clear();
    let response = client
        .post(format!("{proxy}{AUDIO_PATH}"))
        .header("content-type", AUDIO_CONTENT_TYPE)
        .body(audio_body("file"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(response
        .text()
        .await
        .unwrap()
        .contains("does not advertise multipart"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn multipart_preserves_bytes_and_audits_effective_header_pins_with_local_policy_on_or_off() {
    let session_id = crate::aci::digest::sha256_bare_hex(&vector_session_bytes());
    let body = audio_body("file");
    let receipt = receipt_for_bodies(AUDIO_PATH, &body, RESPONSE_BODY);
    for local_policy in [true, false] {
        for accepted in [session_id.clone(), "b".repeat(64)] {
            let upstream = with_receipt_routes(Router::new()
                .route(AUDIO_PATH, post({
                    let (accepted, body) = (accepted.clone(), body.clone());
                    move |headers: HeaderMap, received: Bytes| {
                        let (accepted, body) = (accepted.clone(), body.clone());
                        async move {
                            assert_eq!(received, body);
                            let carrier = header_str(&headers, "x-aci-provider").unwrap();
                            assert!(carrier.is_ascii());
                            let carrier: Value = serde_json::from_str(carrier).unwrap();
                            assert_eq!(carrier, json!({"order": ["café 🎙"], "aci_verified": true, "aci_session_ids": [accepted]}));
                            ([("x-receipt-id", "rcpt-0001")], RESPONSE_BODY)
                        }
                    }
                })), receipt.clone());
            let (tx, mut rx) = mpsc::unbounded_channel();
            let mut state = state_over(spawn_server(upstream).await, tx);
            if local_policy {
                let inner = Arc::get_mut(&mut state).unwrap();
                inner.enforce_verified = true;
                inner.fixed_pins = vec![accepted.clone()];
            }
            enable_multipart(&state);
            let proxy = spawn_server(build_proxy_router(state.clone())).await;
            let caller_pins = if local_policy {
                vec![accepted.clone(), "c".repeat(64)]
            } else {
                vec![accepted.clone()]
            };
            let response = reqwest::Client::new()
                .post(format!("{proxy}{AUDIO_PATH}"))
                .header("content-type", AUDIO_CONTENT_TYPE)
                .header(
                    "x-aci-provider",
                    json!({"order": ["café 🎙"], "aci_session_ids": caller_pins})
                        .to_string()
                        .replace("café 🎙", r"caf\u00e9 \ud83c\udf99"),
                )
                .body(body.clone())
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.bytes().await.unwrap().as_ref(), RESPONSE_BODY);
            let _pending = rx.recv().await.unwrap();
            let audited = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                audited.verified,
                Some(accepted == session_id),
                "{}",
                audited.detail
            );
            let recorded = state.recorded.lock().unwrap();
            let exchange = recorded.back().unwrap();
            assert_eq!(exchange.pinned_sessions, vec![accepted]);
            assert_eq!(exchange.request.sha256, BodyDigest::of(&body).sha256);
            assert!(exchange.requires_verified);
            assert_eq!(exchange.local_policy_applied, local_policy);
        }
    }
}

#[tokio::test]
async fn bridge_multipart_uses_managed_constraints() {
    use agent_bridge::{
        catalog::Catalog,
        proxy::{self as bridge, Session},
        tokens::{TokenSet, LOCAL_TOOLS_AGENT},
    };

    let session_id = crate::aci::digest::sha256_bare_hex(&vector_session_bytes());
    let body = audio_body("file");
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = with_receipt_routes(
        Router::new().route(
            AUDIO_PATH,
            post({
                let (calls, body, session_id) = (calls.clone(), body.clone(), session_id.clone());
                move |headers: HeaderMap, received: Bytes| {
                    let (calls, body, session_id) =
                        (calls.clone(), body.clone(), session_id.clone());
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(received, body);
                        assert_eq!(
                            header_str(&headers, "content-type"),
                            Some(AUDIO_CONTENT_TYPE)
                        );
                        assert_eq!(
                            header_str(&headers, "authorization"),
                            Some("Bearer test-key")
                        );
                        let provider: Value =
                            serde_json::from_str(header_str(&headers, "x-aci-provider").unwrap())
                                .unwrap();
                        assert_eq!(
                            provider,
                            json!({"aci_verified": true, "aci_session_ids": [session_id]})
                        );
                        ([("x-receipt-id", "rcpt-0001")], RESPONSE_BODY)
                    }
                }
            }),
        ),
        receipt_for_bodies(AUDIO_PATH, &body, RESPONSE_BODY),
    );
    let (tx, mut outcomes) = mpsc::unbounded_channel();
    let mut verifier = state_over(spawn_server(upstream).await, tx);
    let inner = Arc::get_mut(&mut verifier).unwrap();
    inner.enforce_verified = true;
    inner.fixed_pins = vec![session_id.clone()];
    enable_multipart(&verifier);

    let (events, _events) = mpsc::channel(8);
    let local = bridge::ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let mut tokens = TokenSet::default();
    tokens.insert("local-token".into(), LOCAL_TOOLS_AGENT.into());
    local.set_tokens(tokens);
    local.set_api_key(Some("test-key".into()));
    local.publish(Session {
        generation: 1,
        epoch: 1,
        session_id: Some("bridge-session".into()),
        service: Some(verifier.clone()),
        verified: true,
        catalog: Some(
            Catalog::from_remote(
                &json!({"data": [{
                    "id": "m", "input_modalities": ["audio"], "output_modalities": ["transcription"]
                }]}),
                1,
            )
            .unwrap(),
        ),
    });
    let base = spawn_server(bridge::router(local)).await;
    let response = reqwest::Client::new()
        .post(format!("{base}{AUDIO_PATH}"))
        .bearer_auth("local-token")
        .header("content-type", AUDIO_CONTENT_TYPE)
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-receipt-id"], "rcpt-0001");
    assert_eq!(response.bytes().await.unwrap().as_ref(), RESPONSE_BODY);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let _pending = outcomes.recv().await.unwrap();
    let audited = tokio::time::timeout(std::time::Duration::from_secs(5), outcomes.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(audited.verified, Some(true), "{}", audited.detail);
    let context = audited.context.as_ref().unwrap();
    assert_eq!(context.agent, LOCAL_TOOLS_AGENT);
    assert_eq!(context.model.as_deref(), Some("m"));
    let recorded = verifier.recorded.lock().unwrap();
    let exchange = recorded.back().unwrap();
    assert_eq!(exchange.pinned_sessions, vec![session_id.clone()]);
    assert_eq!(exchange.request.sha256, BodyDigest::of(&body).sha256);
    assert!(exchange.requires_verified);
    assert!(exchange.local_policy_applied);
    verifier.shutdown.cancel();
}

#[tokio::test]
async fn bridge_embeddings_are_scoped_audited_and_counted_with_a_gzip_capable_gateway() {
    use agent_bridge::{
        proxy::{self as bridge, Session},
        tokens::{TokenSet, LOCAL_TOOLS_AGENT},
    };

    const PATH: &str = "/v1/embeddings";
    const REQUEST: &[u8] = br#"{"model":"embed","input":"hello"}"#;
    const RESPONSE: &[u8] = br#"{"object":"list","data":[{"embedding":[0.5]}],"model":"embed","usage":{"prompt_tokens":3,"total_tokens":3,"cost":0.002}}"#;
    // RESPONSE encoded by gzip with mtime=0.
    const GZIP_RESPONSE: &[u8] = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff\x4d\x8c\x31\x0a\x80\x30\x10\x04\xff\xb2\x75\x90\xa0\xd8\xdc\x57\x44\x24\x9a\x43\xd4\xc4\x13\x73\x56\x21\x7f\x37\x58\x59\
        \xee\xcc\xb0\x19\x32\xef\xbc\x28\x08\x61\x4b\x0a\x03\xef\xd4\x81\x86\x0c\x8e\x33\x7b\xbf\x9d\x6b\x5d\xb6\xe9\xc7\x32\x1a\x44\xf1\x1c\x6a\xfb\xb9\x1a\x3f\xc9\xad\
        \x0c\xca\xb8\x6e\x89\x97\x4e\x2a\x07\x9f\x09\xd4\x19\xa8\xa8\x0b\x7f\xb0\x48\xfd\x27\xdb\x58\xdb\x96\xf2\x02\xb3\xe3\xcc\xba\x78\x00\x00\x00";
    let session_id = crate::aci::digest::sha256_bare_hex(&vector_session_bytes());
    let sent = serde_json::to_vec(&json!({
        "model": "embed", "input": "hello",
        "provider": {"aci_verified": true, "aci_session_ids": [session_id]},
    }))
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({"data": [{"id": "chat"}]})) }),
        )
        .route(
            "/v1/embeddings/models",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer test-key");
                Json(json!({"data": [{"id": "embed", "output_modalities": ["embeddings"]}]}))
            }),
        )
        .route(
            PATH,
            post({
                let (calls, sent) = (calls.clone(), sent.clone());
                move |headers: HeaderMap, body: Bytes| {
                    let (calls, sent) = (calls.clone(), sent.clone());
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        assert_eq!(headers["authorization"], "Bearer test-key");
                        assert_eq!(body.as_ref(), sent);
                        let response = Response::builder()
                            .header("content-type", "application/json")
                            .header("x-receipt-id", "rcpt-0001");
                        if header_str(&headers, "accept-encoding") == Some("gzip") {
                            response
                                .header("content-encoding", "gzip")
                                .body(Body::from(GZIP_RESPONSE))
                        } else {
                            assert_eq!(headers["accept-encoding"], "identity");
                            response.body(Body::from(RESPONSE))
                        }
                        .unwrap()
                    }
                }
            }),
        );
    let upstream = with_receipt_routes(upstream, receipt_for_bodies(PATH, &sent, RESPONSE));
    let (events, mut received) = mpsc::channel(16);
    let (tx, _) = mpsc::unbounded_channel();
    let mut verifier = state_over(spawn_server(upstream).await, tx);
    let inner = Arc::get_mut(&mut verifier).unwrap();
    inner.enforce_verified = true;
    inner.fixed_pins = vec![session_id];
    inner.reporter = managed_reporter(events.clone());
    let local = bridge::ProxyState::new(events, Duration::ZERO).unwrap();
    let mut tokens = TokenSet::default();
    tokens.insert("local-token".into(), LOCAL_TOOLS_AGENT.into());
    tokens.insert("opencode-token".into(), "opencode".into());
    local.set_tokens(tokens);
    local.set_api_key(Some("test-key".into()));
    let base = spawn_server(bridge::router(local.clone())).await;
    let client = reqwest::Client::new();
    let send = |token: &str, body: &'static [u8]| {
        client
            .post(format!("{base}{PATH}"))
            .bearer_auth(token)
            .header("accept-encoding", "gzip")
            .header("content-type", "application/json")
            .body(body)
            .send()
    };
    assert_eq!(
        send("local-token", REQUEST).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let session = Session {
        generation: 1,
        epoch: 1,
        session_id: Some("bridge-session".into()),
        service: Some(verifier.clone()),
        ..Session::default()
    };
    local.publish(session.clone());
    let catalog = local.fetch_catalog(1, 1).await.unwrap();
    local.publish(Session {
        verified: true,
        catalog: Some(catalog),
        ..session
    });
    assert_eq!(
        send("opencode-token", REQUEST).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send("local-token", br#"{"model":"chat","input":"hello"}"#)
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let response = send("local-token", REQUEST).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-receipt-id"], "rcpt-0001");
    assert_eq!(response.bytes().await.unwrap().as_ref(), RESPONSE);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let (usage, audited) = tokio::time::timeout(Duration::from_secs(5), async {
        let mut usage = None;
        let mut audited = None;
        while usage.is_none() || audited.is_none() {
            let event = received.recv().await.unwrap();
            if event.verified.is_some() {
                audited = Some(event);
            } else if event.input_tokens.is_some() {
                usage = Some(event);
            }
        }
        (usage.unwrap(), audited.unwrap())
    })
    .await
    .unwrap();
    assert_eq!(audited.verified, Some(true), "{}", audited.detail);
    assert_eq!(usage.request_id, audited.request_id);
    assert_eq!(usage.receipt_id.as_deref(), Some("rcpt-0001"));
    assert_eq!(usage.agent.as_deref(), Some(LOCAL_TOOLS_AGENT));
    assert_eq!(usage.model.as_deref(), Some("embed"));
    assert_eq!(usage.path, PATH);
    assert_eq!(usage.input_tokens, Some(3));
    assert_eq!(usage.cost_usd, Some(0.002));
    verifier.shutdown.cancel();
}
