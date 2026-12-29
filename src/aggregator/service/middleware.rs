//! The middleware seam: forwarding a request on behalf of the
//! middleware and finalizing the receipt/response it returns.
//!

use super::e2ee_crypto::{encrypt_e2ee_final_response, is_sse_content_type};
use super::forward::{attested_route_eligible, ReverifyOutcome, SelectedUpstream};
use super::helpers::{
    accepted_response_model, collect_upstream_body, extract_chat_id, generate_receipt_id,
};
use super::streaming::{
    finalize_sse_body, MiddlewareProviderResponseDraftingStream, ResponseContext, ResponseInput,
    ResponseOwner,
};
use super::{
    AciService, ChatCompletionRequest, E2eeRequestContext, E2eeResponseInfo, FailedAttempt,
    ForwardCandidate, MiddlewareAllFailed, MiddlewareForwardResult, MiddlewareForwarded,
    MiddlewareGeneratedFinalization, MiddlewareReceiptDraft, MiddlewareReceiptFinalization,
    MiddlewareReceiptJournal, MiddlewareStreamFinalization, MiddlewareStreamingForwarded,
    MiddlewareUpstreamError, ReceiptOwner, ServiceError, ServiceResponseStream,
    StreamingUpstreamError, UpstreamVerificationError,
};
use crate::aci::receipt::{ReceiptBuilder, UpstreamVerifiedEvent};
use crate::aci::upstream::request_id::request_id_from_headers;
use crate::aci::upstream::{
    PreparedUpstreamRequest, UpstreamError, UpstreamRequest, UpstreamResponse,
    EVENT_UPSTREAM_RESPONSE_ATTESTED,
};
use crate::aggregator::metrics::{RequestMode, StreamErrorKind};
use crate::endpoint::Endpoint;
use crate::middleware::errors::{is_upstream_capacity_signal, recorded_attempt_status};
use crate::middleware::sse::Accounting;
use crate::middleware::types::ProviderFormat;
use crate::sse::EventStream;
use std::collections::HashMap;
use std::time::{Duration, Instant};

// Provider statuses that make this candidate worth abandoning for the next one.
// Beyond the transient 429/5xx signals, an auth/account failure specific to this
// provider — 401 (invalid key), 402 (out of credit), 403 (key lacks access) — can
// still be served by a sibling candidate on a different account.
//
// 404 belongs here too, and is the one that looks like it shouldn't. It reads as
// a request-level fault, but a provider answering 404 is saying "I do not serve
// this model" — a statement about that provider's catalog, not about the
// request. Candidates are different vendors with different catalogs, and the
// model is in OURS or the control plane would not have offered a route, so a
// sibling is exactly what should be tried. Suppliers retiring a model is routine
// and permanent, and without this the request dies on the one node that dropped
// it while healthy siblings stand by.
//
// 400/422 stay excluded: those describe the request body, which every candidate
// receives identically.
/// Status recorded for a candidate that produced no HTTP response: 504 when the
/// gateway's own connect/read deadline expired, 502 for every other failure, and
/// none for a request the route cannot carry — the caller's fault, which must
/// not count against the provider. That skip leaves no attempt behind, so it
/// is logged; the adapters' messages name a field or path, never content.
fn abandoned_status(err: &UpstreamError, prepared: &PreparedUpstreamRequest) -> Option<u16> {
    match err {
        UpstreamError::Timeout(_) => Some(504),
        // The reason is written for the caller and can quote the request, so
        // it is served, not logged.
        UpstreamError::InvalidRequest(_) => {
            tracing::warn!(upstream = %prepared.upstream_name, route = prepared.route_id.as_deref().unwrap_or_default(), model = %prepared.model_id, "candidate skipped before sending: the route cannot carry this request");
            None
        }
        // A withheld non-2xx is forwarded as a response before it gets here;
        // one that did not is still the upstream's answer.
        UpstreamError::Upstream { status } if !(200..300).contains(status) => Some(*status),
        // A withheld 2xx (no verifiable body) is no answer; the rest never
        // got one.
        UpstreamError::Upstream { .. }
        | UpstreamError::Routing(_)
        | UpstreamError::Transport(_)
        | UpstreamError::SseLineOverflow
        | UpstreamError::SseTruncated
        | UpstreamError::EnvelopeTruncated
        | UpstreamError::ResponseTooLarge
        | UpstreamError::ChannelBindingMismatch(_)
        | UpstreamError::ResponseBindingMismatch { .. } => Some(502),
    }
}

fn is_retryable_provider_status(status: u16) -> bool {
    // 520-527: a reverse proxy in front of the provider could not get an
    // answer from the node behind it, which says nothing about a sibling.
    matches!(
        status,
        401 | 402 | 403 | 404 | 429 | 500 | 502 | 503 | 504 | 520..=527
    )
}

// Whether to abandon this candidate and try the next. The status must be a
// provider-specific/transient failure AND the error must not be the client's own
// fault: a fetch failure on a client-supplied image URL fails identically on every
// candidate, so it is terminal (committed and surfaced as a 400) rather than retried.
// One delayed second pass for a request whose whole candidate chain died on
// capacity. An upstream 429 is a transient: the upstream's free capacity
// fluctuates on the scale of seconds, so a rejection often clears moments
// later. After the chain is exhausted, the request sleeps briefly and
// re-tries exactly the candidates that answered 429 — once. A request that
// already spent long in the chain is returned rather than delayed further.
// The jittered delay de-synchronizes requests bounced by the same capacity dip.
// An upstream that says how long to wait (`Retry-After`) is waited on instead
// when that is longer, up to the walk's budget.
//
// x-user-tier does not gate this. Preemptible callers were once excluded on
// the reasoning that they handle capacity signals themselves; they do, by
// routing away, which costs more than the delay. The tier governs shedding
// under pressure, not retries.
const CAPACITY_RETRY_DELAY_MS: u64 = 2_000;
const CAPACITY_RETRY_MAX_ELAPSED: Duration = Duration::from_secs(10);

