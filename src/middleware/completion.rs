//! Completion forwarding.
//!
//! Runs the completion flow: consult the control plane, shape one
//! body per candidate, call `AciService::forward_chat_completion_for_middleware`
//! directly, consume the typed result, transform the buffered or streaming
//! response, inject cost, post the usage report, and finalize through the
//! existing receipt/E2EE finalizers.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::{
    body::Body,
    http::{header::CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use std::future::Future;
use std::pin::Pin;

use futures_util::StreamExt;
use serde_json::Value;
use tokio::task::JoinHandle;

use crate::aci::upstream::request_id::{request_id_from_body, request_id_from_headers};
use crate::aci::upstream::UpstreamError;
use crate::aggregator::service::ResponseContext;
use crate::aggregator::service::{
    decode_source, error_records, AciService, ChatCompletionRequest, E2eeRequestContext,
    E2eeResponseInfo, FailedAttempt, ForwardCandidate, GatewayRequestContext,
    MiddlewareForwardResult, MiddlewareReceiptDraft, MiddlewareReceiptJournal, ReceiptOwner,
    ServiceError, ServiceResponseStream, UpstreamVerificationError,
};
use crate::aggregator::upstream_config::UpstreamProvider;

use super::cache_salt::CacheSaltKey;
use super::control::{AlreadySeen, ControlClient, SeenRequest};
use super::errors::{self, Surface};
use super::reasoning;
use super::request_features::{self, PrefixHashKey, SessionKind};
use super::request_transform::{
    build_candidates, messages_reasoning, responses_to_chat_params, validate_responses_request,
    Endpoint, ResponsesCandidateInput, TransformError,
};
use super::sse::{Accounting, AccountingHandle, KeepAliveStream, StreamReport};
use super::stream_transform::{EventTransformStream, StreamTransform};
use super::types::{
    ErrorClass, ErrorSource, PostReport, ProviderFormat, RouteCandidate, SpendMode, TenantIdentity,
};
use super::{pricing, response_transform, stream_transform};
use crate::sse::{EventStream, Record};
use crate::sse_protocol::SseProtocol;

/// Everything the completion path needs, computed by the HTTP handler after E2EE
/// termination and JSON normalization.
pub struct CompletionInput {
    pub form: Option<Arc<super::media::MediaForm>>,
    /// Byte-budget reservation for the buffered upload, held through consult.
    pub upload_permit: Option<tokio::sync::OwnedSemaphorePermit>,
    pub endpoint: Endpoint,
    pub endpoint_path: &'static str,
    pub surface: Surface,
    /// Normalized request body used for routing + transforms.
    pub params: Value,
    /// Exact cleartext bytes the service observed (recorded into the receipt).
    pub received_body: Bytes,
    /// SHA-256 hex of the bearer key, for the pre-consult.
    pub api_key_hash: Option<String>,
    pub requester: Option<ReceiptOwner>,
    pub e2ee: Option<E2eeRequestContext>,
    /// Request is restricted to ACI-verified attested upstreams.
    pub aci_required: bool,
    /// Optional hard allowlist of attested session ids.
    pub aci_session_ids: Vec<String>,
    pub request_id: String,
    pub user_model: Option<String>,
    pub stream: bool,
    /// Request arrived on a TEE-only host: the pre-consult carries `tee: true`
    /// so the control plane 404s a non-TEE model before any forward. Attested
    /// serving itself is enforced via `aci_required` (forced true alongside this).
    pub tee_only: bool,
    /// A sealed OHTTP request, recorded as seen by the pre-consult.
    pub seen_request: Option<SeenRequest>,
    /// Set when a relay that holds the API key pays for the request (OHTTP
    /// E2EE §5): failures are reported to it as they are recorded.
    pub relay: Option<super::Relay>,
}

/// What response finalization needs to answer a request the gateway itself
/// refuses: the surface to shape the error for, and the inputs of the refusal
/// receipt.
#[derive(Clone, Copy)]
struct OutcomeCtx<'a> {
    surface: Surface,
    service: &'a AciService,
    endpoint_path: &'a str,
    request_id: &'a str,
    model: &'a str,
    /// The exact bytes the workload received — a §7.5 refusal receipt
    /// commits to them.
    received_body: &'a [u8],
    requester: &'a Option<ReceiptOwner>,
}

/// Run the completion flow and produce the client response.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    control: &ControlClient,
    service: &Arc<AciService>,
    sse_keepalive_ms: Option<u64>,
    send_request_features: bool,
    provider_names: &BTreeMap<String, Vec<UpstreamProvider>>,
    prefix_hash_key: &PrefixHashKey,
    cache_salt_key: &CacheSaltKey,
    input: CompletionInput,
) -> Response {
    let mut inference_permit = None;
    let response = run_inner(
        control,
        service,
        sse_keepalive_ms,
        send_request_features,
        provider_names,
        prefix_hash_key,
        cache_salt_key,
        input,
        &mut inference_permit,
    )
    .await;
    super::admission::hold_permit(response, inference_permit)
}

