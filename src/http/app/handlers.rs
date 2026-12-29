//! Axum route handlers and their query types.

use std::collections::HashSet;

use axum::{
    body::{Body, Bytes},
    extract::{Extension, Path, Query, RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::aci::e2ee::{E2EE_ALGO_LEGACY_ECDSA, E2EE_ALGO_LEGACY_ED25519};
use crate::aci::keys::{
    ethereum_address_from_uncompressed_public_key, KeyError, LEGACY_ALGO_ECDSA, LEGACY_ALGO_ED25519,
};
use crate::aci::types::{
    AttestationReport, KeyedPublicKey, PROVIDER_ACI_SESSION_IDS, PROVIDER_ACI_VERIFIED,
};
use crate::aggregator::service::{
    E2eeRequestContext, GatewayRequestContext, ReceiptOwner, ServiceError, CHAT_COMPLETIONS_PATH,
    COMPLETIONS_PATH, EMBEDDINGS_PATH, MESSAGES_PATH, RESPONSES_PATH, SYSTEMONE_PATH,
};
use crate::aggregator::upstream_config::{parse_config_text, UpstreamProvider};

use super::backend::{
    fetch_upstream_nvidia_payload, forward_to_backend, inbound_aci_forward_depth,
    strip_empty_tool_calls, upstream_direct_response, upstream_proxy_error_response,
    BackendForwardInput,
};
use super::error_responses::{
    admin_not_found_response, e2ee_error_response, error_response, insert_str_header,
    internal_error_response, unknown_downstream_host_response, unsupported_e2ee_response,
    upstream_config_error_response,
};
use super::ohttp::SealedRequest;
use super::rejected_body::discard_before_reply;
use super::util::{
    e2ee_request_parts, enforce_admin, enforce_owner, extract_bearer, force_tee_true,
    has_e2ee_headers, header_str, request_host_domain,
};
use super::{AppState, RequestId};
use crate::middleware::errors::Surface;
use crate::middleware::request_transform::Endpoint;
use crate::middleware::{hash_api_key, CompletionInput, Middleware};

/// What the OHTTP gateway left on a request it decrypted, if any.
type SealedExtension = Option<Extension<SealedRequest>>;

#[derive(Deserialize)]
pub(super) struct AttestationQuery {
    nonce: Option<String>,
    signing_algo: Option<String>,
    model: Option<String>,
    version: Option<u32>,
}

#[derive(Deserialize)]
pub(super) struct SignatureQuery {
    signing_algo: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct SessionListQuery {
    upstream_name: Option<String>,
    model: Option<String>,
}

// Liveness probe for load balancers and orchestrators. Unauthenticated and
// version-independent: it reports only that the process is serving requests.
pub(super) async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

/// The signed list of accepted releases this gateway holds upstreams to.
pub(super) async fn accepted_releases(State(state): State<AppState>) -> Response {
    match state.service.accepted_releases() {
        Some(published) => Json(published).into_response(),
        None => error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "this gateway is not configured with a list of accepted releases",
        ),
    }
}

pub(super) async fn root(State(state): State<AppState>) -> Json<Value> {
    Json(json!({
        "api_version": "aci/1",
        "workload_keyset_digest": state.service.workload_keyset_digest(),
    }))
}

// Catalog filters (e.g. `?zdr=true`) are the control plane's to interpret, so
// the query string is relayed verbatim rather than parsed here. Without this the
// gateway would silently drop it and serve an unfiltered catalog.
fn catalog_path(base: &str, query: Option<String>) -> String {
    match query.as_deref().filter(|q| !q.is_empty()) {
        Some(q) => format!("{base}?{q}"),
        None => base.to_string(),
    }
}

/// On a TEE-only host, rewrite the relayed catalog query to force `?tee=true`
/// (see `force_tee_true`); otherwise pass the client's query through unchanged.
fn tee_only_catalog_query(
    state: &AppState,
    headers: &HeaderMap,
    query: Option<String>,
) -> Option<String> {
    if is_tee_only_request(state, headers) {
        Some(force_tee_true(query))
    } else {
        query
    }
}

/// Whether this request may reach only TEE upstreams: every request through
/// the OHTTP gateway, otherwise per hostname (see `AciService::is_tee_only_host`).
fn is_tee_only_request(state: &AppState, headers: &HeaderMap) -> bool {
    state.sealed
        || state
            .service
            .is_tee_only_host(request_host_domain(headers).as_deref())
}

/// The hash of the key a catalog request carried, relayed so the control
/// plane can answer for that caller. A request with no key sends none.
fn caller_key_hash(headers: &HeaderMap) -> Option<String> {
    extract_bearer(headers).as_deref().map(hash_api_key)
}

pub(super) async fn models(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if let Some(middleware) = state.middleware.clone() {
        let query = tee_only_catalog_query(&state, &headers, query);
        return middleware
            .handle_catalog(
                &catalog_path("/v1/models", query),
                caller_key_hash(&headers).as_deref(),
            )
            .await;
    }
    match state
        .service
        .model_catalog(is_tee_only_request(&state, &headers))
        .await
    {
        Ok(upstream) => upstream_direct_response(upstream, "application/json"),
        Err(err) => internal_error_response(err),
    }
}

/// Whether `rest` (the percent-decoded tail of `/v1/models/<rest>`) names a
/// sub-catalog: one or more `/`-separated segments of unreserved URL characters
/// plus `:` and `@`, none of them `.` or `..`. The tail becomes part of the
/// control-plane request path, so anything a URL parser could read as a dot
/// segment, another separator, a query or a fragment is refused here.
fn is_catalog_subpath(rest: &str) -> bool {
    rest.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._~:@".contains(&byte))
    })
}