/// A capacity rejection's `Retry-After`, in its delay-seconds form, capped at
/// the walk's budget. An HTTP-date or unparsable value counts as absent.
fn retry_after(headers: &HashMap<String, String>) -> Duration {
    headers
        .get("retry-after")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(Duration::ZERO, |secs| {
            Duration::from_secs(secs).min(CAPACITY_RETRY_MAX_ELAPSED)
        })
}

/// Whether this request may still take the delayed capacity-retry pass.
fn capacity_retry_eligible(done: bool, started: Instant) -> bool {
    !done && started.elapsed() <= CAPACITY_RETRY_MAX_ELAPSED
}

fn should_fail_over(status: u16, received_body: &[u8], upstream_body: &[u8]) -> bool {
    // The capacity signal must be failover-able regardless of the literal
    // status: error normalization surfaces the recognized capacity body under
    // ANY 5xx as a client 429, so a status outside the retryable whitelist
    // (e.g. 501) carrying that body would otherwise be told "capacity" while
    // having been denied both the failover and the capacity retry that
    // capacity outcomes get.
    (is_retryable_provider_status(status) || is_upstream_capacity_signal(status, upstream_body))
        && crate::middleware::errors::classify_image_input_error(
            received_body,
            status,
            upstream_body,
        )
        .is_none()
}

/// Track the highest-priority failover error so that, when every candidate
/// fails, the returned error reflects the most informative failure.
/// Priority order: verification (3), then transport (2), then routing (1),
/// then a route the ACI constraint made ineligible (0) — it never got the
/// chance to fail, so any real failure must outrank it in either order.
fn upgrade_err(slot: &mut Option<(u8, ServiceError)>, priority: u8, err: ServiceError) {
    if slot.as_ref().map(|(p, _)| priority >= *p).unwrap_or(true) {
        *slot = Some((priority, err));
    }
}

/// A candidate's real upstream response, held back while the failover walk
/// keeps looking for a 2xx. A later candidate may never reach an upstream at
/// all (unroutable, unverified, transport error); without retention its
/// failure would overwrite this answer and the client's status would depend on
/// candidate order.
enum RetainedResponse {
    /// Relayed as an upstream error — a stream that never completed has no
    /// receipt to bind.
    Streaming {
        error: StreamingUpstreamError,
        route_id: String,
        attempt_slot: usize,
    },
    /// Committed like any other buffered response, receipt included.
    Buffered {
        inputs: Box<BufferedCommit>,
        attempt_slot: usize,
    },
}

impl RetainedResponse {
    /// Drop the answer's `Retry-After`. It counted from when the answer
    /// arrived; once the gateway has waited on it, relaying it would make the
    /// caller wait a second time.
    fn forget_retry_after(&mut self) {
        match self {
            Self::Streaming { error, .. } => error.upstream_headers.remove("retry-after"),
            Self::Buffered { inputs, .. } => inputs.response.headers.remove("retry-after"),
        };
    }

    /// Where this candidate's own entry sits in `failed_attempts`. Removing it
    /// on commit keeps the committed attempt last: attempts are reported by
    /// position, and a request's user-facing status is read as the one at the
    /// highest attempt index.
    fn attempt_slot(&self) -> usize {
        match self {
            Self::Streaming { attempt_slot, .. } | Self::Buffered { attempt_slot, .. } => {
                *attempt_slot
            }
        }
    }
}

/// Everything [`AciService::commit_buffered_response`] needs to turn one
/// buffered upstream response into a committed result.
pub(super) struct BufferedCommit {
    pub response: UpstreamResponse,
    /// Resolved where the response arrived, alongside its one metrics count.
    pub response_model: Option<String>,
    pub admission: SelectedUpstream,
    pub route_id: String,
    pub endpoint: Endpoint,
    pub format: ProviderFormat,
    pub middleware_forwarded_body: Vec<u8>,
    pub forwarded_body: bytes::Bytes,
}

/// The request/response context observed for one forwarded candidate,
/// captured inside the TEE. Grouped so
/// [`AciService::build_middleware_receipt_prefix`] reads by field name rather
/// than ten positional arguments.
pub(super) struct MiddlewareReceiptInputs<'a> {
    pub keyset: &'a crate::aci::identity::SealedWorkloadKeyset,
    pub receipt_id: &'a str,
    pub chat_id: Option<String>,
    /// The user-requested model (received request's top-level `model`), recorded
    /// as the receipt's top-level `model`; `None` when the request carried none.
    pub model: Option<String>,
    pub served_at: u64,
    pub endpoint_path: &'a str,
    pub received_body: &'a [u8],
    pub middleware_forwarded_body: &'a [u8],
    pub selected_route_id: &'a str,
    pub forwarded_body: &'a [u8],
    pub recorded_event: UpstreamVerifiedEvent,
    pub recorded: Option<String>,
    pub upstream_headers: &'a HashMap<String, String>,
}

impl AciService {
    pub(super) fn build_middleware_receipt_prefix(
        &self,
        inputs: MiddlewareReceiptInputs<'_>,
    ) -> Result<ReceiptBuilder, ServiceError> {
        let MiddlewareReceiptInputs {
            keyset,
            receipt_id,
            chat_id,
            model,
            served_at,
            endpoint_path,
            received_body,
            middleware_forwarded_body,
            selected_route_id,
            forwarded_body,
            recorded_event,
            recorded,
            upstream_headers,
        } = inputs;
        let mut builder = ReceiptBuilder::new(
            receipt_id.to_string(),
            chat_id,
            model,
            keyset.digest().to_string(),
            endpoint_path.to_string(),
            "POST".to_string(),
            served_at,
        );
        builder.add_request_received(received_body)?;
        builder.add_middleware_forwarded(middleware_forwarded_body)?;
        builder.add_route_selected(selected_route_id)?;
        builder.add_request_forwarded(forwarded_body)?;
        // A direct service has no upstream hop, so §7.5's event does not apply.
        if !self.serves_directly() {
            Self::append_upstream_verified(
                &mut builder,
                &recorded_event,
                recorded,
                upstream_headers,
            )?;
        }
        Ok(builder)
    }

