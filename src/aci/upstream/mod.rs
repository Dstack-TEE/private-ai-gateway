//! Upstream backend abstraction for the aggregator.
//!
//! The aggregator forwards a chat-completion request to an upstream
//! after ACI-side hashing. Different upstream providers (Chutes,
//! Tinfoil, NEAR AI, Privatemode, Phala dstack-vllm-proxy, raw OpenAI-compatible
//! endpoints) speak slightly different dialects on top of the OpenAI
//! base. We isolate that with the small trait defined here so:
//!
//! * the per-request flow in the service layer never special-cases a
//!   provider;
//! * future provider adapters plug in by name without touching the hot
//!   path (§1.2: every TEE-attesting upstream is verified before it
//!   serves, over the channel that verification bound).
//!
//! The first concrete backend is [`OpenAICompatibleBackend`]: it
//! speaks the bare OpenAI `POST /v1/chat/completions` surface. That
//! is enough to front a stock vLLM, a dstack-vllm-proxy in
//! trust-this-only mode, or any OpenAI-shaped endpoint, and is the
//! simplest thing the aggregator can forward to today.

use std::collections::HashMap;
use std::pin::Pin;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{stream, Stream};

use crate::aci::receipt::UpstreamVerifiedEvent;
use crate::aggregator::upstream_config::UpstreamProvider;
use crate::endpoint::Endpoint;
pub use crate::sse_protocol::SseProtocol;

mod body;
mod cache_salt;
mod chutes;
mod near;
mod openai;
mod privatemode;
pub mod request_id;
mod router;
mod streaming_usage;
mod tls;
mod zero_g;

pub use body::MAX_BUFFERED_UPSTREAM_RESPONSE_BYTES;
pub(crate) use body::{collect_buffered_upstream_body, read_buffered_upstream_response};
pub use cache_salt::CacheSaltField;
pub use chutes::{
    ChutesProviderBackend, ChutesSessionStore, ChutesVerifiedDiscovery, ChutesVerifiedInstance,
};
pub use near::{NearAiBackend, EVENT_UPSTREAM_RESPONSE_ATTESTED};
pub use openai::OpenAICompatibleBackend;
pub(crate) use privatemode::{forwarding_client, readiness_client};
pub use privatemode::{
    PrivatemodeDeploymentConfigError, PrivatemodeProviderBackend, PrivatemodeProxyDeployment,
};
pub use router::{ModelRoute, ModelRouterBackend};
pub(crate) use streaming_usage::supports_streaming_usage;
pub use streaming_usage::StreamingUsage;
pub use tls::{observing_spki_client, SpkiObservations};
pub(crate) use zero_g::{broker_api, VerifiedProvider, TRUST_MODE_HEADER};
pub use zero_g::{ZeroGProviderBackend, ZERO_G_E2EE_ALGORITHM, ZERO_G_PROVIDER};

use openai::request_model_id;

pub const DEFAULT_UPSTREAM_CONNECT_TIMEOUT_SECONDS: u64 = 10;
pub const DEFAULT_UPSTREAM_READ_TIMEOUT_SECONDS: u64 = 600;