// Relay every /v1/models/<sub> sub-catalog to the middleware, which owns the
// real routing (namespace, providers, ...). matchit 0.7.3 forbids a param and
// a static sibling at the same position, so we relay the whole subtree rather
// than enumerate routes here. Only meaningful in the middleware topology.
pub(super) async fn models_subpath(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(rest): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(middleware) = state.middleware.clone() else {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "model sub-catalogs are not available in direct-upstream mode",
        );
    };
    if !is_catalog_subpath(&rest) {
        return error_response(StatusCode::NOT_FOUND, "not_found", "no such model catalog");
    }
    let query = tee_only_catalog_query(&state, &headers, query);
    middleware
        .handle_catalog(
            &catalog_path(&format!("/v1/models/{rest}"), query),
            caller_key_hash(&headers).as_deref(),
        )
        .await
}

// Embedding model catalog. Only meaningful in the control-plane middleware
// topology.
pub(super) async fn embeddings_models(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(middleware) = state.middleware.clone() else {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "embedding model catalog is not available in direct-upstream mode",
        );
    };
    let query = tee_only_catalog_query(&state, &headers, query);
    middleware
        .handle_catalog(
            &catalog_path("/v1/embeddings/models", query),
            caller_key_hash(&headers).as_deref(),
        )
        .await
}

// Provider catalog. Only meaningful in the control-plane middleware topology.
pub(super) async fn providers(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    relay_catalog(&state, &headers, "/v1/providers", query).await
}

// Catalog of zero-data-retention endpoints. Only meaningful in the
// control-plane middleware topology.
pub(super) async fn zdr_endpoints(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    relay_catalog(&state, &headers, "/v1/endpoints/zdr", query).await
}

/// Relay a catalog the control plane owns, as the model catalogs are relayed:
/// with the caller's key hash, and `tee=true` forced on a TEE-only host.
async fn relay_catalog(
    state: &AppState,
    headers: &HeaderMap,
    path: &str,
    query: Option<String>,
) -> Response {
    let Some(middleware) = state.middleware.clone() else {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "this catalog is not available in direct-upstream mode",
        );
    };
    let query = tee_only_catalog_query(state, headers, query);
    middleware
        .handle_catalog(
            &catalog_path(path, query),
            caller_key_hash(headers).as_deref(),
        )
        .await
}

// Usage is owned by the control plane and is relayed for the caller's key.
// Only meaningful in the control-plane middleware topology.
pub(super) async fn usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(middleware) = state.middleware.clone() else {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "usage is not available in direct-upstream mode",
        );
    };
    middleware
        .handle_catalog(
            &catalog_path("/v1/usage", query),
            caller_key_hash(&headers).as_deref(),
        )
        .await
}

pub(super) async fn metrics(State(state): State<AppState>) -> Response {
    match state.service.metrics() {
        Ok(snapshot) => {
            let mut headers = HeaderMap::new();
            insert_str_header(&mut headers, "content-type", &snapshot.content_type);
            (StatusCode::OK, headers, snapshot.body).into_response()
        }
        Err(err) => internal_error_response(err),
    }
}

pub(super) async fn admin_get_upstreams(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Some(resp) = enforce_admin(&state, &headers) {
        return resp;
    }
    let Some(manager) = &state.upstream_config else {
        return admin_not_found_response();
    };
    Json(manager.snapshot()).into_response()
}

pub(super) async fn admin_put_upstreams(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(resp) = enforce_admin(&state, &headers) {
        return resp;
    }
    let Some(manager) = &state.upstream_config else {
        return admin_not_found_response();
    };
    let text = match std::str::from_utf8(&body) {
        Ok(text) => text,
        Err(e) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_upstream_config",
                format!("upstream config body must be UTF-8 JSON: {e}"),
            );
        }
    };
    let config = match parse_config_text(text) {
        Ok(config) => config,
        Err(e) => return upstream_config_error_response(e),
    };
    match manager.replace(config) {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(e) => upstream_config_error_response(e),
    }
}

pub(super) async fn attestation_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AttestationQuery>,
) -> Response {
    let domain = request_host_domain(&headers);
    // The id upstreams are configured under; a requested alias resolves to it.
    let served_model = match q.model.as_deref().filter(|m| !m.is_empty()) {
        Some(model) => match legacy_report_served_model(&state, &headers, model).await {
            Ok(served) => Some(served),
            Err(response) => return response,
        },
        None => None,
    };
    let model = served_model.as_deref();

    // Resolve the configured upstream serving `model`.
    let target = model.and_then(|m| {
        state
            .upstream_config
            .as_ref()
            .and_then(|mgr| mgr.attestation_upstream_target(m))
    });

    // Chutes serves a self-contained multi-instance report from the upstream,
    // independent of the gateway's own keyset.
    if let (Some(model), Some(target)) = (model, target.as_ref()) {
        if target.provider == UpstreamProvider::Chutes {
            return match state
                .service
                .upstream()
                .chutes_attestation_report(model)
                .await
            {
                Ok(value) => Json(value).into_response(),
                Err(e) => upstream_proxy_error_response(e),
            };
        }
    }

    // Otherwise (no model, or a non-Chutes provider): the gateway's own report,
    // enriched with the upstream model node's real GPU evidence when the provider
    // exposes it (PhalaDirect / NearAi).
    //
    // Effective nonce: the client's, or a freshly generated one when omitted —
    // matching dstack-vllm-proxy, which binds a fresh nonce rather than leaving
    // the slot empty. The same nonce is bound into report_data, echoed as
    // request_nonce, and used to fetch the upstream GPU evidence so all three
    // agree.
    let nonce = resolve_report_nonce(q.nonce.as_deref());
    match state
        .service
        .legacy_attestation_report_for_domain(
            q.signing_algo.as_deref(),
            q.version.unwrap_or(1),
            Some(&nonce),
            domain.as_deref(),
            is_tee_only_request(&state, &headers),
        )
        .await
    {
        Ok(report) => {
            let nvidia_payload = match target.as_ref() {
                Some(target) => {
                    fetch_upstream_nvidia_payload(
                        target,
                        &nonce,
                        inbound_aci_forward_depth(&headers),
                    )
                    .await
                }
                None => None,
            }
            .unwrap_or_else(|| empty_nvidia_payload(Some(&nonce)));
            match report_with_legacy_attestation_fields(
                report,
                q.signing_algo.as_deref(),
                nvidia_payload,
                &state.service.legacy_e2ee_keys(),
            ) {
                Ok(value) => Json(value).into_response(),
                Err(e) => internal_error_response(e),
            }
        }
        Err(
            e @ (ServiceError::DownstreamTlsDomainMissing
            | ServiceError::DownstreamTlsDomainUnknown(_)),
        ) => unknown_downstream_host_response(e),
        Err(e) => internal_error_response(e),
    }
}

