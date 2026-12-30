//! ACI aggregator service.
//!
//! `AciService` is thin:
//!
//! * `attestation_report(nonce)` builds a fresh report over the sealed keyset.
//! * `renew_keyset_if_due(lifetime)` re-seals the same keys with a later
//!   `not_after` once half the lifetime has passed (§3.4).
//! * `forward_chat_completion(...)` runs the receipt-issuing hot path for
//!   buffered responses.
//! * `forward_chat_completion_stream_request(...)` runs the same path
//!   for SSE responses and hashes bytes incrementally until the stream
//!   ends.
//! * `get_receipt(...)` returns a previously-issued receipt by id.
//!
//! Requests constrained by `provider.aci_verified` (or served on a TEE-only
//! endpoint) are fail-closed: when no verifier event is supplied for the
//! chosen attested upstream, the service refuses to forward sensitive bytes
//! and surfaces [`UpstreamVerificationError`], which the HTTP layer answers
//! with `upstream_verification_failed` plus a refusal receipt (§7.5).

use std::sync::{Arc, RwLock};

use crate::aci::identity::SealedWorkloadKeyset;
use crate::aci::keys::{KeyProvider, Quoter};
use crate::aci::types::WorkloadKeyset;
use crate::aci::upstream::{UpstreamBackend, UpstreamError, UpstreamRequest, UpstreamResponse};
use crate::aggregator::metrics::{MetricsSnapshot, ServiceMetrics};
use crate::aggregator::session_store::{InMemorySessionStore, SessionStore};

pub const CHAT_COMPLETIONS_PATH: &str = "/v1/chat/completions";
pub const COMPLETIONS_PATH: &str = "/v1/completions";
pub const AUDIO_SPEECH_PATH: &str = "/v1/audio/speech";
pub const RERANK_PATH: &str = "/v1/rerank";
pub const EMBEDDINGS_PATH: &str = "/v1/embeddings";
pub const MESSAGES_PATH: &str = "/v1/messages";
pub const RESPONSES_PATH: &str = "/v1/responses";
pub use crate::aci::types::{AUDIO_TRANSCRIPTIONS_PATH, IMAGES_EDITS_PATH};
pub const IMAGES_GENERATIONS_PATH: &str = "/v1/images/generations";
pub const SYSTEMONE_PATH: &str = "/v1/systemone";
const CHANNEL_BINDING_REVERIFY_ATTEMPTS: usize = 2;

mod claims;
pub(crate) use claims::reviewed_session_material;
mod clock;
mod config;
mod e2ee;
mod e2ee_crypto;
pub use e2ee_crypto::is_sse_content_type;
mod errors;
mod forward;
mod helpers;
mod middleware;
mod ohttp;
mod receipt_store;
mod receipts;
mod streaming;
mod wire;

pub use clock::{Clock, FixedClock, SystemClock};
pub use config::{
    validate_source_provenance, AciServiceConfig, ReceiptOwner,
    DEFAULT_ATTESTED_SESSION_TTL_SECONDS, DEFAULT_KEYSET_NOT_AFTER_SECONDS, TEST_NON_TEE_HOST,
};
pub use errors::{E2eeError, ServiceError, UpstreamVerificationError};
pub use ohttp::OhttpDateOutsideWindow;
pub use receipt_store::{InMemoryReceiptStore, ReceiptStore};
pub use wire::{
    ChatCompletionRequest, E2eePreparedRequest, E2eeRequestContext, E2eeRequestParts,
    E2eeResponseInfo, FailedAttempt, ForwardCandidate, ForwardResult, GatewayRequestContext,
    InFlightAttempt, LegacySignatureResult, MiddlewareAllFailed, MiddlewareForwardResult,
    MiddlewareForwarded, MiddlewareGeneratedFinalization, MiddlewareReceiptDraft,
    MiddlewareReceiptFinalization, MiddlewareReceiptJournal, MiddlewareStreamFinalization,
    MiddlewareStreamingForwarded, MiddlewareUpstreamError, ServiceResponseStream,
    StreamingForwardResult, StreamingForwardStream, StreamingUpstreamError,
    UpstreamVerificationRequest, UpstreamVerifier,
};