#[derive(Debug, Clone, Default)]
pub struct UpstreamRequest {
    /// Internal user secret, consumed by model routing before forwarding.
    pub cache_salt: Option<crate::middleware::cache_salt::CacheSalt>,
    /// Shared file bytes, encoded once after route selection and model rewrite.
    pub form: Option<std::sync::Arc<crate::middleware::media::MediaForm>>,
    /// Matches `body`; absent for JSON requests.
    pub content_type: Option<String>,
    pub body: Bytes,
    pub headers: HashMap<String, String>,
    pub path: Option<String>,
    pub target_route_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PreparedUpstreamRequest {
    pub request: UpstreamRequest,
    pub upstream_name: String,
    pub url_origin: Option<String>,
    pub model_id: String,
    pub route_id: Option<String>,
    /// Whether the selected route is an attested (TEE) provider. Only
    /// `Some(true)` is eligible when the effective policy requires verified
    /// serving — a TEE-only endpoint (§1.2), `provider.aci_verified`, or a
    /// pinned ACI session. Unconstrained requests may use any classification;
    /// their receipts still record the verification outcome.
    pub is_tee: Option<bool>,
}

impl PreparedUpstreamRequest {
    pub(crate) async fn encode_media(&mut self) -> Result<(), UpstreamError> {
        if let Some(form) = self.request.form.take() {
            let params = serde_json::from_slice(&self.request.body)
                .map_err(|_| UpstreamError::InvalidRequest("invalid media metadata".into()))?;
            let (body, content_type) = form.encode(&params).await?;
            self.request.body = body;
            self.request.content_type = Some(content_type);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct UpstreamResponse {
    pub status_code: u16,
    pub body: Vec<u8>,
    pub headers: HashMap<String, String>,
    /// The instance that actually served this request, when the backend fronts
    /// several (Chutes: the serving instance id). Lets the receipt cite that
    /// instance's attested session; `None` for single-channel backends.
    pub served_instance_id: Option<String>,
    /// Supplemental signature verification to record in the receipt. This
    /// does not select the session cited by the receipt.
    pub response_attestation: Option<serde_json::Map<String, serde_json::Value>>,
}

pub type UpstreamBodyStream = Pin<Box<dyn Stream<Item = Result<Bytes, UpstreamError>> + Send>>;

pub struct UpstreamStreamResponse {
    pub status_code: u16,
    pub headers: HashMap<String, String>,
    pub body: UpstreamBodyStream,
    /// See [`UpstreamResponse::served_instance_id`].
    pub served_instance_id: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    /// No route can serve the request: an unknown model, or a route the
    /// gateway cannot resolve. Reported to the client as a 404 carrying this
    /// text. A malformed request is [`Self::InvalidRequest`].
    #[error("upstream routing error: {0}")]
    Routing(String),
    /// The caller's request cannot be forwarded as sent; nothing reached the
    /// upstream. Reported to the client as a 400 carrying this text, so it
    /// says only what is wrong with the request.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("upstream transport error: {0}")]
    Transport(String),
    #[error("upstream transport error: sse line overflow")]
    SseLineOverflow,
    #[error("upstream transport error: provider ended mid-event")]
    SseTruncated,
    #[error("upstream transport error: provider SSE envelope ended mid-event")]
    EnvelopeTruncated,
    /// The buffered HTTP body or decompressed Chutes response exceeded the
    /// gateway's size limit. Reported to the client as a 502.
    #[error("buffered upstream response exceeds the endpoint size limit")]
    ResponseTooLarge,
    /// A deadline the gateway's own HTTP client enforced (connect or read
    /// timeout) expired before the upstream answered. Kept apart from
    /// `Transport` because callers record it as 504 rather than 502: the
    /// upstream was reachable but did not answer in time.
    #[error("upstream timed out: {0}")]
    Timeout(String),
    #[error("upstream channel binding mismatch: {0}")]
    ChannelBindingMismatch(String),
    /// The provider's first response frame failed PSK authentication before
    /// delivery. Reverify this instance at most once.
    #[error("upstream response binding mismatch")]
    ResponseBindingMismatch { instance_id: String },
    /// The upstream answered `status` and the adapter withheld the body, which
    /// is unverified. Carries the status alone: an error's `Display` reaches
    /// logs, where a response body has no place. The service forwards it as
    /// that status with an empty body.
    #[error("upstream rejected request with status {status}")]
    Upstream { status: u16 },
}

/// Classify a reqwest failure. `is_timeout` walks the error's source chain,
/// so it covers the connect deadline, a `send()` that never got headers, and a
/// read deadline surfaced through a `bytes_stream()` chunk alike.
pub(crate) fn transport_error(err: reqwest::Error) -> UpstreamError {
    if err.is_timeout() {
        UpstreamError::Timeout(err.to_string())
    } else {
        UpstreamError::Transport(err.to_string())
    }
}

/// Forward an OpenAI-compatible request to one upstream.
#[async_trait]
pub trait UpstreamBackend: Send + Sync {
    /// Stable identifier (e.g. `"openai-compatible"`, `"chutes"`).
    fn name(&self) -> &str;

    /// Origin (scheme + host + port) recorded in receipts.
    fn url_origin(&self) -> Option<&str>;

    /// Prepare an upstream request before verification and receipt
    /// hashing. Routers use this phase to select the concrete upstream
    /// and rewrite request bytes such as model aliases. Plain backends
    /// leave the request untouched.
    fn prepare(&self, req: UpstreamRequest) -> Result<PreparedUpstreamRequest, UpstreamError> {
        let model_id = request_model_id(&req.body).unwrap_or_default();
        Ok(PreparedUpstreamRequest {
            request: req,
            upstream_name: self.name().to_string(),
            url_origin: self.url_origin().map(str::to_string),
            model_id,
            route_id: None,
            is_tee: None,
        })
    }

    /// The configured provider of the upstream `route_id` selects. `None` means
    /// unknown. Wrappers must delegate.
    fn route_provider(&self, _route_id: &str) -> Option<UpstreamProvider> {
        None
    }

    /// Response wire protocol for the selected operation on this prepared
    /// backend. This is a trusted backend declaration, independent of paths and
    /// control-plane formats. Unknown backends publish receipts at clean EOF.
    /// Wrappers must delegate to the backend that will serve the request;
    /// implementations without protocol knowledge must explicitly return `None`.
    fn response_protocol(
        &self,
        req: &PreparedUpstreamRequest,
        operation: Endpoint,
    ) -> Option<SseProtocol>;

    /// Forward `req` to the upstream and return the response.
    async fn forward(&self, req: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError>;

    /// Forward a request after [`Self::prepare`] has selected and
    /// normalized the upstream request bytes.
    async fn forward_prepared(
        &self,
        req: PreparedUpstreamRequest,
    ) -> Result<UpstreamResponse, UpstreamError> {
        self.forward(req.request).await
    }

    /// Whether `req` can be served only over a verified channel binding. Such
    /// a request is held to the fail-closed verification gate even when the
    /// caller did not ask for verification, so an unverified provider is
    /// refused like any other verification failure.
    fn requires_verified_binding(&self, _req: &PreparedUpstreamRequest) -> bool {
        false
    }

    /// Forward a verified request. Backends that cannot enforce the
    /// verifier's channel bindings must fail closed.
    async fn forward_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamResponse, UpstreamError> {
        if !event.channel_bindings.is_empty() {
            return Err(UpstreamError::Transport(format!(
                "backend {} cannot enforce upstream channel bindings",
                self.name()
            )));
        }
        self.forward_prepared(req).await
    }

    /// Return the upstream's OpenAI-compatible model list.
    async fn models(&self) -> Result<UpstreamResponse, UpstreamError> {
        Err(UpstreamError::Transport(
            "upstream backend does not implement /v1/models".to_string(),
        ))
    }

    /// Forward `req` to the upstream and return an ordered byte stream.
    ///
    /// Implementations that cannot stream may use the default buffered
    /// adapter. Real OpenAI-compatible providers should override this
    /// so SSE chunks are forwarded as they arrive.
    async fn forward_stream(
        &self,
        req: UpstreamRequest,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        let response = self.forward(req).await?;
        let body = Bytes::from(response.body);
        Ok(UpstreamStreamResponse {
            status_code: response.status_code,
            headers: response.headers,
            body: Box::pin(stream::once(async move { Ok(body) })),
            served_instance_id: response.served_instance_id,
        })
    }

    /// Stream a request after [`Self::prepare`] has selected and
    /// normalized the upstream request bytes.
    async fn forward_stream_prepared(
        &self,
        req: PreparedUpstreamRequest,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        self.forward_stream(req.request).await
    }

    /// Streaming variant of [`Self::forward_verified_prepared`].
    async fn forward_stream_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        if !event.channel_bindings.is_empty() {
            return Err(UpstreamError::Transport(format!(
                "backend {} cannot enforce upstream channel bindings",
                self.name()
            )));
        }
        self.forward_stream_prepared(req).await
    }

    /// Legacy multi-instance attestation report for `model`, in the old
    /// dstack/chutes shape. Only the Chutes provider supports it; other
    /// backends fail so callers can fall back to the gateway's own report.
    async fn chutes_attestation_report(
        &self,
        _model: &str,
    ) -> Result<serde_json::Value, UpstreamError> {
        Err(UpstreamError::Routing(format!(
            "backend {} does not produce a chutes attestation report",
            self.name()
        )))
    }
}

#[cfg(test)]
pub(crate) mod tests;