/// A model-scoped legacy report reads as "this model runs in a TEE", so it
/// answers only on a TEE-only host whose catalog (the one `/v1/models` serves
/// there) lists `model`. Anything else is a 404; a catalog failure is an error.
/// Returns the id `model` is served under, which differs when it is an alias.
async fn legacy_report_served_model(
    state: &AppState,
    headers: &HeaderMap,
    model: &str,
) -> Result<String, Response> {
    if !is_tee_only_request(state, headers) {
        return Err(error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "model attestation is only available on a TEE-only host",
        ));
    }
    let served = match state.middleware.as_deref() {
        Some(middleware) => catalog_served_model(state, middleware, headers, model).await?,
        None => state
            .service
            .tee_catalog_lists_model(model)
            .await
            .map_err(internal_error_response)?
            .then(|| model.to_string()),
    };
    served.ok_or_else(|| {
        error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("model {model} is not served on this host"),
        )
    })
}

/// The id `model` is served under in the control-plane catalog this host's
/// `/v1/models` answers with (see [`Middleware::catalog_served_model`]).
async fn catalog_served_model(
    state: &AppState,
    middleware: &Middleware,
    headers: &HeaderMap,
    model: &str,
) -> Result<Option<String>, Response> {
    let path = catalog_path("/v1/models", tee_only_catalog_query(state, headers, None));
    middleware
        .catalog_served_model(&path, caller_key_hash(headers).as_deref(), model)
        .await
}

/// The nonce a legacy report binds: the client's when supplied (and non-empty),
/// otherwise a freshly generated 32-byte hex nonce — matching dstack-vllm-proxy,
/// which never leaves the report-data nonce slot empty.
fn resolve_report_nonce(client_nonce: Option<&str>) -> String {
    match client_nonce.filter(|n| !n.is_empty()) {
        Some(nonce) => nonce.to_string(),
        None => {
            let mut bytes = [0u8; 32];
            rand::thread_rng().fill_bytes(&mut bytes);
            hex::encode(bytes)
        }
    }
}

/// Empty legacy `nvidia_payload` (a JSON string), used when no real upstream GPU
/// evidence is available. Field shape stays stable for old clients; the empty
/// `evidence_list` honestly signals "no GPU evidence".
fn empty_nvidia_payload(nonce: Option<&str>) -> Value {
    Value::String(
        json!({
            "nonce": nonce.unwrap_or_default(),
            "evidence_list": [],
            "arch": "HOPPER",
        })
        .to_string(),
    )
}

/// Canonical ACI attestation report — the bare report, no legacy
/// dstack-vllm-proxy compatibility fields injected.
pub(super) async fn aci_attestation_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AttestationQuery>,
) -> Response {
    let domain = request_host_domain(&headers);
    match state
        .service
        .attestation_report_for_domain(
            q.nonce,
            domain.as_deref(),
            is_tee_only_request(&state, &headers),
        )
        .await
    {
        Ok(report) => Json(report).into_response(),
        Err(
            e @ (ServiceError::DownstreamTlsDomainMissing
            | ServiceError::DownstreamTlsDomainUnknown(_)),
        ) => unknown_downstream_host_response(e),
        Err(e) => internal_error_response(e),
    }
}

