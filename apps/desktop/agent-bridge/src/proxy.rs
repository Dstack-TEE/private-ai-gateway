//! The loopback application proxy on the stable local HTTP endpoint. It admits
//! only requests that carry an issued agent token for that agent's paths,
//! forwards only while a verified session (identity + catalog, one generation
//! and epoch) is published, and swaps the agent token for the provider key on
//! the way to the in-process verifier. It relays method, path, query, body,
//! status, and stream unchanged.
//! Request bodies are buffered (bounded, with a read timeout) only so the
//! `model` can be checked against the verified catalog; responses stream
//! through. Credentials and the session are re-validated after the body is
//! read, right before anything leaves the process. Request attribution is
//! passed directly to the verifier and never appears on an HTTP hop.

mod request;
use request::model_of;
pub use request::{check_carrier_headers, multipart};
mod routes;
#[cfg(test)]
use routes::models;
pub use routes::router;
mod usage;
use usage::*;

use std::{
    collections::HashSet,
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, PoisonError, RwLock, RwLockReadGuard,
    },
    time::Duration,
};

use std::sync::atomic::AtomicBool;

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::State,
    http::{header, uri::PathAndQuery, HeaderMap, HeaderValue, Request, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::{FutureExt, StreamExt};
use rand::{rngs::SysRng, TryRng};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::{net::TcpListener, sync::mpsc, sync::Semaphore};
use tokio_util::sync::CancellationToken;

use desktop_core::{
    agents::Agent,
    brand::{PRODUCT_NAME, SERVICE_NAME},
    contracts::ResponseInterruption,
    now_secs,
    sse::DataLines,
};

use crate::{
    agents::AgentIntegration,
    catalog::{Catalog, CatalogModel, Surface},
    tokens::{agent_allows, TokenSet},
};

/// Request bodies are buffered up to this size; the verifier applies the same
/// limit. Responses stream.
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
pub const IMAGE_EDITS_MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_IN_FLIGHT: usize = 64;
/// Connections the Local API holds open at once; later ones wait to be accepted.
const MAX_CONNECTIONS: usize = 128;
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(not(test))]
const VERIFIER_CALL_TIMEOUT: Duration = Duration::from_secs(660);
#[cfg(test)]
const VERIFIER_CALL_TIMEOUT: Duration = Duration::from_millis(100);
/// How long requests wait for a session that stopped being verified, so a
/// re-verification of a few seconds delays agents instead of failing them.
pub const VERIFICATION_WAIT: Duration = Duration::from_secs(30);
/// The `Retry-After` of a request refused while a session awaits verification.
const VERIFICATION_RETRY_SECS: u64 = 5;
/// OpenAI and Anthropic clients retry 5xx responses and honor this header.
/// One second matches their initial retry delay while the old backend drains.
const SHUTDOWN_RETRY_SECS: u64 = 1;
/// The error code for a model the catalog lacks.
const MODEL_NOT_FOUND: &str = "model_not_found";
const EMBEDDING_MODELS_PATH: &str = "/v1/embeddings/models";
/// An unknown model reads the catalog again at most this often, so a model
/// the service just added works at once and a misspelled one costs one read.
const CATALOG_MISS_REFRESH: Duration = Duration::from_secs(60);
// Match the gateway's SSE limit: Responses terminal events repeat the full output.
const MAX_USAGE_CAPTURE_BYTES: usize = desktop_core::sse::MAX_LINE_BYTES;
// Image and embedding JSON can fill the gateway's buffered response cap.
const MAX_BUFFERED_USAGE_CAPTURE_BYTES: usize = 64 * 1024 * 1024;
const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "proxy-connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// The verified in-process session the proxy may forward to. Identity, catalog,
/// generation (per verifier start) and epoch (per identity/catalog read) are
/// published together; anything from another generation or epoch is stale.
#[derive(Clone, Default)]
pub struct Session {
    pub generation: u64,
    pub epoch: u64,
    pub session_id: Option<String>,
    pub service: Option<Arc<dyn VerifiedService>>,
    pub verified: bool,
    pub catalog: Option<Catalog>,
}

/// Stable attribution carried directly into the verifier and its asynchronous
/// receipt audit. This replaces the private `x-aci-tag` wire protocol.
#[derive(Clone, Debug)]
pub struct ForwardContext {
    pub generation: u64,
    pub request_id: String,
    pub session_id: String,
    pub agent: String,
    pub model: Option<String>,
    pub at: u64,
}

pub type VerifiedResponse = Pin<Box<dyn Future<Output = Response> + Send + 'static>>;

/// Marks a response the verifier wrote itself instead of relaying one from
/// the service. Its plain-text body is the reason.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum VerifierRefusal {
    /// Refused before anything was sent.
    NotSent,
    /// Stopped while being sent; it may have reached the service.
    Interrupted,
    /// The service could not be reached or dropped the connection; the
    /// request may have reached it.
    Unreachable,
}
pub type CatalogRefresher =
    Box<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> + Send + Sync>;

/// An already-attested forwarding service. Implementations must retain the
/// verifier's TLS pinning, policy and receipt-audit behavior.
pub trait VerifiedService: Send + Sync {
    fn call(
        self: Arc<Self>,
        request: Request<Body>,
        context: Option<ForwardContext>,
    ) -> VerifiedResponse;

    /// Attests the service again with a fresh nonce, without interrupting
    /// what it forwards: an unchanged identity keeps its delivery gate.
    fn verify_again(self: Arc<Self>) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
        Box::pin(async { Err("This service cannot be verified in place".to_string()) })
    }
}