#[allow(clippy::too_many_arguments)]
async fn run_inner(
    control: &ControlClient,
    service: &Arc<AciService>,
    sse_keepalive_ms: Option<u64>,
    send_request_features: bool,
    provider_names: &BTreeMap<String, Vec<UpstreamProvider>>,
    prefix_hash_key: &PrefixHashKey,
    cache_salt_key: &CacheSaltKey,
    input: CompletionInput,
    inference_permit: &mut Option<tokio::sync::OwnedSemaphorePermit>,
) -> Response {
    let CompletionInput {
        form,
        upload_permit,
        endpoint,
        endpoint_path,
        surface,
        mut params,
        received_body,
        api_key_hash,
        requester,
        e2ee,
        aci_required,
        aci_session_ids,
        request_id,
        user_model,
        stream,
        tee_only,
        seen_request,
        relay,
    } = input;

    // Capture the caller's optional sub-partition before bridges or allowlists
    // discard it. No raw cache-control field may reach a middleware upstream.
    let caller_salt = params
        .get("cache_salt")
        .and_then(Value::as_str)
        .filter(|salt| !salt.is_empty())
        .map(str::to_owned);
    if let Some(object) = params.as_object_mut() {
        object.remove("cache_salt");
        object.remove("user_cache_secret");
    }

    // What the client is told about who served the request. Built before
    // `user_model` moves into the request context, and shared with the streaming
    // transform, which needs it for every chunk.
    let received_body = Arc::new(received_body);
    let identity = Arc::new(response_transform::ResponseIdentity {
        request_id: request_id.clone(),
        user_model: user_model.clone(),
    });

    if let Err(err) = super::validate_buffered(endpoint, &params) {
        return err.into_response();
    }
    let started = Instant::now();
    let client_endpoint = endpoint;
    let validated = match endpoint {
        Endpoint::ChatComplete => reasoning::normalize_chat_request(&params)
            .map(Some)
            .map_err(TransformError::invalid_request),
        Endpoint::CreateModelResponse => validate_responses_request(&params).map(|()| None),
        // Encoded per Chat candidate; a native route reads `thinking` itself.
        Endpoint::Messages => {
            let (requirements, visible) = messages_reasoning(&params);
            Ok(Some((params.clone(), requirements, !visible)))
        }
        _ => Ok(None),
    };
    let (params, reasoning_requirements, exclude_reasoning) = match validated {
        Ok(normalized) => normalized.unwrap_or((params, None, false)),
        Err(err) => {
            let model = params.get("model").and_then(Value::as_str).unwrap_or("");
            let message = err.to_string();
            let body = errors::envelope_bytes(
                surface,
                errors::error_type(surface, 400),
                &message,
                Some(&request_id),
            );
            return finalize_generated(
                400,
                body,
                &[],
                e2ee,
                OutcomeCtx {
                    surface,
                    service,
                    endpoint_path,
                    request_id: &request_id,
                    model,
                    received_body: received_body.as_ref(),
                    requester: &requester,
                },
            );
        }
    };
    let responses = (endpoint == Endpoint::CreateModelResponse).then(|| params.clone());
    // A bridge-only conversion failure is retained until candidates are known:
    // native Responses routes can still receive the original request, while
    // Chat-only routes are skipped by `build_candidates`.
    let (params, endpoint, reasoning_requirements, exclude_reasoning, responses_bridge_error) =
        if let Some(original) = responses.as_ref() {
            match responses_to_chat_params(original).and_then(|chat| {
                reasoning::normalize_chat_request(&chat).map_err(TransformError::invalid_request)
            }) {
                Ok((chat, requirements, exclude)) => {
                    (chat, Endpoint::ChatComplete, requirements, exclude, None)
                }
                Err(err) => (params, endpoint, None, false, Some(err)),
            }
        } else {
            (
                params,
                endpoint,
                reasoning_requirements,
                exclude_reasoning,
                None,
            )
        };
    let echo = responses
        .as_ref()
        .map(|params| Arc::new(response_transform::responses_echo(params)));
    let model = params.get("model").and_then(Value::as_str);
    let outcome_ctx = OutcomeCtx {
        surface,
        service,
        endpoint_path,
        request_id: &request_id,
        model: model.unwrap_or(""),
        received_body: received_body.as_ref(),
        requester: &requester,
    };
    // Forward the routing block verbatim; the control plane validates it. Parsing
    // it here would silently drop a caller's restrictions on a malformed field.
    let provider = params.get("provider");

    // Content-derived scalars for request-aware routing; the content itself
    // never leaves this process. Computed before the consult (its whole point
    // is to inform it) and echoed on the post report via the meters below.
    let request_features = if send_request_features {
        request_features::extract(
            endpoint,
            &params,
            reasoning_requirements.as_ref(),
            prefix_hash_key,
        )
    } else {
        None
    };

    let consult = match control
        .consult_pre(
            model,
            client_endpoint.path(),
            api_key_hash.as_deref(),
            provider,
            tee_only,
            request_features.as_ref(),
            seen_request.as_ref(),
        )
        .await
    {
        Ok(consult) => consult,
        Err(AlreadySeen) => {
            tracing::info!(request_id = %request_id, "sealed request refused: already seen");
            return errors::replay_detected();
        }
    };

    let mut candidates =
        drop_conflicting_route_twins(consult.candidates.clone().unwrap_or_default());

    let mut meter = Meter {
        control: control.clone(),
        request_id: request_id.clone(),
        endpoint_path,
        request_model: model.unwrap_or("").to_string(),
        pricing: consult.pricing.clone(),
        omit_usage_cost: consult.omit_usage_cost,
        chat_providers: Arc::new(if client_endpoint == Endpoint::ChatComplete {
            provider_names_by_route(&candidates)
        } else {
            HashMap::new()
        }),
        spend_mode: consult.spend_mode,
        tenant: consult.tenant,
        virtual_key_id: consult.virtual_key_id,
        prefix_hash: request_features
            .as_ref()
            .and_then(|features| features.prefix_hash.clone()),
        session_kind: request_features
            .as_ref()
            .and_then(|features| features.session_kind),
        started,
        is_streaming: stream,
        armed: None,
        attempt_delivery: None,
        images: None,
        audio: None,
        relay,
    };

    // Denial (also the fail-closed control-unavailable path: allow=false, 503).
    if !consult.allow {
        let status = consult.status.unwrap_or(403);
        let message = consult.message.as_deref().unwrap_or("forbidden");
        let class = if status >= 500 {
            ErrorClass::ControlUnavailable
        } else {
            ErrorClass::ControlDenied
        };
        // Report every denial the control plane could attribute to a key
        // (identity present), plus 429/5xx regardless. Unauthenticated
        // denials (401/402/403, malformed-body 400) stay unreported: a report
        // without identity is unattributable and a scanner would otherwise
        // flood the usage pipeline. ErrorSource::Control keeps these out of
        // upstream-health signals.
        if consult.tenant.user_id.is_some() || status == 429 || status >= 500 {
            meter.gateway_failure(status, ErrorSource::Control, class, stream);
        }
        if status == 429 {
            if let Some(rate_limit) = &consult.rate_limit {
                let body = errors::rate_limit_envelope_bytes(surface, message, Some(&request_id));
                let extra = errors::rate_limit_headers(rate_limit.limit, rate_limit.reset_at);
                return finalize_generated(429, body, &extra, e2ee, outcome_ctx);
            }
        }
        let body = errors::envelope_bytes(
            surface,
            errors::error_type(surface, status),
            message,
            Some(&request_id),
        );
        return finalize_generated(status, body, &[], e2ee, outcome_ctx);
    }

    // None left takes the `model_not_found` exit below.
    let route_provider = |route_id: &str| service.upstream().route_provider(route_id);
    hold_provider_block(&mut candidates, provider_names, provider, route_provider);
    // Shape one body per candidate (typed per-route contract).
    let shaped = match build_candidates(
        &params,
        client_endpoint,
        &candidates,
        reasoning_requirements.as_ref(),
        responses.as_ref().map(|original| ResponsesCandidateInput {
            original,
            bridge_error: responses_bridge_error.as_ref(),
        }),
    ) {
        Ok(shaped) => shaped,
        Err(err) => {
            // A body we cannot shape for the chosen route is a 400, not a 500:
            // reported as 500 it became `type: "upstream_error"` on the OpenAI
            // surface, blaming the provider for a request the gateway itself
            // declined to send.
            let status = err.client_status();
            let message = format!("cannot shape this request: {err}");
            meter.gateway_failure(
                status,
                ErrorSource::Gateway,
                ErrorClass::RequestShapingFailed,
                stream,
            );
            let body = errors::envelope_bytes(
                surface,
                errors::error_type(surface, status),
                &message,
                Some(&request_id),
            );
            return finalize_generated(status, body, &[], e2ee, outcome_ctx);
        }
    };
    if shaped.is_empty() {
        // Not found, not malformed — 404 is what the `model_not_found` body has
        // always said, and what an OpenAI-compatible client expects for a model
        // it cannot reach. Empty when the control plane answered with nothing
        // to route to, or with no route that serves this endpoint.
        let message = format!("no route available for model {}", model.unwrap_or("(none)"));
        // Reported as the control plane's failure so the request is accounted
        // for, like a denial.
        meter.gateway_failure(404, ErrorSource::Control, ErrorClass::ModelNotFound, stream);
        let body = errors::envelope_bytes(surface, "model_not_found", &message, Some(&request_id));
        return finalize_generated(404, body, &[], e2ee, outcome_ctx);
    }
    // Admit only validated uploads that the control plane allowed and can route.
    match super::admission::try_acquire(client_endpoint) {
        Ok(permit) => *inference_permit = permit,
        Err(_) => {
            if client_endpoint == Endpoint::AudioTranscriptions {
                service.record_audio_failure("admission_rejection");
            }
            meter.gateway_failure(
                429,
                ErrorSource::Gateway,
                ErrorClass::GatewayCapacity,
                false,
            );
            let body = super::admission::capacity_body(Some(&request_id));
            return finalize_generated(
                429,
                body,
                &[("retry-after", "1".into())],
                e2ee,
                outcome_ctx,
            );
        }
    }
    drop(upload_permit);
    let forward_candidates: Vec<ForwardCandidate> = shaped
        .into_iter()
        .map(|candidate| ForwardCandidate {
            format: candidate.format,
            route_id: candidate.route_id,
            body: serde_json::to_vec(&candidate.body).unwrap_or_default(),
            endpoint: candidate.endpoint,
            wire_endpoint: candidate.wire_endpoint,
            first_pass_user_tier: candidate.first_pass_user_tier,
        })
        .collect();

    let context = GatewayRequestContext {
        request_id: request_id.clone(),
        // §7.3: the receipt `model` is the model the client asked for — under
        // E2EE the envelope model, which `user_model` already carries.
        user_model,
        target_route_id: None,
        user_tier: consult.user_tier.clone(),
        cache_salt: consult
            .tenant
            .user_id
            .map(|user_id| cache_salt_key.derive(user_id, caller_salt.as_deref())),
    };

    // The receipt-draft journal is only consumed by the streaming finalizer; the
    // buffered result carries its draft inline.
    let journal = MiddlewareReceiptJournal::default();
    // The consult above is not covered: a client that leaves during it has no
    // identity to report under yet.
    meter.arm(journal.clone());

    // An unset interval uses the 5-second default. Only 0 disables the
    // heartbeat and, with it, the pre-first-byte early commit below.
    let keepalive = sse_keepalive_ms
        .map(Duration::from_millis)
        .unwrap_or(crate::sse::DEFAULT_KEEP_ALIVE);
    let keepalive = (!keepalive.is_zero()).then_some(keepalive);

    // The forward is driven as an owned future so that, when the upstream is
    // slow, it can be moved into the response body and kept running while the
    // client is held with heartbeats.
    // An ACI-constrained request is never committed early: its contract
    // includes refusal receipts and the 412 pinned-session refresh, which only
    // exist as HTTP responses. Clients that request ACI verification and read
    // `x-receipt-id` from every 2xx response therefore keep their header.
    let aci_constrained = aci_required || !aci_session_ids.is_empty();
    let forward_service = service.clone();
    let forward_body = received_body.clone();
    let forward_requester = requester.clone();
    let forward_e2ee = e2ee.clone();
    let forward_journal = journal.clone();
    let mut forward: Pin<
        Box<dyn Future<Output = Result<MiddlewareForwardResult, ServiceError>> + Send>,
    > = Box::pin(async move {
        forward_service
            .forward_chat_completion_for_middleware(
                ChatCompletionRequest {
                    form,
                    context,
                    endpoint_path,
                    received_body: forward_body.as_ref(),
                    forwarded_body: None,
                    aci_required,
                    aci_session_ids,
                    upstream_verification_event: None,
                    requester: forward_requester,
                    e2ee: forward_e2ee,
                },
                forward_candidates,
                stream,
                forward_journal,
            )
            .await
    });

    // Pre-first-byte early commit: a streaming request whose upstream has not
    // answered within the keep-alive interval is answered now with a 200 SSE
    // body that heartbeats until the upstream does. E2EE responses are
    // excluded — they can only be re-encrypted once the stream is known to be
    // SSE, which is not known before the upstream answers — and so are
    // ACI-constrained requests (see `aci_constrained` above). A fast upstream
    // (answering inside the interval) keeps today's real HTTP status
    // semantics either way.
    let early_commit = stream && e2ee.is_none() && !aci_constrained;
    let result = match (keepalive, early_commit) {
        (Some(interval), true) => loop {
            match tokio::time::timeout(interval, &mut forward).await {
                Ok(result) => break result,
                Err(_) => {
                    // Commit only while the candidate being waited on has not
                    // itself failed under the tier now sent. A same-route
                    // retry (the delayed capacity pass above all) usually ends in a
                    // relayable HTTP status — a 429 the caller uses to fail
                    // over and that its uptime accounting excludes — which an
                    // early 200 would demote to an in-band error. A fresh
                    // candidate that is merely slow is the case this commit
                    // exists for, whatever happened to its predecessors. So is
                    // a candidate that refused the first-pass tier and is now
                    // queueing the request under the other one.
                    let waiting_on_clean_candidate = journal
                        .in_flight()
                        .is_some_and(|current| !current.already_failed);
                    if !waiting_on_clean_candidate {
                        continue;
                    }
                    let pipeline_inputs = StreamPipelineInputs {
                        endpoint: client_endpoint,
                        endpoint_path,
                        identity: identity.clone(),
                        exclude_reasoning,
                        echo: echo.clone(),
                    };
                    return build_early_streaming_response(
                        service.clone(),
                        meter,
                        forward,
                        journal,
                        pipeline_inputs,
                        keepalive,
                        surface,
                        received_body.clone(),
                        requester.clone(),
                        request_id.clone(),
                    );
                }
            }
        },
        _ => forward.await,
    };

    match result {
        Ok(MiddlewareForwardResult::Forwarded(mut forward)) => {
            let upstream_status = forward.upstream_status;
            // The forwarder tries candidates in order and pushes exactly one
            // `failed_attempts` entry per candidate it abandons, so the serving
            // candidate's index is the number of attempts before it (all three
            // arms derive it this way). Derived, not looked up by route id: the
            // candidate list is not deduped here, and a repeated route id would
            // resolve to the earlier copy — colliding with that attempt's report
            // under control's (request_id, attempt, status) idempotency gate and
            // mislabeling a failed-over serve as a first-choice one.
            let attempt_index = forward.failed_attempts.len() as u32;
            meter.failed_attempts(&forward.failed_attempts, false);
            let upstream_request_id = request_id_from_headers(&forward.upstream_headers);
            if client_endpoint == Endpoint::AudioSpeech {
                if let (Some(usage), Some(content_type)) = (
                    forward.usage.take(),
                    forward.upstream_headers.get("content-type"),
                ) {
                    meter.success(
                        upstream_status,
                        attempt_index,
                        Some(&forward.selected_route),
                        Some(usage),
                        None,
                        upstream_request_id,
                    );
                    return finalize_buffered(
                        forward.receipt,
                        upstream_status,
                        forward.upstream_body,
                        content_type,
                        e2ee,
                        outcome_ctx,
                    );
                }
            }
            let route = selected_route(
                forward.selected_format,
                forward.selected_endpoint,
                echo.is_some(),
            );

            let protocol = route.protocol();
            let SelectedRoute {
                format: selected_format,
                endpoint: upstream_endpoint,
                responses_passthrough,
            } = route;
            let parsed_upstream = serde_json::from_slice::<Value>(&forward.upstream_body);
            let upstream_request_id = upstream_request_id.or_else(|| {
                (200..300)
                    .contains(&forward.upstream_status)
                    .then(|| parsed_upstream.as_ref().ok().and_then(request_id_from_body))
                    .flatten()
            });
            let mut raw_usage = parsed_upstream
                .as_ref()
                .ok()
                .and_then(|body| super::sse::source_usage(body, protocol));
            if matches!(
                client_endpoint,
                Endpoint::AudioTranscriptions | Endpoint::AudioSpeech | Endpoint::Rerank
            ) {
                // Only validated duration/tokens or gateway-derived characters may be billed.
                raw_usage = None;
            } else if client_endpoint == Endpoint::SystemOne {
                response_transform::filter_systemone_usage(raw_usage.as_mut());
            } else if client_endpoint.is_image() {
                super::images::filter_usage(raw_usage.as_mut());
            } else {
                response_transform::filter_usage(raw_usage.as_mut(), protocol);
            }
            if let Some(usage) = raw_usage.as_mut() {
                response_transform::normalize_reasoning_usage_value(usage);
            }

            // The buffered forward commits the candidate even on non-2xx; a
            // non-2xx body is normalized rather than transformed, but the receipt
            // is finalized either way.
            let (client_status, final_body) = if (200..300).contains(&upstream_status) {
                // A 2xx body that does not parse, or that the client surface
                // cannot represent, must not be coerced into a fabricated
                // success: it is the upstream's malformed answer, a 502.
                // Reasoning is excluded from the upstream body before any
                // conversion could re-express it in the client surface's shape.
                let converted =
                    parsed_upstream
                        .map_err(|err| err.to_string())
                        .and_then(|mut upstream_json| {
                            if client_endpoint == Endpoint::AudioSpeech {
                                return Err("upstream returned an invalid speech response".into());
                            }
                            if client_endpoint == Endpoint::AudioTranscriptions {
                                let (body, audio) =
                                    super::audio::sanitize_response(upstream_json, &params)
                                        .map_err(|err| {
                                            service.record_audio_failure("malformed_duration");
                                            err.to_string()
                                        })?;
                                raw_usage = body.get("usage").cloned();
                                upstream_json = body;
                                meter.audio = Some(audio);
                            }
                            if client_endpoint == Endpoint::Rerank {
                                super::rerank::sanitize_response(&mut upstream_json, &params)
                                    .map_err(str::to_string)?;
                                raw_usage = upstream_json.get("usage").cloned();
                            }
                            if client_endpoint.is_image() {
                                super::images::validate_response(
                                    &upstream_json,
                                    super::images::requested_count(&params),
                                )
                                .map_err(str::to_string)?;
                            }
                            if exclude_reasoning {
                                response_transform::exclude_reasoning(&mut upstream_json);
                            }
                            response_transform::transform_response(
                                selected_format,
                                upstream_endpoint,
                                upstream_json,
                            )
                            .map_err(|err| err.to_string())
                        });
                let mut transformed = match converted {
                    Ok(transformed) => transformed,
                    Err(err) => {
                        tracing::warn!(
                            route_id = %forward.selected_route,
                            error = %err,
                            "upstream success body cannot be represented on the client surface"
                        );
                        meter.finish(PostReport {
                            status: 502,
                            attempt_index: Some(attempt_index),
                            selected_route_id: Some(forward.selected_route.clone()),
                            usage: raw_usage,
                            error_source: Some(ErrorSource::Upstream),
                            error_message: Some(ErrorClass::UpstreamMalformedResponse),
                            upstream_request_id,
                            ..meter.base()
                        });
                        let body = errors::envelope_bytes(
                            surface,
                            errors::error_type(surface, 502),
                            "upstream returned a malformed success body",
                            Some(&request_id),
                        );
                        // Native buffered endpoints retain the served route's
                        // receipt draft and attest the sanitized error bytes.
                        if client_endpoint.is_buffered_native() {
                            return finalize_buffered(
                                forward.receipt,
                                502,
                                body,
                                "application/json",
                                e2ee,
                                outcome_ctx,
                            );
                        }
                        return finalize_generated(502, body, &[], e2ee, outcome_ctx);
                    }
                };
                // Report usage before cost or image SDK defaults. Audio usage
                // has already been normalized to duration only.
                meter.images = client_endpoint
                    .is_image()
                    .then(|| super::images::usage(&transformed, &params));
                if let Some(echo) = echo.as_ref().filter(|_| !responses_passthrough) {
                    transformed = response_transform::openai_chat_to_responses(
                        transformed,
                        echo,
                        &identity.request_id,
                    );
                }
                response_transform::rewrite_identity(&mut transformed, &identity);

                // Priced from the usage that is reported, so the cost shown is the
                // cost billed: the bridge's Responses usage cannot carry
                // cache-creation tokens.
                if consult.omit_usage_cost {
                    response_transform::omit_usage_cost(&mut transformed);
                } else if let Some(pricing_config) =
                    pricing::for_route(consult.pricing.as_ref(), Some(&forward.selected_route))
                {
                    if meter.audio.is_some() || meter.images.is_some() {
                        let cost = if let Some(audio) = meter.audio.as_ref() {
                            pricing::compute_audio_cost(pricing_config, audio)
                        } else {
                            meter.images.as_ref().and_then(|images| {
                                pricing::compute_image_cost(
                                    raw_usage.as_ref(),
                                    pricing_config,
                                    images,
                                )
                            })
                        };
                        if let Some(cost) = cost {
                            if !transformed.get("usage").is_some_and(Value::is_object) {
                                transformed["usage"] = serde_json::json!({});
                            }
                            transformed["usage"]["cost"] = pricing::cost_to_json(cost);
                        } else {
                            // Control bills independently from raw usage and its
                            // pricing snapshot. Never display a free request on
                            // arithmetic overflow or replace the upstream usage.
                            if let Some(usage) =
                                transformed.get_mut("usage").and_then(Value::as_object_mut)
                            {
                                usage.remove("cost");
                            }
                            tracing::warn!(
                                "multimodal cost arithmetic overflow; omitting usage.cost"
                            );
                        }
                    } else if let Some(usage) = raw_usage
                        .clone()
                        .or_else(|| transformed.get("usage").cloned())
                    {
                        let cost = pricing::compute_cost(&usage, pricing_config);
                        if let Some(usage_obj) =
                            transformed.get_mut("usage").and_then(Value::as_object_mut)
                        {
                            usage_obj.insert("cost".to_string(), pricing::cost_to_json(cost));
                        }
                    }
                }
                // Last, after identity rewrite and cost injection: reduce the body
                // to the gateway's documented output schema, so the client sees one
                // shape and no upstream-specific field — including any we have never
                // seen — can leak.
                response_transform::canonicalize(
                    &mut transformed,
                    client_endpoint,
                    Some(request_id.as_str()),
                );
                if let Some(name) = meter.chat_providers.get(&forward.selected_route) {
                    response_transform::name_provider(&mut transformed, name);
                }
                // A valid Responses envelope can carry a failed operation over
                // HTTP 200. Record its outcome after conversion and scrubbing,
                // while retaining the upstream usage for billing.
                let failed_response = echo.is_some()
                    && transformed.get("status").and_then(Value::as_str) == Some("failed");
                if failed_response {
                    meter.report_relay_failure(surface, 502, ErrorClass::UpstreamResponseFailed);
                }
                meter.success(
                    if failed_response {
                        502
                    } else {
                        upstream_status
                    },
                    attempt_index,
                    Some(&forward.selected_route),
                    raw_usage,
                    failed_response.then_some(ErrorClass::UpstreamResponseFailed),
                    upstream_request_id,
                );
                (
                    upstream_status,
                    serde_json::to_vec(&transformed).unwrap_or_default(),
                )
            } else {
                let (mapped, body) = errors::normalize_upstream_error_parts(
                    surface,
                    upstream_status,
                    &forward.upstream_body,
                    received_body.as_ref(),
                    Some(&request_id),
                );
                let class = errors::classify_upstream(
                    received_body.as_ref(),
                    upstream_status,
                    &forward.upstream_body,
                );
                meter.success(
                    reported_status(mapped, upstream_status, &forward.upstream_body),
                    attempt_index,
                    Some(&forward.selected_route),
                    raw_usage,
                    Some(class),
                    upstream_request_id,
                );
                (mapped, body)
            };

            let mut response = finalize_buffered(
                forward.receipt,
                client_status,
                final_body,
                "application/json",
                e2ee,
                outcome_ctx,
            );
            errors::relay_retry_after(&mut response, &forward.upstream_headers);
            response
        }
        Ok(MiddlewareForwardResult::Stream(forward)) => {
            // Normalized, not relayed: providers spell the content type
            // differently (`text/event-stream` vs `text/event-stream; charset=utf-8`),
            // and that difference alone distinguishes backends. Emit only the base
            // media type — everything before any `;` parameter — so the value is
            // identical no matter which upstream served the stream, while a genuinely
            // non-SSE type keeps its own base type rather than being mislabeled.
            let content_type = forward
                .upstream_headers
                .get("content-type")
                .map(|value| value.split(';').next().unwrap_or("").trim())
                .filter(|base| !base.is_empty())
                .unwrap_or("text/event-stream")
                .to_string();
            let upstream_status = forward.upstream_status;
            let attempt_index = forward.failed_attempts.len() as u32;
            meter.failed_attempts(&forward.failed_attempts, true);

            // An E2EE response can only be re-encrypted as SSE. Decided here,
            // before the pipeline exists. Settle the refusal here because no
            // response owner will be created to settle the request.
            if e2ee.is_some() && !forward.is_sse {
                let err = ServiceError::Upstream(UpstreamError::InvalidRequest(
                    "this streamed response cannot be end-to-end encrypted".into(),
                ));
                meter.gateway_failure_at(
                    attempt_index,
                    400,
                    ErrorSource::Gateway,
                    ErrorClass::E2eeFailed,
                    true,
                );
                return service_error_response(outcome_ctx, err, None);
            }

            let report = meter.into_stream_report(
                forward.selected_route.clone(),
                attempt_index,
                upstream_status,
                request_id_from_headers(&forward.upstream_headers),
            );
            let accounting = Accounting::new(report);
            let inputs = StreamPipelineInputs {
                endpoint: client_endpoint,
                endpoint_path,
                identity: identity.clone(),
                exclude_reasoning,
                echo: echo.clone(),
            };
            let receipt_id = journal.peek_receipt_id();
            let finalized = if forward.is_sse {
                let events = build_metered_pipeline(
                    forward.body,
                    forward.selected_format,
                    forward.selected_endpoint,
                    accounting.handle.clone(),
                    accounting.control.clone(),
                    journal.clone(),
                    &inputs,
                );
                let kept = Box::pin(KeepAliveStream::new(events, keepalive));
                service.finalize_middleware_events(
                    journal,
                    kept,
                    ResponseContext {
                        endpoint: endpoint_path.into(),
                        requester: requester.clone(),
                        e2ee,
                        request_id: Some(request_id.clone()),
                        identity: Some(identity.clone()),
                    },
                    accounting,
                )
            } else {
                let protocol = selected_route(
                    forward.selected_format,
                    forward.selected_endpoint,
                    inputs.echo.is_some(),
                )
                .protocol();
                let body = json_stream(forward.body, accounting.handle.clone(), inputs, protocol);
                service.finalize_middleware_bytes(
                    journal,
                    body,
                    endpoint_path,
                    requester.clone(),
                    Some(request_id.clone()),
                    accounting,
                )
            };
            let status = StatusCode::from_u16(upstream_status).unwrap_or(StatusCode::BAD_GATEWAY);
            let mut headers = gateway_owned_headers(&content_type);
            let has_receipt = receipt_id.is_some();
            if let Some(receipt_id) = receipt_id {
                insert_header(&mut headers, "x-receipt-id", &receipt_id);
                insert_header(&mut headers, "x-aci-keyset-digest", &forward.keyset_digest);
            }
            apply_e2ee_headers(&mut headers, finalized.e2ee.as_ref(), has_receipt);
            headers.insert(
                HeaderName::from_static("x-accel-buffering"),
                HeaderValue::from_static("no"),
            );
            headers.insert(
                HeaderName::from_static("cache-control"),
                HeaderValue::from_static("no-cache"),
            );
            let body = graceful_body(finalized.body, request_id);
            (status, headers, body).into_response()
        }
        Ok(MiddlewareForwardResult::UpstreamError(forward)) => {
            // Streaming non-2xx: no receipt (no completed stream to bind), but the
            // attempt did reach an upstream, so it reports the serving route and
            // every failed-over candidate exactly like the Stream arm.
            let (status, body) = errors::normalize_upstream_error_parts(
                surface,
                forward.error.upstream_status,
                &forward.error.upstream_body,
                received_body.as_ref(),
                Some(&request_id),
            );
            let class = errors::classify_upstream(
                received_body.as_ref(),
                forward.error.upstream_status,
                &forward.error.upstream_body,
            );
            let attempt_index = forward.failed_attempts.len() as u32;
            meter.failed_attempts(&forward.failed_attempts, true);
            meter.upstream_error(
                reported_status(
                    status,
                    forward.error.upstream_status,
                    &forward.error.upstream_body,
                ),
                attempt_index,
                &forward.selected_route,
                Some(class),
                request_id_from_headers(&forward.error.upstream_headers),
            );
            let mut response = finalize_generated(status, body, &[], e2ee, outcome_ctx);
            errors::relay_retry_after(&mut response, &forward.error.upstream_headers);
            response
        }
        // Every candidate was attempted and failed without an HTTP response to
        // relay (a chain that ends in an upstream HTTP status — including an
        // all-429 chain — exits via the UpstreamError arm above, which relays
        // that status). Report each attempt so deployment health and triage
        // see the full chain, then a summary row placed after them carrying
        // the class of the aggregate failure.
        Ok(MiddlewareForwardResult::AllFailed(forward)) => {
            meter.forward_failure(&forward.error, &forward.failed_attempts);
            service_error_response(outcome_ctx, forward.error, e2ee)
        }
        // Failures where no attempt chain is available (pre-forward errors,
        // plus the forwarder's rare mid-walk internal-error abort).
        Err(err) => {
            meter.forward_failure(&err, &[]);
            service_error_response(outcome_ctx, err, e2ee)
        }
    }
}

