use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;
use serde_json::Value;

use crate::aci::digest;
use crate::aci::receipt::{
    ChannelBinding, ReceiptBuilder, ReceiptError, SignedReceipt, UpstreamVerifiedEvent,
    VerificationFailure, VerificationResult, VerificationRound,
};
use crate::aci::upstream::{
    PreparedUpstreamRequest, UpstreamError, UpstreamRequest, UpstreamResponse,
    UpstreamStreamResponse, EVENT_UPSTREAM_RESPONSE_ATTESTED,
};
use crate::aggregator::metrics::{RequestMode, StreamErrorKind};
use crate::aggregator::session::{
    AttestedSession, EvidenceRef, SessionClaims, SessionDocument, WorkloadIdentityRef,
    SESSION_API_VERSION,
};
use crate::aggregator::session_store::SessionLease;
use crate::endpoint::Endpoint;

use super::claims::{
    instance_id, is_multi_instance, per_instance_session_claims, session_claims_for_event,
};
use super::e2ee_crypto::encrypt_e2ee_response_body;
use super::e2ee_crypto::is_sse_content_type;
use super::helpers::{
    accepted_response_model, collect_upstream_body, extract_chat_id, generate_receipt_id,
};
use super::streaming::{direct_response, ResponseContext};
use super::{
    reviewed_session_material, AciService, ChatCompletionRequest, E2eeError, E2eeResponseInfo,
    ForwardResult, GatewayRequestContext, MiddlewareReceiptJournal, ReceiptOwner, ServiceError,
    StreamingForwardResult, StreamingForwardStream, StreamingUpstreamError,
    UpstreamVerificationError, UpstreamVerificationRequest, CHANNEL_BINDING_REVERIFY_ATTEMPTS,
    CHAT_COMPLETIONS_PATH,
};

const MAX_TINFOIL_ENCLAVE_HEADER_BYTES: usize = 256;

/// Outcome of [`AciService::forward_with_binding_reverify`]. The caller maps
/// each non-success variant to its own policy — abort (single forward) or fail
/// over to the next candidate (middleware).
pub(super) enum ReverifyOutcome<R> {
    /// Forwarding succeeded, after zero or more transparent reverify rounds.
    Forwarded(R, Box<AdmittedUpstream>),
    /// A reverify (cached-event refresh) attempt itself failed.
    RefreshFailed(ServiceError),
    /// Forwarding failed: either a terminal channel-binding mismatch (after the
    /// verifier cache was invalidated per policy) or an unrelated upstream
    /// error. Both map to the caller's failure path; the helper has already
    /// applied any mismatch invalidation.
    Failed(UpstreamError),
}

/// A response with an upstream's status and no body: what an adapter that
/// withholds unverified bodies answered ([`UpstreamError::Upstream`]).
pub(super) trait WithheldResponse {
    fn withheld(status_code: u16) -> Self;
}

impl WithheldResponse for UpstreamResponse {
    fn withheld(status_code: u16) -> Self {
        Self {
            status_code,
            body: Vec::new(),
            headers: Default::default(),
            served_instance_id: None,
            response_attestation: None,
        }
    }
}

impl WithheldResponse for UpstreamStreamResponse {
    fn withheld(status_code: u16) -> Self {
        Self {
            status_code,
            headers: Default::default(),
            body: Box::pin(futures_util::stream::empty()),
            served_instance_id: None,
        }
    }
}

/// A complete logical channel, or one independently selectable Chutes or 0G instance.
pub(super) struct SessionGroup {
    instance_key: Option<String>,
    bindings: Vec<ChannelBinding>,
    pub(super) lease: SessionLease,
}

/// JCS ordering preserves every field and removes only exact duplicates.
fn canonical_bindings(bindings: &[ChannelBinding]) -> Result<Vec<ChannelBinding>, ServiceError> {
    let mut canonical = BTreeMap::new();
    for binding in bindings {
        // Fixed text, as for the fingerprint below: a binding's members come
        // from a verifier.
        let canonicalization_failed =
            || ServiceError::SessionStore("channel binding canonicalization failed".to_string());
        let value = serde_json::to_value(binding).map_err(|_| canonicalization_failed())?;
        let bytes = digest::jcs_bytes(&value).map_err(|_| canonicalization_failed())?;
        canonical.insert(bytes, binding.clone());
    }
    Ok(canonical.into_values().collect())
}

fn expired_evidence(event: &UpstreamVerifiedEvent, now: u64) -> Option<VerificationFailure> {
    if event.result != VerificationResult::Verified {
        return None;
    }
    if event
        .aci_identity
        .as_ref()
        .is_some_and(|binding| now >= binding.keyset.not_after)
    {
        return Some(VerificationFailure::KeysetExpired);
    }
    event
        .freshness_expires_at
        .filter(|end| now >= *end)
        .map(|_| VerificationFailure::EvidenceUnavailable)
}

/// Owned authorization for exactly one forwarding attempt.
pub(super) struct AdmittedUpstream {
    pub(super) event: UpstreamVerifiedEvent,
    pub(super) admitted_at: u64,
    sessions: Vec<SessionGroup>,
    requires_instance: bool,
}

/// The admitted session selected by the response. Sibling leases are released
/// at selection, before buffering or streaming ownership is handed off.
pub(super) struct SelectedUpstream {
    pub(super) event: UpstreamVerifiedEvent,
    pub(super) admitted_at: u64,
    pub(super) lease: Option<SessionLease>,
}

impl AdmittedUpstream {
    fn withheld_without_instance(mut self) -> Self {
        if self.requires_instance {
            self.sessions.clear();
            self.requires_instance = false;
            self.event.channel_bindings.clear();
            self.event.result = VerificationResult::Failed;
            self.event.failure = VerificationFailure::UnattributedResponse;
        }
        self
    }