/// One stage of a request observed by the local proxy. Forwarded requests can
/// emit an initial response event and a final usage event before the verifier's
/// receipt verdict is merged through the same event stream.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyEvent {
    pub generation: u64,
    pub request_id: String,
    pub session_id: String,
    pub agent: Option<String>,
    pub method: String,
    pub path: String,
    pub model: Option<String>,
    pub status: u16,
    pub streamed: bool,
    pub receipt_id: Option<String>,
    /// The receipt document the verifier checked, exactly as the service
    /// returned it.
    pub receipt: Option<String>,
    pub verified: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_interruption: Option<ResponseInterruption>,
    pub detail: String,
    pub at: u64,
    pub local_policy_applied: Option<bool>,
    pub rewritten: Option<bool>,
    pub left_device: bool,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub image_count: Option<u64>,
    pub audio_seconds: Option<u64>,
    pub speech_characters: Option<u64>,
}

#[derive(Default)]
struct Credentials {
    tokens: TokenSet,
    api_key: Option<String>,
}

pub struct ProxyState {
    session: RwLock<Session>,
    /// Set before the Local API enters its listener drain. Existing keep-alive
    /// connections then receive the same retryable response as new ones.
    draining: AtomicBool,
    /// Wakes the requests waiting for a verification on every publication.
    session_published: tokio::sync::Notify,
    verification_wait: Duration,
    /// When the session the user intends last stopped being verified.
    pending_since: RwLock<Option<tokio::time::Instant>>,
    credentials: RwLock<Credentials>,
    /// Bumped on every token or key change; a request admitted under an
    /// older epoch is refused before it is sent.
    credential_epoch: AtomicU64,
    /// Delivery gate: every revocation (credentials or session) replaces and
    /// cancels this token, so a request that already passed its final checks
    /// but has not started sending is stopped instead of delivered.
    gate: RwLock<CancellationToken>,
    events: mpsc::Sender<ProxyEvent>,
    in_flight: Arc<Semaphore>,
    /// Reads and publishes the catalog again; set by the session's owner.
    catalog_refresher: std::sync::OnceLock<CatalogRefresher>,
    /// When an unknown model last made the catalog be read again.
    catalog_miss: tokio::sync::Mutex<Option<tokio::time::Instant>>,
    /// Populated on demand and scoped to the verified session and credentials.
    embedding_catalog: tokio::sync::Mutex<Option<EmbeddingCatalog>>,
    #[cfg(test)]
    pause: std::sync::Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}

struct EmbeddingCatalog {
    generation: u64,
    epoch: u64,
    credential_epoch: u64,
    fetched_at: tokio::time::Instant,
    models: Vec<CatalogModel>,
    error: Option<Rejection>,
}

impl EmbeddingCatalog {
    fn admits(&self, model: &str) -> Result<(), Rejection> {
        if self.models.iter().any(|entry| entry.id() == model) {
            return Ok(());
        }
        Err(self.error.clone().unwrap_or_else(|| {
            Rejection::new(
                StatusCode::NOT_FOUND,
                MODEL_NOT_FOUND,
                format!("`{model}` is not in the verified embedding model catalog"),
            )
        }))
    }
}

impl ProxyState {
    /// `events` is bounded; when it is full, low-value rejection events are
    /// dropped rather than blocking a request.
    pub fn new(
        events: mpsc::Sender<ProxyEvent>,
        verification_wait: Duration,
    ) -> Result<Arc<Self>, String> {
        Ok(Arc::new(Self {
            session: RwLock::new(Session::default()),
            draining: AtomicBool::new(false),
            session_published: tokio::sync::Notify::new(),
            verification_wait,
            pending_since: RwLock::new(None),
            credentials: RwLock::new(Credentials::default()),
            credential_epoch: AtomicU64::new(1),
            gate: RwLock::new(CancellationToken::new()),
            events,
            in_flight: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
            catalog_refresher: std::sync::OnceLock::new(),
            catalog_miss: tokio::sync::Mutex::new(None),
            embedding_catalog: tokio::sync::Mutex::new(None),
            #[cfg(test)]
            pause: std::sync::Mutex::new(None),
        }))
    }

    pub fn draining(&self) -> bool {
        self.draining.load(Ordering::Acquire)
    }

    /// Cancels deliveries only when the Local API drain deadline has forced
    /// the backend to stop. The resulting audit is protection-revoked rather
    /// than a client cancellation.
    pub fn stop_for_shutdown(&self) {
        self.revoke_deliveries();
    }

    /// How a request for a model the catalog lacks has it read again.
    pub fn set_catalog_refresher(&self, refresher: CatalogRefresher) {
        let _ = self.catalog_refresher.set(refresher);
    }

    /// Reads the catalog again for an unknown model, unless one just did.
    /// Requests that arrive meanwhile wait for that read and share it.
    async fn refresh_catalog_for_miss(&self) {
        let Some(refresh) = self.catalog_refresher.get() else {
            return;
        };
        let mut last = self.catalog_miss.lock().await;
        if last.is_some_and(|last| last.elapsed() < CATALOG_MISS_REFRESH) {
            return;
        }
        refresh().await;
        *last = Some(tokio::time::Instant::now());
    }

    /// Cancel every delivery admitted so far; called after any state change
    /// that invalidates earlier admissions.
    fn revoke_deliveries(&self) {
        let previous = std::mem::replace(&mut *write(&self.gate), CancellationToken::new());
        previous.cancel();
    }

