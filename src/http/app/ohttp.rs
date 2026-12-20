//! The OHTTP E2EE (v3) gateway at `/.well-known/ohttp-gateway`
//! (`spec/ohttp-e2ee.md`). It decrypts a sealed Binary HTTP request, serves it
//! through the API router in-process, and seals the response back. A relay
//! that holds the API key gets the sealed response as an event stream (§5).

use std::future::Future;
use std::io::{self, Cursor};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, UNIX_EPOCH};

use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, Version},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures_util::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use futures_util::{FutureExt, Stream, StreamExt, TryStreamExt};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt as _;
use tower_http::cors::CorsLayer;

use super::backend::generate_request_id;
use super::rejected_body::discard_before_reply;
use super::util::{has_e2ee_headers, normalize_host_domain, request_host_domain};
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

/// Where the gateway serves requests and its key configurations (RFC 9540).
pub const OHTTP_GATEWAY_PATH: &str = "/.well-known/ohttp-gateway";

const CHUNKED_REQUEST: &str = "message/ohttp-chunked-req";
const CHUNKED_RESPONSE: &str = "message/ohttp-chunked-res";
const REQUEST: &str = "message/ohttp-req";
const RESPONSE: &str = "message/ohttp-res";
const KEYS: &str = "application/ohttp-keys";
const PROBLEM_JSON: &str = "application/problem+json";
const PROBLEM_OHTTP_KEY: &str = "https://iana.org/assignments/http-problem-types#ohttp-key";
const PROBLEM_DATE: &str = "https://iana.org/assignments/http-problem-types#date";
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

/// Cap on a sealed request: the largest body any endpoint accepts (image
/// edits) plus sealing overhead, so each endpoint's own limit applies after
/// decryption exactly as in plaintext.
const MAX_SEALED_REQUEST_BYTES: usize = image_edits::MAX_BODY_BYTES
    // Chunk framing (a varint length and a 16-byte tag per chunk), for chunks
    // down to ~320 bytes, plus the OHTTP header, encapsulated key, and the
    // Binary HTTP control data and header section.
    + image_edits::MAX_BODY_BYTES / 16
    + 64 * 1024;
const _: () = assert!(
    image_edits::MAX_BODY_BYTES >= MAX_REQUEST_BODY_BYTES
        && image_edits::MAX_BODY_BYTES >= audio::MAX_BODY_BYTES
);

/// Fields that describe one connection, not the message (RFC 9110 §7.6.1).
const CONNECTION_FIELDS: [&str; 6] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "transfer-encoding",
    "upgrade",
];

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
    enc_len: usize,
    key_list: Bytes,
}

