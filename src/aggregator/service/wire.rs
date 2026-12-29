use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::Stream;

use super::{ReceiptOwner, ServiceError};
use crate::aci::e2ee::{E2eeKdf, E2EE_REQUEST_SECRET_LEN};
use crate::aci::identity::SealedWorkloadKeyset;
use crate::aci::receipt::{ReceiptBuilder, SignedReceipt, UpstreamVerifiedEvent};
use crate::aggregator::metrics::RequestMode;

pub struct E2eeRequestParts<'a> {
    pub signing_algo: Option<&'a str>,
    pub client_public_key: Option<&'a str>,
    pub model_public_key: Option<&'a str>,
    pub version: Option<&'a str>,
    pub nonce: Option<&'a str>,
    pub timestamp: Option<&'a str>,
    /// `X-E2EE-Request-Key` (v2.1 only).
    pub request_key: Option<&'a str>,
}

pub struct E2eePreparedRequest {
    pub decrypted_body: Vec<u8>,
    pub context: E2eeRequestContext,
}

#[derive(Debug, Clone)]
pub struct E2eeRequestContext {
    pub(super) version: String,
    pub(super) algo: String,
    pub(super) aad_mode: E2eeAadMode,
    pub(super) request_model: String,
    pub(super) client_public_key_hex: String,
    pub(super) nonce: Option<String>,
    pub(super) timestamp: Option<u64>,
    /// The v2.1 request secret; response field keys mix it in.
    pub(super) request_secret: Option<RequestSecret>,
}

impl E2eeRequestContext {
    /// The request `model`: bound into the AAD and recorded as the
    /// receipt `model` (§7.3).
    pub fn request_model(&self) -> &str {
        &self.request_model
    }

    /// The key derivation for this request's ACI response fields.
    pub(super) fn response_kdf(&self) -> Result<E2eeKdf<'_>, super::E2eeError> {
        match (self.aad_mode, &self.request_secret) {
            (E2eeAadMode::AciV2, None) => Ok(E2eeKdf::V2),
            (E2eeAadMode::AciV2_1, Some(secret)) => Ok(E2eeKdf::V2_1Field {
                request_secret: &secret.0,
            }),
            _ => Err(super::E2eeError::EncryptionFailed),
        }
    }
}

/// The client's v2.1 request secret. `Debug` never prints it.
#[derive(Clone)]
pub(super) struct RequestSecret(pub(super) [u8; E2EE_REQUEST_SECRET_LEN]);

impl std::fmt::Debug for RequestSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RequestSecret(..)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum E2eeAadMode {
    /// The E2EE v2 path: JCS AAD.
    AciV2,
    /// The E2EE v2.1 path: JCS AAD under the v2.1 purposes, request-secret
    /// keys.
    AciV2_1,
    /// The inherited dstack-vllm-proxy path (`X-Signing-Algo`): no AAD.
    LegacyV1,
}

impl E2eeAadMode {
    /// The E2EE v2 or v2.1 path (JCS AAD), as opposed to the no-AAD legacy
    /// X-Signing-Algo compatibility mode. Per-part multimodal field paths
    /// exist only here.
    pub(super) fn is_aci(self) -> bool {
        matches!(self, Self::AciV2 | Self::AciV2_1)
    }
}

pub(super) enum E2eeDecryptor<'a> {
    Aci { key_id: &'a str, kdf: E2eeKdf<'a> },
    Legacy { signing_algo: &'a str },
}

#[derive(Debug, Clone)]
pub struct ForwardResult {
    pub receipt: SignedReceipt,
    /// Client-facing status: the upstream's, or 400 when the service remapped a
    /// client image-URL fetch failure. The receipt attests the matching body.
    pub upstream_status: u16,
    pub upstream_body: Vec<u8>,
    pub upstream_headers: std::collections::HashMap<String, String>,
    pub e2ee: Option<E2eeResponseInfo>,
}

pub enum MiddlewareForwardResult {
    Forwarded(Box<MiddlewareForwarded>),
    Stream(Box<MiddlewareStreamingForwarded>),
    UpstreamError(Box<MiddlewareUpstreamError>),
    /// Every candidate was attempted and failed without an HTTP response to
    /// relay. Carries the per-attempt outcomes so the caller can report each
    /// attempt (they are otherwise unrecoverable from the aggregated error)
    /// and derive an honest client status from the failure mix.
    AllFailed(Box<MiddlewareAllFailed>),
}