/// Hold the control plane's candidates to the providers a request's `provider`
/// block allows: `only`, `order` when `allow_fallbacks` is `false`, and
/// `ignore`. A list is held only when every name in it is stated in
/// `provider_names`; `ignore` drops what it states. Anything else is left to
/// the control plane.
fn hold_provider_block(
    candidates: &mut Vec<RouteCandidate>,
    names: &BTreeMap<String, Vec<UpstreamProvider>>,
    provider: Option<&Value>,
    route_provider: impl Fn(&str) -> Option<UpstreamProvider>,
) {
    let Some(provider) = provider else {
        return;
    };
    let mut allowed = vec![listed_providers(names, provider.get("only"))];
    if provider.get("allow_fallbacks").and_then(Value::as_bool) == Some(false) {
        allowed.push(listed_providers(names, provider.get("order")));
    }
    let ignored = stated_providers(names, provider.get("ignore"));
    candidates.retain(|candidate| {
        let provider = route_provider(&candidate.route_id);
        let kept = allowed
            .iter()
            .flatten()
            .all(|allowed| provider.is_some_and(|p| allowed.contains(&p)))
            && !provider.is_some_and(|p| ignored.contains(&p));
        if !kept {
            tracing::warn!(route_id = %candidate.route_id, "dropped a candidate outside the provider block");
        }
        kept
    });
}

