//! The OHTTP E2EE (v3) gateway at `/.well-known/ohttp-gateway`
//! (`spec/ohttp-e2ee.md`). It decrypts a sealed Binary HTTP request, serves it
//! through the API router in-process, and seals the response back.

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
use futures_util::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use futures_util::Stream;
use http_body_util::{BodyExt, LengthLimitError, Limited};
use serde_json::json;
use sha2::{Digest, Sha256};
use tower::ServiceExt as _;
use tower_http::cors::CorsLayer;

use super::backend::generate_request_id;
use super::rejected_body::discard_before_reply;
use super::util::{has_e2ee_headers, normalize_host_domain, request_host_domain};
use super::{stamp_aci_headers, AppState, MAX_REQUEST_BODY_BYTES};
use crate::aci::ohttp::{OhttpGatewayKey, OHTTP_REQUEST_HEADER_LEN};
use crate::aggregator::service::{AciService, OhttpDateOutsideWindow};
use crate::middleware::errors::{error_response, error_type, Surface};
use crate::middleware::{apply_request_id_header, audio, image_edits, Middleware, ReplayClaim};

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

/// The gateway: its key, and the API router that serves decrypted requests.
pub(super) struct OhttpGateway {
    service: Arc<AciService>,
    middleware: Option<Arc<Middleware>>,
    /// The API router for decrypted requests, built with `AppState::sealed`.
    api: Router,
    server: ohttp::Server,
    request_header: [u8; OHTTP_REQUEST_HEADER_LEN],
    enc_len: usize,
    key_list: Bytes,
}

impl OhttpGateway {
    pub(super) fn new(key: &OhttpGatewayKey, state: &AppState, api: Router) -> Self {
        // RFC 9458 §3.2: each configuration behind a 2-byte length.
        let config = key.encoded_config();
        let length = u16::try_from(config.len()).expect("an OHTTP key configuration fits u16");
        let mut key_list = length.to_be_bytes().to_vec();
        key_list.extend_from_slice(config);
        Self {
            service: state.service.clone(),
            middleware: state.middleware.clone(),
            api,
            server: key.server(),
            request_header: key.request_header(),
            enc_len: key.enc_len(),
            key_list: key_list.into(),
        }
    }

    /// The gateway route, with the same CORS and ACI headers as the API.
    pub(super) fn router(self, state: AppState) -> Router {
        Router::new()
            .route(OHTTP_GATEWAY_PATH, get(key_configs).post(gateway))
            .with_state(Arc::new(self))
            .layer(CorsLayer::permissive())
            .layer(axum::middleware::from_fn_with_state(
                state,
                super::aci_headers_middleware,
            ))
    }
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
    // Relays that hold the API key (spec §5) are not served: refuse any outer
    // credential before reading the request.
    if headers.contains_key(header::AUTHORIZATION) {
        let refusal = StatusCode::BAD_REQUEST.into_response();
        return discard_before_reply(&headers, body, MAX_REQUEST_BODY_BYTES, refusal).await;
    }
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
        Form::Chunked => serve_chunked(gateway, host, sealed).await,
        Form::Whole => serve_whole(gateway, host, sealed),
    }
}

fn request_form(headers: &HeaderMap) -> Option<Form> {
    let media_type: mime::Mime = headers
        .get(header::CONTENT_TYPE)?
        .to_str()
        .ok()?
        .parse()
        .ok()?;
    match media_type.essence_str() {
        CHUNKED_REQUEST => Some(Form::Chunked),
        REQUEST => Some(Form::Whole),
        _ => None,
    }
}

/// The RFC 9458 `ohttp-key` problem: the request is not sealed to the gateway key.
fn ohttp_key_problem() -> Response {
    let body = json!({ "type": PROBLEM_OHTTP_KEY, "title": "key identifier unknown" });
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
) -> Response {
    let mut request = gateway.server.clone().decapsulate_stream(&sealed[..]);
    let mut plain = Vec::new();
    // Returns only after the final chunk, which runs to the end of the body,
    // authenticates.
    if request.read_to_end(&mut plain).await.is_err() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let sink = SharedBuf::default();
    let Ok(writer) = request.response(sink.clone()) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let replay_id = replay_id(&gateway, &sealed);
    let response = async move { gateway.open(host.as_deref(), plain, replay_id).await };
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
        return StatusCode::BAD_REQUEST.into_response();
    };
    let replay_id = replay_id(&gateway, &sealed);
    let response = async move { gateway.open(host.as_deref(), plain, replay_id).await };
    (
        [(header::CONTENT_TYPE, RESPONSE)],
        Body::from_stream(sealed_whole(sealer, response)),
    )
        .into_response()
}