/// One candidate the failover walk abandoned.
///
/// `status` is the upstream's HTTP status when it answered (e.g. 429, after
/// the quota reclassification in `recorded_attempt_status`), 504 when a
/// deadline the gateway's own client enforces (connect or read timeout)
/// expired first, and 502 for any other non-HTTP failure (prepare,
/// verification, transport). `duration_ms` is the attempt's own wall time,
/// from preparing the candidate to abandoning it, so a timed-out attempt
/// records how long it was waited for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedAttempt {
    pub route_id: String,
    pub status: u16,
    pub duration_ms: u64,
    /// The request id the candidate stated in its response headers, when it
    /// answered and stated one.
    pub upstream_request_id: Option<String>,
}

pub struct MiddlewareAllFailed {
    /// Every candidate attempted, in the order tried. See [`FailedAttempt`]
    /// for how each status is chosen.
    ///
    /// Usage-report consumers: the caller reports these as attempt rows
    /// 0..N-1, and MAY additionally report one request-level summary row at
    /// attempt index N (currently only for 5xx aggregate errors) with an
    /// empty route and a gateway/upstream error source. A row with no route
    /// and a non-empty error source is a request-level summary, not an
    /// attempt; attempt counting must only consider rows that carry a route.
    pub failed_attempts: Vec<FailedAttempt>,
    /// The highest-priority underlying failure or a terminal gateway refusal.
    pub error: ServiceError,
}

pub struct MiddlewareForwarded {
    /// Validated gateway-derived usage for a buffered binary response.
    pub usage: Option<serde_json::Value>,
    pub receipt_id: String,
    pub receipt: MiddlewareReceiptDraft,
    pub upstream_status: u16,
    pub upstream_body: Vec<u8>,
    pub upstream_headers: std::collections::HashMap<String, String>,
    /// Which route served the request and the attested session id (if any).
    /// These are internal routing outcomes, not emitted as response headers;
    /// the committed reference for what happened is the receipt.
    pub selected_route: String,
    pub selected_endpoint: crate::endpoint::Endpoint,
    pub selected_format: crate::middleware::types::ProviderFormat,
    /// Failed-over candidates in the order tried (see [`FailedAttempt`]). The
    /// committed route is `selected_route`; these are surfaced so the caller can
    /// observe every attempt, not just the one that served the response.
    pub failed_attempts: Vec<FailedAttempt>,
    pub session_id: Option<String>,
}

pub struct MiddlewareStreamingForwarded {
    /// One selected body mode shared by source hashing and response decoding.
    pub is_sse: bool,
    pub receipt_id: String,
    pub keyset_digest: String,
    pub upstream_status: u16,
    pub upstream_headers: std::collections::HashMap<String, String>,
    pub body: ServiceResponseStream,
    /// Which route served the request and the attested session id (if any).
    /// These are internal routing outcomes, not emitted as response headers;
    /// the committed reference for what happened is the receipt.
    pub selected_route: String,
    pub selected_endpoint: crate::endpoint::Endpoint,
    pub selected_format: crate::middleware::types::ProviderFormat,
    /// Failed-over candidates in the order tried (see [`FailedAttempt`]). The
    /// committed route is `selected_route`; these are surfaced so the caller can
    /// observe every attempt, not just the one that served the response.
    pub failed_attempts: Vec<FailedAttempt>,
    pub session_id: Option<String>,
}

pub struct MiddlewareReceiptDraft {
    pub(super) session_lease: Option<crate::aggregator::session_store::SessionLease>,
    pub(super) receipt_id: String,
    pub(super) builder: ReceiptBuilder,
    pub(super) endpoint_path: String,
    pub(super) request_mode: RequestMode,
    pub(super) response_model: Arc<OnceLock<String>>,
}

/// The candidate whose upstream response the forwarder is waiting for.
///
/// Published so a request abandoned while that wait is in progress — the
/// client hung up before the upstream answered — can still be attributed to
/// the route that was serving it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlightAttempt {
    pub route_id: String,
    pub attempt_index: u32,
}

