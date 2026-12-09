use super::*;

pub fn router(state: Arc<ProxyState>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/models", get(models))
        .route("/v1/usage", get(usage))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/messages", post(messages))
        .route("/v1/messages/count_tokens", post(count_tokens))
        .route("/v1/responses", post(responses))
        .route("/v1/responses/compact", post(responses_compact))
        .route("/v1/systemone", post(systemone))
        .route(Surface::Embeddings.path(), post(embeddings))
        .route(Surface::Images.path(), post(images))
        .route(
            Surface::AudioTranscriptions.path(),
            post(audio_transcriptions),
        )
        .route(Surface::Speech.path(), post(speech))
        .route(Surface::Rerank.path(), post(rerank))
        .route(Surface::ImageEdits.path(), post(image_edits))
        .fallback(not_found)
        .with_state(state)
}

/// Router used while the backend is draining. It authenticates the caller
/// before returning a retryable response, but never reads or forwards a body.
pub fn draining_router(state: Arc<ProxyState>) -> Router {
    Router::new().fallback(draining).with_state(state)
}

async fn draining(State(state): State<Arc<ProxyState>>, headers: HeaderMap, uri: Uri) -> Response {
    let path = uri.path();
    let surface = match path {
        "/v1/messages" | "/v1/messages/count_tokens" => Surface::Messages,
        "/v1/responses" | "/v1/responses/compact" => Surface::Responses,
        "/v1/systemone" => Surface::SystemOne,
        "/v1/images/generations" => Surface::Images,
        "/v1/audio/transcriptions" => Surface::AudioTranscriptions,
        "/v1/audio/speech" => Surface::Speech,
        "/v1/rerank" => Surface::Rerank,
        "/v1/images/edits" => Surface::ImageEdits,
        _ => Surface::ChatCompletions,
    };
    if let Err(rejection) = state.authorize(&headers, path) {
        return rejection.response(surface);
    }
    Rejection::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "shutdown_in_progress",
        "The Local API is restarting; retry shortly",
    )
    .retry_after(Some(SHUTDOWN_RETRY_SECS))
    .response(surface)
}

async fn health(State(state): State<Arc<ProxyState>>) -> Response {
    let session = state.session();
    let models = session
        .catalog
        .as_ref()
        .map_or(0, |catalog| catalog.models.len());
    Json(json!({ "status": "ok", "verified": session.verified, "models": models })).into_response()
}

pub(super) async fn models(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    let surface = Surface::ChatCompletions;
    let auth = match state.authorize(&headers, "/v1/models") {
        Ok(auth) => auth,
        Err(rejection) => return rejection.response(surface),
    };
    if state.draining() {
        return Rejection::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutdown_in_progress",
            "The Local API is restarting; retry shortly",
        )
        .retry_after(Some(SHUTDOWN_RETRY_SECS))
        .response(surface);
    }
    state.verification_settled().await;
    let session = state.session();
    match (session.verified, session.catalog) {
        (true, Some(catalog)) => {
            let catalog = Agent::from_id(&auth.agent)
                .map(|agent| agent.catalog(&catalog))
                .unwrap_or(catalog);
            Json(catalog.openai_list()).into_response()
        }
        _ => Rejection::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_not_verified",
            "The verified model list is not available until verification succeeds",
        )
        .retry_after(
            session
                .session_id
                .is_some()
                .then_some(VERIFICATION_RETRY_SECS),
        )
        .response(surface),
    }
}

async fn usage(State(state): State<Arc<ProxyState>>, headers: HeaderMap, uri: Uri) -> Response {
    let surface = Surface::ChatCompletions;
    let path = "/v1/usage";
    if let Err(rejection) = state.authorize(&headers, path) {
        return rejection.response(surface);
    }
    if state.draining() {
        return Rejection::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "shutdown_in_progress",
            "The Local API is restarting; retry shortly",
        )
        .retry_after(Some(SHUTDOWN_RETRY_SECS))
        .response(surface);
    }
    state.verification_settled().await;
    let auth = match state.authorize(&headers, path) {
        Ok(auth) => auth,
        Err(rejection) => return rejection.response(surface),
    };
    let delivery = read(&state.gate).clone();
    let lease = match state.verified_session() {
        Ok(lease) => lease,
        Err(rejection) => return rejection.response(surface),
    };
    let key = match state.current_key(&auth) {
        Ok(key) => key,
        Err(rejection) => return rejection.response(surface),
    };
    let target = uri
        .path_and_query()
        .cloned()
        .unwrap_or_else(|| PathAndQuery::from_static(path));
    let Ok(request) = Request::get(target)
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .body(Body::empty())
    else {
        return error_response(
            surface,
            StatusCode::BAD_GATEWAY,
            "invalid_upstream_request",
            "Cannot build the usage request",
        );
    };

    // As with catalog reads, no attribution is needed for the verifier.
    match call_verified(lease.service, request, None, &delivery).await {
        Ok(response) => response.map(|body| deliver_body(body, delivery, || None)),
        Err(rejection) => rejection.response(surface),
    }
}

async fn chat_completions(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::ChatCompletions,
        "/v1/chat/completions",
    )
    .await
}

async fn messages(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(state, headers, uri, body, Surface::Messages, "/v1/messages").await
}

async fn responses(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::Responses,
        "/v1/responses",
    )
    .await
}

/// Helper endpoints belong to their surface and are gated exactly like
/// inference: agent scope, verified session, and a model present in the
/// catalog (both protocols require `model`).
async fn count_tokens(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::Messages,
        "/v1/messages/count_tokens",
    )
    .await
}

async fn responses_compact(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::Responses,
        "/v1/responses/compact",
    )
    .await
}

async fn systemone(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::SystemOne,
        "/v1/systemone",
    )
    .await
}

async fn images(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::Images,
        Surface::Images.path(),
    )
    .await
}

async fn embeddings(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::Embeddings,
        Surface::Embeddings.path(),
    )
    .await
}

async fn audio_transcriptions(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::AudioTranscriptions,
        Surface::AudioTranscriptions.path(),
    )
    .await
}

async fn speech(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::Speech,
        Surface::Speech.path(),
    )
    .await
}

async fn rerank(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::Rerank,
        Surface::Rerank.path(),
    )
    .await
}

async fn image_edits(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Response {
    relay(
        state,
        headers,
        uri,
        body,
        Surface::ImageEdits,
        Surface::ImageEdits.path(),
    )
    .await
}

async fn not_found() -> Response {
    error_response(
        Surface::ChatCompletions,
        StatusCode::NOT_FOUND,
        "not_found",
        &format!(
            "{PRODUCT_NAME} serves /v1/models, /v1/usage, /v1/chat/completions, /v1/messages, /v1/messages/count_tokens, /v1/responses, /v1/responses/compact, /v1/systemone, {}, {}, {}, {}, {}, and {}",
            Surface::Embeddings.path(),
            Surface::Images.path(),
            Surface::AudioTranscriptions.path(),
            Surface::Speech.path(),
            Surface::Rerank.path(),
            Surface::ImageEdits.path()
        ),
    )
}