/// Place the legacy dstack-vllm-proxy compatibility fields on a gateway
/// attestation report. `nvidia_payload` is supplied by the caller — the
/// handler decides whether it carries real upstream GPU evidence or an empty
/// placeholder. `legacy_keys` are the legacy keys from the key provider
/// (the ACI keyset no longer lists them).
pub(super) fn report_with_legacy_attestation_fields(
    report: AttestationReport,
    signing_algo: Option<&str>,
    nvidia_payload: Value,
    legacy_keys: &[KeyedPublicKey],
) -> Result<Value, ServiceError> {
    let mut value = serde_json::to_value(report)
        .map_err(|e| ServiceError::Key(KeyError::Crypto(format!("serialize report: {e}"))))?;
    let Some(obj) = value.as_object_mut() else {
        return Ok(value);
    };

    let signing_algo = signing_algo
        .unwrap_or(LEGACY_ALGO_ECDSA)
        .to_ascii_lowercase();
    let legacy_algo = match signing_algo.as_str() {
        LEGACY_ALGO_ECDSA => E2EE_ALGO_LEGACY_ECDSA,
        LEGACY_ALGO_ED25519 => E2EE_ALGO_LEGACY_ED25519,
        _ => return Err(ServiceError::Key(KeyError::UnsupportedAlgo(signing_algo))),
    };

    if let Some(key) = legacy_keys.iter().find(|key| key.algo == legacy_algo) {
        // The pre-ACI report served the 65-byte `04`-prefixed SEC1 form;
        // compatibility surfaces keep their wire shape (Appendix B).
        let public_key = if signing_algo == LEGACY_ALGO_ECDSA && key.public_key_hex.len() == 128 {
            format!("04{}", key.public_key_hex)
        } else {
            key.public_key_hex.clone()
        };
        let signing_address = if signing_algo == LEGACY_ALGO_ED25519 {
            public_key.clone()
        } else {
            ethereum_address_from_uncompressed_public_key(&public_key)?
        };
        obj.insert("signing_public_key".to_string(), Value::String(public_key));
        obj.insert("signing_algo".to_string(), Value::String(signing_algo));
        obj.insert(
            "signing_address".to_string(),
            Value::String(signing_address),
        );
    }

    // Legacy dstack-vllm-proxy compatibility fields. Old clients read these from
    // the top level (and from each `all_attestations` entry), so inject them
    // before the clone below.
    if let Some(intel_quote) = obj
        .get("attestation")
        .and_then(|v| v.get("evidence"))
        .and_then(|v| v.get("quote"))
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        obj.insert("intel_quote".to_string(), Value::String(intel_quote));
    }
    obj.insert("nvidia_payload".to_string(), nvidia_payload);

    let mut legacy_attestation = obj.clone();
    legacy_attestation.remove("all_attestations");
    obj.insert(
        "all_attestations".to_string(),
        Value::Array(vec![Value::Object(legacy_attestation)]),
    );
    Ok(value)
}

pub(super) async fn chat_completions(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    openai_completion_endpoint(
        state,
        id,
        sealed,
        headers,
        body,
        CHAT_COMPLETIONS_PATH,
        false,
    )
    .await
}

pub(super) async fn embeddings(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // OpenAI embeddings is buffered-only: any client-sent `stream:true`
    // is forced back to buffered so the receipt/E2EE pipeline runs the
    // single non-streaming response path.
    openai_completion_endpoint(state, id, sealed, headers, body, EMBEDDINGS_PATH, true).await
}

pub(super) async fn messages(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // Native Anthropic-format downstream surface. The frontend treats the body
    // as opaque plaintext: it only extracts `model`/`stream` and forwards to the
    // middleware, which handles Anthropic<->provider conversion. The E2EE v2
    // compatibility protocol does not define Anthropic response content blocks,
    // so fail closed rather than mark an unencrypted response as E2EE-applied.
    if has_e2ee_headers(&headers) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "e2ee_unsupported_endpoint",
            "E2EE v2 is not supported on /v1/messages",
        );
    }
    openai_completion_endpoint(state, id, sealed, headers, body, MESSAGES_PATH, false).await
}

pub(super) async fn responses(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    // OpenAI Responses API (create only): routes that implement it receive the
    // request as is, Chat-only routes through the Chat Completions bridge. The
    // frontend treats the body as opaque plaintext (extracts `model`/`stream`).
    // E2EE v2 is not
    // supported on this endpoint yet — its body uses `input`, not `messages` —
    // so reject E2EE requests cleanly instead of failing later in field decryption.
    if has_e2ee_headers(&headers) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "e2ee_unsupported_endpoint",
            "E2EE v2 is not supported on /v1/responses",
        );
    }
    openai_completion_endpoint(state, id, sealed, headers, body, RESPONSES_PATH, false).await
}

pub(super) async fn systemone(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if has_e2ee_headers(&headers) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "e2ee_unsupported_endpoint",
            "E2EE v2 is not supported on /v1/systemone",
        );
    }
    openai_completion_endpoint(state, id, sealed, headers, body, SYSTEMONE_PATH, true).await
}

pub(super) async fn rerank(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    buffered_native_endpoint(state, id, sealed, headers, body, Endpoint::Rerank).await
}

pub(super) async fn images_edits(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    buffered_native_endpoint(state, id, sealed, headers, body, Endpoint::ImagesEdits).await
}

pub(super) async fn images_generations(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    buffered_native_endpoint(
        state,
        id,
        sealed,
        headers,
        body,
        Endpoint::ImagesGenerations,
    )
    .await
}

pub(super) async fn audio_speech(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    buffered_native_endpoint(state, id, sealed, headers, body, Endpoint::AudioSpeech).await
}

pub(super) async fn audio_transcriptions(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    buffered_native_endpoint(
        state,
        id,
        sealed,
        headers,
        body,
        Endpoint::AudioTranscriptions,
    )
    .await
}