/// A list of provider names, normalized as the control plane does: trimmed,
/// lowercased, empty names ignored, so a spelling cannot skip a check. `None`
/// when the field is absent or not a list of strings.
fn request_names(field: Option<&Value>) -> Option<Vec<String>> {
    field?
        .as_array()?
        .iter()
        .map(|name| name.as_str().map(|name| name.trim().to_lowercase()))
        .filter(|name| name.as_ref().is_none_or(|name| !name.is_empty()))
        .collect()
}

/// The providers a list allows, or `None` when it is absent, malformed, empty
/// or names one the configuration does not state: the control plane decides.
fn listed_providers(
    names: &BTreeMap<String, Vec<UpstreamProvider>>,
    field: Option<&Value>,
) -> Option<Vec<UpstreamProvider>> {
    let listed = request_names(field)?;
    if listed.is_empty() {
        return None;
    }
    let mut allowed = Vec::new();
    for name in listed {
        allowed.extend(names.get(&name)?);
    }
    Some(allowed)
}

/// The providers of every name in a list that the configuration states; a name
/// it does not state is left to the control plane.
fn stated_providers(
    names: &BTreeMap<String, Vec<UpstreamProvider>>,
    field: Option<&Value>,
) -> Vec<UpstreamProvider> {
    request_names(field)
        .unwrap_or_default()
        .iter()
        .filter_map(|name| names.get(name))
        .flatten()
        .copied()
        .collect()
}