    // State is guarded by std locks: writers are the desktop shell's event
    // handlers (synchronous), readers never hold a guard across an await.
    /// Catalog-only updates affect subsequent admissions, not existing requests.
    /// Identity, credentials and explicit stop retain their revocation barriers.
    pub fn publish(&self, session: Session) {
        let mut current = write(&self.session);
        let revoke = current.generation != session.generation
            || current.epoch != session.epoch
            || current.session_id != session.session_id
            || current.service.is_some() != session.service.is_some()
            || current.verified != session.verified
            || current.catalog.is_some() != session.catalog.is_some();
        // A stopped session publishes no session id; one that goes on does.
        let pending = session.session_id.is_some()
            && !(session.verified && session.service.is_some() && session.catalog.is_some());
        *current = session;
        {
            let mut since = write(&self.pending_since);
            *since = pending.then(|| since.unwrap_or_else(tokio::time::Instant::now));
        }
        drop(current);
        if revoke {
            self.revoke_deliveries();
        }
        self.session_published.notify_waiters();
    }

    /// Waits while a session the user intends is starting, re-verifying or
    /// being retried, until `verification_wait` after it stopped being
    /// verified. Once an outage lasts longer, requests are refused at once.
    async fn verification_settled(&self) {
        loop {
            let published = self.session_published.notified();
            tokio::pin!(published);
            published.as_mut().enable();
            let Some(since) = *read(&self.pending_since) else {
                return;
            };
            let deadline = since + self.verification_wait;
            if tokio::time::timeout_at(deadline, published).await.is_err() {
                return;
            }
        }
    }

    pub fn session(&self) -> Session {
        read(&self.session).clone()
    }

    /// Replace the key in memory. Revocation is immediate: the epoch moves
    /// and admitted-but-unsent deliveries are cancelled before this returns.
    pub fn set_api_key(&self, key: Option<String>) {
        write(&self.credentials).api_key = key;
        self.credential_epoch.fetch_add(1, Ordering::SeqCst);
        self.revoke_deliveries();
    }

    pub fn set_tokens(&self, tokens: TokenSet) {
        {
            let mut credentials = write(&self.credentials);
            // Periodic reconciliation republishes the same set. It must not
            // revoke valid requests unless a credential actually changed.
            if credentials.tokens == tokens {
                return;
            }
            credentials.tokens = tokens;
        }
        self.credential_epoch.fetch_add(1, Ordering::SeqCst);
        self.revoke_deliveries();
    }

    pub fn tokens(&self) -> TokenSet {
        read(&self.credentials).tokens.clone()
    }

    /// Read the model list through the verifier of `generation`; the caller
    /// publishes it under `epoch`. A result for another generation or a newer
    /// epoch is refused here so it can never be published stale.
    pub async fn fetch_catalog(&self, generation: u64, epoch: u64) -> Result<Catalog, String> {
        let service = {
            let session = read(&self.session);
            if session.generation != generation || session.epoch != epoch {
                return Err("The gateway's identity changed while reading the model list".into());
            }
            session.service.clone().ok_or("Protection is not running")?
        };
        let key = read(&self.credentials).api_key.clone();
        let body = fetch_model_list(service, key.as_deref(), "/v1/models")
            .await
            .map_err(|error| error.message)?;
        let catalog = Catalog::from_remote(&body, now_secs())?;
        let session = read(&self.session);
        if session.generation != generation || session.epoch != epoch {
            return Err("The gateway's identity changed while reading the model list".into());
        }
        Ok(catalog)
    }

    /// Read the separate embedding model list through the verifier of
    /// `generation`, as OpenRouter lists embedding models apart. A service
    /// without that list, such as a direct upstream, has no embedding models.
    pub async fn fetch_embedding_models(
        &self,
        generation: u64,
        epoch: u64,
    ) -> Result<Vec<CatalogModel>, String> {
        let changed = || "The gateway's identity changed while reading the model list".to_string();
        let service = {
            let session = read(&self.session);
            if session.generation != generation || session.epoch != epoch {
                return Err(changed());
            }
            session.service.clone().ok_or("Protection is not running")?
        };
        let key = read(&self.credentials).api_key.clone();
        let models = match fetch_model_list(service, key.as_deref(), EMBEDDING_MODELS_PATH).await {
            Ok(body) => Catalog::models_from_remote(&body)?,
            Err(error) if error.status == StatusCode::NOT_FOUND => Vec::new(),
            Err(error) => return Err(error.message),
        };
        let session = read(&self.session);
        if session.generation != generation || session.epoch != epoch {
            return Err(changed());
        }
        Ok(models)
    }