async fn buffered_native_endpoint(
    state: AppState,
    request_id: String,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
    endpoint: Endpoint,
) -> Response {
    if !headers.contains_key(axum::http::header::AUTHORIZATION) {
        let mut response = error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "inference bearer token required",
        );
        response.headers_mut().insert(
            axum::http::header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer"),
        );
        return discard_before_reply(&headers, body, super::MAX_REQUEST_BODY_BYTES, response).await;
    }
    // Decide before parsing or admission. Bounded discard preserves the JSON refusal.
    if has_e2ee_headers(&headers)
        || headers
            .keys()
            .any(|key| key.as_str().starts_with("x-e2ee-"))
    {
        return discard_before_reply(
            &headers,
            body,
            super::MAX_REQUEST_BODY_BYTES,
            error_response(
                StatusCode::BAD_REQUEST,
                "e2ee_unsupported_endpoint",
                format!("E2EE is not supported on {}", endpoint.path()),
            ),
        )
        .await;
    }
    use crate::middleware::media::{IMAGE_EDIT, TRANSCRIPTION};
    let media = match endpoint {
        Endpoint::AudioTranscriptions => Some(&TRANSCRIPTION),
        Endpoint::ImagesEdits => Some(&IMAGE_EDIT),
        _ => None,
    };
    if media.is_none() && headers.contains_key(crate::aci::types::MULTIPART_PROVIDER_HEADER) {
        return reject_json_provider_header(&headers, body).await;
    }
    let (received_body, parsed, form, upload_permit) = if let Some(spec) = media {
        let provider = match multipart_provider(&headers) {
            Ok(value) => value,
            Err(message) => {
                return discard_before_reply(
                    &headers,
                    body,
                    spec.max_body_bytes,
                    error_response(StatusCode::BAD_REQUEST, "invalid_request_error", message),
                )
                .await;
            }
        };
        let upload = async {
            let (bytes, permit) =
                crate::middleware::media::read_upload(&headers, body, spec).await?;
            let content_type = header_str(&headers, "content-type").unwrap_or("");
            let (params, form) = if endpoint == Endpoint::AudioTranscriptions {
                crate::middleware::audio::parse(bytes.clone(), content_type).await?
            } else {
                crate::middleware::image_edits::parse(bytes.clone(), content_type).await?
            };
            Ok::<_, crate::middleware::media::MediaError>((bytes, permit, params, form))
        }
        .await;
        let (bytes, permit, mut params, form) = match upload {
            Ok(upload) => upload,
            Err(err) => {
                if endpoint == Endpoint::AudioTranscriptions {
                    state.service.record_audio_failure("upload_rejection");
                }
                return err.into_response();
            }
        };
        if let Some(provider) = provider {
            params["provider"] = provider;
        }
        (bytes, params, Some(form), Some(permit))
    } else {
        let bytes = match read_json_body(&headers, body, Surface::Openai, &request_id).await {
            Ok(bytes) => bytes,
            Err(response) => return *response,
        };
        let parsed = match serde_json::from_slice::<Value>(&bytes) {
            Ok(parsed) => parsed,
            Err(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid JSON request body",
                )
            }
        };
        (bytes, parsed, None, None)
    };
    let mut input = match completion_input(
        &state,
        &headers,
        received_body,
        parsed,
        endpoint,
        None,
        request_id,
        sealed,
    ) {
        Ok(input) => input,
        Err(response) => return *response,
    };
    input.form = form;
    input.upload_permit = upload_permit;
    if state.middleware.is_some() {
        return dispatch_completion(state, input, true).await;
    }
    match crate::middleware::validate_buffered(endpoint, &input.params) {
        Ok(Some(params)) => input.params = params,
        Ok(None) => {}
        Err(err) => return err.into_response(),
    }
    // Uploads and invalid requests do not reserve generation capacity.
    // Middleware admission happens after its control-plane consult instead.
    let permit = match crate::middleware::admission::try_acquire(endpoint) {
        Ok(permit) => permit,
        Err(_) => {
            if endpoint == Endpoint::AudioTranscriptions {
                state.service.record_audio_failure("admission_rejection");
            }
            return crate::middleware::admission::capacity_response();
        }
    };
    let response = dispatch_completion(state, input, true).await;
    crate::middleware::admission::hold_permit(response, permit)
}

// The carrier is consumed here. It is routing policy, never an upstream header.
fn multipart_provider(headers: &HeaderMap) -> Result<Option<Value>, String> {
    use crate::aci::types::{MAX_MULTIPART_PROVIDER_BYTES, MULTIPART_PROVIDER_HEADER};
    let mut values = headers.get_all(MULTIPART_PROVIDER_HEADER).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() || value.as_bytes().len() > MAX_MULTIPART_PROVIDER_BYTES {
        return Err("duplicate or oversized X-ACI-Provider".into());
    }
    let value = value
        .to_str()
        .map_err(|_| "X-ACI-Provider must contain only ASCII bytes")?;
    let provider: Value = serde_json::from_str(value).map_err(|_| "invalid X-ACI-Provider JSON")?;
    if !provider.is_object() {
        return Err("X-ACI-Provider must be an object".into());
    }
    aci_constraint(&json!({"provider":provider}))?;
    Ok(Some(provider))
}

#[derive(Debug, Default)]
struct AciConstraint {
    required: bool,
    session_ids: Vec<String>,
}

/// Parse the gateway-owned ACI routing constraints. The rest of `provider` is
/// still forwarded verbatim to the control plane for its own validation.
/// Malformed constraints are rejected rather than silently downgraded.
fn aci_constraint(parsed: &Value) -> Result<AciConstraint, String> {
    let Some(provider) = parsed.get("provider") else {
        return Ok(AciConstraint::default());
    };
    if provider.is_null() {
        return Ok(AciConstraint::default());
    }
    let Some(block) = provider.as_object() else {
        return Err("invalid 'provider' routing block: expected an object".to_string());
    };

    let explicitly_verified = match block.get(PROVIDER_ACI_VERIFIED) {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err("invalid 'provider.aci_verified': expected a boolean".to_string()),
    };

    let mut session_ids = Vec::new();
    let mut seen_session_ids = HashSet::new();
    if let Some(value) = block.get(PROVIDER_ACI_SESSION_IDS) {
        let Some(values) = value.as_array() else {
            return Err("invalid 'provider.aci_session_ids': expected an array".to_string());
        };
        if values.is_empty() {
            return Err("invalid 'provider.aci_session_ids': must not be empty".to_string());
        }
        for value in values {
            // §5.3: ids are bare 64-hex (§8). A malformed id is a 400 —
            // treating it as a membership miss would misreport a client bug
            // as `session_not_accepted`.
            let Some(id) = value.as_str().filter(|id| {
                id.len() == 64
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }) else {
                return Err(
                    "invalid 'provider.aci_session_ids': expected 64-hex session ids".to_string(),
                );
            };
            if seen_session_ids.insert(id) {
                session_ids.push(id.to_string());
            }
        }
    }

    // §5.3: an unknown `aci_`-prefixed member is rejected, never ignored —
    // silently dropping one would let a client believe it constrained serving
    // when it did not.
    if let Some(unknown) = block.keys().find(|name| {
        name.starts_with("aci_")
            && !matches!(
                name.as_str(),
                PROVIDER_ACI_VERIFIED | PROVIDER_ACI_SESSION_IDS
            )
    }) {
        return Err(format!(
            "unknown ACI serving constraint: provider.{unknown}"
        ));
    }

    if explicitly_verified == Some(false) && !session_ids.is_empty() {
        return Err(
            "invalid provider constraint: 'aci_session_ids' requires 'aci_verified'".to_string(),
        );
    }

    Ok(AciConstraint {
        required: explicitly_verified.unwrap_or(false) || !session_ids.is_empty(),
        session_ids,
    })
}