/// The gateway route for `key`, serving decrypted requests through `api`, with
/// the same CORS and ACI headers as the API.
pub(super) fn router(key: &OhttpGatewayKey, state: &AppState, api: Router) -> Router {
    // RFC 9458 §3.2: each configuration behind a 2-byte length.
    let config = key.encoded_config();
    let length = u16::try_from(config.len()).expect("an OHTTP key configuration fits u16");
    let mut key_list = length.to_be_bytes().to_vec();
    key_list.extend_from_slice(config);
    let shared = OhttpGateway {
        service: state.service.clone(),
        middleware: state.middleware.clone(),
        api,
        server: key.server(),
        request_header: key.request_header(),
        enc_len: key.enc_len(),
        key_list: key_list.into(),
    };
    Router::new()
        .route(OHTTP_GATEWAY_PATH, get(key_configs).post(gateway))
        .with_state(Arc::new(shared))
        .layer(CorsLayer::permissive())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            super::aci_headers_middleware,
        ))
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
        let single = |name: HeaderName| {
            let mut values = headers.get_all(name).iter();
            match (values.next(), values.next()) {
                (Some(value), None) => Some(value.clone()),
                _ => None,
            }
        };
        let request_id = generate_request_id();
        let credential = match (
            single(header::AUTHORIZATION),
            single(E2EE_MODEL),
            single(E2EE_PATH),
        ) {
            (Some(authorization), Some(model), Some(path)) => Some(RelayCredential {
                authorization,
                path,
                relay: Relay::new(model),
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

/// The RFC 9458 `ohttp-key` problem: the request is not sealed to the gateway key.
fn ohttp_key_problem() -> Response {
    let body = json!({ "type": PROBLEM_OHTTP_KEY, "title": "key not accepted" });
    (
        StatusCode::BAD_REQUEST,
        [(header::CONTENT_TYPE, PROBLEM_JSON)],
        body.to_string(),
    )
        .into_response()
}

/// Replay id: SHA-256 of the key identifier and the request's HPKE `enc`.
fn replay_id(gateway: &OhttpGateway, sealed: &[u8]) -> [u8; 32] {
    let enc = &sealed[OHTTP_REQUEST_HEADER_LEN..OHTTP_REQUEST_HEADER_LEN + gateway.enc_len];
    let mut hash = Sha256::new();
    hash.update([sealed[0]]);
    hash.update(enc);
    hash.finalize().into()
}

async fn serve_chunked(
    gateway: Arc<OhttpGateway>,
    host: Option<String>,
    sealed: Bytes,
    relayed: Option<Relayed>,
) -> Response {
    let mut request = gateway.server.clone().decapsulate_stream(&sealed[..]);
    let mut plain = Vec::new();
    // Returns only after the final chunk, which runs to the end of the body,
    // authenticates.
    if request.read_to_end(&mut plain).await.is_err() {
        return ohttp_key_problem();
    }
    let sink = SharedBuf::default();
    let Ok(writer) = request.response(sink.clone()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let replay_id = replay_id(&gateway, &sealed);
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
                sealed_pieces(ChunkSealer { writer, sink }, response),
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
        Body::from_stream(sealed_chunks(ChunkSealer { writer, sink }, response)),
    )
        .into_response()
}

fn serve_whole(gateway: Arc<OhttpGateway>, host: Option<String>, sealed: Bytes) -> Response {
    let Ok((plain, sealer)) = gateway.server.decapsulate(&sealed) else {
        return ohttp_key_problem();
    };
    let replay_id = replay_id(&gateway, &sealed);
    let response = async move { gateway.open(host.as_deref(), plain, replay_id, None).await };
    (
        [(header::CONTENT_TYPE, RESPONSE)],
        Body::from_stream(sealed_whole(sealer, response)),
    )
        .into_response()
}

/// One step of sealing a chunked response.
enum Piece {
    /// The response nonce, sent before the inner response exists.
    Nonce(Bytes),
    /// The inner response's status and headers, sealed by the chunks that follow.
    Head(StatusCode, HeaderMap),
    /// Inner body content, sealed by the chunks that follow.
    Content(Bytes),
    /// The inner body is complete; the chunks that follow seal its end.
    End,
    /// One sealed chunk with its length prefix.
    Chunk(Bytes),
    /// The final chunk.
    Final(Bytes),
}

/// Seal the inner response as an indeterminate-length Binary HTTP message, as
/// it is produced. A failing inner body ends the pieces without the final
/// chunk, so the client rejects the response.
fn sealed_pieces(
    mut sealer: ChunkSealer,
    response: impl Future<Output = Response> + Send + 'static,
) -> impl Stream<Item = io::Result<Piece>> + Send + 'static {
    async_stream::try_stream! {
        yield Piece::Nonce(sealer.nonce().await?);
        let (parts, mut body) = response.await.into_parts();
        let head = response_head(parts.status, &parts.headers);
        yield Piece::Head(parts.status, parts.headers);
        for chunk in sealer.seal(&head).await? {
            yield Piece::Chunk(chunk);
        }
        let mut trailers = HeaderMap::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(io::Error::other)?;
            match frame.into_data() {
                Ok(data) if data.is_empty() => {}
                Ok(data) => {
                    let mut content = Vec::with_capacity(data.len() + 8);
                    put_varint(&mut content, data.len() as u64);
                    content.extend_from_slice(&data);
                    yield Piece::Content(data);
                    for chunk in sealer.seal(&content).await? {
                        yield Piece::Chunk(chunk);
                    }
                }
                Err(frame) => {
                    if let Ok(fields) = frame.into_trailers() {
                        trailers.extend(fields);
                    }
                }
            }
        }
        yield Piece::End;
        // Content terminator, then the trailer section.
        let mut tail = vec![0];
        put_fields(&mut tail, &trailers);
        put_varint(&mut tail, 0);
        for chunk in sealer.seal(&tail).await? {
            yield Piece::Chunk(chunk);
        }
        yield Piece::Final(sealer.finish().await?);
    }
}

/// The chunked response body (§4): the nonce at once, then each chunk as it
/// is sealed.
fn sealed_chunks(
    sealer: ChunkSealer,
    response: impl Future<Output = Response> + Send + 'static,
) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
    sealed_pieces(sealer, response).try_filter_map(|piece| {
        std::future::ready(Ok(match piece {
            Piece::Nonce(bytes) | Piece::Chunk(bytes) | Piece::Final(bytes) => Some(bytes),
            Piece::Head(..) | Piece::Content(_) | Piece::End => None,
        }))
    })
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
        // An error response's body so far, and whether it is an RFC 9457 problem.
        let mut error_body: Option<(Vec<Bytes>, bool)> = None;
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
                    reader = protocol.and_then(|protocol| UsageReader::new(&headers, protocol));
                    if head.is_client_error() || head.is_server_error() {
                        let problem = media_type(&headers)
                            .is_some_and(|media_type| media_type.essence_str() == PROBLEM_JSON);
                        error_body = Some((Vec::new(), problem));
                    }
                    continue;
                }
                Piece::Content(data) => {
                    if let Some((body, _)) = &mut error_body {
                        body.push(data.clone());
                    }
                    if let Some(latest) = reader.as_mut().and_then(|reader| reader.read(data)) {
                        usage = Some(latest);
                    }
                    continue;
                }
                Piece::End => {
                    if let Some(latest) = reader.take().and_then(UsageReader::finish) {
                        usage = Some(latest);
                    }
                    error = error_body
                        .take()
                        .and_then(|(body, problem)| error_class(Frames::new(&body), problem));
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

/// Reads the usage the inner response reports to its client (§5.2): the
/// cumulative usage its events carry, or its JSON body's once complete.
enum UsageReader {
    Events {
        input: tokio::sync::mpsc::UnboundedSender<Bytes>,
        events: Box<DecodedStream>,
        protocol: SseProtocol,
        /// A Messages stream's `message_start` usage.
        start: Option<Value>,
    },
    /// The body's frames, read once it is complete.
    Body(Vec<Bytes>, SseProtocol),
}

impl UsageReader {
    fn new(headers: &HeaderMap, protocol: SseProtocol) -> Option<Self> {
        match media_type(headers)?.essence_str() {
            EVENT_STREAM => {
                let (input, mut received) = tokio::sync::mpsc::unbounded_channel();
                let source = futures_util::stream::poll_fn(move |cx| {
                    received.poll_recv(cx).map(|bytes| bytes.map(Ok))
                });
                Some(Self::Events {
                    input,
                    events: Box::new(DecodedStream::new(Box::pin(source), None)),
                    protocol,
                    start: None,
                })
            }
            "application/json" => Some(Self::Body(Vec::new(), protocol)),
            _ => None,
        }
    }

    /// Read more of the body: the latest usage it reports, if any.
    fn read(&mut self, data: Bytes) -> Option<Value> {
        match self {
            Self::Events {
                input,
                events,
                protocol,
                start,
            } => {
                input.send(data).ok()?;
                latest_usage(events, *protocol, start)
            }
            Self::Body(frames, _) => {
                frames.push(data);
                None
            }
        }
    }

    /// The body is complete: the latest usage it reports, if any.
    fn finish(self) -> Option<Value> {
        match self {
            Self::Events {
                input,
                mut events,
                protocol,
                mut start,
            } => {
                drop(input);
                latest_usage(&mut events, protocol, &mut start)
            }
            Self::Body(frames, protocol) => body_usage(Frames::new(&frames), protocol),
        }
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

/// The non-chunked response body: the whole inner response as one
/// known-length Binary HTTP message, sealed once complete. A failing inner
/// body ends the stream before anything is sent.
fn sealed_whole(
    sealer: ohttp::ServerResponse,
    response: impl Future<Output = Response> + Send + 'static,
) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
    async_stream::try_stream! {
        let (parts, body) = response.await.into_parts();
        let collected = body.collect().await.map_err(io::Error::other)?;
        let trailers = collected.trailers().cloned().unwrap_or_default();
        let status =
            bhttp::StatusCode::try_from(parts.status.as_u16()).map_err(io::Error::other)?;
        let mut message = bhttp::Message::response(status);
        for (name, value) in message_fields(&parts.headers) {
            message.put_header(name.as_str(), value.as_bytes());
        }
        message.write_content(collected.to_bytes());
        for (name, value) in message_fields(&trailers) {
            message.put_trailer(name.as_str(), value.as_bytes());
        }
        let mut encoded = Vec::new();
        message
            .write_bhttp(bhttp::Mode::KnownLength, &mut encoded)
            .map_err(io::Error::other)?;
        yield Bytes::from(sealer.encapsulate(&encoded).map_err(io::Error::other)?);
    }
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
            Ok(parsed) => parsed,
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
        let body = json!({
            "type": PROBLEM_DATE,
            "title": "date field value outside of acceptable range",
        });
        let now = httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(err.now));
        let response = (
            StatusCode::BAD_REQUEST,
            [
                (header::CONTENT_TYPE, PROBLEM_JSON),
                (header::DATE, now.as_str()),
            ],
            body.to_string(),
        )
            .into_response();
        self.refusal(
            request_id,
            response,
            "sealed Date missing or outside the window",
        )
    }
}