/// Enforce at the consult boundary what the selected-format lookups below
/// assume: one route id, one description. A repeated id is legitimate (an
/// ordered candidate list may name a route twice), but only as an IDENTICAL copy —
/// a later copy that disagrees on format/engine/anything would make the
/// route-id -> format lookup ambiguous, so it is dropped (keeping the first,
/// which is what the lookups resolve to anyway) and logged as control's bug.
/// This turns the invariant from an assumption about the control plane into a
/// property of whatever arrives on the wire.
fn drop_conflicting_route_twins(candidates: Vec<RouteCandidate>) -> Vec<RouteCandidate> {
    let mut kept: Vec<RouteCandidate> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        match kept.iter().find(|k| k.route_id == candidate.route_id) {
            Some(first) if *first != candidate => {
                tracing::error!(
                    route_id = %candidate.route_id,
                    "control returned conflicting candidates under one route id; \
                     dropping the later copy"
                );
            }
            _ => kept.push(candidate),
        }
    }
    kept
}

fn provider_names_by_route(candidates: &[RouteCandidate]) -> HashMap<String, String> {
    candidates
        .iter()
        .filter_map(|candidate| {
            let name = candidate.provider_name.as_deref()?;
            (!name.is_empty()).then(|| (candidate.route_id.clone(), name.to_string()))
        })
        .collect()
}

// Posts usage reports to the control plane (fire-and-forget). Buffered reports
// have no TTFT and `is_streaming = false`; the status recorded is the raw upstream
// status, distinct from the client-facing mapped status.
//
// Every admitted request must produce exactly one terminal report, whichever
// way the handler exits. The methods below cover the exits the code reaches;
// `Drop` covers the one it does not — hyper dropping the handler future
// because the client connection closed while the upstream was still being
// waited for. While `armed` holds the forward's journal, that drop reports a
// client disconnect against the candidate that was in flight.
pub(super) struct Meter {
    images: Option<super::images::ImageUsage>,
    audio: Option<super::audio::AudioUsage>,
    control: ControlClient,
    request_id: String,
    endpoint_path: &'static str,
    request_model: String,
    pricing: Option<Value>,
    omit_usage_cost: bool,
    /// Public provider name by route id, for the `provider` of a chat
    /// response. Empty on every other surface.
    chat_providers: Arc<HashMap<String, String>>,
    spend_mode: Option<SpendMode>,
    tenant: TenantIdentity,
    virtual_key_id: Option<i64>,
    /// Echoed on every report so billing can key cache affinity; see
    /// `PostReport::prefix_hash` and `PostReport::session_kind`.
    prefix_hash: Option<String>,
    session_kind: Option<SessionKind>,
    started: Instant,
    is_streaming: bool,
    /// Present only between arming the forward and reporting its outcome.
    armed: Option<MiddlewareReceiptJournal>,
    pub(super) attempt_delivery: Option<JoinHandle<()>>,
    relay: Option<super::Relay>,
}

impl Meter {
    /// Account one non-Stream forward result to the usage pipeline and return
    /// the client-facing status for it. Mirrors the terminal reporting the
    /// immediate match arms do; used by the early-committed streaming path,
    /// which cannot take those arms because it has already sent 200 headers
    /// and delivers the failure in-band.
    pub(super) fn account_forward_failure(
        &mut self,
        surface: Surface,
        received_body: &[u8],
        result: Result<MiddlewareForwardResult, ServiceError>,
    ) -> u16 {
        let meter = self;
        let request_id = &meter.request_id.clone();
        let is_streaming = meter.is_streaming;
        match result {
            Ok(MiddlewareForwardResult::UpstreamError(forward)) => {
                let (status, _) = errors::normalize_upstream_error_parts(
                    surface,
                    forward.error.upstream_status,
                    &forward.error.upstream_body,
                    received_body,
                    Some(request_id),
                );
                let class = errors::classify_upstream(
                    received_body,
                    forward.error.upstream_status,
                    &forward.error.upstream_body,
                );
                let attempt_index = forward.failed_attempts.len() as u32;
                meter.failed_attempts(&forward.failed_attempts, is_streaming);
                meter.upstream_error(
                    reported_status(
                        status,
                        forward.error.upstream_status,
                        &forward.error.upstream_body,
                    ),
                    attempt_index,
                    &forward.selected_route,
                    Some(class),
                    request_id_from_headers(&forward.error.upstream_headers),
                );
                status
            }
            Ok(MiddlewareForwardResult::AllFailed(forward)) => {
                meter.forward_failure(&forward.error, &forward.failed_attempts)
            }
            Err(err) => meter.forward_failure(&err, &[]),
            // A streaming request never resolves to a buffered forward, and the
            // Stream case is handled by the caller; an unexpected value is recorded
            // as a gateway failure rather than dropped.
            Ok(MiddlewareForwardResult::Forwarded(_)) | Ok(MiddlewareForwardResult::Stream(_)) => {
                meter.gateway_failure(
                    502,
                    ErrorSource::Gateway,
                    ErrorClass::InternalError,
                    is_streaming,
                );
                502
            }
        }
    }
}

/// Answer a slow streaming request that has not produced upstream headers within
/// the keep-alive interval: commit `200 text/event-stream` now and move the
/// still-running forward into the response body. The body heartbeats until the
/// forward resolves, then splices in the metered client pipeline (2xx) or
/// delivers the failure as the surface's in-band error event. A drop before the
/// forward resolves is the client giving up: the meter is still armed, so its
/// drop records the 499.
#[allow(clippy::too_many_arguments)]
fn build_early_streaming_response(
    service: Arc<AciService>,
    meter: Meter,
    forward: Pin<Box<dyn Future<Output = Result<MiddlewareForwardResult, ServiceError>> + Send>>,
    journal: MiddlewareReceiptJournal,
    inputs: StreamPipelineInputs,
    keepalive: Option<Duration>,
    surface: Surface,
    received_body: Arc<Bytes>,
    requester: Option<ReceiptOwner>,
    request_id: String,
) -> Response {
    let endpoint_path = inputs.endpoint_path;
    let protocol = SseProtocol::from(inputs.endpoint);
    let content_type = "text/event-stream";
    // The pending forward resumes in the body, after these headers commit.
    // Its receipt must cite this snapshot rather than a later renewal.
    let keyset = service.current_keyset();
    journal.set_early_response_keyset(keyset.clone());
    let accounting = Accounting::pending(meter);
    let accounting_handle = accounting.handle.clone();
    let stream_control = accounting.control.clone();
    let source_journal = journal.clone();
    let stream_request_id = request_id.clone();
    let identity = inputs.identity.clone();
    let body_stream = async_stream::stream! {
        yield Ok::<Record, ServiceError>(Record::Heartbeat);
        match forward.await {
            Ok(MiddlewareForwardResult::Stream(f)) => {
                accounting_handle.selected(
                    f.selected_route.clone(),
                    &f.failed_attempts,
                    f.upstream_status,
                    request_id_from_headers(&f.upstream_headers),
                );
                if !f.is_sse {
                    // Switch the response owner to the explicit byte path before
                    // polling the body, so EOF cannot synthesize an SSE terminal.
                    yield Ok(Record::BeginNonSse);
                    let protocol = selected_route(
                        f.selected_format,
                        f.selected_endpoint,
                        inputs.echo.is_some(),
                    )
                    .protocol();
                    let mut body = json_stream(
                        f.body,
                        accounting_handle.clone(),
                        inputs.clone(),
                        protocol,
                    );
                    while let Some(item) = body.next().await {
                        yield item.map(Record::NonSse);
                    }
                } else {
                    let mut pipeline = build_metered_pipeline(
                        f.body,
                        f.selected_format,
                        f.selected_endpoint,
                        accounting_handle,
                        stream_control,
                        source_journal,
                        &inputs,
                    );
                    while let Some(item) = pipeline.next().await {
                        yield item;
                    }
                }
            }
            other => {
                match accounting_handle.forward_failure(
                    surface,
                    received_body.as_ref(),
                    other,
                ) {
                    Ok(status) => {
                        for record in error_records(
                            protocol,
                            status,
                            Some(&stream_request_id),
                            None,
                        ) {
                            yield Ok(record);
                        }
                    }
                    Err(error) => yield Err(error),
                }
            }
        }
    };
    let kept = Box::pin(KeepAliveStream::new(Box::pin(body_stream), keepalive));
    let finalized = service.finalize_middleware_events(
        journal,
        kept,
        ResponseContext {
            endpoint: endpoint_path.into(),
            requester,
            e2ee: None,
            request_id: Some(request_id.clone()),
            identity: Some(identity),
        },
        accounting,
    );

    // No `x-receipt-id`: at commit time no candidate has been chosen, so none is
    // reserved yet. The receipt is still issued and retrievable by the response
    // `id`.
    let mut headers = gateway_owned_headers(content_type);
    insert_header(&mut headers, "x-aci-keyset-digest", keyset.digest());
    headers.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    headers.insert(
        HeaderName::from_static("cache-control"),
        HeaderValue::from_static("no-cache"),
    );
    let body = graceful_body(finalized.body, request_id);
    (StatusCode::OK, headers, body).into_response()
}