    /// Serialize only embedding catalog reads. Regular discovery and session
    /// publication never wait for this optional request.
    async fn check_embedding_catalog(
        &self,
        lease: &Lease,
        auth: &Auth,
        model: &str,
    ) -> Result<(), Rejection> {
        let delivery = read(&self.gate).clone();
        let read_catalog = async {
            let mut cache = self.embedding_catalog.lock().await;
            if !self.lease_valid(lease) {
                return Err(verification_changed());
            }
            let key = self.current_key(auth)?;
            let previous = cache.as_ref().filter(|catalog| {
                catalog.generation == lease.generation
                    && catalog.epoch == lease.epoch
                    && catalog.credential_epoch == auth.epoch
            });
            if let Some(catalog) = previous {
                let admission = catalog.admits(model);
                if admission.is_ok() || catalog.fetched_at.elapsed() < CATALOG_MISS_REFRESH {
                    return admission;
                }
            }
            let result =
                fetch_model_list(lease.service.clone(), Some(&key), EMBEDDING_MODELS_PATH).await;
            let result = match result {
                Ok(body) => Catalog::models_from_remote(&body).map_err(|_| {
                    Rejection::catalog_unavailable("The embedding model list is malformed")
                }),
                // The separate catalog is unavailable in direct-upstream mode.
                Err(error) if error.status == StatusCode::NOT_FOUND => Ok(Vec::new()),
                Err(error) => Err(error),
            };
            if !self.lease_valid(lease) || delivery.is_cancelled() {
                return Err(verification_changed());
            }
            let (models, error) = match result {
                Ok(models) => (models, None),
                Err(error) => (
                    previous.map_or_else(Vec::new, |catalog| catalog.models.clone()),
                    Some(error),
                ),
            };
            let catalog = EmbeddingCatalog {
                generation: lease.generation,
                epoch: lease.epoch,
                credential_epoch: auth.epoch,
                fetched_at: tokio::time::Instant::now(),
                models,
                error,
            };
            let admission = catalog.admits(model);
            *cache = Some(catalog);
            admission
        };
        tokio::select! {
            biased;
            _ = delivery.cancelled() => Err(verification_changed()),
            result = read_catalog => result,
        }
    }

    /// The verified session, or the rejection to send instead.
    fn verified_session(&self) -> Result<Lease, Rejection> {
        let session = read(&self.session);
        match (&session.service, session.verified, &session.catalog) {
            (Some(service), true, Some(_)) => Ok(Lease {
                generation: session.generation,
                epoch: session.epoch,
                session_id: session
                    .session_id
                    .clone()
                    .unwrap_or_else(|| "unscoped".to_string()),
                service: service.clone(),
            }),
            _ => Err(Rejection::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "gateway_not_verified",
                format!(
                    "{PRODUCT_NAME} is not protecting right now, so the request was not sent. \
                     It is retried automatically; `pap status` shows the reason"
                ),
            )
            .retry_after(
                session
                    .session_id
                    .is_some()
                    .then_some(VERIFICATION_RETRY_SECS),
            )),
        }
    }

    /// Re-check a lease right before sending upstream.
    fn lease_valid(&self, lease: &Lease) -> bool {
        let session = read(&self.session);
        session.verified
            && session.generation == lease.generation
            && session.epoch == lease.epoch
            && session.catalog.is_some()
    }

    fn authorize(&self, headers: &HeaderMap, path: &str) -> Result<Auth, Rejection> {
        let token = presented_token(headers).ok_or_else(|| {
            Rejection::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                format!("Missing API key. Use the Local API token shown in {PRODUCT_NAME}."),
            )
        })?;
        let epoch = self.credential_epoch.load(Ordering::SeqCst);
        let agent = read(&self.credentials)
            .tokens
            .agent_for(&token)
            .map(str::to_string)
            .ok_or_else(|| {
                Rejection::new(
                    StatusCode::UNAUTHORIZED,
                    "unauthorized",
                    format!(
                        "The agent token is not active. If protection is off, start it \
                         (`pap start`); otherwise reconnect the agent in {PRODUCT_NAME}"
                    ),
                )
            })?;
        if !agent_allows(&agent, path) {
            return Err(Rejection::new(
                StatusCode::FORBIDDEN,
                "forbidden",
                "This agent's token is not valid for this endpoint",
            ));
        }
        Ok(Auth {
            agent,
            token,
            epoch,
        })
    }

    /// The API key to send, provided the credentials that admitted this
    /// request are still exactly in force.
    fn current_key(&self, auth: &Auth) -> Result<String, Rejection> {
        if self.credential_epoch.load(Ordering::SeqCst) != auth.epoch {
            return Err(Rejection::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "credentials_changed",
                "Credentials changed while the request was being read; send it again",
            ));
        }
        let credentials = read(&self.credentials);
        if credentials.tokens.agent_for(&auth.token) != Some(auth.agent.as_str()) {
            return Err(Rejection::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "The agent token was revoked",
            ));
        }
        credentials.api_key.clone().ok_or_else(|| {
            Rejection::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "api_key_missing",
                format!("No {SERVICE_NAME} API key is saved in {PRODUCT_NAME}"),
            )
        })
    }

    fn emit(&self, event: ProxyEvent) {
        let _ = self.events.try_send(event);
    }

    pub fn event_sender(&self) -> mpsc::Sender<ProxyEvent> {
        self.events.clone()
    }
}

/// Permission to forward one request through a specific verified session.
struct Lease {
    generation: u64,
    epoch: u64,
    session_id: String,
    service: Arc<dyn VerifiedService>,
}

/// Who a request was admitted as, and under which credential epoch.
struct Auth {
    agent: String,
    token: String,
    epoch: u64,
}

fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Debug)]
struct Rejection {
    status: StatusCode,
    code: &'static str,
    message: String,
    /// Seconds after which the same request may succeed.
    retry_after: Option<u64>,
}

impl Rejection {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            retry_after: None,
        }
    }

    fn catalog_unavailable(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            "model_catalog_unavailable",
            message,
        )
    }

    fn retry_after(mut self, seconds: Option<u64>) -> Self {
        self.retry_after = seconds;
        self
    }

    fn response(&self, surface: Surface) -> Response {
        let mut response = error_response(surface, self.status, self.code, &self.message);
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        if self.code == "shutdown_in_progress" {
            response
                .headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
        }
        response
    }
}