/// The API request a sealed Binary HTTP message carries (spec §3.2), and its
/// `Date` in Unix seconds when present and readable.
fn inner_request(
    plain: &[u8],
    host: Option<&str>,
) -> Result<(Request<Body>, Option<u64>), &'static str> {
    const NOT_BHTTP: &str = "the sealed message is not a valid Binary HTTP request";
    let mut cursor = Cursor::new(plain);
    let message = bhttp::Message::read_bhttp(&mut cursor).map_err(|_| NOT_BHTTP)?;
    // Only zero padding may follow the message (RFC 9292 §3.8).
    if plain[cursor.position() as usize..].iter().any(|&b| b != 0) {
        return Err(NOT_BHTTP);
    }
    let control = message.control();
    let (Some(method), Some(scheme), Some(path)) =
        (control.method(), control.scheme(), control.path())
    else {
        return Err(NOT_BHTTP);
    };
    if scheme != b"https" {
        return Err("the sealed request's scheme is not https");
    }
    let authority = control
        .authority()
        .ok_or("the sealed request has no authority")?;
    let sealed_host = std::str::from_utf8(authority)
        .ok()
        .and_then(normalize_host_domain);
    if sealed_host.is_none() || sealed_host.as_deref() != host {
        return Err("the sealed request's authority is not the host it was sent to");
    }
    let method = Method::from_bytes(method).map_err(|_| NOT_BHTTP)?;
    let target = axum::http::uri::PathAndQuery::try_from(path).map_err(|_| NOT_BHTTP)?;
    if !target.as_str().starts_with('/') {
        return Err(NOT_BHTTP);
    }
    if target.path() == OHTTP_GATEWAY_PATH {
        return Err("a sealed request cannot target the gateway itself");
    }

    let mut fields = HeaderMap::new();
    for field in message.header().fields() {
        let name = HeaderName::from_bytes(field.name()).map_err(|_| NOT_BHTTP)?;
        let value = HeaderValue::from_bytes(field.value()).map_err(|_| NOT_BHTTP)?;
        fields.append(name, value);
    }
    if has_e2ee_headers(&fields)
        || fields
            .keys()
            .any(|name| name.as_str().starts_with("x-e2ee-"))
    {
        return Err("a sealed request cannot carry earlier E2EE headers \
             (X-E2EE-*, X-Client-Pub-Key, X-Model-Pub-Key, X-Signing-Algo)");
    }
    let mut date_values = fields.get_all(header::DATE).iter();
    let date = match (date_values.next(), date_values.next()) {
        (Some(value), None) => value
            .to_str()
            .ok()
            .and_then(|value| httpdate::parse_http_date(value).ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|since| since.as_secs()),
        _ => None,
    };
    // Connection-specific fields, framing and `Host` come from the gateway.
    let nominated: Vec<HeaderName> = fields
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|token| HeaderName::from_bytes(token.trim().as_bytes()).ok())
        .collect();
    for name in CONNECTION_FIELDS
        .into_iter()
        .map(HeaderName::from_static)
        .chain([header::CONTENT_LENGTH, header::HOST])
        .chain(nominated)
    {
        fields.remove(name);
    }
    fields.insert(
        header::HOST,
        HeaderValue::from_bytes(authority).map_err(|_| NOT_BHTTP)?,
    );

    let mut request = Request::builder()
        .method(method)
        .uri(target.as_str())
        .version(Version::HTTP_11)
        .body(Body::from(Bytes::copy_from_slice(message.content())))
        .map_err(|_| NOT_BHTTP)?;
    *request.headers_mut() = fields;
    Ok((request, date))
}