/// Remove gateway-only ACI controls before direct upstream forwarding. The
/// middleware path already shapes a fresh provider request, so it keeps the
/// original block for the control-plane consult.
fn strip_aci_constraint(mut parsed: Value) -> (Value, bool) {
    let Some(provider) = parsed.get_mut("provider").and_then(Value::as_object_mut) else {
        return (parsed, false);
    };
    let changed = provider.remove(PROVIDER_ACI_VERIFIED).is_some()
        | provider.remove(PROVIDER_ACI_SESSION_IDS).is_some();
    if changed && provider.is_empty() {
        let _ = parsed
            .as_object_mut()
            .and_then(|root| root.remove("provider"));
    }
    (parsed, changed)
}

/// The 413 an oversize inference body earns: the surface's error envelope, in
/// place of the extractor's bare connection reset. Only the Anthropic envelope
/// shape has a `request_id` field; the OpenAI envelope deliberately matches the
/// upstream wire shape and carries none.
fn body_too_large_response(
    surface: crate::middleware::errors::Surface,
    request_id: &str,
) -> Response {
    let body = crate::middleware::errors::envelope_bytes(
        surface,
        crate::middleware::errors::error_type(surface, 413),
        &format!(
            "request body exceeds the {} MiB limit",
            super::MAX_REQUEST_BODY_BYTES / (1024 * 1024)
        ),
        Some(request_id),
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert(
        axum::http::header::CONNECTION,
        HeaderValue::from_static("close"),
    );
    (StatusCode::PAYLOAD_TOO_LARGE, headers, body).into_response()
}

pub(super) async fn openai_completion_endpoint(
    state: AppState,
    request_id: String,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
    endpoint_path: &'static str,
    force_buffered: bool,
) -> Response {
    // The surface exists before the body is read so an oversize body is
    // refused with a proper envelope rather than the extractor-level 413 (an
    // unread upload hyper turns into a connection reset).
    let surface = if endpoint_path == MESSAGES_PATH {
        Surface::Anthropic
    } else {
        Surface::Openai
    };
    if headers.contains_key(crate::aci::types::MULTIPART_PROVIDER_HEADER) {
        return reject_json_provider_header(&headers, body).await;
    }
    let body = match read_json_body(&headers, body, surface, &request_id).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let e2ee_parts = match e2ee_request_parts(&headers) {
        Ok(parts) => parts,
        Err(err) => return e2ee_error_response(err),
    };
    // `supported_e2ee_versions` advertises client-facing E2EE extensions (ACI
    // §6). The inherited dstack-vllm-proxy path predates it and is identified
    // by `x-signing-algo`, so this check does not apply to it.
    // A missing version is left to the v2 parser so it returns the precise
    // `e2ee_header_missing` error.
    if headers.get("x-signing-algo").is_none()
        && e2ee_parts
            .as_ref()
            .and_then(|parts| parts.version)
            .is_some_and(|requested| {
                !state
                    .service
                    .supported_e2ee_versions()
                    .iter()
                    .any(|advertised| advertised == requested)
            })
    {
        return unsupported_e2ee_response();
    }

    let (service_body, e2ee) = match e2ee_parts {
        Some(parts) => {
            match state
                .service
                .prepare_e2ee_v2_request(parts, body.as_ref(), endpoint_path)
            {
                Ok(prepared) => (Bytes::from(prepared.decrypted_body), Some(prepared.context)),
                Err(err) => return e2ee_error_response(err),
            }
        }
        None => (body, None),
    };

    // Surface obviously-broken bodies early; we still hash exactly
    // the bytes visible after TLS / E2EE termination.
    let parsed = match serde_json::from_slice::<Value>(&service_body) {
        Ok(value) => value,
        Err(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid JSON request body",
            )
        }
    };
    let (parsed, normalized) = strip_empty_tool_calls(parsed);

    let endpoint = match endpoint_path {
        COMPLETIONS_PATH => Endpoint::Complete,
        EMBEDDINGS_PATH => Endpoint::Embed,
        MESSAGES_PATH => Endpoint::Messages,
        RESPONSES_PATH => Endpoint::CreateModelResponse,
        SYSTEMONE_PATH => Endpoint::SystemOne,
        CHAT_COMPLETIONS_PATH => Endpoint::ChatComplete,
        _ => return error_response(StatusCode::NOT_FOUND, "not_found", "unknown endpoint"),
    };
    let mut input = match completion_input(
        &state,
        &headers,
        service_body,
        parsed,
        endpoint,
        e2ee,
        request_id,
        sealed,
    ) {
        Ok(input) => input,
        Err(response) => return *response,
    };
    input.stream = !force_buffered
        && input
            .params
            .get("stream")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    dispatch_completion(state, input, normalized).await
}