/// The per-request context a committed upstream stream needs to become the
/// client pipeline: which surface it is, the identity to stamp on it, whether
/// reasoning is excluded. Cloned once for the immediate streaming arm and the
/// pre-first-byte deferred path.
#[derive(Clone)]
pub(super) struct StreamPipelineInputs {
    pub endpoint: Endpoint,
    pub endpoint_path: &'static str,
    pub identity: Arc<response_transform::ResponseIdentity>,
    pub exclude_reasoning: bool,
    pub echo: Option<Arc<Value>>,
}

/// What the route that served a request speaks.
struct SelectedRoute {
    format: ProviderFormat,
    /// The endpoint the upstream answered: chat for a bridged Responses request.
    endpoint: Endpoint,
    /// A Responses request served by a route that implements Responses.
    responses_passthrough: bool,
}

impl SelectedRoute {
    fn protocol(&self) -> SseProtocol {
        (self.format, self.endpoint).into()
    }
}

/// The forward result carries the exact candidate's typed shaping outcome.
fn selected_route(format: ProviderFormat, endpoint: Endpoint, responses: bool) -> SelectedRoute {
    SelectedRoute {
        format,
        endpoint,
        responses_passthrough: responses && endpoint == Endpoint::CreateModelResponse,
    }
}

/// Assemble the client-facing streaming pipeline for one committed upstream
/// stream: source accounting followed by format/visibility/sanitize transforms.
/// The caller layers keep-alive and the response owner outside it.
pub(super) fn build_metered_pipeline(
    body: ServiceResponseStream,
    selected_format: ProviderFormat,
    selected_endpoint: Endpoint,
    accounting: AccountingHandle,
    control: crate::aggregator::service::StreamControl,
    journal: MiddlewareReceiptJournal,
    inputs: &StreamPipelineInputs,
) -> EventStream {
    let route = selected_route(selected_format, selected_endpoint, inputs.echo.is_some());
    let source_protocol = route.protocol();
    let SelectedRoute {
        format: selected_format,
        endpoint: upstream_endpoint,
        responses_passthrough,
    } = route;
    let body = decode_source(
        body,
        source_protocol,
        journal,
        accounting.clone(),
        control.clone(),
    );
    // Reasoning is excluded from the upstream's own chat events — the shape
    // exclusion reads — before a conversion could re-express it in the client
    // surface's shape.
    let visible: EventStream =
        if inputs.exclude_reasoning && selected_format == ProviderFormat::Openai {
            Box::pin(EventTransformStream::new(
                body,
                StreamTransform::ExcludeReasoning,
            ))
        } else {
            body
        };
    let format_transform =
        stream_transform::select_stream_transform(selected_format, upstream_endpoint);
    let responses_bridge = inputs.echo.as_ref().filter(|_| !responses_passthrough);
    let transformed: EventStream = match format_transform {
        Some(transform) => {
            let stream = EventTransformStream::new(visible, transform);
            control.bridge(stream.bridge());
            Box::pin(stream)
        }
        None => visible,
    };
    let surfaced: EventStream = match responses_bridge {
        Some(echo) => {
            let stream = EventTransformStream::new(
                transformed,
                StreamTransform::OpenaiChatToResponses(echo.clone(), inputs.identity.clone()),
            );
            control.bridge(stream.bridge());
            Box::pin(stream)
        }
        None => transformed,
    };
    // Every client stream is sanitized, including native streams that need
    // neither format conversion nor reasoning exclusion.
    let sanitized: EventStream = Box::pin(EventTransformStream::new(
        surfaced,
        StreamTransform::SanitizeResponse(inputs.identity.clone(), inputs.endpoint),
    ));
    sanitized
}

fn graceful_body(body: ServiceResponseStream, request_id: String) -> Body {
    Body::from_stream(body.scan((), move |_, item| {
        std::future::ready(match item {
            Ok(bytes) => Some(Ok::<_, std::io::Error>(bytes)),
            Err(error) => {
                tracing::warn!(
                    target: "stream_abort",
                    request_id = %request_id,
                    error = %error,
                    "response stream error; ending body gracefully"
                );
                None
            }
        })
    }))
}

/// Shape the JSON events of a Chat Completions stream whose upstream declared
/// another content type. `None` when the body holds no such event.
fn shape_undeclared_chat_stream(
    bytes: &[u8],
    shape: impl Fn(&mut Value),
) -> Result<Option<Vec<u8>>, ServiceError> {
    // The decoder drops an unterminated last line, which passing the body
    // through would have delivered.
    let source = Bytes::from([bytes, b"\n"].concat());
    let Ok(mut records) = crate::sse::decode_buffered(source, Some(SseProtocol::OpenaiChat)) else {
        return Ok(None);
    };
    let mut shaped = false;
    for record in &mut records {
        record.edit_json(|value| {
            let object = value.is_object();
            if object {
                shape(value);
            }
            shaped |= object;
            object
        });
    }
    if !shaped {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(bytes.len());
    for record in &records {
        out.extend(crate::sse::serialize(record)?);
    }
    Ok(Some(out))
}

fn json_stream(
    mut body: ServiceResponseStream,
    accounting: AccountingHandle,
    inputs: StreamPipelineInputs,
    protocol: SseProtocol,
) -> ServiceResponseStream {
    Box::pin(async_stream::try_stream! {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            let chunk = chunk?;
            if bytes.len().saturating_add(chunk.len()) > crate::sse::MAX_EVENT_BYTES {
                Err(ServiceError::Upstream(UpstreamError::ResponseTooLarge))?;
            }
            bytes.extend_from_slice(&chunk);
        }
        let shape = |value: &mut Value| {
            if inputs.exclude_reasoning {
                response_transform::exclude_reasoning(value);
            }
            response_transform::rewrite_identity(value, &inputs.identity);
            response_transform::canonicalize(
                value,
                inputs.endpoint,
                Some(&inputs.identity.request_id),
            );
            if accounting.omit_usage_cost() {
                response_transform::omit_usage_cost(value);
            }
            accounting.name_provider(value);
        };
        // Observe source usage before sanitation. Opaque and non-object bodies
        // pass through; only valid JSON objects receive identity/sanitation.
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(mut value) if value.is_object() => {
                accounting.observe_payload(&value, protocol);
                shape(&mut value);
                bytes = serde_json::to_vec(&value)
                    .map_err(|_| {
                        ServiceError::AdmissionInvariant("JSON response encoding failed")
                    })?;
            }
            // A mislabeled event stream. This path converts no formats, so its
            // events fit the client's schema only when both sides speak chat.
            Err(_)
                if inputs.endpoint == Endpoint::ChatComplete
                    && protocol == SseProtocol::OpenaiChat =>
            {
                if let Some(events) = shape_undeclared_chat_stream(&bytes, shape)? {
                    bytes = events;
                }
            }
            _ => {}
        }
        accounting.first_byte();
        yield Bytes::from(bytes);
    })
}

impl Meter {
    /// Cover the forward's await: a drop while armed reports the request as
    /// abandoned by the client. Every method that emits the terminal report
    /// disarms; `failed_attempts` alone does not, since attempt rows are not
    /// the request's outcome.
    fn arm(&mut self, journal: MiddlewareReceiptJournal) {
        self.armed = Some(journal);
    }

    /// The terminal report has been scheduled or is owned by stream accounting.
    pub(super) fn disarm(&mut self) {
        self.armed = None;
    }

    /// Tell the paying relay that a successful response carries a failure.
    fn report_relay_failure(&self, surface: Surface, status: u16, class: ErrorClass) {
        if let Some(relay) = &self.relay {
            relay.report_error(
                errors::error_type(surface, status),
                serde_json::json!(class),
            );
        }
    }

    /// Hand accounting to the response owner; the pending-forward guard stands down.
    fn into_stream_report(
        mut self,
        selected_route_id: String,
        attempt_index: u32,
        upstream_status: u16,
        upstream_request_id: Option<String>,
    ) -> StreamReport {
        self.disarm();
        StreamReport {
            upstream_request_id,
            attempt_delivery: self.attempt_delivery.take(),
            ..self.stream_report(Some(selected_route_id), attempt_index, upstream_status)
        }
    }