/// Start of an indeterminate-length Binary HTTP response (RFC 9292 §3.2):
/// framing indicator, status and header section.
fn response_head(status: StatusCode, headers: &HeaderMap) -> Vec<u8> {
    let mut head = Vec::new();
    put_varint(&mut head, 3);
    put_varint(&mut head, status.as_u16().into());
    put_fields(&mut head, headers);
    put_varint(&mut head, 0);
    head
}

/// Field lines of an indeterminate-length section, without its terminator.
fn put_fields(out: &mut Vec<u8>, fields: &HeaderMap) {
    for (name, value) in message_fields(fields) {
        put_varint(out, name.as_str().len() as u64);
        out.extend_from_slice(name.as_str().as_bytes());
        put_varint(out, value.len() as u64);
        out.extend_from_slice(value.as_bytes());
    }
}

/// Response fields that belong in the message: all but connection-specific ones.
fn message_fields(fields: &HeaderMap) -> impl Iterator<Item = (&HeaderName, &HeaderValue)> {
    fields
        .iter()
        .filter(|(name, _)| !CONNECTION_FIELDS.contains(&name.as_str()))
}

/// QUIC variable-length integer (RFC 9000 §16), as Binary HTTP uses.
fn put_varint(out: &mut Vec<u8>, value: u64) {
    match value {
        0..=0x3f => out.push(value as u8),
        0x40..=0x3fff => out.extend_from_slice(&(value as u16 | 0x4000).to_be_bytes()),
        0x4000..=0x3fff_ffff => out.extend_from_slice(&(value as u32 | 0x8000_0000).to_be_bytes()),
        _ => out.extend_from_slice(&(value | 0xc000_0000_0000_0000).to_be_bytes()),
    }
}

