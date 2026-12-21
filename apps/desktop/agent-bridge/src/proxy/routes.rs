use super::*;

pub fn router(state: Arc<ProxyState>) -> Router {
    let mut router = Router::new()
        .route("/health", get(health))
        .route("/v1/models", get(models))
        .route("/v1/usage", get(usage));
    for &(path, surface) in Surface::ROUTES {
        router = router.route(
            path,
            post(move |State(state), headers, uri, body| {
                relay(state, headers, uri, body, surface, path)
            }),
        );
    }
    router.fallback(not_found).with_state(state)
}

/// Router used while the backend is draining. It authenticates the caller
/// before returning a retryable response, but never reads or forwards a body.
pub fn draining_router(state: Arc<ProxyState>) -> Router {
    Router::new().fallback(draining).with_state(state)
}

async fn draining(State(state): State<Arc<ProxyState>>, headers: HeaderMap, uri: Uri) -> Response {
    let path = uri.path();
    let surface = Surface::for_path(path).unwrap_or(Surface::ChatCompletions);
    if let Err(rejection) = state.authorize(&headers, path) {
        return rejection.response(surface);
    }
    Rejection::shutdown().response(surface)
}

async fn health(State(state): State<Arc<ProxyState>>) -> Response {
    let session = state.session_snapshot();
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
        return Rejection::shutdown().response(surface);
    }
    state.verification_settled().await;
    let session = state.session_snapshot();
    match (session.verified, &session.catalog) {
        (true, Some(catalog)) => {
            let agent = Agent::from_id(&auth.agent).ok();
            Json(
                catalog.openai_list_for(|model| {
                    agent.is_none_or(|agent| agent.can_use(catalog, model))
                }),
            )
            .into_response()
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
        return Rejection::shutdown().response(surface);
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
        Ok(response) => response.map(|body| deliver_body(body, delivery, None)),
        Err(rejection) => rejection.response(surface),
    }
}

async fn not_found() -> Response {
    let mut message = format!("{PRODUCT_NAME} serves /v1/models, /v1/usage");
    for (index, (path, _)) in Surface::ROUTES.iter().enumerate() {
        message.push_str(if index + 1 == Surface::ROUTES.len() {
            ", and "
        } else {
            ", "
        });
        message.push_str(path);
    }
    error_response(
        Surface::ChatCompletions,
        StatusCode::NOT_FOUND,
        "not_found",
        &message,
    )
}