    /// Turn one buffered upstream response into a committed result: carry the
    /// admitted session, build the receipt, and report the attempts that
    /// preceded it. Shared by the in-loop commit and the retained-response
    /// commit after the walk.
    fn commit_buffered_response(
        &self,
        commit: BufferedCommit,
        failed_attempts: Vec<FailedAttempt>,
        endpoint_path: &str,
        received_body: &[u8],
        user_model: Option<String>,
    ) -> Result<MiddlewareForwardResult, ServiceError> {
        let BufferedCommit {
            mut response,
            response_model,
            admission,
            route_id,
            endpoint,
            format,
            middleware_forwarded_body,
            forwarded_body,
        } = commit;
        let status = response.status_code;
        let client_endpoint = Endpoint::from_path(endpoint_path);

        let receipt_id = generate_receipt_id();
        let served_at = admission.admitted_at;
        let keyset = self.current_keyset();
        let chat_id = if client_endpoint.is_media() {
            None
        } else {
            extract_chat_id(&response.body)
        };
        let recorded = admission
            .lease
            .as_ref()
            .map(|lease| lease.session_id().to_string());
        let session_id = recorded.clone();
        let mut builder = self.build_middleware_receipt_prefix(MiddlewareReceiptInputs {
            keyset: &keyset,
            receipt_id: &receipt_id,
            chat_id,
            model: user_model,
            served_at,
            endpoint_path,
            received_body,
            middleware_forwarded_body: &middleware_forwarded_body,
            selected_route_id: &route_id,
            forwarded_body: &forwarded_body,
            recorded_event: admission.event,
            recorded,
            upstream_headers: &response.headers,
        })?;
        // The session is keyed on the requested (routed) model; record the
        // exact upstream-served model in the receipt's upstream.verified.
        builder.set_upstream_verified_model_id(response_model.clone());
        builder.add_response_received(&response.body)?;
        if let Some(fields) = response.response_attestation.take() {
            builder.add_extension_event(EVENT_UPSTREAM_RESPONSE_ATTESTED, fields)?;
        }
        let usage = if client_endpoint == Endpoint::AudioSpeech && (200..300).contains(&status) {
            if let Some(content_type) =
                crate::middleware::speech::response_content_type(&response.headers, &response.body)
            {
                response.headers.insert("content-type".into(), content_type);
                let usage = serde_json::from_slice::<serde_json::Value>(received_body)
                    .ok()
                    .and_then(|params| crate::middleware::speech::usage(&params))
                    .ok_or_else(|| {
                        UpstreamError::InvalidRequest("invalid speech input metadata".into())
                    })?;
                Self::append_speech_usage(&mut builder, usage.clone())?;
                Some(usage)
            } else {
                None
            }
        } else {
            None
        };

        Ok(MiddlewareForwardResult::Forwarded(Box::new(
            MiddlewareForwarded {
                usage,
                receipt_id: receipt_id.clone(),
                receipt: MiddlewareReceiptDraft {
                    receipt_id: receipt_id.clone(),
                    builder,
                    endpoint_path: endpoint_path.to_string(),
                    request_mode: RequestMode::Buffered,
                    response_model: std::sync::Arc::new(
                        response_model
                            .map(std::sync::OnceLock::from)
                            .unwrap_or_default(),
                    ),
                    session_lease: admission.lease,
                },
                upstream_status: status,
                upstream_body: response.body,
                upstream_headers: response.headers,
                selected_route: route_id,
                selected_endpoint: endpoint,
                selected_format: format,
                failed_attempts,
                session_id,
            },
        )))
    }