/// Seals response bytes into chunks (at most 16 KiB of plaintext each) and
/// hands back the wire bytes each step produced.
struct ChunkSealer {
    writer: ohttp::stream::ServerResponse<SharedBuf>,
    sink: SharedBuf,
}

impl ChunkSealer {
    async fn nonce(&mut self) -> io::Result<Bytes> {
        self.writer.flush().await?;
        Ok(self.sink.take())
    }

    /// Seal `plain`: each item is one chunk with its length prefix.
    async fn seal(&mut self, mut plain: &[u8]) -> io::Result<Vec<Bytes>> {
        let mut chunks = Vec::new();
        while !plain.is_empty() {
            // Each write seals one chunk of up to 16 KiB.
            let written = self.writer.write(plain).await?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            plain = &plain[written..];
            self.writer.flush().await?;
            chunks.push(self.sink.take());
        }
        Ok(chunks)
    }

    /// The final chunk.
    async fn finish(&mut self) -> io::Result<Bytes> {
        self.writer.close().await?;
        Ok(self.sink.take())
    }
}

/// An in-memory writer the caller drains: the ohttp stream types own their
/// destination, so this is how each sealed chunk is taken out.
#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl SharedBuf {
    fn take(&self) -> Bytes {
        std::mem::take(&mut *self.0.lock().expect("sealed buffer poisoned")).into()
    }
}

