//! The OHTTP E2EE (v3) gateway at `/.well-known/ohttp-gateway`
//! (`spec/ohttp-e2ee.md`). It decrypts a sealed Binary HTTP request, serves it
//! through the API router in-process, and seals the response back. A relay
//! that holds the API key gets the sealed response as an event stream (§5).

use std::io;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures_util::{FutureExt, Stream, StreamExt};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use serde_json::{json, Value};
use tower::ServiceExt as _;

use aci_ohttp::{
    inner_request, open_chunked, replay_id, sealed_chunks, sealed_pieces, sealed_whole,
    single_value, OpenError, Piece, CHUNKED_REQUEST, CHUNKED_RESPONSE, KEYS, OHTTP_GATEWAY_PATH,
    REQUEST, RESPONSE,
};

use super::backend::generate_request_id;
use super::rejected_body::discard_before_reply;
use super::util::request_host_domain;
use super::{is_inference_route, stamp_aci_headers, AppState, RequestId, MAX_REQUEST_BODY_BYTES};
use crate::aci::ohttp::{OhttpGatewayKey, OHTTP_REQUEST_HEADER_LEN};
use crate::aggregator::service::{AciService, OhttpDateOutsideWindow};
use crate::endpoint::Endpoint;
use crate::middleware::errors::{error_response, error_type, replay_detected, Surface};
use crate::middleware::sse::{body_usage, cumulative_usage, source_usage};
use crate::middleware::{
    apply_request_id_header, audio, image_edits, Middleware, Relay, SeenRequest,
};
use crate::sse::DecodedStream;
use crate::sse_protocol::SseProtocol;

const PROBLEM_JSON: &str = "application/problem+json";
const EVENT_STREAM: &str = "text/event-stream";

/// The relay headers of a relay that holds the API key (§5.1).
const E2EE_MODEL: HeaderName = HeaderName::from_static("e2ee-model");
const E2EE_PATH: HeaderName = HeaderName::from_static("e2ee-path");
/// The inference endpoints a relay's API key reaches (§3.3).
const RELAY_PATHS: [&str; 11] = [
    "/v1/chat/completions",
    "/v1/completions",
    "/v1/responses",
    "/v1/messages",
    "/v1/systemone",
    "/v1/embeddings",
    "/v1/rerank",
    "/v1/images/generations",
    "/v1/images/edits",
    "/v1/audio/speech",
    "/v1/audio/transcriptions",
];
/// How long a relay's event stream stays silent before a keep-alive (§5.2).
const RELAY_KEEP_ALIVE: Duration = Duration::from_secs(15);

/// Cap on a sealed request: the largest body any endpoint accepts (the JSON
/// limit) plus sealing overhead, so each endpoint's own limit applies after
/// decryption exactly as in plaintext.
const MAX_SEALED_REQUEST_BYTES: usize = MAX_REQUEST_BODY_BYTES
    // Chunk framing (a varint length and a 16-byte tag per chunk), for chunks
    // down to ~320 bytes, plus the OHTTP header, encapsulated key, and the
    // Binary HTTP control data and header section.
    + MAX_REQUEST_BODY_BYTES / 16
    + 64 * 1024;
const _: () = assert!(
    MAX_REQUEST_BODY_BYTES >= image_edits::MAX_BODY_BYTES
        && MAX_REQUEST_BODY_BYTES >= audio::MAX_BODY_BYTES
);

/// What the gateway leaves on a decrypted request for its endpoint.
#[derive(Clone, Default)]
pub(super) struct SealedRequest {
    /// The record the pre-consult shares, for an inference request with the
    /// middleware.
    pub(super) seen: Option<SeenRequest>,
    /// The relay that holds the API key (§5), for a relay's request.
    pub(super) relay: Option<Relay>,
}

