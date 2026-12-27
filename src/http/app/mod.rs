//! Axum app exposing the ACI endpoints.
//!
//! Endpoints:
//!
//! * `POST /v1/chat/completions` - OpenAI-shaped chat-completion
//!   forwarding with ACI-side hashing and receipt signing. An
//!   optional `Authorization: Bearer <token>` is recorded on the
//!   receipt so later lookups can authenticate the original requester.
//! * `POST /v1/completions` - compatibility surface. The aggregator
//!   forwards legacy prompt completions through the same ACI receipt
//!   path as chat completions. The E2EE v2 extension is an optional add-on here;
//!   plaintext OpenAI-compatible requests remain unchanged.
//! * `POST /v1/embeddings` - OpenAI-shaped embeddings forwarding.
//!   Buffered-only; any client-sent `stream:true` is forced back to
//!   buffered before forwarding. The aggregator hashes the body and
//!   issues a receipt the same way as `/v1/chat/completions`.
//! * `POST /v1/audio/transcriptions` - bounded multipart audio transcription.
//! * `POST /v1/images/generations` - buffered image generation with inline
//!   base64 output and receipts; E2EE and streaming are rejected.
//! * `GET  /v1/models` - proxy the upstream OpenAI-compatible model list.
//! * `GET  /v1/models/*` - relay model sub-catalogs to the middleware, which
//!   owns the routing: `/v1/models/:namespace` (alias-prefix catalog) and
//!   `/v1/models/providers/:provider` (provider catalog). Control-plane
//!   middleware only.
//! * `GET  /v1/embeddings/models` - embedding model catalog (control-plane
//!   middleware only).
//! * `GET  /v1/providers`, `GET /v1/endpoints/zdr` - provider and
//!   zero-data-retention endpoint catalogs (control-plane middleware only).
//! * `GET  /v1/usage` - relay usage for the caller's key to the control plane
//!   (control-plane middleware only).
//! * `GET  /health` - unauthenticated liveness probe for load balancers and
//!   orchestrators; reports only that the process is serving requests.
//! * `GET  /v1/metrics` - expose aggregator-owned Prometheus metrics.
//! * `GET  /v1/admin/upstreams` - authenticated admin view of the
//!   current upstream config, with secrets redacted.
//! * `PUT  /v1/admin/upstreams` - authenticated admin replacement of
//!   the single upstream config file.
//!
//! ACI verification artifacts live under the `/v1/aci/` namespace so they do
//! not pollute the OpenAI surface. The id parameter accepts the gateway
//! `receipt_id` (preferred; always on the `x-receipt-id` response header, and
//! the only handle for `/v1/embeddings` receipts which have no chat_id) or the
//! upstream `chat_id`.
//!
//! * `GET  /v1/aci/attestation` - the ACI attestation report (§4), optionally
//!   nonce-bound (`?nonce=`, §3.2 charset).
//! * `GET  /v1/aci/receipts/{id}` - the §7.2 signed-bytes receipt envelope.
//! * `GET  /v1/aci/sessions/{session_id}` - the attested-session record a receipt
//!   cites, served as its exact sealed bytes (§8).
//! * `GET  /v1/aci/sessions?upstream_name=&model=` - list current sessions.
//!
//! Legacy aliases for dstack-vllm-proxy compatibility:
//! * `GET  /v1/attestation/report` - report plus legacy e2ee/`signing_address`
//!   compatibility fields. `?model=X` is answered only on a TEE-only host whose
//!   catalog lists X (else 404; an unreadable catalog is 502), and then also
//!   surfaces the upstream model node's GPU evidence: PhalaDirect/NearAi
//!   upstreams have their real `nvidia_payload` (bound to the request nonce)
//!   merged into the gateway's own report; Chutes returns the self-contained `attestation_type:"chutes"`
//!   multi-instance report. Without a model (or on upstream failure) the
//!   gateway's own report is returned with an empty `nvidia_payload` placeholder.
//! * `GET  /v1/signature/{id}` - the legacy signature wrapper
//!   (`text`/`signature`/`signing_address`) with the signed ACI receipt
//!   carried in `receipt`.
//!
//! The router installs a middleware that emits `X-ACI-Version` and
//! `X-ACI-Keyset-Digest` on every response, including error paths.

use std::sync::Arc;