    pub async fn forward_chat_completion_for_middleware(
        &self,
        req: ChatCompletionRequest<'_>,
        candidates: Vec<ForwardCandidate>,
        stream: bool,
        receipt_journal: MiddlewareReceiptJournal,
    ) -> Result<MiddlewareForwardResult, ServiceError> {
        // §5.3: a direct service satisfies `aci_verified` by construction — the
        // workload the client verified (§9.1) is the one serving (§4.1); pinned
        // session lists are still refused in `admit_upstream`.
        let aci_required = req.requires_aci_verification() && !self.serves_directly();
        let received_body = req.received_body;
        let endpoint_path = req.endpoint_path;
        let client_endpoint = Endpoint::from_path(endpoint_path);
        // The user-requested model, recorded as the receipt's top-level `model`.
        let user_model = req.context.user_model.clone();
        let mode = if stream {
            RequestMode::Streaming
        } else {
            RequestMode::Buffered
        };
        self.metrics
            .record_request(endpoint_path, mode, req.e2ee.as_ref().is_some());

        if candidates.is_empty() {
            return Err(ServiceError::Upstream(UpstreamError::Routing(
                "no candidate routes supplied".to_string(),
            )));
        }

        // A caller-supplied verifier event only applies to a single
        // explicit candidate (non-failover). With an ordered list the
        // backend always computes per-candidate events.
        let caller_supplied_upstream_event =
            req.upstream_verification_event.is_some() && candidates.len() == 1;
        let single_caller_event = if caller_supplied_upstream_event {
            req.upstream_verification_event.clone()
        } else {
            None
        };
        let candidate_route_ids: Vec<String> =
            candidates.iter().map(|c| c.route_id.clone()).collect();

        // Highest-priority error across exhausted candidates, returned if
        // no candidate succeeds.
        //
        // The number of candidates attempted (`index + 1` when one succeeds)
        // is surfaced via a response header for the caller's metrics. Failover
        // is internal to this forwarder and is NOT recorded in the user-facing
        // receipt; the receipt attests only the served request (route.selected
        // + upstream.verified + hashes).
        let mut aggregated_err: Option<(u8, ServiceError)> = None;

        // Candidates that failed and were failed over, as (route_id, status),
        // in the order tried. The committed route is carried separately via
        // `selected_route`; these are surfaced to the caller so every attempt
        // is observable, not just the one that served the response. How each
        // attempt's status is chosen is documented on `FailedAttempt`.
        let mut failed_attempts: Vec<FailedAttempt> = Vec::new();

        let all_failed = |failed_attempts, error| {
            MiddlewareForwardResult::AllFailed(Box::new(MiddlewareAllFailed {
                failed_attempts,
                error,
            }))
        };

        // The most recent candidate that actually answered, held back in case
        // nothing better follows. See [`RetainedResponse`].
        let mut retained: Option<RetainedResponse> = None;

        // Candidates with a first-pass tier are walked on their own first; the
        // others wait in `held_back` until that pass is over.
        let mut first_pass = candidates
            .iter()
            .any(|candidate| candidate.first_pass_user_tier.is_some());
        let (mut current, mut held_back): (Vec<ForwardCandidate>, Vec<ForwardCandidate>) =
            candidates
                .into_iter()
                .partition(|candidate| !first_pass || candidate.first_pass_user_tier.is_some());

        // How many of `failed_attempts` were sent the first-pass tier.
        let mut first_pass_attempts = 0;

        // Capacity-retry pass state (see CAPACITY_RETRY_DELAY_MS). The walk
        // below runs once, preceded by the first pass when there is one and
        // followed by at most one delayed pass; `failed_attempts`, `retained`
        // and `aggregated_err` deliberately carry across passes so every
        // attempt stays observable and attempt indices never collide.
        let forward_started = Instant::now();
        let mut capacity_retry_done = false;

        // Candidate indices (into `current`) whose attempt this pass came back
        // as a capacity signal — the exact set a retry pass replays. Tracked by
        // index, not route id: route ids may repeat in a caller-supplied chain,
        // and reconstructing the set from ids would replay a hard-failed twin.
        let mut capacity_indices: Vec<usize> = Vec::new();
        // The longest `Retry-After` among this pass's capacity rejections.
        let mut capacity_wait: Duration;

        let mut response_binding_reverified = false;
        loop {
            capacity_indices.clear();
            capacity_wait = Duration::ZERO;
            let last_index = current.len() - 1;
            for (index, candidate) in current.iter().enumerate() {
                let route_id = candidate.route_id.clone();
                // Whether another pass follows the first one is decided at its end.
                let is_last = !first_pass && index == last_index;
                // Optional x-user-tier passed through to the upstream.
                let user_tier = if first_pass {
                    &candidate.first_pass_user_tier
                } else {
                    &req.context.user_tier
                };
                let attempt_started = Instant::now();
                // Mirrored into the journal as well as the local list: the
                // local list reaches the caller only through the forward
                // result, which a request cancelled mid-walk never sees.
                let abandon = |failed_attempts: &mut Vec<FailedAttempt>,
                               status: u16,
                               upstream_request_id: Option<String>| {
                    let attempt = FailedAttempt {
                        route_id: route_id.clone(),
                        status,
                        duration_ms: attempt_started.elapsed().as_millis() as u64,
                        upstream_request_id,
                    };
                    receipt_journal.record_abandoned(attempt.clone());
                    failed_attempts.push(attempt);
                };
                // This candidate is now the one being worked on; a request
                // abandoned anywhere in the attempt — the verification await
                // included, which can be slow on a verifier-cache miss — is
                // attributed to it.
                let already_failed = failed_attempts[first_pass_attempts..]
                    .iter()
                    .any(|attempt| attempt.route_id == route_id);
                receipt_journal.set_in_flight(
                    &route_id,
                    failed_attempts.len() as u32,
                    already_failed,
                );

                let (prepared, source_protocol) = match self
                    .upstream
                    .prepare(UpstreamRequest {
                        cache_salt: req.context.cache_salt.clone(),
                        body: candidate.body.clone().into(),
                        form: req.form.clone(),
                        content_type: None,
                        headers: user_tier
                            .iter()
                            .map(|tier| ("x-user-tier".to_string(), tier.clone()))
                            .collect(),
                        path: Some(candidate.endpoint.path().to_string()),
                        target_route_id: Some(route_id.clone()),
                    })
                    .and_then(|prepared| {
                        let protocol = self
                            .upstream
                            .response_protocol(&prepared, candidate.wire_endpoint);
                        // Evidence validates the shaped route protocol; it never
                        // replaces the protocol used by the source decoder.
                        if stream
                            && protocol.is_some_and(|protocol| {
                                protocol != (candidate.format, candidate.endpoint).into()
                            })
                        {
                            return Err(UpstreamError::Routing(
                                "candidate format contradicts the configured upstream protocol"
                                    .into(),
                            ));
                        }
                        Ok((prepared, protocol))
                    }) {
                    Ok(prepared) => prepared,
                    Err(UpstreamError::Routing(message)) => {
                        abandon(&mut failed_attempts, 502, None);
                        upgrade_err(
                            &mut aggregated_err,
                            1,
                            ServiceError::Upstream(UpstreamError::Routing(message)),
                        );
                        continue;
                    }
                    Err(err) => {
                        abandon(&mut failed_attempts, 502, None);
                        upgrade_err(&mut aggregated_err, 2, err.into());
                        continue;
                    }
                };

                let mut prepared = prepared;
                if let Err(err) = prepared.encode_media().await {
                    abandon(&mut failed_attempts, 502, None);
                    upgrade_err(&mut aggregated_err, 2, err.into());
                    continue;
                }

                // A route not known to be attested cannot serve an
                // `aci_verified` request. Kept out of `failed_attempts`: this is a
                // policy decision, and those are reported per route, which would
                // charge a provider for a request it never saw.
                if aci_required && !attested_route_eligible(prepared.is_tee) {
                    upgrade_err(
                        &mut aggregated_err,
                        0,
                        ServiceError::UpstreamVerification(
                            UpstreamVerificationError::NoEligibleAttestedRoute(
                                user_model.clone().unwrap_or_default(),
                            ),
                        ),
                    );
                    continue;
                }

                // Fail-closed when the effective policy requires it: a TEE-only
                // endpoint or the request's §5.3 constraint (§1.2).
                // Unconstrained requests still record the verifier outcome.
                let candidate_required = aci_required;

                let recorded_event = match self
                    .recorded_upstream_event(
                        &prepared,
                        candidate_required,
                        user_model.as_deref(),
                        single_caller_event.clone(),
                    )
                    .await
                {
                    Ok(event) => event,
                    Err(ServiceError::UpstreamVerification(uv)) => {
                        abandon(&mut failed_attempts, 502, None);
                        upgrade_err(
                            &mut aggregated_err,
                            3,
                            ServiceError::UpstreamVerification(uv),
                        );
                        continue;
                    }
                    Err(err) => return Err(err),
                };

                let admission = match self
                    .admit_upstream(
                        recorded_event,
                        &req.aci_session_ids,
                        &prepared,
                        user_model.as_deref(),
                        caller_supplied_upstream_event,
                        Some(&receipt_journal),
                    )
                    .await
                {
                    Ok(admission) => admission,
                    Err(error @ ServiceError::EarlyResponseKeysetExpired) => {
                        return Ok(all_failed(failed_attempts, error));
                    }
                    Err(
                        err @ ServiceError::UpstreamVerification(
                            UpstreamVerificationError::NoEligibleAttestedSession(_),
                        ),
                    ) => {
                        upgrade_err(&mut aggregated_err, 0, err);
                        continue;
                    }
                    Err(err @ ServiceError::UpstreamVerification(_)) => {
                        abandon(&mut failed_attempts, 502, None);
                        upgrade_err(&mut aggregated_err, 3, err);
                        continue;
                    }
                    Err(err) => return Err(err),
                };

                let forwarded_body = prepared.request.body.clone();

                if stream {
                    let upstream_response = match self
                        .forward_with_binding_reverify(
                            &prepared,
                            admission,
                            candidate_required,
                            user_model.as_deref(),
                            caller_supplied_upstream_event,
                            &req.aci_session_ids,
                            Some(&receipt_journal),
                            // Failover path: flush a possibly-stale binding on any
                            // terminal mismatch so the next candidate/request re-verifies.
                            true,
                            &mut response_binding_reverified,
                            |prepared, event| async move {
                                self.upstream
                                    .forward_stream_verified_prepared(prepared, &event)
                                    .await
                            },
                        )
                        .await
                    {
                        ReverifyOutcome::Forwarded(response, admission) => {
                            Ok((response, admission))
                        }
                        ReverifyOutcome::RefreshFailed(
                            error @ ServiceError::EarlyResponseKeysetExpired,
                        ) => {
                            return Ok(all_failed(failed_attempts, error));
                        }
                        ReverifyOutcome::RefreshFailed(err) => {
                            let priority = if matches!(err, ServiceError::UpstreamVerification(_)) {
                                3
                            } else {
                                2
                            };
                            upgrade_err(&mut aggregated_err, priority, err);
                            Err(Some(502))
                        }
                        ReverifyOutcome::Failed(err) => {
                            // Terminal binding mismatch and transport errors
                            // intentionally share failover priority 2 (a failed
                            // reverify outranks them at 3). The recorded status
                            // still tells them apart: a deadline the gateway's
                            // client enforced is 504, everything else 502.
                            let status = abandoned_status(&err, &prepared);
                            upgrade_err(&mut aggregated_err, 2, err.into());
                            Err(status)
                        }
                    };
                    let (upstream_response, admission) = match upstream_response {
                        Ok(response) => response,
                        Err(status) => {
                            if let Some(status) = status {
                                abandon(&mut failed_attempts, status, None);
                            }
                            continue;
                        }
                    };

                    let admission =
                        (*admission).select(upstream_response.served_instance_id.as_deref())?;
                    let status = upstream_response.status_code;
                    if status != 200 {
                        self.metrics.record_upstream_response(
                            endpoint_path,
                            RequestMode::Streaming,
                            status,
                            None,
                        );
                        // Collect the error body up front so the failover decision
                        // can inspect it. Oversized bodies are upstream failures;
                        // other truncated/unreadable bodies still degrade to empty
                        // for the caller's normalizer to emit its generic message.
                        let upstream_headers = upstream_response.headers;
                        let upstream_body = match collect_upstream_body(
                            upstream_response.body,
                            &upstream_headers,
                            self.config.max_buffered_response_bytes,
                        )
                        .await
                        {
                            Ok(body) => body,
                            Err(ServiceError::Upstream(err @ UpstreamError::ResponseTooLarge)) => {
                                if let Some(status) = abandoned_status(&err, &prepared) {
                                    abandon(
                                        &mut failed_attempts,
                                        status,
                                        request_id_from_headers(&upstream_headers),
                                    );
                                }
                                upgrade_err(&mut aggregated_err, 2, err.into());
                                continue;
                            }
                            Err(_) => Vec::new(),
                        };
                        // A last-candidate answer is retained rather than returned while
                        // a capacity-retry pass is still available and this pass produced
                        // any capacity signal: the walk exit decides whether to replay the
                        // capacity rejections or commit the retained answer.
                        let is_capacity = is_upstream_capacity_signal(status, &upstream_body);
                        // Read before the body moves into `retained`.
                        let attempt_status = recorded_attempt_status(status, &upstream_body);
                        let last_may_retry = (is_capacity || !capacity_indices.is_empty())
                            && capacity_retry_eligible(capacity_retry_done, forward_started);
                        if (!is_last || last_may_retry)
                            && should_fail_over(status, received_body, &upstream_body)
                        {
                            if is_capacity {
                                capacity_indices.push(index);
                                capacity_wait = capacity_wait.max(retry_after(&upstream_headers));
                            }
                            let upstream_request_id = request_id_from_headers(&upstream_headers);
                            // The candidate refused the first-pass tier, not
                            // the request, and is asked again: nothing to relay.
                            if first_pass && is_capacity {
                                abandon(&mut failed_attempts, attempt_status, upstream_request_id);
                                continue;
                            }
                            retained = Some(RetainedResponse::Streaming {
                                error: StreamingUpstreamError {
                                    upstream_status: status,
                                    upstream_headers,
                                    upstream_body,
                                },
                                route_id: route_id.clone(),
                                attempt_slot: failed_attempts.len(),
                            });
                            abandon(&mut failed_attempts, attempt_status, upstream_request_id);
                            continue;
                        }
                        self.metrics
                            .record_stream_error(endpoint_path, StreamErrorKind::UpstreamNon2xx);
                        return Ok(MiddlewareForwardResult::UpstreamError(Box::new(
                            MiddlewareUpstreamError {
                                error: StreamingUpstreamError {
                                    upstream_status: status,
                                    upstream_headers,
                                    upstream_body,
                                },
                                selected_route: route_id,
                                failed_attempts,
                            },
                        )));
                    }

                    // Commit this candidate.
                    let upstream_headers = upstream_response.headers;
                    let content_type = upstream_headers
                        .get("content-type")
                        .map(|value| value.split(';').next().unwrap_or("").trim())
                        .filter(|base| !base.is_empty());
                    let is_sse = content_type.is_none_or(|value| is_sse_content_type(Some(value)));
                    let receipt_id = generate_receipt_id();
                    let served_at = admission.admitted_at;
                    // Early SSE headers may already cite a keyset. Preserve
                    // that snapshot even if renewal happened during the wait.
                    let keyset = receipt_journal
                        .early_response_keyset()
                        .unwrap_or_else(|| self.current_keyset());
                    let recorded = admission
                        .lease
                        .as_ref()
                        .map(|lease| lease.session_id().to_string());
                    let session_id = recorded.clone();
                    let builder =
                        self.build_middleware_receipt_prefix(MiddlewareReceiptInputs {
                            keyset: &keyset,
                            receipt_id: &receipt_id,
                            chat_id: None,
                            model: user_model.clone(),
                            served_at,
                            endpoint_path,
                            received_body,
                            middleware_forwarded_body: &candidate.body,
                            selected_route_id: &route_id,
                            forwarded_body: &forwarded_body,
                            recorded_event: admission.event,
                            recorded,
                            upstream_headers: &upstream_headers,
                        })?;
                    receipt_journal.reserve_receipt_id(receipt_id.clone());

                    let keyset_digest = keyset.digest().to_string();
                    receipt_journal.set_early_publication(source_protocol.is_some());
                    let body = MiddlewareProviderResponseDraftingStream::new(
                        upstream_response.body,
                        MiddlewareReceiptDraft {
                            receipt_id: receipt_id.clone(),
                            builder,
                            session_lease: admission.lease,
                            endpoint_path: endpoint_path.to_string(),
                            request_mode: RequestMode::Streaming,
                            response_model: receipt_journal.response_model.clone(),
                        },
                        receipt_journal,
                        self.metrics.clone(),
                        status,
                        !is_sse,
                    );

                    return Ok(MiddlewareForwardResult::Stream(Box::new(
                        MiddlewareStreamingForwarded {
                            is_sse,
                            receipt_id: receipt_id.clone(),
                            keyset_digest,
                            upstream_status: status,
                            upstream_headers,
                            body: Box::pin(body),
                            selected_route: route_id.clone(),
                            selected_endpoint: candidate.endpoint,
                            selected_format: candidate.format,
                            failed_attempts: std::mem::take(&mut failed_attempts),
                            session_id,
                        },
                    )));
                }

                // Buffered forward.
                let upstream_response = match self
                    .forward_with_binding_reverify(
                        &prepared,
                        admission,
                        candidate_required,
                        user_model.as_deref(),
                        caller_supplied_upstream_event,
                        &req.aci_session_ids,
                        Some(&receipt_journal),
                        // Failover path: flush a possibly-stale binding on any
                        // terminal mismatch so the next candidate/request re-verifies.
                        true,
                        &mut response_binding_reverified,
                        |prepared, event| async move {
                            self.upstream
                                .forward_verified_prepared(prepared, &event)
                                .await
                        },
                    )
                    .await
                {
                    ReverifyOutcome::Forwarded(response, admission) => Ok((response, admission)),
                    ReverifyOutcome::RefreshFailed(err) => {
                        let priority = if matches!(err, ServiceError::UpstreamVerification(_)) {
                            3
                        } else {
                            2
                        };
                        upgrade_err(&mut aggregated_err, priority, err);
                        Err(Some(502))
                    }
                    ReverifyOutcome::Failed(err) => {
                        // Terminal binding mismatch and transport errors
                        // intentionally share failover priority 2 (a failed
                        // reverify outranks them at 3). The recorded status
                        // still tells them apart: a deadline the gateway's
                        // client enforced is 504, everything else 502.
                        let status = abandoned_status(&err, &prepared);
                        upgrade_err(&mut aggregated_err, 2, err.into());
                        Err(status)
                    }
                };
                let (upstream_response, admission) = match upstream_response {
                    Ok(response) => response,
                    Err(status) => {
                        if let Some(status) = status {
                            abandon(&mut failed_attempts, status, None);
                        }
                        continue;
                    }
                };

                let admission =
                    (*admission).select(upstream_response.served_instance_id.as_deref())?;

                // Counted once, here, where the response arrives — a response that is
                // held back and committed after the walk must not be counted again
                // on commit.
                let status = upstream_response.status_code;
                let response_model = accepted_response_model(status, &upstream_response.body)
                    .or_else(|| {
                        client_endpoint
                            .is_media()
                            .then(|| prepared.model_id.clone())
                    });
                self.metrics.record_upstream_response(
                    endpoint_path,
                    RequestMode::Buffered,
                    status,
                    response_model.as_deref(),
                );
                // A last-candidate answer is retained rather than returned while
                // a capacity-retry pass is still available and this pass produced
                // any capacity signal: the walk exit decides whether to replay the
                // capacity rejections or commit the retained answer.
                let is_capacity = is_upstream_capacity_signal(status, &upstream_response.body);
                // Read before `upstream_response` moves into `retained`.
                let attempt_status = recorded_attempt_status(status, &upstream_response.body);
                let last_may_retry = (is_capacity || !capacity_indices.is_empty())
                    && capacity_retry_eligible(capacity_retry_done, forward_started);
                if (!is_last || last_may_retry)
                    && should_fail_over(status, received_body, &upstream_response.body)
                {
                    if is_capacity {
                        capacity_indices.push(index);
                        capacity_wait = capacity_wait.max(retry_after(&upstream_response.headers));
                    }
                    let upstream_request_id = request_id_from_headers(&upstream_response.headers);
                    // The candidate refused the first-pass tier, not the
                    // request, and is asked again: nothing to relay.
                    if first_pass && is_capacity {
                        abandon(&mut failed_attempts, attempt_status, upstream_request_id);
                        continue;
                    }
                    retained = Some(RetainedResponse::Buffered {
                        inputs: Box::new(BufferedCommit {
                            response: upstream_response,
                            response_model,
                            admission,
                            route_id: route_id.clone(),
                            endpoint: candidate.endpoint,
                            format: candidate.format,
                            middleware_forwarded_body: candidate.body.clone(),
                            forwarded_body,
                        }),
                        attempt_slot: failed_attempts.len(),
                    });
                    abandon(&mut failed_attempts, attempt_status, upstream_request_id);
                    continue;
                }

                // Commit this candidate.
                return self.commit_buffered_response(
                    BufferedCommit {
                        response: upstream_response,
                        response_model,
                        admission,
                        route_id,
                        endpoint: candidate.endpoint,
                        format: candidate.format,
                        middleware_forwarded_body: candidate.body.clone(),
                        forwarded_body,
                    },
                    std::mem::take(&mut failed_attempts),
                    endpoint_path,
                    received_body,
                    user_model.clone(),
                );
            }

            // Pass exhausted without a 2xx. Only its capacity rejections may be
            // asked again; hard failures stay abandoned.
            let mut index = 0;
            current.retain(|_| {
                index += 1;
                capacity_indices.contains(&(index - 1))
            });

            // They refused only the first-pass tier, so go on at once with
            // `user_tier`: them first, then the candidates held back.
            if first_pass {
                first_pass = false;
                first_pass_attempts = failed_attempts.len();
                current.append(&mut held_back);
                if current.is_empty() {
                    break;
                }
                continue;
            }

            // One delayed further pass: a capacity wall is a second-scale
            // transient.
            if !current.is_empty() && capacity_retry_eligible(capacity_retry_done, forward_started)
            {
                capacity_retry_done = true;
                if let Some(retained) = retained.as_mut() {
                    retained.forget_retry_after();
                }
                let jitter = rand::random::<u64>() % CAPACITY_RETRY_DELAY_MS;
                // Nothing is being waited on during the pause; a request abandoned
                // here must not be pinned on whichever candidate happened to
                // answer last.
                receipt_journal.clear_in_flight();
                tokio::time::sleep(
                    Duration::from_millis(CAPACITY_RETRY_DELAY_MS + jitter).max(capacity_wait),
                )
                .await;
                continue;
            }
            break;
        }

        // No candidate produced a 2xx, but one may still have answered — commit
        // that rather than a status synthesized from a candidate that never
        // reached an upstream. Its own entry leaves `failed_attempts` so the
        // committed attempt is once again the last one reported.
        if let Some(retained) = retained {
            let mut failed_attempts = failed_attempts;
            failed_attempts.remove(retained.attempt_slot());
            return match retained {
                RetainedResponse::Streaming {
                    error, route_id, ..
                } => {
                    // Counted here rather than where the response arrived: this
                    // is the point at which it becomes the stream's outcome,
                    // matching the in-loop return below.
                    self.metrics
                        .record_stream_error(endpoint_path, StreamErrorKind::UpstreamNon2xx);
                    Ok(MiddlewareForwardResult::UpstreamError(Box::new(
                        MiddlewareUpstreamError {
                            error,
                            selected_route: route_id,
                            failed_attempts,
                        },
                    )))
                }
                RetainedResponse::Buffered { inputs, .. } => self.commit_buffered_response(
                    *inputs,
                    failed_attempts,
                    endpoint_path,
                    received_body,
                    user_model,
                ),
            };
        }

        // No candidate answered at all. Return the highest-priority failure
        // together with every attempt's outcome — the caller reports the
        // attempts (they are unrecoverable from the error alone) and derives
        // the client status from the failure mix.
        let error = aggregated_err.map(|(_, err)| err).unwrap_or_else(|| {
            ServiceError::Upstream(UpstreamError::Routing(format!(
                "all upstream routes failed (attempted: {})",
                candidate_route_ids.join(", ")
            )))
        });
        Ok(all_failed(failed_attempts, error))
    }