fn verification_changed() -> Rejection {
    Rejection::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "gateway_not_verified",
        "The gateway's verification changed while the request was being read",
    )
    .retry_after(Some(VERIFICATION_RETRY_SECS))
}

/// Bind the local endpoint synchronously and exclusively. A busy port surfaces
/// here, before the app can start or connect anything.
pub fn bind_std(addr: SocketAddr) -> Result<std::net::TcpListener, String> {
    std::net::TcpListener::bind(addr).map_err(|error| format!("Cannot listen on {addr}: {error}"))
}

pub async fn serve(
    state: Arc<ProxyState>,
    listener: std::net::TcpListener,
    drain: CancellationToken,
    close: CancellationToken,
) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("Cannot configure the local listener: {error}"))?;
    let listener = TcpListener::from_std(listener)
        .map_err(|error| format!("Cannot use the local listener: {error}"))?;
    let state_for_drain = state.clone();
    let drain_signal = async move {
        drain.cancelled().await;
        state_for_drain.draining.store(true, Ordering::Release);
    };
    let drain = desktop_core::serve::serve_with_drain(
        listener,
        router(state.clone()),
        routes::draining_router(state),
        MAX_CONNECTIONS,
        drain_signal,
        close.cancelled_owned(),
    )
    .await;
    // A rebind closes the listener before existing streams finish. Keep those
    // connections alive independently of the endpoint task.
    tokio::spawn(drain);
    Ok(())
}

async fn relay(
    state: Arc<ProxyState>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
    surface: Surface,
    path: &'static str,
) -> Response {
    // Only a recognized caller waits.
    let initial_auth = match state.authorize(&headers, path) {
        Ok(auth) => auth,
        Err(rejection) => return reject(&state, None, "POST", path, None, surface, rejection),
    };
    if state.draining() {
        let rejection = Rejection::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutdown_in_progress",
            "The Local API is restarting; retry shortly",
        )
        .retry_after(Some(SHUTDOWN_RETRY_SECS));
        return reject(
            &state,
            Some(initial_auth.agent),
            "POST",
            path,
            None,
            surface,
            rejection,
        );
    }
    state.verification_settled().await;
    // The restart that ends an outage changes the credential epoch; what was
    // read before the wait would refuse the request it waited for.
    let auth = match state.authorize(&headers, path) {
        Ok(auth) => auth,
        Err(rejection) => return reject(&state, None, "POST", path, None, surface, rejection),
    };
    let agent = auth.agent.clone();
    let Ok(mut permit) = state.in_flight.clone().try_acquire_owned() else {
        let rejection = Rejection::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many requests are in flight through the Local API; retry shortly",
        )
        .retry_after(Some(1));
        return reject(&state, Some(agent), "POST", path, None, surface, rejection);
    };
    let lease = match state.verified_session() {
        Ok(lease) => lease,
        Err(rejection) => {
            return reject(&state, Some(agent), "POST", path, None, surface, rejection)
        }
    };
    if let Err(rejection) = state.current_key(&auth) {
        return reject(&state, Some(agent), "POST", path, None, surface, rejection);
    }
    let body_limit = if surface == Surface::ImageEdits {
        IMAGE_EDITS_MAX_BODY_BYTES
    } else {
        MAX_BODY_BYTES
    };
    let bytes = match tokio::time::timeout(BODY_READ_TIMEOUT, to_bytes(body, body_limit)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => {
            let rejection = Rejection::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_too_large",
                "The request body exceeds the Local API limit",
            );
            return reject(&state, Some(agent), "POST", path, None, surface, rejection);
        }
        Err(_) => {
            let rejection = Rejection::new(
                StatusCode::REQUEST_TIMEOUT,
                "request_timeout",
                "The request body was not received in time",
            );
            return reject(&state, Some(agent), "POST", path, None, surface, rejection);
        }
    };
    let model = match model_of(&headers, &bytes, surface).await {
        Ok(model) => model,
        Err(rejection) => {
            return reject(&state, Some(agent), "POST", path, None, surface, rejection)
        }
    };
    let mut admitted = check_catalog(&state, model.as_deref(), surface);
    if let Some(model_id) = model.as_deref().filter(|_| {
        admitted
            .as_ref()
            .is_err_and(|rejection| rejection.code == MODEL_NOT_FOUND)
    }) {
        // The read may take a while and must not hold a place in flight.
        drop(permit);
        if surface == Surface::Embeddings {
            let embedding = state.check_embedding_catalog(&lease, &auth, model_id).await;
            admitted = check_catalog(&state, Some(model_id), surface).or_else(|rejection| {
                if rejection.code == MODEL_NOT_FOUND {
                    embedding
                } else {
                    Err(rejection)
                }
            });
        } else {
            state.refresh_catalog_for_miss().await;
            admitted = check_catalog(&state, Some(model_id), surface);
        }
        permit = match state.in_flight.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                let rejection = Rejection::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    "Too many requests are in flight through the Local API; retry shortly",
                )
                .retry_after(Some(1));
                return reject(&state, Some(agent), "POST", path, model, surface, rejection);
            }
        };
    }
    let _permit = permit;
    // Take the delivery token first, then re-validate session and credentials:
    // a revocation after this point cancels the token, and the send below is
    // raced against it, so nothing admitted here can leave once revoked.
    let delivery = read(&state.gate).clone();
    if !state.lease_valid(&lease) {
        return reject(
            &state,
            Some(agent),
            "POST",
            path,
            model,
            surface,
            verification_changed(),
        );
    }
    if let Err(rejection) = admitted {
        return reject(&state, Some(agent), "POST", path, model, surface, rejection);
    }
    let key = match state.current_key(&auth) {
        Ok(key) => key,
        Err(rejection) => {
            return reject(&state, Some(agent), "POST", path, model, surface, rejection)
        }
    };
    #[cfg(test)]
    {
        let pause = state.pause.lock().ok().and_then(|slot| slot.clone());
        if let Some((reached, resume)) = pause {
            reached.notify_one();
            resume.notified().await;
        }
    }
    forward(
        state,
        lease.service,
        lease.generation,
        &lease.session_id,
        &key,
        &agent,
        surface,
        path,
        uri.path_and_query()
            .cloned()
            .unwrap_or_else(|| PathAndQuery::from_static(path)),
        &headers,
        bytes,
        model,
        delivery,
    )
    .await
}