/// Per-request channel between the forwarder and the completion handler:
/// the reserved receipt id, the receipt draft handed over at end of stream,
/// the keyset committed in early response headers, and the candidate currently
/// in flight.
#[derive(Clone, Default)]
pub struct MiddlewareReceiptJournal {
    inner: Arc<Mutex<MiddlewareReceiptJournalState>>,
    pub(super) source_hash: crate::sse::SourceHash,
    pub(super) response_model: Arc<OnceLock<String>>,
}

#[derive(Default)]
struct MiddlewareReceiptJournalState {
    receipt_id: Option<String>,
    draft: Option<MiddlewareReceiptDraft>,
    early_response_keyset: Option<Arc<SealedWorkloadKeyset>>,
    in_flight: Option<InFlightAttempt>,
    /// Candidates the failover walk has abandoned so far, mirrored out of the
    /// forwarder's own list so a request cancelled mid-walk can still report
    /// them. Never read on a completed request (the forward result carries
    /// the authoritative list).
    abandoned: Vec<FailedAttempt>,
    /// How many of `abandoned` were sent the first-pass tier, set when the
    /// walk moves on to `user_tier`.
    abandoned_in_first_pass: usize,
    source_finished: bool,
    source_hash_finished: bool,
    /// Only matching trusted backend evidence permits publication before EOF.
    early_publication: bool,
}

impl MiddlewareReceiptJournal {
    pub(crate) fn set_early_publication(&self, eligible: bool) {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .early_publication = eligible;
    }
    pub(crate) fn early_publication(&self) -> bool {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .early_publication
    }
    pub(crate) fn set_early_response_keyset(&self, keyset: Arc<SealedWorkloadKeyset>) {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .early_response_keyset = Some(keyset);
    }

    pub(crate) fn early_response_keyset(&self) -> Option<Arc<SealedWorkloadKeyset>> {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .early_response_keyset
            .clone()
    }

    pub fn set_in_flight(&self, route_id: &str, attempt_index: u32) {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .in_flight = Some(InFlightAttempt {
            route_id: route_id.to_string(),
            attempt_index,
        });
    }

    pub fn in_flight(&self) -> Option<InFlightAttempt> {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .in_flight
            .clone()
    }

    /// No candidate is being waited on (e.g. the delayed capacity-retry
    /// pause): a request abandoned now is attributed to no route.
    pub fn clear_in_flight(&self) {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .in_flight = None;
    }

    pub fn record_abandoned(&self, attempt: FailedAttempt) {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .abandoned
            .push(attempt);
    }

    pub fn abandoned_attempts(&self) -> Vec<FailedAttempt> {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .abandoned
            .clone()
    }

    /// The first pass is over; later attempts carry `user_tier`.
    pub(super) fn end_first_pass(&self) {
        let mut inner = self
            .inner
            .lock()
            .expect("middleware receipt journal poisoned");
        inner.abandoned_in_first_pass = inner.abandoned.len();
    }

    /// [`Self::abandoned_attempts`] without those that were sent a first-pass
    /// tier the walk has since moved on from.
    pub(crate) fn abandoned_under_current_tier(&self) -> Vec<FailedAttempt> {
        let inner = self
            .inner
            .lock()
            .expect("middleware receipt journal poisoned");
        inner.abandoned[inner.abandoned_in_first_pass..].to_vec()
    }

    pub fn reserve_receipt_id(&self, receipt_id: String) {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .receipt_id = Some(receipt_id);
    }

    pub fn set(&self, draft: MiddlewareReceiptDraft) {
        let mut inner = self
            .inner
            .lock()
            .expect("middleware receipt journal poisoned");
        inner.receipt_id = Some(draft.receipt_id.clone());
        inner.draft = Some(draft);
    }

    pub fn take(&self) -> Option<MiddlewareReceiptDraft> {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .draft
            .take()
    }