    /// Start a streaming chat completion. The response stream hashes
    /// every byte in order and stores the receipt only after the
    /// upstream stream completes.
    pub fn finalize_middleware_receipt(
        &self,
        mut draft: MiddlewareReceiptDraft,
        final_cleartext_body: Vec<u8>,
        content_type: Option<&str>,
        requester: Option<ReceiptOwner>,
        e2ee: Option<E2eeRequestContext>,
    ) -> Result<MiddlewareReceiptFinalization, ServiceError> {
        let is_sse = is_sse_content_type(content_type);
        let wire_body = if is_sse {
            let (wire, ids) =
                finalize_sse_body(&final_cleartext_body, e2ee.as_ref(), &draft.endpoint_path)?;
            if ids.chat_id.is_some() {
                draft.builder.set_chat_id(ids.chat_id);
            }
            wire
        } else {
            if let Some(id) = extract_chat_id(&final_cleartext_body) {
                draft.builder.set_chat_id(Some(id));
            }
            match e2ee.as_ref() {
                Some(ctx) => encrypt_e2ee_final_response(
                    &final_cleartext_body,
                    ctx,
                    &draft.endpoint_path,
                    false,
                )?,
                None => final_cleartext_body,
            }
        };
        let e2ee_response = e2ee.as_ref().map(|ctx| E2eeResponseInfo {
            version: ctx.version.clone(),
            algo: ctx.algo.clone(),
        });

        draft.builder.add_response_returned(&wire_body)?;
        let receipt = draft
            .builder
            .finalize(self.keys.as_ref(), &self.default_receipt_key_id)?;
        self.store_receipt(receipt.clone(), requester, draft.session_lease.as_ref())?;
        self.metrics.record_receipt_issued(
            &draft.endpoint_path,
            draft.request_mode,
            draft.response_model.get().map(String::as_str),
        );

        Ok(MiddlewareReceiptFinalization {
            receipt,
            wire_body,
            e2ee: e2ee_response,
        })
    }