    pub(super) fn stream_report(
        &self,
        selected_route_id: Option<String>,
        attempt_index: u32,
        upstream_status: u16,
    ) -> StreamReport {
        StreamReport {
            control: self.control.clone(),
            attempt_delivery: None,
            request_id: self.request_id.clone(),
            endpoint: self.endpoint_path.to_string(),
            request_model: self.request_model.clone(),
            pricing: self.pricing.clone(),
            omit_usage_cost: self.omit_usage_cost,
            chat_providers: self.chat_providers.clone(),
            spend_mode: self.spend_mode,
            tenant: self.tenant,
            virtual_key_id: self.virtual_key_id,
            selected_route_id,
            attempt_index,
            upstream_status,
            upstream_request_id: None,
            prefix_hash: self.prefix_hash.clone(),
            session_kind: self.session_kind,
            started: self.started,
            relay: self.relay.clone(),
        }
    }

    fn base(&self) -> PostReport {
        PostReport {
            request_id: self.request_id.clone(),
            endpoint: self.endpoint_path.to_string(),
            status: 0,
            terminal: false,
            duration_ms: self.started.elapsed().as_millis() as u64,
            ttft_ms: None,
            is_streaming: Some(false),
            attempt_index: Some(0),
            selected_route_id: None,
            request_model: self.request_model.clone(),
            usage: None,
            images: None,
            audio: None,
            pricing: self.pricing.clone(),
            spend_mode: self.spend_mode,
            tenant: self.tenant,
            virtual_key_id: self.virtual_key_id,
            error_source: None,
            error_message: None,
            upstream_request_id: None,
            prefix_hash: self.prefix_hash.clone(),
            session_kind: self.session_kind,
        }
    }

    // `error_class` names why the upstream's answer was an error, when it was
    // one. `error_source` stays unset:
    // the control plane reads any value there as "one of our components broke",
    // which would misattribute a provider's failure and take it out of that
    // provider's health signal entirely.
    fn success(
        &mut self,
        status: u16,
        attempt_index: u32,
        selected_route_id: Option<&str>,
        usage: Option<Value>,
        error_class: Option<ErrorClass>,
        upstream_request_id: Option<String>,
    ) {
        self.finish(PostReport {
            status,
            attempt_index: Some(attempt_index),
            upstream_request_id,
            selected_route_id: selected_route_id.map(str::to_string),
            images: self.images.clone().filter(|_| (200..300).contains(&status)),
            audio: self.audio.clone().filter(|_| (200..300).contains(&status)),
            usage,
            error_message: error_class,
            ..self.base()
        });
    }

    fn upstream_error(
        &mut self,
        status: u16,
        attempt_index: u32,
        selected_route_id: &str,
        error_class: Option<ErrorClass>,
        upstream_request_id: Option<String>,
    ) {
        self.finish(PostReport {
            status,
            upstream_request_id,
            is_streaming: Some(true),
            attempt_index: Some(attempt_index),
            selected_route_id: Some(selected_route_id.to_string()),
            error_message: error_class,
            ..self.base()
        });
    }

    pub(super) fn failed_attempts(&mut self, attempts: &[FailedAttempt], is_streaming: bool) {
        let reports: Vec<_> = attempts
            .iter()
            .enumerate()
            .filter(|(_, attempt)| attempt.status != 0)
            .map(|(index, attempt)| PostReport {
                status: attempt.status,
                duration_ms: attempt.duration_ms,
                is_streaming: Some(is_streaming),
                attempt_index: Some(index as u32),
                selected_route_id: Some(attempt.route_id.clone()),
                upstream_request_id: attempt.upstream_request_id.clone(),
                ..self.base()
            })
            .collect();
        if !reports.is_empty() {
            self.attempt_delivery = self
                .control
                .spawn_posts(self.attempt_delivery.take(), reports.into_iter());
        }
    }

    fn forward_failure(&mut self, err: &ServiceError, attempts: &[FailedAttempt]) -> u16 {
        let status = errors::client_error_status(err);
        let class = match err {
            ServiceError::Upstream(UpstreamError::Routing(_)) => ErrorClass::ModelNotFound,
            _ => ErrorClass::from(err),
        };
        self.failed_attempts(attempts, self.is_streaming);
        self.gateway_failure_at(
            attempts.len() as u32,
            status,
            forward_error_source(err, status),
            class,
            self.is_streaming,
        );
        status
    }

    fn gateway_failure(
        &mut self,
        status: u16,
        source: ErrorSource,
        class: ErrorClass,
        is_streaming: bool,
    ) {
        self.gateway_failure_at(0, status, source, class, is_streaming);
    }

    // Like `gateway_failure`, but placed at an explicit attempt index. Control
    // dedupes reports by (request_id, attempt, status), so a summary row that
    // follows per-attempt rows must sit after them or it collides with (and
    // silently drops) the first attempt's row.
    fn gateway_failure_at(
        &mut self,
        attempt_index: u32,
        status: u16,
        source: ErrorSource,
        class: ErrorClass,
        is_streaming: bool,
    ) {
        self.finish(PostReport {
            status,
            is_streaming: Some(is_streaming),
            attempt_index: Some(attempt_index),
            error_source: Some(source),
            error_message: Some(class),
            ..self.base()
        });
    }

    fn finish(&mut self, mut report: PostReport) {
        self.disarm();
        report.terminal = true;
        self.control
            .spawn_posts(self.attempt_delivery.take(), std::iter::once(report));
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        // Reached only when the handler future was dropped between arming and
        // the forward's return: hyper cancels the handler when the client
        // connection closes, so this is the client giving up before the
        // upstream answered — the same client-attributed 499 that
        // response owner records for a disconnect mid-stream, with no TTFT
        // because no byte ever arrived. The route is the candidate the
        // forwarder was waiting on, when it had reached one.
        let Some(journal) = self.armed.take() else {
            return;
        };
        // Candidates that had already failed before the disconnect are real
        // route evidence (a 429/502/504 each) and would otherwise vanish with
        // the cancelled forward — exactly when failover is slow and evidence
        // matters most.
        let abandoned = journal.abandoned_attempts();
        self.failed_attempts(&abandoned, self.is_streaming);
        let in_flight = journal.in_flight();
        self.finish(PostReport {
            status: 499,
            is_streaming: Some(self.is_streaming),
            attempt_index: Some(
                in_flight
                    .as_ref()
                    .map_or(abandoned.len() as u32, |a| a.attempt_index),
            ),
            selected_route_id: in_flight.map(|a| a.route_id),
            error_message: Some(ErrorClass::ClientDisconnected),
            ..self.base()
        });
    }
}

// The status reported to the control plane for a normalized upstream error: the
// client-facing status when it is client-attributable (4xx) — a remapped
// image-fetch failure must not count against the provider's health — otherwise
// the raw upstream status, preserving the provider's real code in the logs.
fn reported_status(mapped: u16, upstream_status: u16, upstream_body: &[u8]) -> u16 {
    // A provider refusing because our account with it is unpaid records as
    // 402, whatever status it chose to say that under. The record then names
    // the condition rather than the wording: a provider that reports this as a
    // 429 and one that reports it as a literal 402 are the same row, and the
    // 429 it may have arrived as does not stand for load it is not carrying.
    let recorded = errors::recorded_attempt_status(upstream_status, upstream_body);
    if recorded != upstream_status {
        return recorded;
    }
    if (400..500).contains(&mapped) {
        mapped
    } else {
        upstream_status
    }
}

// Which component a terminal forward failure is attributable to.
//
// Upstream by default: a forward chain that ends in a 5xx is a provider
// failure. The exceptions are ACI constraints that leave no eligible route or
// current session — no prompt was forwarded, so attributing them to a provider
// would report the gateway's policy decision as someone else's failure.
fn forward_error_source(err: &ServiceError, status: u16) -> ErrorSource {
    match err {
        ServiceError::UpstreamVerification(
            UpstreamVerificationError::NoEligibleAttestedRoute(_)
            | UpstreamVerificationError::NoEligibleAttestedSession(_),
        )
        | ServiceError::EarlyResponseKeysetExpired => ErrorSource::Gateway,
        // A client-attributable rejection or a gateway internal error should
        // stay out of route health signals.
        _ if (400..=500).contains(&status) => ErrorSource::Gateway,
        _ => ErrorSource::Upstream,
    }
}

// Map a forward/finalize `ServiceError` to a client-facing generated response.
// E2EE clients still get an encrypted error body, except for `E2ee` errors
// themselves (the E2EE setup failed, so the response cannot be encrypted).
fn service_error_response(
    outcome: OutcomeCtx<'_>,
    err: ServiceError,
    e2ee: Option<E2eeRequestContext>,
) -> Response {
    let surface = outcome.surface;
    let request_id = outcome.request_id;
    let e2ee = match &err {
        ServiceError::E2ee(_) => None,
        _ => e2ee,
    };
    let error = errors::client_error(surface, &err, Some(request_id));
    let body = error.body(surface, Some(request_id));
    // §7.5: a fail-closed refusal is receipt-committed, exactly like the
    // direct path (`http/app/backend.rs::refusal_response`).
    if !matches!(err, ServiceError::UpstreamVerification(_)) {
        return finalize_generated(error.status, body, &[], e2ee, outcome);
    }
    match outcome.service.issue_upstream_refusal_receipt(
        outcome.endpoint_path,
        (!outcome.model.is_empty()).then(|| outcome.model.to_string()),
        outcome.received_body,
        &error.message,
        &body,
        outcome.requester.clone(),
    ) {
        Ok(receipt) => {
            let headers = vec![
                ("x-receipt-id", receipt.receipt_id.clone()),
                ("x-aci-keyset-digest", receipt.workload_keyset_digest),
            ];
            finalize_generated(error.status, body, &headers, e2ee, outcome)
        }
        // The receipt is part of the refusal contract (§5.2); a refusal that
        // cannot be committed is a server error, not a bare 503.
        Err(receipt_err) => service_error_response(outcome, receipt_err, e2ee),
    }
}