async fn reject_json_provider_header(headers: &HeaderMap, body: Body) -> Response {
    discard_before_reply(
        headers,
        body,
        super::MAX_REQUEST_BODY_BYTES,
        error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "X-ACI-Provider is only supported on multipart media requests",
        ),
    )
    .await
}

async fn read_json_body(
    headers: &HeaderMap,
    body: Body,
    surface: Surface,
    request_id: &str,
) -> Result<Bytes, Box<Response>> {
    // Reject on a declared length before reading anything; this is the common
    // case (a client that sets content-length) and avoids buffering the body.
    if let Some(declared) =
        header_str(headers, "content-length").and_then(|value| value.parse::<usize>().ok())
    {
        if declared > super::MAX_REQUEST_BODY_BYTES {
            return Err(Box::new(body_too_large_response(surface, request_id)));
        }
    }
    let body = match axum::body::to_bytes(body, super::MAX_REQUEST_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(err) => {
            // `to_bytes` fails either because the body ran past the limit or
            // because the transport broke mid-read. Only the former is a 413;
            // the response is written without draining the rest of the upload,
            // so a client still sending may still see a reset after the 413
            // headers — the content-length check above catches the usual case.
            // The limit error can sit at any depth of the wrapper chain, so
            // walk the whole chain rather than trusting one `source()` level.
            let mut source = std::error::Error::source(&err);
            while let Some(current) = source {
                if current.is::<http_body_util::LengthLimitError>() {
                    return Err(Box::new(body_too_large_response(surface, request_id)));
                }
                source = current.source();
            }
            return Err(Box::new(error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "could not read request body",
            )));
        }
    };
    Ok(body)
}

#[allow(clippy::too_many_arguments)]
fn completion_input(
    state: &AppState,
    headers: &HeaderMap,
    received_body: Bytes,
    parsed: Value,
    endpoint: Endpoint,
    e2ee: Option<E2eeRequestContext>,
    request_id: String,
    sealed: SealedExtension,
) -> Result<CompletionInput, Box<Response>> {
    // OHTTP E2EE §5.1: the relay's `E2EE-Model` names the model this
    // endpoint routes and bills on.
    let SealedRequest { seen, relay } = sealed.map(|Extension(sealed)| sealed).unwrap_or_default();
    if let Some(relay) = &relay {
        let model = parsed.get("model").and_then(Value::as_str);
        if !model.is_some_and(|model| relay.declares_model(model)) {
            return Err(Box::new(error_response(
                StatusCode::BAD_REQUEST,
                "e2ee_relay_header_mismatch",
                match model {
                    Some(_) => "E2EE-Model differs from the sealed request's model",
                    None => "the sealed request has no model",
                },
            )));
        }
        // A speech response carries no usage; the service counts the input.
        if endpoint == Endpoint::AudioSpeech {
            if let Some(usage) = crate::middleware::speech::usage(&parsed) {
                relay.record_request_usage(usage);
            }
        }
    }

    if headers.contains_key("x-upstream-verification") {
        return Err(Box::new(error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "X-Upstream-Verification is no longer supported; use provider.aci_verified",
        )));
    }

    let aci = match aci_constraint(&parsed) {
        Ok(constraint) => constraint,
        Err(message) => {
            return Err(Box::new(error_response(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                message,
            )))
        }
    };

    let requester = extract_bearer(headers)
        .as_deref()
        .map(ReceiptOwner::from_bearer);
    let user_model = e2ee
        .as_ref()
        .map(|ctx| ctx.request_model().to_string())
        .or_else(|| {
            parsed
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    // A request whose host cannot be resolved is TEE-only (§1.2 fail closed);
    // the component in front must forward the original `Host`.
    let tee_only = is_tee_only_request(state, headers);
    Ok(CompletionInput {
        form: None,
        upload_permit: None,
        endpoint,
        endpoint_path: endpoint.path(),
        surface: if endpoint == Endpoint::Messages {
            Surface::Anthropic
        } else {
            Surface::Openai
        },
        params: parsed,
        received_body,
        api_key_hash: extract_bearer(headers).as_deref().map(hash_api_key),
        requester,
        e2ee,
        aci_required: aci.required || tee_only,
        aci_session_ids: aci.session_ids,
        request_id,
        user_model,
        stream: false,
        tee_only,
        seen_request: seen,
        relay,
    })
}

async fn dispatch_completion(
    state: AppState,
    input: CompletionInput,
    normalized: bool,
) -> Response {
    if let Some(middleware) = state.middleware {
        return middleware.handle_completion(&state.service, input).await;
    }
    let (direct_params, aci_stripped) = strip_aci_constraint(input.params);
    let forwarded_body = if normalized || aci_stripped {
        match serde_json::to_vec(&direct_params) {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                tracing::error!(error = %e, "failed to serialize normalized request");
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "failed to serialize normalized request",
                );
            }
        }
    } else {
        None
    };
    drop(input.upload_permit);
    forward_to_backend(
        state.service,
        BackendForwardInput {
            form: input.form,
            context: GatewayRequestContext {
                request_id: input.request_id,
                user_model: input.user_model,
                target_route_id: None,
                user_tier: None,
                first_pass_user_tier: None,
                cache_salt: None,
            },
            endpoint_path: input.endpoint_path,
            received_body: input.received_body,
            forwarded_body,
            aci_required: input.aci_required,
            aci_session_ids: input.aci_session_ids,
            requester: input.requester,
            e2ee: input.e2ee,
            stream: input.stream,
        },
    )
    .await
}