impl AsyncWrite for SharedBuf {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.0
            .lock()
            .expect("sealed buffer poisoned")
            .extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    /// A request sealed to `key`, the gateway's response sealer, and the
    /// client-side request that opens the response.
    async fn exchange(
        key: &OhttpGatewayKey,
    ) -> (ChunkSealer, ohttp::stream::ClientRequest<SharedBuf>) {
        let sent = SharedBuf::default();
        let mut client = ohttp::ClientRequest::from_encoded_config(key.encoded_config())
            .unwrap()
            .encapsulate_stream(sent.clone())
            .unwrap();
        client.write_all(b"request").await.unwrap();
        client.close().await.unwrap();
        let sealed = sent.take();
        let mut request = key.server().decapsulate_stream(&sealed[..]);
        let mut plain = Vec::new();
        request.read_to_end(&mut plain).await.unwrap();
        let sink = SharedBuf::default();
        let writer = request.response(sink.clone()).unwrap();
        (ChunkSealer { writer, sink }, client)
    }

    async fn open(
        client: &ohttp::stream::ClientRequest<SharedBuf>,
        items: &[io::Result<Bytes>],
    ) -> io::Result<Vec<u8>> {
        let wire: Vec<u8> = items
            .iter()
            .filter_map(|item| item.as_ref().ok())
            .flat_map(|bytes| bytes.iter().copied())
            .collect();
        let mut plain = Vec::new();
        client
            .response(&wire[..])
            .unwrap()
            .read_to_end(&mut plain)
            .await?;
        Ok(plain)
    }

    #[tokio::test]
    async fn chunked_response_opens_as_binary_http() {
        let key = OhttpGatewayKey::derive("k", &[9; 32]).unwrap();
        let (sealer, client) = exchange(&key).await;
        // Larger than one chunk, so it is split at 16 KiB.
        let large = vec![b'a'; 40 * 1024];
        let body = Body::from_stream(futures_util::stream::iter([
            Ok::<_, io::Error>(Bytes::from_static(b"data: 1\n\n")),
            Ok(Bytes::new()),
            Ok(Bytes::from(large.clone())),
        ]));
        let response = Response::builder()
            .status(201)
            .header("content-type", "text/event-stream")
            .body(body)
            .unwrap();
        let items: Vec<_> = sealed_chunks(sealer, async move { response })
            .collect()
            .await;
        assert!(items.iter().all(Result::is_ok));
        let plain = open(&client, &items).await.unwrap();
        let message = bhttp::Message::read_bhttp(&mut Cursor::new(&plain[..])).unwrap();
        assert_eq!(message.control().status().unwrap().code(), 201);
        assert_eq!(
            message.header().get(b"content-type"),
            Some(&b"text/event-stream"[..])
        );
        assert_eq!(message.content(), [&b"data: 1\n\n"[..], &large].concat());
    }

    #[tokio::test]
    async fn a_failing_inner_body_leaves_out_the_final_chunk() {
        let key = OhttpGatewayKey::derive("k", &[9; 32]).unwrap();
        let (sealer, client) = exchange(&key).await;
        let body = Body::from_stream(futures_util::stream::iter([
            Ok(Bytes::from_static(b"data: 1\n\n")),
            Err(io::Error::other("upstream went away")),
        ]));
        let response = Response::new(body);
        let items: Vec<_> = sealed_chunks(sealer, async move { response })
            .collect()
            .await;
        assert!(items.last().unwrap().is_err());
        assert!(open(&client, &items).await.is_err());
    }

    #[test]
    fn a_messages_stream_reports_its_cumulative_usage() {
        let headers =
            HeaderMap::from_iter([(header::CONTENT_TYPE, HeaderValue::from_static(EVENT_STREAM))]);
        let mut reader = UsageReader::new(&headers, SseProtocol::AnthropicMessages).unwrap();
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
        let headers = HeaderMap::from_iter([(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )]);
        let mut reader = UsageReader::new(&headers, SseProtocol::OpenaiChat).unwrap();
        for frame in [
            &b"{\"data\":[[0.5]],\"us"[..],
            b"age\":{\"total_tokens\":2}}",
        ] {
            assert_eq!(reader.read(Bytes::from_static(frame)), None);
        }
        assert_eq!(reader.finish(), Some(json!({"total_tokens": 2})));
    }
}