    pub fn finalize_middleware_generated_response(
        &self,
        endpoint_path: &str,
        cleartext_body: &[u8],
        content_type: Option<&str>,
        e2ee: Option<E2eeRequestContext>,
    ) -> Result<MiddlewareGeneratedFinalization, ServiceError> {
        let is_sse = is_sse_content_type(content_type);
        let wire_body = match e2ee.as_ref() {
            Some(ctx) => encrypt_e2ee_final_response(cleartext_body, ctx, endpoint_path, is_sse)?,
            None if is_sse => finalize_sse_body(cleartext_body, None, endpoint_path)?.0,
            None => cleartext_body.to_vec(),
        };
        let e2ee_response = e2ee.as_ref().map(|ctx| E2eeResponseInfo {
            version: ctx.version.clone(),
            algo: ctx.algo.clone(),
        });
        Ok(MiddlewareGeneratedFinalization {
            wire_body,
            e2ee: e2ee_response,
        })
    }

    pub(crate) fn finalize_middleware_events(
        &self,
        journal: MiddlewareReceiptJournal,
        events: EventStream,
        context: ResponseContext,
        accounting: Accounting,
    ) -> MiddlewareStreamFinalization {
        let info = context.e2ee.as_ref().map(|ctx| E2eeResponseInfo {
            version: ctx.version.clone(),
            algo: ctx.algo.clone(),
        });
        MiddlewareStreamFinalization {
            body: Box::pin(ResponseOwner::middleware(
                self,
                ResponseInput::Events(events),
                journal,
                context,
                accounting,
            )),
            e2ee: info,
        }
    }
    pub(crate) fn finalize_middleware_bytes(
        &self,
        journal: MiddlewareReceiptJournal,
        body: ServiceResponseStream,
        endpoint: &str,
        requester: Option<ReceiptOwner>,
        request_id: Option<String>,
        accounting: Accounting,
    ) -> MiddlewareStreamFinalization {
        MiddlewareStreamFinalization {
            body: Box::pin(ResponseOwner::middleware(
                self,
                ResponseInput::Bytes(body),
                journal,
                ResponseContext {
                    requester,
                    endpoint: endpoint.into(),
                    e2ee: None,
                    request_id,
                    identity: None,
                },
                accounting,
            )),
            e2ee: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use super::{is_retryable_provider_status, retry_after, RetainedResponse};

    /// The gateway waits on a rejection's `Retry-After` before its second
    /// pass. If that pass gets no answer, the first one is what the caller
    /// receives — without a delay the gateway has already served.
    #[test]
    fn a_retained_answer_loses_the_retry_after_the_gateway_waited_on() {
        let mut retained = RetainedResponse::Streaming {
            error: crate::aggregator::service::StreamingUpstreamError {
                upstream_status: 429,
                upstream_headers: HashMap::from([
                    ("retry-after".to_string(), "8".to_string()),
                    ("content-type".to_string(), "application/json".to_string()),
                ]),
                upstream_body: Vec::new(),
            },
            route_id: "route".to_string(),
            attempt_slot: 0,
        };
        retained.forget_retry_after();
        let RetainedResponse::Streaming { error, .. } = retained else {
            unreachable!()
        };
        assert_eq!(
            error.upstream_headers,
            HashMap::from([("content-type".to_string(), "application/json".to_string())])
        );
    }

    #[test]
    fn retry_after_reads_delay_seconds_capped_at_the_budget() {
        let headers = |value: &str| HashMap::from([("retry-after".to_string(), value.to_string())]);
        assert_eq!(retry_after(&headers("5")), Duration::from_secs(5));
        assert_eq!(retry_after(&headers("60")), Duration::from_secs(10));
        assert_eq!(
            retry_after(&headers("Wed, 21 Oct 2026 07:28:00 GMT")),
            Duration::ZERO
        );
        assert_eq!(retry_after(&HashMap::new()), Duration::ZERO);
    }

    #[test]
    fn retryable_covers_transient_and_account_specific_statuses() {
        // Transient provider trouble (429/5xx), auth/account failures (401
        // invalid key, 402 out of credit, 403 no access), and 404 (this provider
        // dropped the model; a sibling's catalog may still have it) fail over.
        for status in [
            401, 402, 403, 404, 429, 500, 502, 503, 504, 520, 522, 524, 527,
        ] {
            assert!(
                is_retryable_provider_status(status),
                "{status} should retry"
            );
        }
        // Request-level errors would fail identically on every candidate.
        for status in [400, 422, 501, 528] {
            assert!(
                !is_retryable_provider_status(status),
                "{status} should not retry"
            );
        }
    }
}