fn check_catalog(
    state: &ProxyState,
    model: Option<&str>,
    surface: Surface,
) -> Result<(), Rejection> {
    let model = model.ok_or_else(|| {
        Rejection::new(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "The request body must contain a string `model`",
        )
    })?;
    let session = read(&state.session);
    let catalog = session.catalog.as_ref().ok_or_else(|| {
        Rejection::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_not_verified",
            "The verified model list is not available",
        )
    })?;
    let entry = catalog.get(model).ok_or_else(|| {
        Rejection::new(
            StatusCode::NOT_FOUND,
            MODEL_NOT_FOUND,
            format!("`{model}` is not in the verified model list; `pap models list` shows the available ones"),
        )
    })?;
    if !entry.supports(surface) {
        return Err(Rejection::new(
            StatusCode::BAD_REQUEST,
            "model_endpoint_unavailable",
            format!(
                "`{model}` has no confirmed {} support; choose a compatible model",
                surface.path()
            ),
        ));
    }
    Ok(())
}

async fn fetch_model_list(
    service: Arc<dyn VerifiedService>,
    key: Option<&str>,
    path: &'static str,
) -> Result<Value, Rejection> {
    let mut request = Request::get(path).header(header::ACCEPT_ENCODING, "identity");
    if let Some(key) = key {
        request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    let request = request
        .body(Body::empty())
        .map_err(|_| Rejection::catalog_unavailable("Cannot build the model list request"))?;
    tokio::time::timeout(Duration::from_secs(30), async {
        let response = service.call(request, None).await;
        if let Some(refusal) = response.extensions().get::<VerifierRefusal>().copied() {
            let rejection = verifier_rejection(response, refusal).await;
            return Err(if rejection.status == StatusCode::SERVICE_UNAVAILABLE {
                // Only the catalog read could have left; inference is safe to retry.
                rejection.retry_after(Some(VERIFICATION_RETRY_SECS))
            } else {
                rejection
            });
        }
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(service_key_rejection(response).await);
        }
        if !response.status().is_success() {
            return Err(Rejection::new(
                response.status(),
                "model_catalog_unavailable",
                format!(
                    "The model list request failed with HTTP {}",
                    response.status().as_u16()
                ),
            ));
        }
        let bytes = to_bytes(response.into_body(), MAX_BODY_BYTES)
            .await
            .map_err(|_| Rejection::catalog_unavailable("The model list could not be read"))?;
        serde_json::from_slice(&bytes)
            .map_err(|_| Rejection::catalog_unavailable("The model list is not valid JSON"))
    })
    .await
    .map_err(|_| {
        Rejection::new(
            StatusCode::GATEWAY_TIMEOUT,
            "upstream_timeout",
            "The verified gateway did not answer the model list request",
        )
    })?
}