use axum::{
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderName, HeaderValue, Method},
    middleware::{self, Next},
    response::Response,
    routing::{get, post, MethodRouter},
    Router,
};
use hyper::body::Incoming;
use hyper::server::conn::http1::Builder as HyperHttp1Builder;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tower::ServiceExt as _;
use tower_http::cors::CorsLayer;

/// Request-body cap for the inference surface. Multimodal chat payloads with
/// base64 image parts routinely run 5–20 MB; axum's 2 MB default rejected them
/// with an extractor-level 413 that reached clients as a connection reset.
/// Bodies are buffered in memory, so the cap stays bounded rather than
/// unlimited.
pub(super) const MAX_REQUEST_BODY_BYTES: usize = 32 * 1024 * 1024;

use crate::aggregator::service::{
    AciService, AUDIO_SPEECH_PATH, AUDIO_TRANSCRIPTIONS_PATH, CHAT_COMPLETIONS_PATH,
    COMPLETIONS_PATH, EMBEDDINGS_PATH, IMAGES_EDITS_PATH, IMAGES_GENERATIONS_PATH, MESSAGES_PATH,
    RERANK_PATH, RESPONSES_PATH, SYSTEMONE_PATH,
};
use crate::aggregator::upstream_config::UpstreamConfigManager;
use crate::middleware::Middleware;

mod backend;
mod error_responses;
mod handlers;
mod ohttp;
mod rejected_body;
mod util;
mod write_idle_timeout;

use handlers::{
    accepted_releases, aci_attestation_report, aci_list_sessions, aci_receipt, admin_get_upstreams,
    admin_put_upstreams, attestation_report, attested_session, audio_speech, audio_transcriptions,
    chat_completions, completions, embeddings, embeddings_models, health, images_edits,
    images_generations, messages, metrics, models, models_subpath, providers, receipt_by_chat_id,
    rerank, responses, root, systemone, usage, zdr_endpoints,
};

/// Serve the public entry, wrapping each connection's IO with a write-idle
/// timeout.
///
/// This is `axum::serve` plus one thing: the accepted stream is wrapped in
/// [`write_idle_timeout::WriteIdleTimeout`] before hyper sees it. Upgrade
/// support and the accept-error handling mirror `axum::serve`.
///
/// HTTP/1 only, and deliberately so. `axum = "0.7"` with default features
/// enables `hyper/http1` but not `http2`, so the public listener was already
/// h1-only before this change; reaching for hyper-util's auto builder to
/// "match axum" would instead turn HTTP/2 on crate-wide. That would be worse
/// than a behaviour change: under h2 flow control a downstream that stops
/// consuming stops hyper from queueing DATA rather than blocking the socket
/// write, so `poll_write` never goes pending, the timer never arms, and the
/// leak this function exists to close would stay open on exactly those
/// connections.
///
/// The wrapper cannot live anywhere else. A downstream that stops reading
/// without closing blocks the serving connection's write, which stops the
/// response body from being polled, which pins the streaming forward's upstream
/// connection open forever. Hyper only learns of a *closed* downstream, and a
/// timeout on the body's poll chain can never fire because that chain is exactly
/// what is no longer polled — so it has to sit in the IO layer, which hyper
/// always polls.
///
/// axum 0.7 takes a concrete `TcpListener` and exposes no hook for wrapping the
/// IO (`Listener` arrived in 0.8), hence the explicit accept loop.
pub async fn serve_with_write_idle_timeout(
    listener: tokio::net::TcpListener,
    app: Router,
) -> std::io::Result<()> {
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(err) => {
                if util::is_connection_error(&err) {
                    continue;
                }
                // Same rationale as axum: a full fd table (EMFILE) must not kill
                // the accept loop, so log loudly and back off rather than exit.
                tracing::error!(error = %err, "accept error");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        let service = app
            .clone()
            .map_request(|request: hyper::Request<Incoming>| request.map(axum::body::Body::new));
        tokio::spawn(async move {
            let hyper_service = TowerToHyperService::new(service);
            let io = TokioIo::new(write_idle_timeout::WriteIdleTimeout::new(
                stream,
                write_idle_timeout::DOWNSTREAM_WRITE_IDLE_TIMEOUT,
            ));
            if let Err(err) = HyperHttp1Builder::new()
                .serve_connection(io, hyper_service)
                .with_upgrades()
                .await
            {
                // Mostly clients that connect and go away without sending a
                // request; axum swallows these too.
                tracing::debug!(peer = %peer, error = %err, "connection closed");
            }
        });
    }
}