/// The gateway: its key, and the API router that serves decrypted requests.
struct OhttpGateway {
    service: Arc<AciService>,
    middleware: Option<Arc<Middleware>>,
    /// The API router for decrypted requests, built with `AppState::sealed`.
    api: Router,
    server: ohttp::Server,
    request_header: [u8; OHTTP_REQUEST_HEADER_LEN],
    key_list: Bytes,
}

/// The gateway route for `key`, serving decrypted requests through `api`.
pub(super) fn router(key: &OhttpGatewayKey, state: &AppState, api: Router) -> Router<AppState> {
    let shared = OhttpGateway {
        service: state.service.clone(),
        middleware: state.middleware.clone(),
        api,
        server: key.server(),
        request_header: key.request_header(),
        key_list: key.key_list().into(),
    };
    Router::new()
        .route(OHTTP_GATEWAY_PATH, get(key_configs).post(gateway))
        .with_state(Arc::new(shared))
}

/// `GET`: the `application/ohttp-keys` list (RFC 9458 §3.2).
async fn key_configs(State(gateway): State<Arc<OhttpGateway>>) -> Response {
    ([(header::CONTENT_TYPE, KEYS)], gateway.key_list.clone()).into_response()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Chunked,
    Whole,
}

/// `POST`: one sealed request.
async fn gateway(
    State(gateway): State<Arc<OhttpGateway>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(form) = request_form(&headers) else {
        let refusal = StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
        return discard_before_reply(&headers, body, MAX_REQUEST_BODY_BYTES, refusal).await;
    };
    // An outer credential makes this a relay's request (§5.1), which only the
    // chunked form can answer with its event stream.
    let relayed = if headers.contains_key(header::AUTHORIZATION) {
        if form == Form::Whole {
            let refusal = StatusCode::BAD_REQUEST.into_response();
            return discard_before_reply(&headers, body, MAX_REQUEST_BODY_BYTES, refusal).await;
        }
        Some(Relayed::from_headers(&headers))
    } else {
        None
    };
    let sealed = match Limited::new(body, MAX_SEALED_REQUEST_BYTES).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(err) if err.is::<LengthLimitError>() => {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response()
        }
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    if sealed.len() < OHTTP_REQUEST_HEADER_LEN {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if sealed[..OHTTP_REQUEST_HEADER_LEN] != gateway.request_header {
        return ohttp_key_problem();
    }
    let host = request_host_domain(&headers);
    match form {
        Form::Chunked => serve_chunked(gateway, host, sealed, relayed).await,
        Form::Whole => serve_whole(gateway, host, sealed),
    }
}

/// A request from a relay that holds the API key (§5).
struct Relayed {
    /// The id the service gives the request, reported on the first event.
    request_id: String,
    /// `None` unless `Authorization` and each relay header came exactly once.
    credential: Option<RelayCredential>,
}

struct RelayCredential {
    authorization: HeaderValue,
    path: HeaderValue,
    /// Carries `E2EE-Model` to the endpoint, and a failure back.
    relay: Relay,
}

impl Relayed {
    fn from_headers(headers: &HeaderMap) -> Self {
        let request_id = generate_request_id();
        let credential = match (
            single_value(headers, header::AUTHORIZATION),
            single_value(headers, E2EE_MODEL),
            single_value(headers, E2EE_PATH),
        ) {
            (Some(authorization), Some(model), Some(path)) => Some(RelayCredential {
                authorization: authorization.clone(),
                path: path.clone(),
                relay: Relay::new(model.clone()),
            }),
            _ => None,
        };
        Self {
            request_id,
            credential,
        }
    }
}

fn request_form(headers: &HeaderMap) -> Option<Form> {
    match media_type(headers)?.essence_str() {
        CHUNKED_REQUEST => Some(Form::Chunked),
        REQUEST => Some(Form::Whole),
        _ => None,
    }
}

/// An RFC 9458 problem of `problem_type`, an IANA HTTP problem type name.
fn problem(problem_type: &str, title: &str) -> Response {
    let body = json!({
        "type": format!("https://iana.org/assignments/http-problem-types#{problem_type}"),
        "title": title,
    });
    (
        StatusCode::BAD_REQUEST,
        [(header::CONTENT_TYPE, PROBLEM_JSON)],
        body.to_string(),
    )
        .into_response()
}

/// The `ohttp-key` problem: the request is not sealed to the gateway key.
fn ohttp_key_problem() -> Response {
    problem("ohttp-key", "key not accepted")
}

async fn serve_chunked(
    gateway: Arc<OhttpGateway>,
    host: Option<String>,
    sealed: Bytes,
    relayed: Option<Relayed>,
) -> Response {
    let (plain, sealer) = match open_chunked(gateway.server.clone(), &sealed).await {
        Ok(opened) => opened,
        Err(OpenError::Key) => return ohttp_key_problem(),
        Err(OpenError::Response) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let replay_id = replay_id(&sealed);
    if let Some(relayed) = relayed {
        let request_id = relayed.request_id.clone();
        let credential = relayed.credential.as_ref();
        let relay = credential.map(|credential| credential.relay.clone());
        // The endpoint's protocol says where its response carries `usage`.
        let protocol = credential
            .and_then(|credential| credential.path.to_str().ok())
            .map(|path| SseProtocol::from(Endpoint::from_path(path)));
        let response = async move {
            gateway
                .open(host.as_deref(), plain, replay_id, Some(&relayed))
                .await
        };
        return (
            [
                (header::CONTENT_TYPE, EVENT_STREAM),
                (header::CACHE_CONTROL, "no-cache"),
                (HeaderName::from_static("x-accel-buffering"), "no"),
            ],
            Body::from_stream(relay_events(
                sealed_pieces(sealer, response),
                request_id,
                relay,
                protocol,
            )),
        )
            .into_response();
    }
    let response = async move { gateway.open(host.as_deref(), plain, replay_id, None).await };
    (
        [
            (header::CONTENT_TYPE, CHUNKED_RESPONSE),
            (HeaderName::from_static("incremental"), "?1"),
            // Like the gateway's other streams: tells buffering reverse proxies not to.
            (HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Body::from_stream(sealed_chunks(sealer, response)),
    )
        .into_response()
}

fn serve_whole(gateway: Arc<OhttpGateway>, host: Option<String>, sealed: Bytes) -> Response {
    let Ok((plain, sealer)) = gateway.server.decapsulate(&sealed) else {
        return ohttp_key_problem();
    };
    let replay_id = replay_id(&sealed);
    let response = async move { gateway.open(host.as_deref(), plain, replay_id, None).await };
    (
        [(header::CONTENT_TYPE, RESPONSE)],
        Body::from_stream(sealed_whole(sealer, response)),
    )
        .into_response()
}

/// The event stream of a relay that holds the API key (§5.2): one event per
/// sealed chunk, the first prefixed with the nonce and carrying the status
/// and request id, each carrying the usage and error once known.
fn relay_events(
    pieces: impl Stream<Item = io::Result<Piece>> + Send + 'static,
    request_id: String,
    relay: Option<Relay>,
    protocol: Option<SseProtocol>,
) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
    async_stream::try_stream! {
        let mut pieces = std::pin::pin!(pieces);
        let mut nonce = Bytes::new();
        let mut status = None;
        let mut reader = None;
        let mut usage = None;
        // A JSON body's protocol, to read its usage once complete.
        let mut json_protocol = None;
        // For an error response, whether it is an RFC 9457 problem.
        let mut problem = None;
        // The body, kept while either of those needs it.
        let mut body = Vec::new();
        let mut error = None;
        loop {
            let piece = match tokio::time::timeout(RELAY_KEEP_ALIVE, pieces.next()).await {
                Err(_) => {
                    yield Bytes::from_static(b": keep-alive\n\n");
                    continue;
                }
                Ok(None) => break,
                Ok(Some(piece)) => piece?,
            };
            let (chunk, last) = match piece {
                Piece::Nonce(bytes) => {
                    nonce = bytes;
                    continue;
                }
                Piece::Head(head, headers) => {
                    status = Some(head);
                    if head.is_success() {
                        // Usage the service takes from the request, such as speech characters.
                        usage = relay.as_ref().and_then(Relay::request_usage);
                    }
                    let media_type = media_type(&headers);
                    let essence = media_type.as_ref().map(mime::Mime::essence_str);
                    reader = protocol
                        .filter(|_| essence == Some(EVENT_STREAM))
                        .map(UsageReader::new);
                    json_protocol = protocol.filter(|_| essence == Some("application/json"));
                    if head.is_client_error() || head.is_server_error() {
                        problem = Some(essence == Some(PROBLEM_JSON));
                    }
                    continue;
                }
                Piece::Content(data) => {
                    if json_protocol.is_some() || problem.is_some() {
                        body.push(data.clone());
                    }
                    if let Some(latest) = reader.as_mut().and_then(|reader| reader.read(data)) {
                        usage = Some(latest);
                    }
                    continue;
                }
                Piece::End => {
                    let body = std::mem::take(&mut body);
                    if let Some(latest) = reader.take().and_then(UsageReader::finish).or_else(|| {
                        json_protocol.and_then(|protocol| body_usage(Frames::new(&body), protocol))
                    }) {
                        usage = Some(latest);
                    }
                    error = problem.and_then(|problem| error_class(Frames::new(&body), problem));
                    continue;
                }
                Piece::Chunk(bytes) => (bytes, false),
                Piece::Final(bytes) => (bytes, true),
            };
            let mut wire = std::mem::take(&mut nonce).to_vec();
            wire.extend_from_slice(&chunk);
            let mut event = serde_json::Map::new();
            event.insert("chunk".into(), BASE64.encode(wire).into());
            if let Some(status) = status.take() {
                event.insert("status".into(), status.as_u16().into());
                event.insert("request_id".into(), request_id.clone().into());
            }
            if let Some(usage) = &usage {
                event.insert("usage".into(), usage.clone());
            }
            // An error response's own error, else a failure inside a success.
            if let Some(error) = error.clone().or_else(|| relay.as_ref().and_then(Relay::error)) {
                event.insert("error".into(), error);
            }
            if last {
                event.insert("final".into(), true.into());
            }
            yield Bytes::from(format!("data: {}\n\n", Value::Object(event)));
        }
    }
}

/// Reads the cumulative usage the inner response's events report to its
/// client (§5.2).
struct UsageReader {
    input: tokio::sync::mpsc::UnboundedSender<Bytes>,
    events: Box<DecodedStream>,
    protocol: SseProtocol,
    /// A Messages stream's `message_start` usage.
    start: Option<Value>,
}

impl UsageReader {
    fn new(protocol: SseProtocol) -> Self {
        let (input, mut received) = tokio::sync::mpsc::unbounded_channel();
        let source = futures_util::stream::poll_fn(move |cx| {
            received.poll_recv(cx).map(|bytes| bytes.map(Ok))
        });
        Self {
            input,
            events: Box::new(DecodedStream::new(Box::pin(source), None)),
            protocol,
            start: None,
        }
    }

    /// Read more of the body: the latest usage it reports, if any.
    fn read(&mut self, data: Bytes) -> Option<Value> {
        self.input.send(data).ok()?;
        latest_usage(&mut self.events, self.protocol, &mut self.start)
    }

    /// The body is complete: the latest usage it reports, if any.
    fn finish(mut self) -> Option<Value> {
        drop(self.input);
        latest_usage(&mut self.events, self.protocol, &mut self.start)
    }
}

/// The cumulative usage after the events decoded from the input so far.
fn latest_usage(
    events: &mut DecodedStream,
    protocol: SseProtocol,
    start: &mut Option<Value>,
) -> Option<Value> {
    let mut usage = None;
    while let Some(Some(Ok(record))) = events.next().now_or_never() {
        let Some(body) = record.json() else { continue };
        if let Some(found) = source_usage(body, protocol) {
            usage = Some(cumulative_usage(start, body, found, protocol));
        }
    }
    usage
}

/// Reads a body's frames in order, without joining them.
struct Frames<'a> {
    rest: std::slice::Iter<'a, Bytes>,
    current: &'a [u8],
}

impl<'a> Frames<'a> {
    fn new(frames: &'a [Bytes]) -> Self {
        Self {
            rest: frames.iter(),
            current: &[],
        }
    }
}

impl io::Read for Frames<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.current.is_empty() {
            let Some(frame) = self.rest.next() else {
                return Ok(0);
            };
            self.current = frame;
        }
        io::Read::read(&mut self.current, buf)
    }
}