#[allow(clippy::too_many_arguments)]
async fn forward(
    state: Arc<ProxyState>,
    service: Arc<dyn VerifiedService>,
    generation: u64,
    session_id: &str,
    key: &str,
    agent: &str,
    surface: Surface,
    path: &str,
    target: PathAndQuery,
    headers: &HeaderMap,
    body: Bytes,
    model: Option<String>,
    delivery: CancellationToken,
) -> Response {
    let request_id = new_id();
    let dropped = hop_by_hop_names(headers);
    let mut request = Request::builder().method("POST").uri(target);
    for (name, value) in headers {
        let name = name.as_str();
        if !dropped.contains(name)
            && !matches!(
                name,
                "host"
                    | "content-length"
                    | "authorization"
                    | "x-api-key"
                    | "x-aci-tag"
                    | "accept-encoding"
            )
        {
            request = request.header(name, value);
        }
    }
    let request = match request
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        // Request unencoded bytes so usage is readable without changing the receipt digest.
        .header(header::ACCEPT_ENCODING, "identity")
        .body(Body::from(body))
    {
        Ok(request) => request,
        Err(_) => {
            let rejection = Rejection::new(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "The request path or headers are invalid",
            );
            return reject(
                &state,
                Some(agent.to_string()),
                "POST",
                path,
                model,
                surface,
                rejection,
            );
        }
    };
    let context = ForwardContext {
        generation,
        request_id: request_id.clone(),
        session_id: session_id.to_string(),
        agent: agent.to_string(),
        model: model.clone(),
        at: now_secs(),
    };
    if delivery.is_cancelled() {
        let rejection = Rejection::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "revoked",
            "Credentials or the verified session were revoked before the request was sent; \
             send it again",
        );
        return reject(
            &state,
            Some(agent.to_string()),
            "POST",
            path,
            model,
            surface,
            rejection,
        );
    }
    // Once the verifier call is polled, bytes may have reached the service.
    let upstream = match call_verified(service, request, Some(context), &delivery).await {
        Ok(response) => response,
        Err(rejection) => {
            return reject_after_send(
                &state, generation, request_id, session_id, agent, path, model, surface, rejection,
            );
        }
    };
    if let Some(refusal) = upstream.extensions().get::<VerifierRefusal>().copied() {
        let rejection = verifier_rejection(upstream, refusal).await;
        return reject_with_context(
            &state,
            generation,
            request_id,
            session_id.to_string(),
            Some(agent.to_string()),
            "POST",
            path,
            model,
            surface,
            rejection,
            refusal != VerifierRefusal::NotSent,
        );
    }
    if upstream.status() == StatusCode::UNAUTHORIZED {
        let rejection = service_key_rejection(upstream).await;
        return reject_after_send(
            &state, generation, request_id, session_id, agent, path, model, surface, rejection,
        );
    }
    let status = upstream.status().as_u16();
    let streamed = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"));
    let receipt_id = upstream
        .headers()
        .get("x-receipt-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    state.emit(ProxyEvent {
        generation,
        request_id: request_id.clone(),
        session_id: session_id.to_string(),
        agent: Some(agent.to_string()),
        method: "POST".to_string(),
        path: path.to_string(),
        model: model.clone(),
        status,
        streamed,
        receipt_id: receipt_id.clone(),
        receipt: None,
        verified: None,
        response_interruption: None,
        detail: String::new(),
        at: now_secs(),
        local_policy_applied: None,
        rewritten: None,
        left_device: true,
        input_tokens: None,
        output_tokens: None,
        cache_read_tokens: None,
        cache_write_tokens: None,
        cost_usd: None,
        image_count: None,
        audio_seconds: None,
        speech_characters: None,
    });
    let dropped = hop_by_hop_names(upstream.headers());
    let mut builder = Response::builder().status(upstream.status().as_u16());
    for (name, value) in upstream.headers() {
        if !dropped.contains(name.as_str()) {
            builder = builder.header(name.as_str(), value.as_bytes());
        }
    }
    let event_request_id = request_id;
    let event_session_id = session_id.to_string();
    let event_agent = agent.to_string();
    let event_path = path.to_string();
    let event_model = model;
    let event_receipt_id = receipt_id;
    let body = deliver_body(upstream.into_body(), delivery, move || {
        Some(UsageReport {
            capture: Some(UsageCapture::new(streamed, surface)),
            state,
            event: ProxyEvent {
                generation,
                request_id: event_request_id,
                session_id: event_session_id,
                agent: Some(event_agent),
                method: "POST".to_string(),
                path: event_path,
                model: event_model,
                status,
                streamed,
                receipt_id: event_receipt_id,
                receipt: None,
                verified: None,
                response_interruption: None,
                detail: String::new(),
                at: now_secs(),
                local_policy_applied: None,
                rewritten: None,
                left_device: true,
                input_tokens: None,
                output_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                cost_usd: None,
                image_count: None,
                audio_seconds: None,
                speech_characters: None,
            },
        })
    });
    builder.body(body).unwrap_or_else(|_| {
        error_response(
            surface,
            StatusCode::BAD_GATEWAY,
            "upstream_unreachable",
            "The verified gateway returned an unusable response",
        )
    })
}

async fn verifier_rejection(response: Response, refusal: VerifierRefusal) -> Rejection {
    // Agents parse the provider's error envelope, not plain text.
    let status = response.status();
    let reason = to_bytes(response.into_body(), 4096)
        .await
        .map(|body| String::from_utf8_lossy(&body).trim().to_string())
        .unwrap_or_default();
    let (code, message, retry) = match status {
        StatusCode::BAD_GATEWAY => (
            "upstream_unreachable",
            format!(
                "{PRODUCT_NAME} could not reach the service ({reason}); check the network. \
                 `pap status` shows details"
            ),
            None,
        ),
        // Only a request that provably never left is safe to send again.
        StatusCode::SERVICE_UNAVAILABLE if refusal == VerifierRefusal::Interrupted => (
            "revoked",
            format!("{PRODUCT_NAME} stopped the request: {reason}"),
            None,
        ),
        StatusCode::SERVICE_UNAVAILABLE => (
            "gateway_not_verified",
            format!("{PRODUCT_NAME} did not send the request: {reason}"),
            Some(VERIFICATION_RETRY_SECS),
        ),
        _ => ("invalid_request_error", reason, None),
    };
    Rejection::new(status, code, message).retry_after(retry)
}

async fn service_key_rejection(response: Response) -> Rejection {
    // The service refused the profile key sent by the Local API.
    let reason = to_bytes(response.into_body(), 4096)
        .await
        .ok()
        .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
        .and_then(|body| Some(format!(" ({})", body["error"]["message"].as_str()?)))
        .unwrap_or_default();
    Rejection::new(
        StatusCode::UNAUTHORIZED,
        "service_key_rejected",
        format!(
            "The provider rejected the API key saved in {PRODUCT_NAME}{reason}; the agent's \
             token is fine. Replace the key (`pap profiles verify <profile> --replace-key`) \
             or sign in again (`pap profiles login <profile>`)"
        ),
    )
}