    pub(super) fn select(
        mut self,
        served_instance_id: Option<&str>,
    ) -> Result<SelectedUpstream, ServiceError> {
        let lease = if self.requires_instance {
            let id = served_instance_id.ok_or(ServiceError::AdmissionInvariant(
                "multi-instance response omitted its instance identifier",
            ))?;
            let index = self
                .sessions
                .iter()
                .position(|s| s.instance_key.as_deref() == Some(id))
                .ok_or(ServiceError::AdmissionInvariant(
                    "response instance was not admitted",
                ))?;
            Some(self.sessions.swap_remove(index).lease)
        } else {
            self.sessions.pop().map(|s| s.lease)
        };
        Ok(SelectedUpstream {
            event: self.event,
            admitted_at: self.admitted_at,
            lease,
        })
    }
}

/// Whether a route with this TEE classification may serve a request restricted
/// to ACI-verified upstreams. Every forwarding path applies this eligibility
/// check before running the fail-closed verifier gate.
///
/// Only `Some(true)` qualifies: an unclassified route is not *known* to be
/// attested, so no verifier (nor a caller-supplied event) can stand in for the
/// classification.
pub(super) fn attested_route_eligible(is_tee: Option<bool>) -> bool {
    is_tee == Some(true)
}

/// Local key over a channel's verified material — the dedup handle the hot
/// path uses to find "the current session for this channel" without sealing a
/// new document per request. Never served; carries no protocol meaning.
#[derive(Serialize)]
struct ChannelMaterial<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    schema: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider_type: Option<&'a str>,
    upstream_name: &'a str,
    endpoint: &'a Option<String>,
    verifier_id: &'a str,
    identity: &'a Option<WorkloadIdentityRef>,
    channel_binding: &'a [ChannelBinding],
    claims: &'a SessionClaims,
    evidence_digest: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verification_round: Option<&'a VerificationRound>,
}

impl ChannelMaterial<'_> {
    fn fingerprint(&self) -> Result<String, serde_json::Error> {
        // JCS form: `claims.extra` holds provider JSON whose member order
        // follows the parse, so a plain serialization would fingerprint the
        // same material differently across rounds.
        let value = serde_json::to_value(self)?;
        let bytes = digest::jcs_bytes(&value).map_err(serde::ser::Error::custom)?;
        Ok(digest::sha256_hex(&bytes))
    }
}

impl AciService {
    pub(super) fn append_speech_usage(
        builder: &mut ReceiptBuilder,
        usage: Value,
    ) -> Result<(), ServiceError> {
        builder.add_extension_event(
            crate::aci::receipt::EVENT_USAGE_REPORTED,
            serde_json::Map::from_iter([("usage".into(), usage)]),
        )?;
        Ok(())
    }