pub(super) async fn completions(
    State(state): State<AppState>,
    Extension(RequestId(id)): Extension<RequestId>,
    sealed: SealedExtension,
    headers: HeaderMap,
    body: Body,
) -> Response {
    openai_completion_endpoint(state, id, sealed, headers, body, COMPLETIONS_PATH, false).await
}

/// Canonical ACI receipt — the §7.2 receipt document. `id` accepts the
/// gateway `receipt_id` (preferred; on the `x-receipt-id` header) or the
/// upstream `chat_id`.
pub(super) async fn aci_receipt(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let Some(receipt) = state
        .service
        .get_receipt_by_receipt_id(&id)
        .or_else(|| state.service.get_receipt_by_chat_id(&id))
    else {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "receipt id (receipt_id or chat_id) not found or expired",
        );
    };
    if let Some(resp) = enforce_owner(&state, &headers, &receipt.receipt_id) {
        return resp;
    }
    // The §7.2 receipt document, served as its stored bytes (any encoding
    // of the same document verifies; ours is the JCS form).
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        receipt.document.clone(),
    )
        .into_response()
}

/// List the attested TEE channels (one per upstream endpoint), optionally
/// filtered by `?upstream_name=` (the operator's upstream config name) and/or
/// `?model=`.
///
/// Sessions are per-TEE-channel, not per-model, so a `?model=` filter is
/// resolved to the upstream(s) that serve that model (via the upstream config)
/// and then matched on `upstream_name`. A name no upstream is configured with
/// may be a control-plane alias, so it is looked up in the catalog first.
///
/// Intentionally unauthenticated (like [`attested_session`]): a session record
/// is a transparency artifact carrying only verification material — upstream
/// name, endpoint, the verified identity (e.g. signing address), channel bindings,
/// claims, and an evidence digest. It holds no request or response content. The
/// list response carries only the evidence **digest**, not the full evidence
/// `data` bundle: fetch a single session by id (`/v1/aci/sessions/{session_id}`) for the
/// bytes. This keeps any larger/raw evidence payload off the broad listing.
pub(super) async fn aci_list_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<SessionListQuery>,
) -> Response {
    let mut model = q.model;
    if let (Some(name), Some(config), Some(middleware)) = (
        model.as_deref(),
        state.upstream_config.as_ref(),
        state.middleware.as_deref(),
    ) {
        if !config.configures_model(name) {
            match catalog_served_model(&state, middleware, &headers, name).await {
                Ok(Some(served)) => model = Some(served),
                Ok(None) => {}
                Err(response) => return response,
            }
        }
    }
    let requests = state
        .upstream_config
        .as_ref()
        .map(|config| {
            config.current_verification_requests(
                model.as_deref(),
                q.upstream_name.as_deref(),
                state.middleware.is_some(),
            )
        })
        .unwrap_or_default();
    let sessions = match state.service.list_current_sessions(&requests) {
        Ok(sessions) => sessions,
        Err(err) => {
            tracing::error!(error = %err, "failed to list attested sessions");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "failed to list attested sessions",
            );
        }
    };
    // List entries add a `session_id` member for lookup and keep the digest as
    // the integrity anchor while dropping the raw evidence `data` (§8.1). Only
    // the full record's served bytes hash to the session id.
    let sessions: Vec<Value> = sessions
        .iter()
        .map(|s| {
            // The sealed bytes parsed when the store adopted them, so this
            // cannot fail; parse them rather than re-serializing the struct.
            let mut value: Value =
                serde_json::from_slice(s.bytes()).expect("sealed session bytes are valid JSON");
            if let Some(obj) = value.as_object_mut() {
                obj.insert(
                    "session_id".to_string(),
                    Value::String(s.session_id().to_string()),
                );
                if let Some(evidence) = obj.get_mut("evidence").and_then(Value::as_object_mut) {
                    evidence.remove("data");
                }
            }
            value
        })
        .collect();
    Json(json!({
        "api_version": "aci/1",
        "sessions": sessions,
    }))
    .into_response()
}

pub(super) async fn receipt_by_chat_id(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<SignatureQuery>,
) -> Response {
    let Some(receipt) = state
        .service
        .get_receipt_by_chat_id(&id)
        .or_else(|| state.service.get_receipt_by_receipt_id(&id))
    else {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "receipt id (chat_id or receipt_id) not found or expired",
        );
    };
    if let Some(resp) = enforce_owner(&state, &headers, &receipt.receipt_id) {
        return resp;
    }
    match state
        .service
        .legacy_signature_for_receipt(&receipt, q.signing_algo.as_deref())
    {
        Ok(sig) => Json(json!({
            "api_version": "aci/1",
            "text": sig.text,
            "signature": sig.signature,
            "signing_address": sig.signing_address,
            "signing_algo": sig.signing_algo,
            "receipt": receipt.document_json().unwrap_or(serde_json::Value::Null),
        }))
        .into_response(),
        Err(other) => internal_error_response(other),
    }
}

/// Serve one attested session as its **exact sealed bytes** (§8): the client
/// recomputes `sha256:` over the body and compares it to the id a receipt
/// cited. `{session_id}` is the id exactly as receipts cite it
/// (`bare 64-hex`), so the value from a receipt pastes straight in.
pub(super) async fn attested_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Response {
    let Some(session) = state.service.get_attested_session(&session_id) else {
        return error_response(
            StatusCode::NOT_FOUND,
            "not_found",
            "attested session not found or expired",
        );
    };
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        session.bytes().to_vec(),
    )
        .into_response()
}