fn deliver_body(
    upstream: Body,
    delivery: CancellationToken,
    make_report: impl FnOnce() -> Option<UsageReport> + Send + 'static,
) -> Body {
    let mut stream = upstream.into_data_stream();
    Body::from_stream(async_stream::stream! {
        let mut report = make_report();
        loop {
            let chunk = tokio::select! {
                biased;
                _ = delivery.cancelled() => {
                    if let Some(report) = &mut report {
                        report.event.status = 502;
                        report.event.response_interruption = Some(ResponseInterruption::ProtectionRevoked);
                        report.event.detail = "Response stream interrupted because protection or credentials were revoked".into();
                    }
                    yield Err(std::io::Error::other("Response delivery revoked"));
                    break;
                }
                chunk = stream.next() => chunk,
            };
            let Some(chunk) = chunk else { break; };
            match chunk {
                Ok(bytes) => {
                    if let Some(capture) = report.as_mut().and_then(|report| report.capture.as_mut()) {
                        capture.push(&bytes);
                    }
                    yield Ok::<Bytes, std::io::Error>(bytes);
                }
                Err(error) => {
                    if let Some(report) = &mut report {
                        report.event.status = 502;
                        report.event.detail = "Upstream response stream interrupted".into();
                    }
                    yield Err(std::io::Error::other(error));
                    break;
                }
            }
        }
    })
}

async fn call_verified(
    service: Arc<dyn VerifiedService>,
    request: Request<Body>,
    context: Option<ForwardContext>,
    delivery: &CancellationToken,
) -> Result<Response, Rejection> {
    let call = async move {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            service.call(request, context)
        })) {
            Ok(future) => std::panic::AssertUnwindSafe(future).catch_unwind().await,
            Err(panic) => Err(panic),
        }
    };
    tokio::select! {
        biased;
        _ = delivery.cancelled() => Err(Rejection::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "revoked",
            "Credentials or the verified session were revoked before the service answered; \
             whether the request was delivered is unknown",
        )),
        result = tokio::time::timeout(VERIFIER_CALL_TIMEOUT, call) => match result {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => Err(Rejection::new(
                StatusCode::BAD_GATEWAY,
                "upstream_unreachable",
                "The verified upstream handler failed before returning a response",
            )),
            Err(_) => Err(Rejection::new(
                StatusCode::GATEWAY_TIMEOUT,
                "upstream_timeout",
                "The verified upstream did not return a response in time",
            )),
        },
    }
}

/// Standard hop-by-hop names plus whatever the `Connection` header names.
pub fn hop_by_hop_names(headers: &HeaderMap) -> HashSet<String> {
    let mut names: HashSet<String> = HOP_BY_HOP.iter().map(|name| name.to_string()).collect();
    for value in headers.get_all(header::CONNECTION) {
        if let Ok(value) = value.to_str() {
            names.extend(
                value
                    .split(',')
                    .map(|token| token.trim().to_ascii_lowercase())
                    .filter(|token| !token.is_empty()),
            );
        }
    }
    names
}

#[allow(clippy::too_many_arguments)]
fn reject(
    state: &ProxyState,
    agent: Option<String>,
    method: &str,
    path: &str,
    model: Option<String>,
    surface: Surface,
    rejection: Rejection,
) -> Response {
    let session = state.session();
    let generation = session.generation;
    let session_id = session.session_id.unwrap_or_else(|| "unscoped".to_string());
    reject_with_context(
        state,
        generation,
        new_id(),
        session_id,
        agent,
        method,
        path,
        model,
        surface,
        rejection,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn reject_after_send(
    state: &ProxyState,
    generation: u64,
    request_id: String,
    session_id: &str,
    agent: &str,
    path: &str,
    model: Option<String>,
    surface: Surface,
    rejection: Rejection,
) -> Response {
    reject_with_context(
        state,
        generation,
        request_id,
        session_id.to_string(),
        Some(agent.to_string()),
        "POST",
        path,
        model,
        surface,
        rejection,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn reject_with_context(
    state: &ProxyState,
    generation: u64,
    request_id: String,
    session_id: String,
    agent: Option<String>,
    method: &str,
    path: &str,
    model: Option<String>,
    surface: Surface,
    rejection: Rejection,
    left_device: bool,
) -> Response {
    state.emit(ProxyEvent {
        generation,
        request_id,
        session_id,
        agent,
        method: method.to_string(),
        path: path.to_string(),
        model,
        status: rejection.status.as_u16(),
        streamed: false,
        receipt_id: None,
        receipt: None,
        verified: None,
        response_interruption: None,
        detail: rejection.message.clone(),
        at: now_secs(),
        local_policy_applied: None,
        rewritten: None,
        left_device,
        input_tokens: None,
        output_tokens: None,
        cache_read_tokens: None,
        cache_write_tokens: None,
        cost_usd: None,
        image_count: None,
        audio_seconds: None,
        speech_characters: None,
    });
    rejection.response(surface)
}

/// An error in the surface's own envelope so the agent can display it.
fn error_response(surface: Surface, status: StatusCode, code: &str, message: &str) -> Response {
    let body = match surface {
        Surface::Messages => {
            json!({ "type": "error", "error": { "type": code, "message": message } })
        }
        _ => json!({ "error": { "message": message, "type": code, "code": code } }),
    };
    let mut response = (status, Json(body)).into_response();
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_str(&format!("Bearer realm=\"{PRODUCT_NAME}\""))
                .unwrap_or_else(|_| HeaderValue::from_static("Bearer")),
        );
    }
    response
}

fn presented_token(headers: &HeaderMap) -> Option<String> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
        });
    let api_key = headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok());
    bearer
        .or(api_key)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}

fn new_id() -> String {
    let mut bytes = [0u8; 16];
    SysRng
        .try_fill_bytes(&mut bytes)
        .expect("the system random source failed");
    hex::encode(bytes)
}

#[cfg(test)]
mod tests;