    fn sanitize_buffered_success(
        &self,
        endpoint: Endpoint,
        response: Vec<u8>,
        request_metadata: &Value,
        headers: &std::collections::HashMap<String, String>,
    ) -> Result<(Vec<u8>, String), &'static str> {
        let body = match endpoint {
            Endpoint::AudioSpeech => {
                let content_type =
                    crate::middleware::speech::response_content_type(headers, &response)
                        .ok_or("upstream returned a non-audio speech response")?;
                return Ok((response, content_type));
            }
            Endpoint::Rerank => {
                crate::middleware::rerank::response_body(&response, request_metadata)
            }
            Endpoint::ImagesEdits | Endpoint::ImagesGenerations => {
                crate::middleware::images::response_body(
                    &response,
                    crate::middleware::images::requested_count(request_metadata),
                )
            }
            Endpoint::AudioTranscriptions => {
                let message = "upstream returned a malformed transcription response";
                let body = serde_json::from_slice::<Value>(&response).map_err(|_| message)?;
                let (body, _) = crate::middleware::audio::sanitize_response(body, request_metadata)
                    .map_err(|_| {
                        self.metrics.record_audio_failure("malformed_duration");
                        message
                    })?;
                return serde_json::to_vec(&body)
                    .map(|body| (body, "application/json".into()))
                    .map_err(|_| message);
            }
            _ => None,
        };
        body.map(|body| (body, "application/json".into()))
            .ok_or("upstream returned a malformed success body")
    }

    pub async fn forward_chat_completion(
        &self,
        received_body: &[u8],
        forwarded_body: Option<Vec<u8>>,
        aci_required: bool,
        upstream_verification_event: Option<UpstreamVerifiedEvent>,
    ) -> Result<ForwardResult, ServiceError> {
        self.forward_chat_completion_request(ChatCompletionRequest {
            form: None,
            context: GatewayRequestContext::default(),
            endpoint_path: CHAT_COMPLETIONS_PATH,
            received_body,
            forwarded_body,
            aci_required,
            aci_session_ids: Vec::new(),
            upstream_verification_event,
            requester: None,
            e2ee: None,
        })
        .await
    }

    /// Rich variant of [`Self::forward_chat_completion`] that also takes
    /// the receipt owner so the receipt store can authenticate later
    /// lookups (ACI §7.6).
    pub async fn forward_chat_completion_request(
        &self,
        req: ChatCompletionRequest<'_>,
    ) -> Result<ForwardResult, ServiceError> {
        // §5.3: a direct service satisfies `aci_verified` by construction — the
        // workload the client verified (§9.1) is the one serving (§4.1); pinned
        // session lists are still refused in `admit_upstream`.
        let aci_required = req.requires_aci_verification() && !self.serves_directly();
        let received_body = req.received_body;
        let endpoint_path = req.endpoint_path;
        let endpoint = Endpoint::from_path(endpoint_path);
        self.metrics.record_request(
            endpoint_path,
            RequestMode::Buffered,
            req.e2ee.as_ref().is_some(),
        );
        let target_route_id = req.context.target_route_id.clone();
        let backend_input_body = req.forwarded_body.unwrap_or_else(|| received_body.to_vec());
        let middleware_forwarded_body =
            target_route_id.as_ref().map(|_| backend_input_body.clone());
        let request_metadata = endpoint
            .is_buffered_native()
            .then(|| serde_json::from_slice::<Value>(&backend_input_body).unwrap_or(Value::Null));
        let mut prepared = self.upstream.prepare(UpstreamRequest {
            cache_salt: req.context.cache_salt.clone(),
            body: backend_input_body.into(),
            form: req.form,
            path: Some(endpoint_path.to_string()),
            target_route_id: target_route_id.clone(),
            ..Default::default()
        })?;
        prepared.encode_media().await?;
        if aci_required && !attested_route_eligible(prepared.is_tee) {
            return Err(ServiceError::UpstreamVerification(
                UpstreamVerificationError::NoEligibleAttestedRoute(
                    req.context.user_model.clone().unwrap_or_default(),
                ),
            ));
        }
        let forwarded_body = prepared.request.body.clone();
        let caller_supplied_upstream_event = req.upstream_verification_event.is_some();
        let verification_required = aci_required;
        let user_model = req.context.user_model.clone();
        let recorded_event = self
            .recorded_upstream_event(
                &prepared,
                verification_required,
                user_model.as_deref(),
                req.upstream_verification_event,
            )
            .await?;
        let admission = self
            .admit_upstream(
                recorded_event,
                &req.aci_session_ids,
                &prepared,
                user_model.as_deref(),
                caller_supplied_upstream_event,
                None,
            )
            .await?;

        let (upstream_response, admission) = match self
            .forward_with_binding_reverify(
                &prepared,
                admission,
                verification_required,
                user_model.as_deref(),
                caller_supplied_upstream_event,
                &req.aci_session_ids,
                None,
                // Single forward: only flush the cache for an event we own.
                false,
                &mut false,
                |prepared, event| async move {
                    self.upstream
                        .forward_verified_prepared(prepared, &event)
                        .await
                },
            )
            .await
        {
            ReverifyOutcome::Forwarded(response, admission) => (response, admission),
            ReverifyOutcome::RefreshFailed(err) => return Err(err),
            ReverifyOutcome::Failed(err) => return Err(err.into()),
        };
        let selected = (*admission).select(upstream_response.served_instance_id.as_deref())?;
        let response_attestation = upstream_response
            .response_attestation
            .map(|fields| (digest::sha256_hex(&upstream_response.body), fields));
        let response_model =
            accepted_response_model(upstream_response.status_code, &upstream_response.body)
                .or_else(|| endpoint.is_media().then(|| prepared.model_id.clone()));
        self.metrics.record_upstream_response(
            endpoint_path,
            RequestMode::Buffered,
            upstream_response.status_code,
            response_model.as_deref(),
        );

        // An upstream error reaches the client as the middleware and the
        // streaming path give it: the gateway's own envelope at a mapped status,
        // so the provider's wording and its auth statuses (which would read as
        // the caller's) never pass through, and a client image-URL fetch failure
        // becomes a 400. This is decided on the cleartext body here — before E2EE
        // encryption and before the receipt is built — so the receipt attests
        // exactly the body/status the client receives.
        let mut upstream_headers = upstream_response.headers;
        let (client_status, client_body) = if (200..300).contains(&upstream_response.status_code) {
            if endpoint.is_buffered_native() {
                let sanitized = self.sanitize_buffered_success(
                    endpoint,
                    upstream_response.body,
                    request_metadata.as_ref().unwrap_or(&Value::Null),
                    &upstream_headers,
                );
                match sanitized {
                    Ok((body, content_type)) => {
                        upstream_headers.insert("content-type".into(), content_type);
                        (upstream_response.status_code, body)
                    }
                    Err(message) => {
                        upstream_headers.insert("content-type".into(), "application/json".into());
                        (
                            502,
                            crate::middleware::errors::envelope_bytes(
                                crate::middleware::errors::Surface::Openai,
                                "upstream_error",
                                message,
                                None,
                            ),
                        )
                    }
                }
            } else {
                (upstream_response.status_code, upstream_response.body)
            }
        } else {
            // The envelope is JSON; don't let the client inherit a non-JSON
            // upstream content-type (some backends 5xx with text/*).
            upstream_headers.insert("content-type".to_string(), "application/json".to_string());
            crate::middleware::errors::normalize_upstream_error_parts(
                crate::middleware::errors::surface_for_path(endpoint_path),
                upstream_response.status_code,
                &upstream_response.body,
                received_body,
                None,
            )
        };

        let chat_id = extract_chat_id(&client_body);
        let e2ee = req.e2ee.as_ref();
        let wire_response_body = match e2ee {
            Some(ctx) => encrypt_e2ee_response_body(&client_body, ctx, endpoint_path)?,
            None => client_body,
        };
        let e2ee_response = e2ee.as_ref().map(|ctx| E2eeResponseInfo {
            version: ctx.version.clone(),
            algo: ctx.algo.clone(),
        });

        // Receipt construction with bytes the service actually
        // observed. X-Request-Hash is never trusted here because we
        // do not even consult it; the byte source is the body the
        // service received from axum.
        let receipt_id = generate_receipt_id();
        let served_at = selected.admitted_at;
        let keyset = self.current_keyset();
        let mut builder = ReceiptBuilder::new(
            receipt_id,
            chat_id,
            req.context.user_model.clone(),
            keyset.digest().to_string(),
            endpoint_path.to_string(),
            "POST".to_string(),
            served_at,
        );
        builder.add_request_received(received_body)?;
        if let Some(body) = middleware_forwarded_body.as_deref() {
            builder.add_middleware_forwarded(body)?;
        }
        if let Some(route_id) = target_route_id.as_deref() {
            builder.add_route_selected(route_id)?;
        }
        builder.add_request_forwarded(&forwarded_body)?;
        if !self.serves_directly() {
            let recorded = selected
                .lease
                .as_ref()
                .map(|lease| lease.session_id().to_string());
            Self::append_upstream_verified(
                &mut builder,
                &selected.event,
                recorded,
                &upstream_headers,
            )?;
            // The session is keyed on the requested (routed) model; record the
            // exact upstream-served model in the receipt's event.
            builder.set_upstream_verified_model_id(response_model.clone());
        }
        if let Some((hash, fields)) = response_attestation {
            builder.add_response_received_hash(hash)?;
            builder.add_extension_event(EVENT_UPSTREAM_RESPONSE_ATTESTED, fields)?;
        }
        // §7.4 wire bytes: whatever is actually served — after E2EE sealing
        // or an image-input 400 remap, when either applies.
        if endpoint == Endpoint::AudioSpeech && (200..300).contains(&client_status) {
            let usage =
                crate::middleware::speech::usage(request_metadata.as_ref().unwrap_or(&Value::Null))
                    .ok_or_else(|| {
                        UpstreamError::InvalidRequest("invalid speech input metadata".into())
                    })?;
            Self::append_speech_usage(&mut builder, usage)?;
        }
        builder.add_response_returned(&wire_response_body)?;

        let receipt = builder.finalize(self.keys.as_ref(), &self.default_receipt_key_id)?;
        self.store_receipt(
            receipt.clone(),
            req.requester.clone(),
            selected.lease.as_ref(),
        )?;
        self.metrics.record_receipt_issued(
            endpoint_path,
            RequestMode::Buffered,
            response_model.as_deref(),
        );

        Ok(ForwardResult {
            receipt,
            upstream_status: client_status,
            upstream_body: wire_response_body,
            upstream_headers,
            e2ee: e2ee_response,
        })
    }

    /// Forward a middleware-selected request without finalizing the receipt.
    ///
    /// The backend records trust-critical provider facts into the returned
    /// draft. The public frontend must append `response.returned`, sign, and
    /// store the receipt after middleware returns the final user-visible body.
    ///
    /// Failover is not recorded: the receipt attests only the served route,
    /// and the attempt count reaches ops through an attribution header.
    #[allow(clippy::too_many_arguments)]
    pub async fn forward_chat_completion_stream_request(
        &self,
        req: ChatCompletionRequest<'_>,
    ) -> Result<StreamingForwardResult, ServiceError> {
        // §5.3: a direct service satisfies `aci_verified` by construction — the
        // workload the client verified (§9.1) is the one serving (§4.1); pinned
        // session lists are still refused in `admit_upstream`.
        let aci_required = req.requires_aci_verification() && !self.serves_directly();
        let received_body = req.received_body;
        let endpoint_path = req.endpoint_path;
        self.metrics.record_request(
            endpoint_path,
            RequestMode::Streaming,
            req.e2ee.as_ref().is_some(),
        );
        let target_route_id = req.context.target_route_id.clone();
        let request_id = req.context.request_id.clone();
        let backend_input_body = req.forwarded_body.unwrap_or_else(|| received_body.to_vec());
        let middleware_forwarded_body =
            target_route_id.as_ref().map(|_| backend_input_body.clone());
        let prepared = self.upstream.prepare(UpstreamRequest {
            cache_salt: req.context.cache_salt.clone(),
            body: backend_input_body.into(),
            path: Some(endpoint_path.to_string()),
            target_route_id: target_route_id.clone(),
            ..Default::default()
        })?;
        if aci_required && !attested_route_eligible(prepared.is_tee) {
            return Err(ServiceError::UpstreamVerification(
                UpstreamVerificationError::NoEligibleAttestedRoute(
                    req.context.user_model.clone().unwrap_or_default(),
                ),
            ));
        }
        let forwarded_body = prepared.request.body.clone();
        let caller_supplied_upstream_event = req.upstream_verification_event.is_some();
        let verification_required = aci_required;
        let user_model = req.context.user_model.clone();
        let recorded_event = self
            .recorded_upstream_event(
                &prepared,
                verification_required,
                user_model.as_deref(),
                req.upstream_verification_event,
            )
            .await?;
        let admission = self
            .admit_upstream(
                recorded_event,
                &req.aci_session_ids,
                &prepared,
                user_model.as_deref(),
                caller_supplied_upstream_event,
                None,
            )
            .await?;

        let (upstream_response, admission) = match self
            .forward_with_binding_reverify(
                &prepared,
                admission,
                verification_required,
                user_model.as_deref(),
                caller_supplied_upstream_event,
                &req.aci_session_ids,
                None,
                // Single forward: only flush the cache for an event we own.
                false,
                &mut false,
                |prepared, event| async move {
                    self.upstream
                        .forward_stream_verified_prepared(prepared, &event)
                        .await
                },
            )
            .await
        {
            ReverifyOutcome::Forwarded(response, admission) => (response, admission),
            ReverifyOutcome::RefreshFailed(err) => return Err(err),
            ReverifyOutcome::Failed(err) => return Err(err.into()),
        };
        let selected = (*admission).select(upstream_response.served_instance_id.as_deref())?;
        // Match dstack-vllm-proxy compatibility behavior: streaming
        // requests whose upstream response is not exactly HTTP 200
        // are returned as ordinary buffered error responses. No
        // receipt is issued because there is no completed inference
        // stream to bind.
        if upstream_response.status_code != 200 {
            self.metrics.record_upstream_response(
                endpoint_path,
                RequestMode::Streaming,
                upstream_response.status_code,
                None,
            );
            self.metrics
                .record_stream_error(endpoint_path, StreamErrorKind::UpstreamNon2xx);
            let upstream_status = upstream_response.status_code;
            let upstream_headers = upstream_response.headers;
            let upstream_body = collect_upstream_body(
                upstream_response.body,
                &upstream_headers,
                self.config.max_buffered_response_bytes,
            )
            .await?;
            return Ok(StreamingForwardResult::UpstreamError(
                StreamingUpstreamError {
                    upstream_status,
                    upstream_headers,
                    upstream_body,
                },
            ));
        }

        let receipt_id = generate_receipt_id();
        let served_at = selected.admitted_at;
        let keyset = self.current_keyset();
        let mut builder = ReceiptBuilder::new(
            receipt_id.clone(),
            None,
            req.context.user_model.clone(),
            keyset.digest().to_string(),
            endpoint_path.to_string(),
            "POST".to_string(),
            served_at,
        );
        builder.add_request_received(received_body)?;
        if let Some(body) = middleware_forwarded_body.as_deref() {
            builder.add_middleware_forwarded(body)?;
        }
        if let Some(route_id) = target_route_id.as_deref() {
            builder.add_route_selected(route_id)?;
        }
        builder.add_request_forwarded(&forwarded_body)?;
        if !self.serves_directly() {
            let recorded = selected
                .lease
                .as_ref()
                .map(|lease| lease.session_id().to_string());
            Self::append_upstream_verified(
                &mut builder,
                &selected.event,
                recorded,
                &upstream_response.headers,
            )?;
        }

        // This is the streaming entry point, so a response with no declared
        // media type is taken to be an event stream — the same assumption the
        // middleware path makes. Only a header that says otherwise turns the
        // protocol observation off.
        let is_sse = upstream_response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .is_none_or(|(_, value)| is_sse_content_type(Some(value)));
        // E2EE stream encryption only knows how to encrypt SSE event payloads. A
        // non-SSE body (an upstream that answered `application/json`) cannot be
        // encrypted, and must not be returned in the clear or signed as if it
        // were — the middleware path rejects the same combination.
        if req.e2ee.is_some() && !is_sse {
            return Err(ServiceError::E2ee(E2eeError::EncryptionFailed));
        }

        let e2ee_response = req.e2ee.as_ref().map(|ctx| E2eeResponseInfo {
            version: ctx.version.clone(),
            algo: ctx.algo.clone(),
        });
        let body = direct_response(
            self,
            upstream_response.body,
            builder,
            selected.lease,
            ResponseContext {
                requester: req.requester,
                endpoint: endpoint_path.into(),
                e2ee: req.e2ee.clone(),
                request_id: Some(request_id),
                identity: None,
            },
            is_sse,
        );

        Ok(StreamingForwardResult::Stream(StreamingForwardStream {
            receipt_id,
            keyset_digest: keyset.digest().to_string(),
            upstream_status: upstream_response.status_code,
            upstream_headers: upstream_response.headers,
            e2ee: e2ee_response,
            body,
        }))
    }

    pub(super) async fn recorded_upstream_event(
        &self,
        prepared: &PreparedUpstreamRequest,
        verification_required: bool,
        user_model: Option<&str>,
        upstream_verification_event: Option<UpstreamVerifiedEvent>,
    ) -> Result<UpstreamVerifiedEvent, ServiceError> {
        let verification_required =
            verification_required || self.upstream.requires_verified_binding(prepared);
        let mut upstream_verification_event = match upstream_verification_event {
            Some(event) => Some(event),
            None => match &self.upstream_verifier {
                Some(verifier) => {
                    let request =
                        self.upstream_verification_request(prepared, verification_required);
                    Some(verifier.verify(request).await)
                }
                None => None,
            },
        };
        if let Some(event) = upstream_verification_event.as_mut() {
            // `required` is the effective policy for this request — a TEE-only
            // serving endpoint, the client's §5.3 constraint, or a route that
            // cannot be served unverified. The verifier
            // may report the upstream result, but the service owns the
            // client-facing decision recorded in the receipt (§7.5).
            event.required = verification_required;
            // The model the client asked for decides whether an accepted
            // release must serve it; the route and upstream chosen for the
            // request do not. Only a verified event is tested here, so a
            // transport, quote or policy failure keeps its own cause and
            // diagnostic. A refusal fails the event, so the gate below, the
            // receipt and the failover walk treat it like any other provenance
            // failure. A request that names no model is held to the list by
            // the model of the upstream chosen for it.
            if event.result == VerificationResult::Verified {
                let model = user_model
                    .filter(|model| !model.is_empty())
                    .unwrap_or(&prepared.model_id);
                if let Some(reason) = self.config.accepted_releases.as_ref().and_then(|releases| {
                    releases.refusal(Some(model), verification_required, event)
                }) {
                    event.result = VerificationResult::Failed;
                    event.failure = VerificationFailure::ProvenanceNotAccepted;
                    event.diagnostic = Some(reason);
                }
            }
        }

        let missing_verifier_result = upstream_verification_event.is_none();
        let event = upstream_verification_event.unwrap_or_else(|| UpstreamVerifiedEvent {
            upstream_name: prepared.upstream_name.clone(),
            model_id: prepared.model_id.clone(),
            url_origin: prepared.url_origin.clone(),
            verifier_id: "none".to_string(),
            result: VerificationResult::Failed,
            required: verification_required,
            failure: VerificationFailure::NoVerifier,
            ..Default::default()
        });
        self.metrics.record_upstream_verification(&event);

        // Fail-closed gate. Run before any upstream IO.
        if verification_required {
            if missing_verifier_result {
                return Err(ServiceError::UpstreamVerification(
                    UpstreamVerificationError::NoVerifierResult,
                ));
            }
            if event.result != VerificationResult::Verified {
                // The verifier's own account stays here; the refusal and its
                // receipt carry the cause from the closed set.
                tracing::warn!(upstream = %event.upstream_name, model = %event.model_id, verifier = %event.verifier_id, failure = %event.failure, diagnostic = event.diagnostic.as_deref().unwrap_or_default(), "required upstream verification failed");
                return Err(ServiceError::UpstreamVerification(
                    UpstreamVerificationError::VerifierFailed(event.failure),
                ));
            }
            // §1.2: verification must obtain an *enforceable* channel binding.
            // A verified result with none pins nothing, so no session could
            // record what was enforced — refuse it like a failure.
            if event.channel_bindings.is_empty() {
                return Err(ServiceError::UpstreamVerification(
                    UpstreamVerificationError::VerifierFailed(
                        VerificationFailure::NoChannelBinding,
                    ),
                ));
            }
        }

        // Aggregator receipts always carry an `upstream.verified` event. An
        // unconstrained request records a synthesized failed event so
        // downstream verifiers see the actual state.
        Ok(event)
    }

    /// Forward with an owned admission, refreshing and readmitting on a binding
    /// mismatch up to [`CHANNEL_BINDING_REVERIFY_ATTEMPTS`] times. Return the
    /// admission belonging to the successful attempt. A first-frame PSK
    /// mismatch consumes one retry and refreshes only its serving instance.
    /// The caller shares that one retry across its failover candidates.
    ///
    /// `caller_supplied_event` (the gateway does not own the event) suppresses
    /// reverify entirely. On a *terminal* mismatch the gateway's verifier cache
    /// is invalidated when the gateway owns the event (`!caller_supplied_event`),
    /// or unconditionally when `always_invalidate_on_mismatch` is set — the
    /// failover path's conservative "flush a possibly-stale binding" default.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn forward_with_binding_reverify<R, Fwd, Fut>(
        &self,
        prepared: &PreparedUpstreamRequest,
        mut admission: AdmittedUpstream,
        verification_required: bool,
        user_model: Option<&str>,
        caller_supplied_event: bool,
        aci_session_ids: &[String],
        receipt_journal: Option<&MiddlewareReceiptJournal>,
        always_invalidate_on_mismatch: bool,
        response_binding_reverified: &mut bool,
        mut forward: Fwd,
    ) -> ReverifyOutcome<R>
    where
        R: WithheldResponse,
        Fwd: FnMut(PreparedUpstreamRequest, UpstreamVerifiedEvent) -> Fut,
        Fut: std::future::Future<Output = Result<R, UpstreamError>>,
    {
        let response_started = || {
            receipt_journal
                .and_then(MiddlewareReceiptJournal::early_response_keyset)
                .is_some()
        };
        let mut reverify_attempts = 0;
        loop {
            // The future owns its inputs; the admission keeps its leases until
            // the attempt returns or is cancelled.
            let result = forward(prepared.clone(), admission.event.clone()).await;
            if prepared.request.path.as_deref() == Some(super::AUDIO_TRANSCRIPTIONS_PATH)
                && matches!(result, Err(UpstreamError::ResponseTooLarge))
            {
                self.metrics.record_audio_failure("response_size_failure");
            }
            match result {
                Ok(response) => return ReverifyOutcome::Forwarded(response, Box::new(admission)),
                // Preserve the adapter's non-2xx status even when its body was
                // withheld. No serving instance was authenticated in this case,
                // so do not cite an arbitrary instance's admitted session.
                Err(UpstreamError::Upstream { status }) if !(200..300).contains(&status) => {
                    admission = admission.withheld_without_instance();
                    return ReverifyOutcome::Forwarded(R::withheld(status), Box::new(admission));
                }
                Err(err)
                    if !caller_supplied_event
                        && reverify_attempts < CHANNEL_BINDING_REVERIFY_ATTEMPTS
                        && (matches!(err, UpstreamError::ChannelBindingMismatch(_))
                            || (!*response_binding_reverified
                                && !response_started()
                                && matches!(
                                    err,
                                    UpstreamError::ResponseBindingMismatch { .. }
                                ))) =>
                {
                    let AdmittedUpstream {
                        event: previous,
                        sessions,
                        ..
                    } = admission;
                    drop(sessions);
                    reverify_attempts += 1;
                    let refreshed =
                        if let UpstreamError::ResponseBindingMismatch { instance_id } = &err {
                            *response_binding_reverified = true;
                            let Some(verifier) = &self.upstream_verifier else {
                                return ReverifyOutcome::Failed(err);
                            };
                            let request =
                                self.upstream_verification_request(prepared, verification_required);
                            let Some(event) = verifier
                                .reverify_instance(request, &previous, instance_id)
                                .await
                            else {
                                return ReverifyOutcome::Failed(err);
                            };
                            // Middleware may have started its SSE heartbeat during the quote fetch.
                            if response_started() {
                                return ReverifyOutcome::Failed(err);
                            }
                            self.recorded_upstream_event(
                                prepared,
                                verification_required,
                                user_model,
                                Some(event),
                            )
                            .await
                        } else {
                            self.refresh_upstream_event(
                                prepared,
                                verification_required,
                                user_model,
                                &previous,
                            )
                            .await
                        };
                    match refreshed {
                        Ok(event) => {
                            admission = match self
                                .admit_upstream(
                                    event,
                                    aci_session_ids,
                                    prepared,
                                    user_model,
                                    caller_supplied_event,
                                    receipt_journal,
                                )
                                .await
                            {
                                Ok(admission) => admission,
                                Err(err) => return ReverifyOutcome::RefreshFailed(err),
                            };
                        }
                        Err(err) => return ReverifyOutcome::RefreshFailed(err),
                    }
                }
                Err(err) => {
                    // Reached on a terminal channel-binding mismatch (retries
                    // exhausted, or suppressed because the event is
                    // caller-supplied) OR any other upstream error. Only a
                    // mismatch flushes the cache, and only when we own the event
                    // or the failover path asks us to always flush.
                    if matches!(err, UpstreamError::ChannelBindingMismatch(_))
                        && (always_invalidate_on_mismatch || !caller_supplied_event)
                    {
                        if let Some(verifier) = &self.upstream_verifier {
                            let request =
                                self.upstream_verification_request(prepared, verification_required);
                            verifier.invalidate_mismatch(&request, &admission.event);
                        }
                    }
                    return ReverifyOutcome::Failed(err);
                }
            }
        }
    }

    pub(super) async fn refresh_upstream_event(
        &self,
        prepared: &PreparedUpstreamRequest,
        verification_required: bool,
        user_model: Option<&str>,
        previous: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamVerifiedEvent, ServiceError> {
        let event = match &self.upstream_verifier {
            Some(verifier) => {
                let request = self.upstream_verification_request(prepared, verification_required);
                Some(verifier.reverify_mismatch(request, previous).await)
            }
            None => None,
        };
        self.recorded_upstream_event(prepared, verification_required, user_model, event)
            .await
    }

    pub(super) fn upstream_verification_request(
        &self,
        prepared: &PreparedUpstreamRequest,
        required: bool,
    ) -> UpstreamVerificationRequest {
        UpstreamVerificationRequest {
            upstream_name: prepared.upstream_name.clone(),
            url_origin: prepared.url_origin.clone(),
            model_id: prepared.model_id.clone(),
            forwarded_body_hash: digest::sha256_hex(&prepared.request.body),
            required,
        }
    }

    /// Group complete verified channels before sealing or applying pins. Listing
    /// and admission share this path, using only the current verified event.
    pub(super) fn record_attested_upstream_session(
        &self,
        event: &UpstreamVerifiedEvent,
        now: u64,
    ) -> Result<Vec<SessionGroup>, ServiceError> {
        if self.serves_directly()
            || event.result != VerificationResult::Verified
            || expired_evidence(event, now).is_some()
        {
            return Ok(Vec::new());
        }
        let groups = if is_multi_instance(event.provider_type.as_deref()) {
            // Independent instances retain verifier priority (0G selects the
            // first eligible provider); only bindings within a group are canonical.
            let mut instances = BTreeMap::new();
            let mut groups = Vec::new();
            for binding in &event.channel_bindings {
                let id = instance_id(event, binding)
                    .filter(|id| !id.is_empty())
                    .ok_or(ServiceError::AdmissionInvariant(
                        "multi-instance binding has no instance identifier",
                    ))?;
                if let Some(previous) = instances.insert(id, binding) {
                    if previous != binding {
                        return Err(ServiceError::AdmissionInvariant(
                            "conflicting instance bindings",
                        ));
                    }
                    continue;
                }
                groups.push((Some(id.to_string()), vec![binding.clone()]));
            }
            groups
        } else {
            let bindings = canonical_bindings(&event.channel_bindings)?;
            if bindings.len() <= 1 {
                if bindings.is_empty() {
                    Vec::new()
                } else {
                    vec![(None, bindings)]
                }
            } else {
                let ChannelBinding::TlsSpkiSha256 { origin, .. } = &bindings[0] else {
                    return Err(ServiceError::AdmissionInvariant(
                        "unsupported multi-binding channel",
                    ));
                };
                if !bindings.iter().all(|binding| {
                    matches!(binding,
                    ChannelBinding::TlsSpkiSha256 { origin: other, .. } if other == origin)
                }) || event
                    .url_origin
                    .as_ref()
                    .is_some_and(|endpoint| endpoint != origin)
                {
                    return Err(ServiceError::AdmissionInvariant(
                        "mixed or unsupported channel origins",
                    ));
                }
                vec![(None, bindings)]
            }
        };
        let identity = Self::identity_from_provider_claims(event);
        groups
            .into_iter()
            .map(|(instance_key, bindings)| {
                let claims = match instance_key.as_deref() {
                    Some(id) => per_instance_session_claims(event, id),
                    None => session_claims_for_event(event),
                };
                let lease = self.seal_attested_session(
                    event,
                    identity.clone(),
                    bindings.clone(),
                    claims,
                    now,
                )?;
                Ok(SessionGroup {
                    instance_key,
                    bindings,
                    lease,
                })
            })
            .collect()
    }

    /// Finalize a fail-closed refusal into a receipt (§7.5): the exact request
    /// bytes the workload received, a failed `upstream.verified` event naming
    /// the requested model and the reason, and the exact error bytes served.
    /// No prompt was forwarded, so there is no `request.forwarded` event.
    pub fn issue_upstream_refusal_receipt(
        &self,
        endpoint_path: &str,
        model: Option<String>,
        received_body: &[u8],
        reason: &str,
        wire_error_body: &[u8],
        requester: Option<ReceiptOwner>,
    ) -> Result<SignedReceipt, ServiceError> {
        let keyset = self.current_keyset();
        let mut builder = ReceiptBuilder::new(
            generate_receipt_id(),
            None,
            model.clone(),
            keyset.digest().to_string(),
            endpoint_path.to_string(),
            "POST".to_string(),
            self.clock.now_secs(),
        );
        builder.add_request_received(received_body)?;
        // A refusal only happens when verification was required (§7.5).
        builder.add_upstream_verified_failed(
            model.as_deref().unwrap_or_default(),
            reason,
            true,
            None,
        )?;
        builder.add_response_returned(wire_error_body)?;
        let receipt = builder.finalize(self.keys.as_ref(), &self.default_receipt_key_id)?;
        self.store_receipt(receipt.clone(), requester, None)?;
        Ok(receipt)
    }

    /// Admit against the current verifier event, never against historical storage
    /// alone. Persist and acquire leases before any backend I/O, with or without pins.
    pub(super) async fn admit_upstream(
        &self,
        mut event: UpstreamVerifiedEvent,
        allowed_ids: &[String],
        prepared: &PreparedUpstreamRequest,
        user_model: Option<&str>,
        caller_supplied_event: bool,
        receipt_journal: Option<&MiddlewareReceiptJournal>,
    ) -> Result<AdmittedUpstream, ServiceError> {
        let allowed: HashSet<&str> = allowed_ids.iter().map(String::as_str).collect();
        let mut can_retry = !caller_supplied_event;
        let (sessions, admitted_at) = loop {
            let lookup = self.clock.now_secs();
            let mut sessions = self.record_attested_upstream_session(&event, lookup)?;
            if !allowed.is_empty() {
                sessions.retain(|session| allowed.contains(session.lease.session_id()));
            }
            // Acquisition can wait behind another caller. Check both the upstream
            // evidence and any keyset already committed by an early SSE response.
            let admitted_at = self.clock.now_secs();
            if receipt_journal
                .and_then(MiddlewareReceiptJournal::early_response_keyset)
                .is_some_and(|keyset| admitted_at >= keyset.keyset().not_after)
            {
                return Err(ServiceError::EarlyResponseKeysetExpired);
            }
            let expiry = expired_evidence(&event, lookup.max(admitted_at)).or_else(|| {
                sessions
                    .iter()
                    .any(|s| admitted_at >= s.lease.expires_at())
                    .then_some(VerificationFailure::EvidenceUnavailable)
            });
            let Some(failure) = expiry else {
                break (sessions, admitted_at);
            };
            if !can_retry {
                return Err(UpstreamVerificationError::VerifierFailed(failure).into());
            }
            drop(sessions);
            can_retry = false;
            // verify() rechecks the cache under the single-flight lock. Invalidation
            // here could evict a fresh result another waiter just obtained.
            event = self
                .recorded_upstream_event(prepared, event.required, user_model, None)
                .await?;
        };
        let mut bindings = Vec::new();
        for session in &sessions {
            if session.lease.established_at() > admitted_at {
                return Err(ServiceError::AdmissionInvariant(
                    "store returned a session established after admission",
                ));
            }
            bindings.extend(session.bindings.iter().cloned());
        }
        if !allowed.is_empty() && sessions.is_empty() {
            return Err(ServiceError::UpstreamVerification(
                UpstreamVerificationError::NoEligibleAttestedSession(prepared.model_id.clone()),
            ));
        }
        if (!allowed.is_empty() || sessions.is_empty())
            && event.provider_type.as_deref() == Some("near-ai")
        {
            // A pin uses only the router. With no admitted session there is no
            // verified router receipt to supplement.
            if let Some(evidence) = event.evidence.as_mut().and_then(Value::as_object_mut) {
                evidence.remove("near_model");
            }
        }
        // Preserve direct and failed/non-TEE events; they have no sessions.
        if !sessions.is_empty() {
            event.channel_bindings = bindings;
        }
        let requires_instance = !self.serves_directly()
            && is_multi_instance(event.provider_type.as_deref())
            && event.result == VerificationResult::Verified;
        Ok(AdmittedUpstream {
            requires_instance,
            event,
            admitted_at,
            sessions,
        })
    }

    /// Return the channel's current session id, sealing (serializing once) and
    /// persisting a fresh document only when no session with identical
    /// verified material has a live validity period. The store's channel
    /// fingerprint provides the dedup — the document bytes themselves change
    /// with every validity period, so the id cannot. A new session stores the
    /// event's evidence even when the fingerprint leaves it out.
    fn seal_attested_session(
        &self,
        event: &UpstreamVerifiedEvent,
        identity: Option<WorkloadIdentityRef>,
        channel_bindings: Vec<ChannelBinding>,
        claims: SessionClaims,
        now: u64,
    ) -> Result<SessionLease, ServiceError> {
        let evidence = event.evidence.as_ref();
        let projected = serde_json::to_value(&claims.extra)
            .map_err(|err| ServiceError::SessionStore(err.to_string()))?;
        let reviewed = reviewed_session_material(event, &projected);
        let material = ChannelMaterial {
            schema: reviewed.then_some("aci-session-material/1"),
            provider_type: if reviewed {
                event.provider_type.as_deref()
            } else {
                None
            },
            upstream_name: &event.upstream_name,
            endpoint: &event.url_origin,
            verifier_id: &event.verifier_id,
            identity: &identity,
            channel_binding: &channel_bindings,
            claims: &claims,
            evidence_digest: if reviewed {
                None
            } else {
                evidence.and_then(|e| e["digest"].as_str())
            },
            verification_round: if reviewed {
                None
            } else {
                event.verification_round.as_ref()
            },
        };
        let fingerprint = material
            .fingerprint()
            // Fixed text: the error names the offending member, and the
            // material carries provider-supplied claim names.
            .map_err(|_| {
                ServiceError::SessionStore(
                    "channel fingerprint canonicalization failed".to_string(),
                )
            })?;

        let mut expires_at = now
            .checked_add(self.config.attested_session_ttl_seconds)
            .ok_or_else(|| {
                ServiceError::SessionStore("attested session expiry overflow".to_string())
            })?;
        if let Some(binding) = event.aci_identity.as_ref() {
            expires_at = expires_at.min(binding.keyset.not_after);
        }
        if let Some(deadline) = event.freshness_expires_at {
            expires_at = expires_at.min(deadline);
        }

        // Initial retention covers validity and at least one receipt TTL.
        let retention_until = now.saturating_add(self.config.receipt_ttl_seconds);
        // Runs only when the channel has no current session, so the evidence
        // is copied only for a new session.
        let mut seal = || {
            AttestedSession::seal(SessionDocument {
                api_version: SESSION_API_VERSION.to_string(),
                upstream_name: event.upstream_name.clone(),
                endpoint: event.url_origin.clone(),
                verifier_id: event.verifier_id.clone(),
                established_at: now,
                expires_at,
                identity: identity.clone(),
                channel_binding: channel_bindings.clone(),
                claims: claims.clone(),
                evidence: evidence.map(EvidenceRef::from_value).unwrap_or_default(),
            })
            .map_err(std::io::Error::other)
        };
        self.session_store
            .current_or_seal(&fingerprint, retention_until, now, &mut seal)
            .map_err(|err| {
                ServiceError::SessionStore(format!(
                    "failed to seal or persist attested session: {err}"
                ))
            })
    }

    /// Lift signing identity from provider claims and native ACI identity from
    /// the accepted original-JSON binding, never from arbitrary claims.
    fn identity_from_provider_claims(event: &UpstreamVerifiedEvent) -> Option<WorkloadIdentityRef> {
        let mut identity = WorkloadIdentityRef::default();
        if let Some(Value::Object(map)) = event.provider_claims.as_ref() {
            if let Some(addr) = map.get("signing_address").and_then(Value::as_str) {
                identity.signing_address = Some(addr.to_string());
            }
        }
        if let Some(binding) = event.aci_identity.as_ref() {
            identity.extra.insert(
                "workload_keyset_digest".into(),
                binding.keyset_digest.clone().into(),
            );
            identity.extra.insert(
                "subject".into(),
                binding
                    .keyset
                    .subject
                    .clone()
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
            identity
                .extra
                .insert("keyset_not_after".into(), binding.keyset.not_after.into());
        }
        (!identity.is_empty()).then_some(identity)
    }

    /// Append the `upstream.verified` receipt event, attaching the session id and
    /// the typed claim verdicts when a verified session was recorded.
    pub(super) fn append_upstream_verified(
        builder: &mut ReceiptBuilder,
        event: &UpstreamVerifiedEvent,
        recorded: Option<String>,
        upstream_headers: &HashMap<String, String>,
    ) -> Result<(), ReceiptError> {
        // §8.3: the receipt cites the session; the claims live on the session
        // record, so a verified event carries an id and a failed one a reason.
        match recorded {
            Some(session_id) => {
                builder.add_upstream_verified_with_session(event, &session_id)?;
                if let Some(enclave) = upstream_headers.get("tinfoil-enclave").filter(|value| {
                    event.provider_type.as_deref() == Some("tinfoil")
                        && (1..=MAX_TINFOIL_ENCLAVE_HEADER_BYTES).contains(&value.len())
                }) {
                    builder.add_extension_event(
                        "upstream.tinfoil_enclave",
                        serde_json::Map::from_iter([(
                            "enclave".into(),
                            Value::from(enclave.as_str()),
                        )]),
                    )?;
                }
                Ok(())
            }
            None => builder.add_upstream_verified_failed(
                &event.model_id,
                // A verified result with no session pinned nothing (§1.2).
                match event.result {
                    VerificationResult::Verified => VerificationFailure::NoChannelBinding,
                    VerificationResult::Failed => event.failure,
                }
                .as_str(),
                event.required,
                Some(&event.upstream_name),
            ),
        }
    }
}