/// The chunked response body: the nonce at once, then the inner response as
/// an indeterminate-length Binary HTTP message, sealed as it is produced. A
/// failing inner body ends the stream without the final chunk, so the client
/// rejects the response.
fn sealed_chunks(
    mut sealer: ChunkSealer,
    response: impl Future<Output = Response> + Send + 'static,
) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
    async_stream::try_stream! {
        yield sealer.nonce().await?;
        let (parts, mut body) = response.await.into_parts();
        yield sealer.seal(&response_head(parts.status, &parts.headers)).await?;
        let mut trailers = HeaderMap::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(io::Error::other)?;
            match frame.into_data() {
                Ok(data) if data.is_empty() => {}
                Ok(data) => {
                    let mut content = Vec::with_capacity(data.len() + 8);
                    put_varint(&mut content, data.len() as u64);
                    content.extend_from_slice(&data);
                    yield sealer.seal(&content).await?;
                }
                Err(frame) => {
                    if let Ok(fields) = frame.into_trailers() {
                        trailers.extend(fields);
                    }
                }
            }
        }
        // Content terminator, then the trailer section.
        let mut tail = vec![0];
        put_fields(&mut tail, &trailers);
        put_varint(&mut tail, 0);
        yield sealer.finish(&tail).await?;
    }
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
    /// API. Every refusal here is a sealed response.
    async fn open(&self, host: Option<&str>, plain: Vec<u8>, replay_id: [u8; 32]) -> Response {
        let parsed = inner_request(&plain, host);
        // The request owns a copy of the body; free the plaintext before serving it.
        drop(plain);
        let (request, date) = match parsed {
            Ok(parsed) => parsed,
            Err(message) => return self.sealed_error(400, "e2ee_invalid_request", message),
        };
        let expires_at = match self.service.check_ohttp_date(date) {
            Ok(expires_at) => expires_at,
            Err(err) => return self.date_problem(err),
        };
        if !self.service.claim_ohttp_replay(replay_id, expires_at) {
            return self.replay_refusal();
        }
        if let Some(middleware) = &self.middleware {
            match middleware
                .claim_replay(&hex::encode(replay_id), expires_at)
                .await
            {
                Ok(ReplayClaim::Accepted) => {}
                Ok(ReplayClaim::AlreadySeen) => return self.replay_refusal(),
                Err(err) => {
                    tracing::error!(error = %err, "control-plane replay claim failed");
                    return self.sealed_error(
                        503,
                        error_type(Surface::Openai, 503),
                        "control plane unavailable",
                    );
                }
            }
        }
        match self.api.clone().oneshot(request).await {
            Ok(response) => response,
            Err(infallible) => match infallible {},
        }
    }

    fn sealed_error(&self, status: u16, error_type: &str, message: &str) -> Response {
        let response = error_response(Surface::Openai, status, error_type, message, None);
        self.refusal(response, message)
    }

    /// Give a refusal the gateway builds itself the API's ACI headers and a
    /// request id, and log it under that id.
    fn refusal(&self, mut response: Response, reason: &str) -> Response {
        let request_id = generate_request_id();
        tracing::info!(
            request_id = %request_id,
            status = response.status().as_u16(),
            reason,
            "sealed request refused"
        );
        stamp_aci_headers(&self.service, response.headers_mut());
        apply_request_id_header(&mut response, OHTTP_GATEWAY_PATH, &request_id);
        response
    }

    fn replay_refusal(&self) -> Response {
        self.sealed_error(
            400,
            "e2ee_replay_detected",
            "this sealed request was already accepted",
        )
    }

    /// The RFC 9458 `date` problem, with the service's `Date`.
    fn date_problem(&self, err: OhttpDateOutsideWindow) -> Response {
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
        self.refusal(response, "sealed Date missing or outside the window")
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

    async fn seal(&mut self, plain: &[u8]) -> io::Result<Bytes> {
        self.writer.write_all(plain).await?;
        self.writer.flush().await?;
        Ok(self.sink.take())
    }

    /// Seal `plain`, then the final chunk.
    async fn finish(&mut self, plain: &[u8]) -> io::Result<Bytes> {
        self.writer.write_all(plain).await?;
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
    fn varints_use_the_shortest_quic_encoding() {
        for (value, encoded) in [
            (0, vec![0x00]),
            (63, vec![0x3f]),
            (64, vec![0x40, 0x40]),
            (16383, vec![0x7f, 0xff]),
            (16384, vec![0x80, 0x00, 0x40, 0x00]),
            (1 << 30, vec![0xc0, 0, 0, 0, 0x40, 0, 0, 0]),
        ] {
            let mut out = Vec::new();
            put_varint(&mut out, value);
            assert_eq!(out, encoded, "{value}");
        }
    }
}