fn media_type(headers: &HeaderMap) -> Option<mime::Mime> {
    headers
        .get(header::CONTENT_TYPE)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// `{type, code}` of an error response: its ACI §10 error, or the type of its
/// RFC 9457 problem.
fn error_class(body: impl io::Read, problem: bool) -> Option<Value> {
    let document: Value = serde_json::from_reader(body).ok()?;
    let (error_type, code) = if problem {
        (document.get("type")?, &Value::Null)
    } else {
        let error = document.get("error")?;
        (
            error.get("type")?,
            error.get("code").unwrap_or(&Value::Null),
        )
    };
    error_type
        .is_string()
        .then(|| json!({ "type": error_type, "code": code }))
}

impl OhttpGateway {
    /// Check the decrypted request, claim it once, and serve it through the
    /// API. Every refusal here is a sealed response. With the middleware, an
    /// inference request is recorded as seen by its pre-consult, and any
    /// other request here before it is served (spec §6).
    async fn open(
        &self,
        host: Option<&str>,
        plain: Vec<u8>,
        replay_id: [u8; 32],
        relayed: Option<&Relayed>,
    ) -> Response {
        // A relay's request keeps the id its event stream reports.
        let request_id =
            relayed.map_or_else(generate_request_id, |relayed| relayed.request_id.clone());
        let parsed = inner_request(&plain, host);
        // The request owns a copy of the body; free the plaintext before serving it.
        drop(plain);
        let (mut request, date) = match parsed {
            Ok((request, date)) => (request.map(Body::from), date),
            Err(message) => {
                return self.sealed_error(&request_id, 400, "e2ee_invalid_request", message)
            }
        };
        let expires_at = match self.service.check_ohttp_date(date) {
            Ok(expires_at) => expires_at,
            Err(err) => return self.date_problem(&request_id, err),
        };
        if !self.service.claim_ohttp_replay(replay_id, expires_at) {
            return self.replay_refusal(&request_id);
        }
        let mut sealed = SealedRequest::default();
        // After this replica's record, so one sealed request cannot be probed
        // here with different relay headers.
        if let Some(relayed) = relayed {
            match self.admit_relayed(&mut request, relayed) {
                Ok(relay) => sealed.relay = Some(relay),
                Err(refusal) => return refusal,
            }
        }
        if let Some(middleware) = &self.middleware {
            let seen = SeenRequest {
                id: hex::encode(replay_id),
                expires_at,
            };
            if is_inference_route(request.method(), request.uri().path()) {
                sealed.seen = Some(seen);
            } else {
                match middleware.record_seen_request(&seen).await {
                    Ok(true) => {}
                    Ok(false) => return self.replay_refusal(&request_id),
                    Err(err) => {
                        tracing::error!(error = %err, "recording the request as seen with the control plane failed");
                        return self.sealed_error(
                            &request_id,
                            503,
                            error_type(Surface::Openai, 503),
                            "control plane unavailable",
                        );
                    }
                }
            }
        }
        request.extensions_mut().insert(sealed);
        match self.api.clone().oneshot(request).await {
            Ok(response) => response,
            Err(infallible) => match infallible {},
        }
    }

    /// Check a relay's request against its outer headers (§5.1) and give it
    /// the relay's credential. The endpoint checks the model, against the
    /// field it routes on.
    fn admit_relayed(
        &self,
        request: &mut Request<Body>,
        relayed: &Relayed,
    ) -> Result<Relay, Response> {
        let Some(credential) = &relayed.credential else {
            return Err(self.sealed_error(
                &relayed.request_id,
                400,
                "e2ee_credential_conflict",
                "an outer Authorization needs one E2EE-Model and one E2EE-Path",
            ));
        };
        if request.headers().contains_key(header::AUTHORIZATION) {
            return Err(self.sealed_error(
                &relayed.request_id,
                400,
                "e2ee_credential_conflict",
                "the request carries both an outer and a sealed Authorization",
            ));
        }
        let uri = request.uri();
        if request.method() != Method::POST
            || uri.query().is_some()
            || !RELAY_PATHS.contains(&uri.path())
        {
            return Err(self.sealed_error(
                &relayed.request_id,
                403,
                "e2ee_endpoint_not_allowed",
                "a relay's API key reaches only the inference endpoints",
            ));
        }
        if credential.path.as_bytes() != uri.path().as_bytes() {
            return Err(self.sealed_error(
                &relayed.request_id,
                400,
                "e2ee_relay_header_mismatch",
                "E2EE-Path differs from the sealed request's path",
            ));
        }
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, credential.authorization.clone());
        // The id the relay's event stream reports names the API response too.
        request
            .extensions_mut()
            .insert(RequestId(relayed.request_id.clone()));
        Ok(credential.relay.clone())
    }

    fn sealed_error(
        &self,
        request_id: &str,
        status: u16,
        error_type: &str,
        message: &str,
    ) -> Response {
        let response = error_response(Surface::Openai, status, error_type, message, None);
        self.refusal(request_id, response, message)
    }

    /// Give a refusal the gateway builds itself the API's ACI headers and the
    /// request id, and log it under that id.
    fn refusal(&self, request_id: &str, mut response: Response, reason: &str) -> Response {
        tracing::info!(
            request_id = %request_id,
            status = response.status().as_u16(),
            reason,
            "sealed request refused"
        );
        stamp_aci_headers(&self.service, response.headers_mut());
        apply_request_id_header(&mut response, OHTTP_GATEWAY_PATH, request_id);
        response
    }

    fn replay_refusal(&self, request_id: &str) -> Response {
        self.refusal(
            request_id,
            replay_detected(),
            "this sealed request was already accepted",
        )
    }

    /// The RFC 9458 `date` problem, with the service's `Date`.
    fn date_problem(&self, request_id: &str, err: OhttpDateOutsideWindow) -> Response {
        let now = httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(err.now));
        let response = (
            [(header::DATE, now)],
            problem("date", "date field value outside of acceptable range"),
        )
            .into_response();
        self.refusal(
            request_id,
            response,
            "sealed Date missing or outside the window",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_messages_stream_reports_its_cumulative_usage() {
        let mut reader = UsageReader::new(SseProtocol::AnthropicMessages);
        let start = "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":7,\"output_tokens\":1}}}\n\n";
        let delta = "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":5}}\n\n";
        assert_eq!(
            reader.read(Bytes::from_static(start.as_bytes())),
            Some(json!({"input_tokens": 7, "output_tokens": 1}))
        );
        // The delta's output tokens complete the start's input tokens.
        assert_eq!(
            reader.read(Bytes::from_static(delta.as_bytes())),
            Some(json!({"input_tokens": 7, "output_tokens": 5}))
        );
    }

    #[test]
    fn a_json_body_reports_its_usage_across_frames() {
        let frames = [
            Bytes::from_static(b"{\"data\":[[0.5]],\"us"),
            Bytes::from_static(b"age\":{\"total_tokens\":2}}"),
        ];
        assert_eq!(
            body_usage(Frames::new(&frames), SseProtocol::OpenaiChat),
            Some(json!({"total_tokens": 2}))
        );
    }
}