#[derive(Clone)]
pub struct AppState {
    pub service: Arc<AciService>,
    pub upstream_config: Option<Arc<UpstreamConfigManager>>,
    pub admin_token: Option<String>,
    middleware: Option<Arc<Middleware>>,
    /// Set on the router behind the OHTTP gateway: every inference request it
    /// serves is TEE-only, whatever its hostname.
    sealed: bool,
}

pub fn build_router(service: Arc<AciService>) -> Router {
    build_router_inner(service, None, None, None)
}

pub fn build_router_with_admin(
    service: Arc<AciService>,
    upstream_config: Arc<UpstreamConfigManager>,
    admin_token: Option<String>,
) -> Router {
    build_router_inner(service, Some(upstream_config), admin_token, None)
}

/// Build the gateway router with the middleware, which consults the
/// control plane and calls the service directly (in-process, no extra hop).
pub fn build_router_with_admin_and_middleware(
    service: Arc<AciService>,
    upstream_config: Arc<UpstreamConfigManager>,
    admin_token: Option<String>,
    middleware: Arc<Middleware>,
) -> Router {
    build_router_inner(
        service,
        Some(upstream_config),
        admin_token,
        Some(middleware),
    )
}

fn build_router_inner(
    service: Arc<AciService>,
    upstream_config: Option<Arc<UpstreamConfigManager>>,
    admin_token: Option<String>,
    middleware: Option<Arc<Middleware>>,
) -> Router {
    let state = AppState {
        service,
        upstream_config,
        admin_token,
        middleware,
        sealed: false,
    };
    // The gateway dispatches to its own copy of the API, which has no gateway
    // route, so a sealed request cannot reach the gateway again.
    let gateway = state.service.ohttp_gateway_key().map(|key| {
        let sealed_api = api_router(
            AppState {
                sealed: true,
                ..state.clone()
            },
            None,
        );
        ohttp::router(key, &state, sealed_api)
    });
    api_router(state, gateway)
}

type InferenceHandler = fn() -> MethodRouter<AppState>;

/// The inference routes, all `POST`. Each handler ends in
/// `dispatch_completion`, so with the middleware a request reaches a provider
/// only through `/consult/pre`, where the OHTTP gateway records a sealed
/// inference request as seen.
const INFERENCE_ROUTES: [(&str, InferenceHandler); 13] = [
    (CHAT_COMPLETIONS_PATH, || post(chat_completions)),
    (COMPLETIONS_PATH, || post(completions)),
    (EMBEDDINGS_PATH, || post(embeddings)),
    (MESSAGES_PATH, || post(messages)),
    (RESPONSES_PATH, || post(responses)),
    (SYSTEMONE_PATH, || post(systemone)),
    (AUDIO_TRANSCRIPTIONS_PATH, || post(audio_transcriptions)),
    (AUDIO_SPEECH_PATH, || post(audio_speech)),
    (IMAGES_GENERATIONS_PATH, || post(images_generations)),
    (IMAGES_EDITS_PATH, || post(images_edits)),
    (RERANK_PATH, || post(rerank)),
    ("/v2/rerank", || post(rerank)),
    ("/rerank", || post(rerank)),
];

/// Whether the API serves `method` on `path` with an inference route.
fn is_inference_route(method: &Method, path: &str) -> bool {
    method == Method::POST && INFERENCE_ROUTES.iter().any(|(route, _)| *route == path)
}