pub struct AciService {
    keys: Arc<dyn KeyProvider>,
    quoter: Arc<dyn Quoter>,
    upstream: Arc<dyn UpstreamBackend>,
    upstream_verifier: Option<Arc<dyn UpstreamVerifier>>,
    receipt_store: Arc<dyn ReceiptStore>,
    session_store: Arc<dyn SessionStore>,
    keyset: RwLock<Arc<SealedWorkloadKeyset>>,
    default_receipt_key_id: String,
    config: AciServiceConfig,
    /// Normalized `AciServiceConfig::allow_non_tee_domains`.
    allow_non_tee_domains: std::collections::HashSet<String>,
    clock: Arc<dyn Clock>,
    metrics: Arc<ServiceMetrics>,
    e2ee_replay: RwLock<std::collections::HashMap<E2eeReplayKey, u64>>,
    /// Accepted OHTTP replay ids, kept until their sealed `Date` leaves the window.
    ohttp_replay: std::sync::Mutex<aci_ohttp::OhttpReplayRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct E2eeReplayKey {
    model_public_key_hex: String,
    nonce: String,
}

impl AciService {
    pub fn new(
        keys: Arc<dyn KeyProvider>,
        quoter: Arc<dyn Quoter>,
        upstream: Arc<dyn UpstreamBackend>,
        receipt_store: Arc<dyn ReceiptStore>,
        config: AciServiceConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ServiceError> {
        Self::new_inner(keys, quoter, upstream, None, receipt_store, config, clock)
    }

    pub fn new_with_upstream_verifier(
        keys: Arc<dyn KeyProvider>,
        quoter: Arc<dyn Quoter>,
        upstream: Arc<dyn UpstreamBackend>,
        upstream_verifier: Arc<dyn UpstreamVerifier>,
        receipt_store: Arc<dyn ReceiptStore>,
        config: AciServiceConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ServiceError> {
        Self::new_inner(
            keys,
            quoter,
            upstream,
            Some(upstream_verifier),
            receipt_store,
            config,
            clock,
        )
    }

    fn new_inner(
        keys: Arc<dyn KeyProvider>,
        quoter: Arc<dyn Quoter>,
        upstream: Arc<dyn UpstreamBackend>,
        upstream_verifier: Option<Arc<dyn UpstreamVerifier>>,
        receipt_store: Arc<dyn ReceiptStore>,
        config: AciServiceConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ServiceError> {
        if keys.is_test_only() && !config.allow_test_keys {
            return Err(ServiceError::TestKeysInProduction);
        }
        validate_source_provenance(&config.source_provenance)?;
        if config.attested_session_ttl_seconds == 0
            || clock
                .now_secs()
                .checked_add(config.attested_session_ttl_seconds)
                .is_none()
        {
            return Err(ServiceError::InvalidAttestedSessionTtl);
        }

        let tls_public_keys = config
            .tls_public_keys
            .clone()
            .unwrap_or_else(|| keys.tls_spkis());
        let unsealed = WorkloadKeyset {
            subject: config.subject.clone(),
            not_after: config.keyset_not_after,
            receipt_signing_keys: keys.receipt_keys(),
            e2ee_public_keys: advertised_e2ee_keys(
                keys.as_ref(),
                &config.service_capabilities.supported_e2ee_versions,
            )?,
            tls_public_keys,
        };
        validate_keyset(&unsealed, &config)?;
        let allow_non_tee_domains = config
            .allow_non_tee_domains
            .iter()
            .map(|domain| {
                config::normalize_downstream_domain(domain)
                    .ok_or_else(|| ServiceError::InvalidAllowNonTeeDomain(domain.clone()))
            })
            .collect::<Result<_, _>>()?;
        // These exact bytes (and their digest) are what every report serves
        // until the keyset is renewed (Appendix A, §3.1).
        let keyset = SealedWorkloadKeyset::seal(unsealed)
            .map_err(|e| ServiceError::Keyset(e.to_string()))?;

        let default_receipt_key_id = keys
            .receipt_keys()
            .first()
            .ok_or(ServiceError::NoReceiptKey)?
            .key_id
            .clone();

        Ok(Self {
            keys,
            quoter,
            upstream,
            upstream_verifier,
            receipt_store,
            session_store: Arc::new(InMemorySessionStore::default()),
            keyset: RwLock::new(Arc::new(keyset)),
            default_receipt_key_id,
            config,
            allow_non_tee_domains,
            clock,
            metrics: Arc::new(
                ServiceMetrics::new().map_err(|e| ServiceError::Metrics(e.to_string()))?,
            ),
            e2ee_replay: RwLock::new(std::collections::HashMap::new()),
            ohttp_replay: std::sync::Mutex::new(aci_ohttp::OhttpReplayRecord::default()),
        })
    }

    /// Swap in a durable session store (e.g. [`crate::aggregator::session_store::JsonlSessionStore`]).
    /// Defaults to an in-memory store, which keeps the prior no-persistence behavior.
    pub fn with_session_store(mut self, session_store: Arc<dyn SessionStore>) -> Self {
        self.session_store = session_store;
        self
    }

    /// Snapshot the current sealed keyset for one report or exchange.
    pub(crate) fn current_keyset(&self) -> Arc<SealedWorkloadKeyset> {
        Arc::clone(&self.keyset.read().expect("keyset lock poisoned"))
    }

    pub fn workload_keyset_digest(&self) -> String {
        self.current_keyset().digest().to_string()
    }

    pub fn keyset(&self) -> WorkloadKeyset {
        self.current_keyset().keyset().clone()
    }

    /// Bounded lifetime (§3.4): once at most half of `lifetime_seconds`
    /// remains before `not_after`, re-seal the same keys with
    /// `not_after = now + lifetime_seconds` and serve the new keyset. The keys
    /// are the ones a restart would load again, so this only moves the
    /// expiry; clients see the new `X-ACI-Keyset-Digest` and re-verify
    /// (§5.2). Returns the new `not_after` when the keyset was renewed.
    pub fn renew_keyset_if_due(&self, lifetime_seconds: u64) -> Result<Option<u64>, ServiceError> {
        let now = self.clock.now_secs();
        let mut guard = self.keyset.write().expect("keyset lock poisoned");
        let current = guard.keyset();
        if current.not_after.saturating_sub(now) > lifetime_seconds / 2 {
            return Ok(None);
        }
        let not_after = now.saturating_add(lifetime_seconds);
        let renewed = SealedWorkloadKeyset::seal(WorkloadKeyset {
            not_after,
            ..current.clone()
        })
        .map_err(|e| ServiceError::Keyset(e.to_string()))?;
        *guard = Arc::new(renewed);
        Ok(Some(not_after))
    }

    /// Inference runs inside this attested workload: no upstream hop, so no
    /// `upstream.verified` event and no attested sessions (§7.5, §8).
    pub fn serves_directly(&self) -> bool {
        self.config.service_capabilities.serving == "direct"
    }

    /// Whether requests through `host` may reach only attested (TEE) upstreams:
    /// true unless `allow_non_tee_domains` lists it. A missing host is TEE-only.
    pub fn is_tee_only_host(&self, host: Option<&str>) -> bool {
        host.and_then(config::normalize_downstream_domain)
            .is_none_or(|host| !self.allow_non_tee_domains.contains(&host))
    }

    /// The upstream model catalog. With `tee_only` it lists only models that a
    /// `provider.aci_verified` request may be served on.
    pub async fn model_catalog(&self, tee_only: bool) -> Result<UpstreamResponse, ServiceError> {
        let mut catalog = self.upstream.models().await?;
        if !tee_only {
            return Ok(catalog);
        }
        let not_a_list = || UpstreamError::Transport("model catalog is not a model list".into());
        if catalog.status_code != 200 {
            return Err(UpstreamError::Transport(format!(
                "model catalog returned status {}",
                catalog.status_code
            ))
            .into());
        }
        let mut list: serde_json::Value =
            serde_json::from_slice(&catalog.body).map_err(|_| not_a_list())?;
        let data = list
            .get_mut("data")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or_else(not_a_list)?;
        data.retain(|entry| {
            entry
                .get("id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|model| self.routes_model_to_tee(model))
        });
        catalog.body = serde_json::to_vec(&list).map_err(|_| not_a_list())?;
        Ok(catalog)
    }

    /// Whether the TEE-only catalog (`model_catalog(true)`) lists `model`.
    pub async fn tee_catalog_lists_model(&self, model: &str) -> Result<bool, ServiceError> {
        let catalog = self.model_catalog(true).await?;
        let list: serde_json::Value = serde_json::from_slice(&catalog.body)
            .map_err(|_| UpstreamError::Transport("model catalog is not a model list".into()))?;
        Ok(list["data"]
            .as_array()
            .is_some_and(|data| data.iter().any(|entry| entry["id"] == model)))
    }

    /// Whether a request for `model` routes where `provider.aci_verified` can
    /// be honoured: this workload itself, or a route to an attested provider.
    fn routes_model_to_tee(&self, model: &str) -> bool {
        if self.serves_directly() {
            return true;
        }
        let body = serde_json::json!({ "model": model }).to_string();
        self.upstream
            .prepare(UpstreamRequest {
                body: body.into(),
                ..Default::default()
            })
            .is_ok_and(|prepared| forward::attested_route_eligible(prepared.is_tee))
    }

    /// The keyset object the report serves as `workload_keyset` (§4.1).
    pub fn keyset_value(&self) -> serde_json::Value {
        self.current_keyset().to_value()
    }

    pub fn upstream(&self) -> &dyn UpstreamBackend {
        self.upstream.as_ref()
    }

    pub fn record_audio_failure(&self, reason: &str) {
        self.metrics.record_audio_failure(reason);
    }

    /// The signed list of accepted releases in force, when one is configured.
    pub fn accepted_releases(&self) -> Option<serde_json::Value> {
        self.config
            .accepted_releases
            .as_ref()
            .map(|releases| releases.published())
    }

    pub fn metrics(&self) -> Result<MetricsSnapshot, ServiceError> {
        self.metrics
            .render()
            .map_err(|e| ServiceError::Metrics(e.to_string()))
    }
}

/// The keyset's E2EE entries. When the service terminates v2.1, each v2 suite
/// key is also listed under its v2.1 `algo`, same `key_id` and key material.
/// That entry is the quote-bound signal a client relies on to require v2.1.
/// When it serves v3, the OHTTP gateway key follows.
fn advertised_e2ee_keys(
    provider: &dyn KeyProvider,
    supported_versions: &[String],
) -> Result<Vec<crate::aci::types::KeyedPublicKey>, ServiceError> {
    use crate::aci::e2ee::{v2_1_algo_for, E2EE_VERSION_V2_1};
    use crate::aci::ohttp::E2EE_VERSION_V3;
    let supports = |version: &str| supported_versions.iter().any(|v| v == version);
    let mut keys = provider.e2ee_keys();
    if supports(E2EE_VERSION_V2_1) {
        let v2_1 = keys
            .iter()
            .filter_map(|key| {
                v2_1_algo_for(&key.algo).map(|algo| crate::aci::types::KeyedPublicKey {
                    algo: algo.to_string(),
                    ..key.clone()
                })
            })
            .collect::<Vec<_>>();
        keys.extend(v2_1);
    }
    if supports(E2EE_VERSION_V3) {
        let gateway_key = provider.ohttp_gateway_key().ok_or_else(|| {
            ServiceError::Keyset(
                "E2EE v3 is advertised but the key provider has no OHTTP gateway key".to_string(),
            )
        })?;
        keys.push(gateway_key.keyed_public_key());
    }
    Ok(keys)
}

/// Keyset seal-time rules a library consumer could otherwise violate: this
/// v2-capable gateway must list an E2EE v2 §4 key, and keys must be distinct
/// per role. (The shipped launcher satisfies both by construction.)
fn validate_keyset(
    keyset: &WorkloadKeyset,
    _config: &AciServiceConfig,
) -> Result<(), ServiceError> {
    use crate::aci::digest::sha256_raw;
    use crate::aci::e2ee::is_aci_e2ee_suite;

    // The reference gateway always provisions at least one recognized E2EE v2
    // §4 suite, even while extension termination is explicitly disabled.
    // X25519 is recommended, not required; existing v2 clients may select the
    // secp256k1 suite on its own.
    if !keyset
        .e2ee_public_keys
        .iter()
        .any(|key| is_aci_e2ee_suite(&key.algo))
    {
        return Err(ServiceError::Keyset(
            "e2ee_public_keys has no recognized E2EE v2 suite (E2EE v2 spec §4)".to_string(),
        ));
    }
    for receipt_key in &keyset.receipt_signing_keys {
        if keyset
            .e2ee_public_keys
            .iter()
            .any(|e2ee_key| e2ee_key.public_key_hex == receipt_key.public_key_hex)
        {
            return Err(ServiceError::Keyset(format!(
                "receipt signing key {:?} doubles as an E2EE key; keys must be distinct \
                 per role (§3.1)",
                receipt_key.key_id
            )));
        }
    }
    // §3.1: nor may a receipt or E2EE key double as a TLS key. The TLS role
    // is published as SPKI digests, and the DER SPKI of an Ed25519/X25519
    // raw key is deterministic, so the digest each keyset key WOULD have as
    // a TLS entry is computable exactly.
    for (role, key, der_prefix) in keyset
        .receipt_signing_keys
        .iter()
        .map(|k| {
            (
                "receipt",
                k,
                &b"\x30\x2a\x30\x05\x06\x03\x2b\x65\x70\x03\x21\x00"[..],
            )
        })
        .chain(keyset.e2ee_public_keys.iter().map(|k| {
            (
                "E2EE",
                k,
                &b"\x30\x2a\x30\x05\x06\x03\x2b\x65\x6e\x03\x21\x00"[..],
            )
        }))
    {
        let Ok(raw) = hex::decode(&key.public_key_hex) else {
            continue;
        };
        if raw.len() != 32 {
            continue;
        }
        let spki = [der_prefix, &raw].concat();
        let spki_digest = hex::encode(sha256_raw(&spki));
        if keyset
            .tls_public_keys
            .iter()
            .any(|tls| tls.spki_sha256_hex.eq_ignore_ascii_case(&spki_digest))
        {
            return Err(ServiceError::Keyset(format!(
                "{role} key {:?} doubles as a TLS key; keys must be distinct per role (§3.1)",
                key.key_id
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;

pub(crate) use streaming::{
    decode_source, done_record, error_records, ResponseContext, StreamControl, TerminalPublication,
};