// Finalize a buffered answer, including a sanitized malformed-success error.
fn finalize_buffered(
    draft: MiddlewareReceiptDraft,
    client_status: u16,
    final_body: Vec<u8>,
    content_type: &str,
    e2ee: Option<E2eeRequestContext>,
    outcome: OutcomeCtx<'_>,
) -> Response {
    match outcome.service.finalize_middleware_receipt(
        draft,
        final_body,
        Some(content_type),
        outcome.requester.clone(),
        e2ee,
    ) {
        Ok(finalized) => {
            let status = StatusCode::from_u16(client_status).unwrap_or(StatusCode::BAD_GATEWAY);
            let mut headers = gateway_owned_headers(content_type);
            insert_header(&mut headers, "x-receipt-id", &finalized.receipt.receipt_id);
            insert_header(
                &mut headers,
                "x-aci-keyset-digest",
                &finalized.receipt.workload_keyset_digest,
            );
            apply_e2ee_headers(&mut headers, finalized.e2ee.as_ref(), true);
            (status, headers, finalized.wire_body).into_response()
        }
        // The receipt finalizer consumed the E2EE context, so a generated
        // error here is necessarily cleartext.
        Err(err) => service_error_response(outcome, err, None),
    }
}

// Build a generated (no-receipt) response, E2EE-encrypting the body when a
// request context is present. If encryption fails it is fail-closed: a generic
// error is returned rather than the cleartext body.
#[allow(clippy::too_many_arguments)]
fn finalize_generated(
    status: u16,
    body: Vec<u8>,
    extra_headers: &[(&'static str, String)],
    e2ee: Option<E2eeRequestContext>,
    outcome: OutcomeCtx<'_>,
) -> Response {
    let OutcomeCtx {
        surface,
        service,
        endpoint_path,
        ..
    } = outcome;
    let status_code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    for (name, value) in extra_headers {
        insert_header(&mut headers, name, value);
    }
    if e2ee.is_none() {
        return (status_code, headers, body).into_response();
    }
    match service.finalize_middleware_generated_response(
        endpoint_path,
        &body,
        Some("application/json"),
        e2ee,
    ) {
        Ok(finalized) => {
            apply_e2ee_headers(&mut headers, finalized.e2ee.as_ref(), false);
            (status_code, headers, finalized.wire_body).into_response()
        }
        // Fail-closed: never return the cleartext body when E2EE was requested.
        Err(err) => {
            tracing::error!(error = %err, "E2EE generated-response finalization failed");
            errors::error_response(
                surface,
                500,
                errors::error_type(surface, 500),
                "response finalization failed",
                None,
            )
        }
    }
}

// Client response headers, built from nothing. No upstream header reaches the
// client: which provider served a request is ours to know, and a denylist cannot
// keep that promise because a provider can name itself in a header we have never
// seen — for example a header that names the serving provider, or a `set-cookie`
// that would otherwise land on our own domain.
//
// The caller adds what it owns on top: `x-receipt-id`, `x-e2ee-*`, and for
// streaming `x-accel-buffering`/`cache-control`. `x-aci-*` is stamped by an outer
// layer (`http::app::aci_headers_middleware`).
fn gateway_owned_headers(content_type: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    // Ours, not the upstream's: the body we emit is always identity-encoded
    // (re-serialized JSON or a transformed SSE stream), so relaying the
    // upstream's `content-type`/`content-encoding` could mislabel it.
    if let Ok(value) = HeaderValue::from_str(content_type) {
        headers.insert(CONTENT_TYPE, value);
    }
    headers
}

fn apply_e2ee_headers(
    headers: &mut HeaderMap,
    e2ee: Option<&E2eeResponseInfo>,
    include_plain_false: bool,
) {
    match e2ee {
        Some(info) => {
            headers.insert(
                HeaderName::from_static("x-e2ee-applied"),
                HeaderValue::from_static("true"),
            );
            insert_header(headers, "x-e2ee-version", &info.version);
            insert_header(headers, "x-e2ee-algo", &info.algo);
        }
        None if include_plain_false => {
            headers.insert(
                HeaderName::from_static("x-e2ee-applied"),
                HeaderValue::from_static("false"),
            );
        }
        None => {}
    }
}

fn insert_header(headers: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(name), Ok(value)) = (
        HeaderName::from_bytes(name.as_bytes()),
        HeaderValue::from_str(value),
    ) {
        headers.insert(name, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A report's source decides whose health a failure counts against.
    #[test]
    fn a_gateway_fault_is_never_reported_as_the_upstreams() {
        use super::{forward_error_source, ErrorSource, ServiceError};
        use crate::aci::upstream::UpstreamError;

        for own in [
            ServiceError::SessionStore("disk full".into()),
            ServiceError::Keyset("seal failed".into()),
            ServiceError::NoReceiptKey,
        ] {
            assert_eq!(
                forward_error_source(&own, errors::client_error_status(&own)),
                ErrorSource::Gateway,
                "{own:?}"
            );
        }
        let upstream = UpstreamError::Transport("refused".into()).into();
        assert_eq!(
            forward_error_source(&upstream, errors::client_error_status(&upstream)),
            ErrorSource::Upstream
        );
    }

    fn twin(route_id: &str, format: ProviderFormat) -> RouteCandidate {
        RouteCandidate {
            route_id: route_id.into(),
            supported_endpoints: Vec::new(),
            hoist_system_messages: false,
            format,
            engine: None,
            reasoning_format: None,
            reasoning_policy: None,
            first_pass_user_tier: None,
            provider_name: None,
        }
    }

    /// Hold three routes of three providers to a provider block and name the
    /// routes left, in order.
    fn held(provider: Value) -> Vec<String> {
        let names = BTreeMap::from([
            ("alpha".to_string(), vec![UpstreamProvider::PhalaDirect]),
            ("beta".to_string(), vec![UpstreamProvider::Tinfoil]),
            ("gamma".to_string(), vec![UpstreamProvider::NearAi]),
        ]);
        let mut candidates = vec![
            twin("t:m", ProviderFormat::Openai),
            twin("p:m", ProviderFormat::Openai),
            twin("n:m", ProviderFormat::Openai),
        ];
        let route_provider = |route_id: &str| match route_id {
            "t:m" => Some(UpstreamProvider::Tinfoil),
            "p:m" => Some(UpstreamProvider::PhalaDirect),
            "n:m" => Some(UpstreamProvider::NearAi),
            _ => None,
        };
        hold_provider_block(&mut candidates, &names, Some(&provider), route_provider);
        candidates.into_iter().map(|c| c.route_id).collect()
    }

    #[test]
    fn ignore_drops_the_routes_of_every_stated_provider() {
        assert_eq!(held(json!({"ignore": ["beta"]})), ["p:m", "n:m"]);
        assert_eq!(held(json!({"ignore": [" BETA ", "gamma"]})), ["p:m"]);
        // A name the configuration does not state is the control plane's.
        assert_eq!(held(json!({"ignore": ["delta", "beta"]})), ["p:m", "n:m"]);
        assert_eq!(
            held(json!({"ignore": ["alpha", "beta", "gamma"]})),
            Vec::<String>::new()
        );
        // Not a list of names: left to the control plane, which refuses it.
        assert_eq!(held(json!({"ignore": "beta"})), ["t:m", "p:m", "n:m"]);
    }

    #[test]
    fn without_fallbacks_order_restricts_like_only() {
        assert_eq!(
            held(json!({"allow_fallbacks": false, "order": ["gamma", "alpha"]})),
            ["p:m", "n:m"]
        );
        // With fallbacks, order is the control plane's preference.
        assert_eq!(held(json!({"order": ["gamma"]})), ["t:m", "p:m", "n:m"]);
        // A name the configuration does not state is the control plane's.
        assert_eq!(
            held(json!({"allow_fallbacks": false, "order": ["gamma", "delta"]})),
            ["t:m", "p:m", "n:m"]
        );
    }

    #[test]
    fn the_constraints_compose() {
        assert_eq!(
            held(json!({"only": ["alpha", "gamma"], "ignore": ["gamma"]})),
            ["p:m"]
        );
        assert_eq!(
            held(json!({"only": ["alpha"], "order": ["gamma"], "allow_fallbacks": false})),
            Vec::<String>::new()
        );
    }

    #[test]
    fn conflicting_route_twins_are_dropped_identical_ones_kept() {
        let kept = drop_conflicting_route_twins(vec![
            twin("a:m", ProviderFormat::Anthropic),
            // Identical repeat: an ordered list may name a route twice.
            twin("a:m", ProviderFormat::Anthropic),
            // Conflicting repeat: would make the format lookup ambiguous.
            twin("a:m", ProviderFormat::Openai),
            twin("b:m", ProviderFormat::Openai),
        ]);
        assert_eq!(kept.len(), 3);
        assert!(kept[..2]
            .iter()
            .all(|c| c.format == ProviderFormat::Anthropic));
        assert_eq!(kept[2].route_id, "b:m");
    }
}