/// The API routes, and the OHTTP gateway's if given, with the layers every
/// API response gets.
fn api_router(state: AppState, gateway: Option<Router<AppState>>) -> Router {
    // OpenAI- and Anthropic-compatible inference surface.
    let inference = INFERENCE_ROUTES
        .into_iter()
        .fold(Router::new(), |router, (path, handler)| {
            router.route(path, handler())
        });
    inference
        // Wraps only the inference routes above.
        .route_layer(middleware::from_fn(request_id_middleware))
        .route("/", get(root))
        .route("/health", get(health))
        .route("/v1/models", get(models))
        .route("/v1/models/*rest", get(models_subpath))
        .route("/v1/embeddings/models", get(embeddings_models))
        .route("/v1/providers", get(providers))
        .route("/v1/endpoints/zdr", get(zdr_endpoints))
        .route("/v1/usage", get(usage))
        // Gateway operations.
        .route("/v1/metrics", get(metrics))
        .route(
            "/v1/admin/upstreams",
            get(admin_get_upstreams).put(admin_put_upstreams),
        )
        // Canonical ACI verification surface (clean shapes).
        .route("/v1/aci/attestation", get(aci_attestation_report))
        .route("/v1/aci/receipts/:id", get(aci_receipt))
        .route("/v1/aci/sessions", get(aci_list_sessions))
        .route("/v1/aci/sessions/:session_id", get(attested_session))
        .route("/v1/accepted-releases", get(accepted_releases))
        // Legacy dstack-vllm-proxy aliases (vllm-proxy response shapes only;
        // we owe no back-compat to earlier private-ai-gateway paths).
        .route("/v1/attestation/report", get(attestation_report))
        .route("/v1/signature/:chat_id", get(receipt_by_chat_id))
        .merge(gateway.unwrap_or_default())
        // Permissive CORS so browser clients can call the gateway directly.
        // It answers preflight OPTIONS before routing, which otherwise 405s
        // since the routes only declare GET/POST/PUT. Expose gateway response
        // headers by name rather than `*`: credentialed browser requests ignore
        // `*` in expose-headers, and explicit names work for all requests.
        .layer(CorsLayer::permissive().expose_headers([
            HeaderName::from_static("x-phala-charged-to"),
            HeaderName::from_static("x-receipt-id"),
            HeaderName::from_static("x-aci-keyset-digest"),
            HeaderName::from_static("x-aci-version"),
            HeaderName::from_static("x-request-id"),
            HeaderName::from_static("request-id"),
            HeaderName::from_static("x-typesafe-request-id"),
            HeaderName::from_static("x-e2ee-applied"),
            HeaderName::from_static("x-e2ee-version"),
            HeaderName::from_static("x-e2ee-algo"),
            HeaderName::from_static("retry-after"),
            HeaderName::from_static("x-ratelimit-limit"),
            HeaderName::from_static("x-ratelimit-remaining"),
            HeaderName::from_static("x-ratelimit-reset"),
        ]))
        // Outermost, so §5.2's "every response" includes CORS preflights.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            aci_headers_middleware,
        ))
        // Multimodal chat payloads (base64 image parts) routinely exceed
        // axum's 2 MB default body limit. The default-limit 413 is rejected in
        // the extractor with the client's upload left unread, which hyper
        // turns into a TCP RST — clients see a connection error instead of a
        // 413, and the request never reaches request logging. Raise the cap so
        // legitimate payloads fit.
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BODY_BYTES))
        .with_state(state)
}

/// The gateway's id for one inference request.
#[derive(Clone)]
struct RequestId(String);

/// Give an inference request its id before the handler runs (the OHTTP
/// gateway sets a relay request's id first) and name it on every response,
/// refusals included, in the header the surface's SDK reads.
async fn request_id_middleware(mut req: Request, next: Next) -> Response {
    let RequestId(request_id) = req
        .extensions_mut()
        .get_or_insert_with(|| RequestId(backend::generate_request_id()))
        .clone();
    let path = req.uri().path().to_owned();
    let mut resp = next.run(req).await;
    let status = resp.status();
    if status.is_server_error() {
        tracing::warn!(request_id = %request_id, path = %path, status = status.as_u16(), "inference request failed");
    } else if status.is_client_error() {
        tracing::info!(request_id = %request_id, path = %path, status = status.as_u16(), "inference request refused");
    }
    crate::middleware::apply_request_id_header(&mut resp, &path, &request_id);
    resp
}

/// Middleware that stamps `X-ACI-Version` and `X-ACI-Keyset-Digest` on every
/// response, including errors (§5.2). Unauthenticated routing hints: a
/// changed digest tells the client to re-fetch and re-verify the attestation
/// report.
async fn aci_headers_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let mut resp = next.run(req).await;
    stamp_aci_headers(&state.service, resp.headers_mut());
    resp
}

/// Set `X-ACI-Version`, and `X-ACI-Keyset-Digest` unless the handler set it.
fn stamp_aci_headers(service: &AciService, headers: &mut axum::http::HeaderMap) {
    headers.insert(
        HeaderName::from_static("x-aci-version"),
        HeaderValue::from_static("aci/1"),
    );
    if !headers.contains_key("x-aci-keyset-digest") {
        if let Ok(v) = HeaderValue::from_str(&service.workload_keyset_digest()) {
            headers.insert(HeaderName::from_static("x-aci-keyset-digest"), v);
        }
    }
}