    pub(crate) fn response_model(&self) -> Option<String> {
        self.response_model.get().cloned()
    }
    pub(crate) fn source_finished(&self) -> bool {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .source_finished
    }
    pub(crate) fn finish_source(&self) -> Result<(), ServiceError> {
        self.finish_source_hash()?;
        let mut inner = self
            .inner
            .lock()
            .expect("middleware receipt journal poisoned");
        inner.source_finished = true;
        Ok(())
    }
    pub(crate) fn finish_source_hash(&self) -> Result<(), ServiceError> {
        let hash = self.source_hash.finish();
        let mut inner = self
            .inner
            .lock()
            .expect("middleware receipt journal poisoned");
        if inner.source_hash_finished {
            return Ok(());
        }
        let Some(draft) = &mut inner.draft else {
            return Ok(());
        };
        draft.builder.add_response_received_hash(hash)?;
        inner.source_hash_finished = true;
        Ok(())
    }
    pub(crate) fn observe_source(&self, ids: &super::streaming::Identifiers) {
        let mut inner = self
            .inner
            .lock()
            .expect("middleware receipt journal poisoned");
        if let Some(model) = &ids.model_id {
            self.response_model.get_or_init(|| model.clone());
        }
        if let Some(draft) = &mut inner.draft {
            draft.builder.set_chat_id(ids.chat_id.clone());
            draft
                .builder
                .set_upstream_verified_model_id(ids.model_id.clone());
        }
    }

    pub fn peek_receipt_id(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("middleware receipt journal poisoned")
            .receipt_id
            .clone()
    }
}

pub struct MiddlewareReceiptFinalization {
    pub receipt: SignedReceipt,
    pub wire_body: Vec<u8>,
    pub e2ee: Option<E2eeResponseInfo>,
}

#[derive(Debug, Clone)]
pub struct E2eeResponseInfo {
    pub version: String,
    pub algo: String,
}

pub type ServiceResponseStream = Pin<Box<dyn Stream<Item = Result<Bytes, ServiceError>> + Send>>;

pub struct MiddlewareStreamFinalization {
    pub body: ServiceResponseStream,
    pub e2ee: Option<E2eeResponseInfo>,
}

pub struct MiddlewareGeneratedFinalization {
    pub wire_body: Vec<u8>,
    pub e2ee: Option<E2eeResponseInfo>,
}

/// Returned by [`AciService::forward_chat_completion_stream_request`].
pub enum StreamingForwardResult {
    Stream(StreamingForwardStream),
    UpstreamError(StreamingUpstreamError),
}

pub struct StreamingForwardStream {
    /// Receipt id reserved before the upstream stream starts. The
    /// receipt becomes queryable after the response stream finishes
    /// and the final hash is known.
    pub receipt_id: String,
    pub keyset_digest: String,
    pub upstream_status: u16,
    pub upstream_headers: std::collections::HashMap<String, String>,
    pub e2ee: Option<E2eeResponseInfo>,
    pub body: Pin<Box<dyn Stream<Item = Result<Bytes, ServiceError>> + Send>>,
}

pub struct StreamingUpstreamError {
    pub upstream_status: u16,
    pub upstream_headers: std::collections::HashMap<String, String>,
    pub upstream_body: Vec<u8>,
}

/// A streaming non-2xx on the middleware path, carrying the same route
/// attribution as the `Forwarded`/`Stream` variants. No receipt is issued (there
/// is no completed inference stream to bind), but the attempt still reached an
/// upstream, so the caller must be able to report *which* route produced the
/// status — an unattributed report cannot count against any route's health, which
/// would leave the load behind upstream 429s invisible and never shed.
pub struct MiddlewareUpstreamError {
    pub error: StreamingUpstreamError,
    /// The route that produced the non-2xx (the last one tried).
    pub selected_route: String,
    /// Candidates failed over before this one, in the order tried. Same
    /// contract as the sibling variants' field (see [`FailedAttempt`]).
    pub failed_attempts: Vec<FailedAttempt>,
}

#[derive(Debug, Clone)]
pub struct LegacySignatureResult {
    pub text: String,
    pub signature: String,
    pub signing_address: String,
    pub signing_algo: String,
}

/// Bundle of inputs accepted by [`AciService::forward_chat_completion_request`].
///
/// Adding fields here is the path of least resistance for new
/// hot-path concerns, including request rewrites. The 4-arg
/// [`AciService::forward_chat_completion`] is a thin wrapper that
/// forwards `requester: None`.
pub struct ChatCompletionRequest<'a> {
    /// Buffered multipart file shared across attempted routes; never serialized as JSON.
    pub form: Option<std::sync::Arc<crate::middleware::media::MediaForm>>,
    pub context: GatewayRequestContext,
    pub endpoint_path: &'a str,
    /// Bytes the service observed after TLS / E2EE termination.
    pub received_body: &'a [u8],
    /// Optional post-rewrite body the service will forward upstream.
    /// `None` means "forward `received_body` verbatim" and produces an
    /// `request.received.body_hash == request.forwarded.body_hash` receipt
    /// pair.
    pub forwarded_body: Option<Vec<u8>>,
    /// Restrict this request to ACI-verified attested upstreams: true when
    /// the serving endpoint is TEE-only (§1.2), the request set
    /// `provider.aci_verified`, or a non-empty `provider.aci_session_ids`
    /// implies it. False means best-effort (§7.5 records the outcome).
    pub aci_required: bool,
    /// Optional hard allowlist of attested session ids. A route may forward
    /// only when its current verified channel binding derives one of these ids.
    pub aci_session_ids: Vec<String>,
    /// Verifier event already produced by the caller. When `None`,
    /// the service consults its configured `UpstreamVerifier` (if any)
    /// to compute one before forwarding.
    pub upstream_verification_event: Option<UpstreamVerifiedEvent>,
    /// Authenticated requester recorded with the receipt. Lookups must
    /// present the same credential. `None` produces an anonymous
    /// receipt that any caller can retrieve.
    pub requester: Option<ReceiptOwner>,
    pub e2ee: Option<E2eeRequestContext>,
}

impl ChatCompletionRequest<'_> {
    /// Session pinning is itself an ACI-verification requirement. Keep this
    /// invariant at the service boundary so non-HTTP callers cannot construct
    /// a pinned request that bypasses route classification or verification.
    pub(crate) fn requires_aci_verification(&self) -> bool {
        self.aci_required || !self.aci_session_ids.is_empty()
    }
}

#[derive(Debug, Clone, Default)]
pub struct GatewayRequestContext {
    /// TEE-local user cache secret; absent outside authenticated middleware.
    pub cache_salt: Option<crate::middleware::cache_salt::CacheSalt>,
    pub request_id: String,
    pub user_model: Option<String>,
    pub target_route_id: Option<String>,
    /// Optional x-user-tier value to relay to the upstream. None when the
    /// caller supplied no x-user-tier header.
    pub user_tier: Option<String>,
}

/// One ordered failover candidate: a route id to try, the request body to
/// send to it, and the upstream operation the body is shaped for. Callers may
/// share a single body across candidates or give each candidate its own.
/// Candidates are tried in order until one succeeds.
#[derive(Debug, Clone)]
pub struct ForwardCandidate {
    pub route_id: String,
    /// Request/response format asserted by the control plane. Validated against
    /// the backend's declared protocol before this candidate is sent.
    pub format: crate::middleware::types::ProviderFormat,
    pub body: Vec<u8>,
    pub endpoint: crate::endpoint::Endpoint,
    pub wire_endpoint: crate::endpoint::Endpoint,
    /// Candidates with a value are asked first, in a pass of their own, with it
    /// as `x-user-tier`. The ordinary walk with the request's tier follows over
    /// those that refused it on capacity, then the candidates without a value.
    pub first_pass_user_tier: Option<String>,
}

/// Provider HTTP statuses that trigger failover to the next candidate when
#[derive(Debug, Clone)]
pub struct UpstreamVerificationRequest {
    pub upstream_name: String,
    pub url_origin: Option<String>,
    pub model_id: String,
    pub forwarded_body_hash: String,
    pub required: bool,
}

/// Verifies that the selected upstream is acceptable for this request.
///
/// Production implementations cache provider attestation state and emit a
/// deterministic `verifier_id` traceable to source provenance. Tests use this
/// trait to exercise the real HTTP hot path without talking to a live upstream.
#[async_trait]
pub trait UpstreamVerifier: Send + Sync {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent;

    /// The verification `verify(request)` would serve from cache right now, without verifying; None when `verify` would verify afresh.
    fn cached(&self, _request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        None
    }

    /// Remaining lifetime of a timed successful cache entry; None when absent, expired, or untimed.
    fn cache_remaining(&self, _request: &UpstreamVerificationRequest) -> Option<Duration> {
        None
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.invalidate(&request);
        self.verify(request).await
    }

    /// Reverify a selected instance while preserving cached sibling instances.
    /// Returns only the refreshed instance for readmission on the failed send.
    async fn reverify_instance(
        &self,
        _request: UpstreamVerificationRequest,
        _previous: &UpstreamVerifiedEvent,
        _instance_id: &str,
    ) -> Option<UpstreamVerifiedEvent> {
        None
    }

    fn invalidate(&self, _request: &UpstreamVerificationRequest) {}
}
