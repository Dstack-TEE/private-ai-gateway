use super::*;
use crate::tokens::LOCAL_TOOLS_AGENT;

struct HttpService {
    base_url: String,
    client: reqwest::Client,
}

impl VerifiedService for HttpService {
    fn call(
        self: Arc<Self>,
        request: Request<Body>,
        _context: Option<ForwardContext>,
    ) -> VerifiedResponse {
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let bytes = to_bytes(body, MAX_BODY_BYTES).await.unwrap();
            let mut upstream = self
                .client
                .request(parts.method, format!("{}{}", self.base_url, parts.uri));
            for (name, value) in &parts.headers {
                upstream = upstream.header(name, value);
            }
            match upstream.body(bytes).send().await {
                Ok(response) => {
                    let status = response.status();
                    let headers = response.headers().clone();
                    let mut builder = Response::builder().status(status);
                    for (name, value) in headers {
                        if let Some(name) = name {
                            builder = builder.header(name, value);
                        }
                    }
                    builder
                        .body(Body::from_stream(response.bytes_stream()))
                        .unwrap()
                }
                Err(_) => Response::builder()
                    .status(StatusCode::BAD_GATEWAY)
                    .body(Body::empty())
                    .unwrap(),
            }
        })
    }
}

fn http_service(base_url: &str) -> Arc<dyn VerifiedService> {
    Arc::new(HttpService {
        base_url: base_url.to_string(),
        client: reqwest::Client::builder().no_proxy().build().unwrap(),
    })
}

async fn spawn(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

/// A stand-in verified upstream that echoes what it received.
async fn mock_upstream() -> String {
    let echo = |uri: Uri, headers: HeaderMap, body: Bytes| async move {
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string()
        };
        (
            [("x-receipt-id", "rcpt-1")],
            Json(json!({
                "authorization": header("authorization"),
                "x-api-key": header("x-api-key"),
                "anthropic-beta": header("anthropic-beta"),
                "x-aci-tag": header("x-aci-tag"),
                "proxy-connection": header("proxy-connection"),
                "accept-encoding": header("accept-encoding"),
                "content-type": header("content-type"),
                "x-aci-provider": header("x-aci-provider"),
                "path": uri.to_string(),
                "body": String::from_utf8_lossy(&body),
                "body_bytes": body.as_ref(),
            })),
        )
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(echo))
        .route("/v1/responses", post(echo))
        .route("/v1/messages/count_tokens", post(echo))
        .route("/v1/systemone", post(echo))
        .route("/v1/images/generations", post(echo))
        .route("/v1/audio/transcriptions", post(echo))
        .route("/v1/audio/speech", post(echo))
        .route("/v1/rerank", post(echo))
        .route("/v1/images/edits", post(echo))
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "data": [{ "id": "openai/gpt-oss-20b" }]
                }))
            }),
        );
    spawn(app).await
}

fn state() -> (Arc<ProxyState>, mpsc::Receiver<ProxyEvent>) {
    let (sender, receiver) = mpsc::channel(256);
    (
        ProxyState::new(sender, std::time::Duration::ZERO).unwrap(),
        receiver,
    )
}

fn tokens() -> TokenSet {
    let mut set = TokenSet::default();
    set.insert("codex-token".to_string(), "codex".to_string());
    set.insert("claude-token".to_string(), "claude-code".to_string());
    set.insert("opencode-token".to_string(), "opencode".to_string());
    set.insert(
        "local-tools-token".to_string(),
        LOCAL_TOOLS_AGENT.to_string(),
    );
    set
}

#[tokio::test]
async fn discovery_and_request_admission_keep_non_text_models_from_agents() {
    let (state, _events) = state();
    state.set_tokens(tokens());
    let catalog = Catalog::from_remote(
        &json!({"data": [
            {"id": "text", "output_modalities": ["text"]},
            {"id": "decisions", "output_modalities": ["decisions"]},
            {"id": "image", "output_modalities": ["image"]},
            {"id": "audio", "output_modalities": ["transcription"]}
        ]}),
        1,
    )
    .unwrap();
    state.publish(Session {
        verified: true,
        catalog: Some(catalog),
        ..Session::default()
    });
    for (token, expected) in [
        ("codex-token", &["text"][..]),
        ("claude-token", &["text"]),
        ("opencode-token", &["text"]),
        (
            "local-tools-token",
            &["audio", "decisions", "image", "text"],
        ),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let response = models(State(state.clone()), headers).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        let ids: Vec<_> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|model| model["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected, "{token}");
    }
    assert!(check_catalog(&state, Some("text"), Surface::Messages).is_ok());
    let error = check_catalog(&state, Some("decisions"), Surface::Messages).unwrap_err();
    assert_eq!(error.code, "model_endpoint_unavailable");
}

/// A request that arrives while a session is being verified waits for it.
/// Once the session has been unverified for longer than the wait, requests
/// are refused at once and told when to come back; a stopped session
/// refuses at once too.
#[tokio::test(start_paused = true)]
async fn requests_wait_out_a_brief_verification_only() {
    let wait = Duration::from_secs(30);
    let (sender, _events) = mpsc::channel(4);
    let state = ProxyState::new(sender, wait).unwrap();
    state.set_tokens(tokens());
    let request = |token: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        models(State(state.clone()), headers)
    };
    let pending = || Session {
        session_id: Some("session".into()),
        ..Session::default()
    };
    let refused_after = |response: Response, started: tokio::time::Instant| {
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        (
            started.elapsed(),
            response.headers().get(header::RETRY_AFTER).cloned(),
        )
    };

    let started = tokio::time::Instant::now();
    let stopped = refused_after(request("codex-token").await, started);
    assert_eq!(stopped, (Duration::ZERO, None));

    state.publish(pending());
    let waiting = tokio::spawn(request("codex-token"));
    let mut revoked = Box::pin(request("opencode-token"));
    assert!(futures_util::poll!(&mut revoked).is_pending());
    tokio::time::sleep(wait / 2).await;
    assert!(!waiting.is_finished());
    state.set_tokens(tokens().without("opencode"));
    state.publish(Session {
        verified: true,
        service: Some(http_service("http://127.0.0.1:1")),
        catalog: Some(Catalog::from_remote(&json!({"data": [{"id": "text"}]}), 1).unwrap()),
        ..pending()
    });
    assert_eq!(waiting.await.unwrap().status(), StatusCode::OK);
    assert_eq!(revoked.await.status(), StatusCode::UNAUTHORIZED);

    let retry = Some(HeaderValue::from(VERIFICATION_RETRY_SECS));
    state.publish(pending());
    let started = tokio::time::Instant::now();
    assert_eq!(
        refused_after(request("codex-token").await, started),
        (wait, retry.clone())
    );
    // A retry of the same outage republishes the session and waits no more.
    state.publish(pending());
    let started = tokio::time::Instant::now();
    assert_eq!(
        refused_after(request("codex-token").await, started),
        (Duration::ZERO, retry)
    );
}

async fn verified(state: &ProxyState, upstream: &str, generation: u64, epoch: u64) {
    state.publish(Session {
        generation,
        epoch,
        session_id: Some("test-session".to_string()),
        service: Some(http_service(upstream)),
        verified: false,
        catalog: None,
    });
    let catalog = state.fetch_catalog(generation, epoch).await.unwrap();
    state.publish(Session {
        generation,
        epoch,
        session_id: Some("test-session".to_string()),
        service: Some(http_service(upstream)),
        verified: true,
        catalog: Some(catalog),
    });
}

#[tokio::test]
async fn usage_requires_an_active_local_token_and_a_verified_session() {
    let (state, mut events) = state();
    state.set_tokens(tokens());
    let proxy = spawn(router(state)).await;
    let client = reqwest::Client::new();
    let url = format!("{proxy}/v1/usage");

    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = client
        .get(&url)
        .bearer_auth("inactive-token")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let response = client
        .get(&url)
        .bearer_auth("opencode-token")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "gateway_not_verified");
    assert!(matches!(
        events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn usage_relays_the_profile_key_query_and_upstream_response() {
    use std::sync::atomic::AtomicUsize;

    let cases = [
        (
            StatusCode::OK,
            "no-store",
            r#"{"mode":"quota_limited","isValid":true}"#,
        ),
        (
            StatusCode::UNAUTHORIZED,
            "private, no-store",
            r#"{"error":"key rejected"}"#,
        ),
    ];
    let query = "start_date=2026-01-01&timezone=US%2FPacific&limit=1&limit=2";
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = spawn(
        Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "text"}]})) }),
            )
            .route(
                "/v1/usage",
                get({
                    let calls = calls.clone();
                    move |uri: Uri, headers: HeaderMap| {
                        let index = calls.fetch_add(1, Ordering::SeqCst);
                        async move {
                            assert_eq!(uri.query(), Some(query));
                            assert_eq!(headers[header::AUTHORIZATION], "Bearer profile-test-key");
                            assert!(!headers.contains_key("x-api-key"));
                            let (status, cache_control, body) = cases[index];
                            (status, [(header::CACHE_CONTROL, cache_control)], body)
                        }
                    }
                }),
            ),
    )
    .await;
    let (state, mut events) = state();
    state.set_tokens(tokens());
    state.set_api_key(Some("profile-test-key".to_string()));
    verified(&state, &upstream, 1, 1).await;
    let proxy = spawn(router(state)).await;
    let client = reqwest::Client::new();
    let url = format!("{proxy}/v1/usage?{query}");

    for ((status, cache_control, body), token) in cases
        .into_iter()
        .zip(["opencode-token", "local-tools-token"])
    {
        let response = client
            .get(&url)
            .header("x-api-key", token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], cache_control);
        assert_eq!(response.bytes().await.unwrap().as_ref(), body.as_bytes());
    }
    assert_eq!(calls.load(Ordering::SeqCst), cases.len());
    assert!(matches!(
        events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn usage_stops_delivering_body_when_the_local_token_is_revoked() {
    let resume = Arc::new(tokio::sync::Notify::new());
    let upstream = spawn(
        Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "text"}]})) }),
            )
            .route(
                "/v1/usage",
                get({
                    let resume = resume.clone();
                    move || async move {
                        Body::from_stream(async_stream::stream! {
                            yield Ok::<_, std::io::Error>(Bytes::from_static(b"{"));
                            resume.notified().await;
                            yield Ok(Bytes::from_static(br#""isValid":true}"#));
                        })
                    }
                }),
            ),
    )
    .await;
    let (state, _events) = state();
    state.set_tokens(tokens());
    state.set_api_key(Some("profile-test-key".to_string()));
    verified(&state, &upstream, 1, 1).await;
    let proxy = spawn(router(state.clone())).await;
    let mut response = reqwest::Client::new()
        .get(format!("{proxy}/v1/usage"))
        .bearer_auth("opencode-token")
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.chunk().await.unwrap().unwrap(), "{");

    state.set_tokens(state.tokens().without("opencode"));
    resume.notify_one();

    let error = response.chunk().await.unwrap_err();
    assert!(error.is_decode() && !error.is_timeout(), "{error}");
}

/// A model the service added since the last read works on its first
/// request; a misspelled one costs a single read.
#[tokio::test]
async fn an_unknown_model_reads_the_catalog_again_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (state, _events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));
    let reads = Arc::new(AtomicUsize::new(0));
    state.set_catalog_refresher(Box::new({
        let (state, upstream, reads) = (state.clone(), upstream.clone(), reads.clone());
        move || {
            let (state, upstream, reads) = (state.clone(), upstream.clone(), reads.clone());
            Box::pin(async move {
                reads.fetch_add(1, Ordering::SeqCst);
                let catalog =
                    Catalog::from_remote(&json!({"data": [{"id": "new-model"}]}), 2).unwrap();
                state.publish(Session {
                    generation: 1,
                    epoch: 1,
                    session_id: Some("test-session".to_string()),
                    service: Some(http_service(&upstream)),
                    verified: true,
                    catalog: Some(catalog),
                });
            })
        }
    }));
    let proxy = spawn(router(state.clone())).await;
    let status = |model: &'static str| {
        let request = reqwest::Client::new()
            .post(format!("{proxy}/v1/chat/completions"))
            .bearer_auth("opencode-token")
            .json(&json!({ "model": model, "messages": [] }));
        async move { request.send().await.unwrap().status().as_u16() }
    };
    assert_eq!(status("new-model").await, 200);
    assert_eq!(status("misspelled").await, 404);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn embedding_catalog_is_loaded_once_and_refreshes_on_a_throttled_miss() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (state, _events) = state();
    state.set_tokens(tokens());
    state.set_api_key(Some("sk-real".into()));
    let reads = Arc::new(AtomicUsize::new(0));
    let upstream = spawn(
        Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "chat"}]})) }),
            )
            .route(
                EMBEDDING_MODELS_PATH,
                get({
                    let reads = reads.clone();
                    let state = Arc::downgrade(&state);
                    move || {
                        let read = reads.fetch_add(1, Ordering::SeqCst);
                        let state = state.upgrade().unwrap();
                        async move {
                            // A catalog read does not take an inference slot.
                            drop(
                                state
                                    .in_flight
                                    .clone()
                                    .try_acquire_many_owned(MAX_IN_FLIGHT as u32)
                                    .unwrap(),
                            );
                            if read == 0 {
                                Json(json!({"data": [{"id": "embed"}, {"id": "chat"}]}))
                            } else {
                                Json(json!({"data": [{"id": "embed"}, {"id": "new"}]}))
                            }
                        }
                    }
                }),
            )
            .route(
                Surface::Embeddings.path(),
                post(|| async { Json(json!({"data": []})) }),
            ),
    )
    .await;
    verified(&state, &upstream, 1, 1).await;
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();
    let send = |model: &str| {
        client
            .post(format!("{proxy}/v1/embeddings"))
            .bearer_auth("local-tools-token")
            .json(&json!({"model": model, "input": "text"}))
            .send()
    };
    for (model, expected) in [
        ("embed", StatusCode::OK),
        ("embed", StatusCode::OK),
        // An existing model that doesn't support embeddings never falls back.
        ("chat", StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(send(model).await.unwrap().status(), expected);
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let unknown = send("unknown").await.unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        unknown.json::<Value>().await.unwrap()["error"]["code"],
        MODEL_NOT_FOUND
    );
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    tokio::time::pause();
    tokio::time::advance(CATALOG_MISS_REFRESH).await;
    tokio::time::resume();
    assert_eq!(send("new").await.unwrap().status(), StatusCode::OK);
    assert_eq!(reads.load(Ordering::SeqCst), 2);

    // A new verification epoch starts with a lazy, empty cache.
    verified(&state, &upstream, 1, 2).await;
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert_eq!(send("new").await.unwrap().status(), StatusCode::OK);
    assert_eq!(reads.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn embedding_catalog_refetches_after_api_key_changes() {
    let (state, _events) = state();
    state.set_tokens(tokens());
    state.set_api_key(Some("first-key".into()));
    let catalog_auth = Arc::new(std::sync::Mutex::new(Vec::new()));
    let upstream = spawn(
        Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "chat"}]})) }),
            )
            .route(
                EMBEDDING_MODELS_PATH,
                get({
                    let catalog_auth = catalog_auth.clone();
                    move |headers: HeaderMap| {
                        let catalog_auth = catalog_auth.clone();
                        async move {
                            let auth = headers[header::AUTHORIZATION].to_str().unwrap();
                            catalog_auth.lock().unwrap().push(auth.to_string());
                            match auth {
                                "Bearer first-key" | "Bearer replacement-key" => {
                                    Json(json!({"data": [{"id": "embed"}]})).into_response()
                                }
                                _ => StatusCode::UNAUTHORIZED.into_response(),
                            }
                        }
                    }
                }),
            )
            .route(
                Surface::Embeddings.path(),
                post(|| async { Json(json!({"data": []})) }),
            ),
    )
    .await;
    verified(&state, &upstream, 1, 1).await;
    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();
    let status = || async {
        client
            .post(format!("{proxy}/v1/embeddings"))
            .bearer_auth("local-tools-token")
            .json(&json!({"model": "embed", "input": "text"}))
            .send()
            .await
            .unwrap()
            .status()
    };

    assert_eq!(status().await, StatusCode::OK);

    // Keep the verified session while changing the key. The cached model
    // would admit this same request if the catalog were not refetched.
    state.set_api_key(Some("rejected-key".into()));
    assert_eq!(status().await, StatusCode::UNAUTHORIZED);
    assert_eq!(status().await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        *catalog_auth.lock().unwrap(),
        ["Bearer first-key", "Bearer rejected-key"]
    );

    // A valid replacement key bypasses the cached error's retry throttle.
    state.set_api_key(Some("replacement-key".into()));
    assert_eq!(status().await, StatusCode::OK);
    assert_eq!(
        *catalog_auth.lock().unwrap(),
        [
            "Bearer first-key",
            "Bearer rejected-key",
            "Bearer replacement-key"
        ]
    );
}

struct CatalogFailure(StatusCode, Option<VerifierRefusal>);

impl VerifiedService for CatalogFailure {
    fn call(
        self: Arc<Self>,
        request: Request<Body>,
        _: Option<ForwardContext>,
    ) -> VerifiedResponse {
        Box::pin(async move {
            assert_eq!(request.method(), "GET");
            if request.uri().path() == "/v1/models" {
                return Json(json!({"data": [{"id": "chat"}]})).into_response();
            }
            assert_eq!(request.uri().path(), EMBEDDING_MODELS_PATH);
            let mut response = self.0.into_response();
            if let Some(refusal) = self.1 {
                response.extensions_mut().insert(refusal);
            }
            response
        })
    }
}

#[tokio::test]
async fn embedding_catalog_failures_keep_auth_and_verification_status() {
    for (status, refusal, code, retry) in [
        (StatusCode::NOT_FOUND, None, MODEL_NOT_FOUND, None),
        (StatusCode::UNAUTHORIZED, None, "service_key_rejected", None),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some(VerifierRefusal::NotSent),
            "gateway_not_verified",
            Some(VERIFICATION_RETRY_SECS),
        ),
    ] {
        let (state, _events) = state();
        state.set_tokens(tokens());
        state.set_api_key(Some("sk-real".into()));
        state.publish(Session {
            generation: 1,
            epoch: 1,
            service: Some(Arc::new(CatalogFailure(status, refusal))),
            ..Session::default()
        });
        let catalog = state.fetch_catalog(1, 1).await.unwrap();
        state.publish(Session {
            verified: true,
            catalog: Some(catalog),
            ..state.session()
        });
        let proxy = spawn(router(state.clone())).await;
        let client = reqwest::Client::new();
        let send = || {
            client
                .post(format!("{proxy}/v1/embeddings"))
                .bearer_auth("local-tools-token")
                .json(&json!({"model": "embed", "input": "text"}))
                .send()
        };
        let response = send().await.unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(
            response.headers().get(header::RETRY_AFTER),
            retry.map(HeaderValue::from).as_ref()
        );
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["code"],
            code
        );
    }
}

/// The service's 401 is about the key this proxy sent, not the agent's token.
#[tokio::test]
async fn a_rejected_service_key_is_reported_as_such() {
    let (state, _events) = state();
    state.set_tokens(tokens());
    let upstream = spawn(
        Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data": [{"id": "text"}]})) }),
            )
            .route(
                "/v1/chat/completions",
                post(|| async {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error": {"message": "Invalid API key provided"}})),
                    )
                }),
            ),
    )
    .await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-revoked".to_string()));
    let proxy = spawn(router(state.clone())).await;
    let response = reqwest::Client::new()
        .post(format!("{proxy}/v1/chat/completions"))
        .bearer_auth("opencode-token")
        .json(&json!({ "model": "text", "messages": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "service_key_rejected");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("the agent's token is fine"));
}

struct RefusingService;

impl VerifiedService for RefusingService {
    fn call(
        self: Arc<Self>,
        request: Request<Body>,
        _context: Option<ForwardContext>,
    ) -> VerifiedResponse {
        Box::pin(async move {
            if request.method() == "GET" {
                return Json(json!({"data": [{"id": "text"}]})).into_response();
            }
            let mut response =
                (StatusCode::BAD_GATEWAY, "upstream connection failed\n").into_response();
            response
                .extensions_mut()
                .insert(VerifierRefusal::Unreachable);
            response
        })
    }
}

/// What the verifier refuses in plain text reaches an agent in the error
/// format it parses, on either API.
#[tokio::test]
async fn a_verifier_refusal_reaches_agents_in_their_error_format() {
    let (state, _events) = state();
    state.set_tokens(tokens());
    let session = |catalog: Option<Catalog>| Session {
        generation: 1,
        epoch: 1,
        session_id: Some("test-session".to_string()),
        service: Some(Arc::new(RefusingService) as Arc<dyn VerifiedService>),
        verified: catalog.is_some(),
        catalog,
    };
    state.publish(session(None));
    let catalog = state.fetch_catalog(1, 1).await.unwrap();
    state.publish(session(Some(catalog)));
    state.set_api_key(Some("sk-real".to_string()));
    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();
    let openai: Value = client
        .post(format!("{proxy}/v1/chat/completions"))
        .bearer_auth("opencode-token")
        .json(&json!({ "model": "text", "messages": [] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(openai["error"]["code"], "upstream_unreachable");
    let anthropic = client
        .post(format!("{proxy}/v1/messages"))
        .bearer_auth("claude-token")
        .json(&json!({ "model": "text", "messages": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(anthropic.status().as_u16(), 502);
    let anthropic: Value = anthropic.json().await.unwrap();
    assert_eq!(anthropic["type"], "error");
    assert!(anthropic["error"]["message"]
        .as_str()
        .unwrap()
        .contains("could not reach the service"));
}

/// A restart ends most outages, and a restart replaces the service key.
/// A request that waited through it is sent with the new one.
#[tokio::test]
async fn a_request_that_waited_through_a_restart_is_sent() {
    let (sender, _events) = mpsc::channel(4);
    let state = ProxyState::new(sender, Duration::from_secs(10)).unwrap();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-before".to_string()));
    state.publish(Session {
        generation: 1,
        epoch: 2,
        session_id: Some("test-session".to_string()),
        ..Session::default()
    });
    let proxy = spawn(router(state.clone())).await;
    let waiting = tokio::spawn(
        reqwest::Client::new()
            .post(format!("{proxy}/v1/chat/completions"))
            .bearer_auth("opencode-token")
            .json(&json!({ "model": "openai/gpt-oss-20b", "messages": [] }))
            .send(),
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());
    state.set_api_key(None);
    state.set_api_key(Some("sk-after".to_string()));
    verified(&state, &upstream, 2, 1).await;
    let response = waiting.await.unwrap().unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let echoed: Value = response.json().await.unwrap();
    assert_eq!(echoed["authorization"], "Bearer sk-after");
}

#[test]
fn connection_named_headers_are_hop_by_hop() {
    let mut headers = HeaderMap::new();
    headers.insert(
        "connection",
        HeaderValue::from_static("close, X-Secret-Hop"),
    );
    headers.insert("x-secret-hop", HeaderValue::from_static("1"));
    let dropped = hop_by_hop_names(&headers);
    assert!(dropped.contains("x-secret-hop"));
    assert!(dropped.contains("proxy-connection"));
    assert!(dropped.contains("transfer-encoding"));
    assert!(!dropped.contains("anthropic-beta"));
}

#[test]
fn a_squatted_port_is_refused_before_anything_starts() {
    // Other tests in this binary spawn child processes. On macOS std marks a
    // new socket close-on-exec in a second call after creating it
    // (rust-lang/rust#24237), so a child spawned in between inherits the
    // squatter and keeps its port bound after it is dropped here. The rebind
    // assertion therefore runs in a process of its own.
    const CHILD: &str = "PAP_TEST_SQUATTED_PORT";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "proxy::tests::a_squatted_port_is_refused_before_anything_starts",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&output.stdout).contains("running 1 test"));
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let squatter = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = squatter.local_addr().unwrap();
    let error = bind_std(addr).unwrap_err();
    assert!(error.contains("Cannot listen"));
    drop(squatter);
    assert!(bind_std(addr).is_ok());
}

#[tokio::test]
async fn anonymous_wrong_and_cross_agent_tokens_are_refused() {
    let (state, mut events) = state();
    state.set_tokens(tokens());
    let proxy = spawn(router(state)).await;
    let client = reqwest::Client::new();
    let anonymous = client
        .post(format!("{proxy}/v1/chat/completions"))
        .json(&json!({ "model": "openai/gpt-oss-20b" }))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status().as_u16(), 401);
    assert!(anonymous.headers().contains_key("www-authenticate"));
    let body: Value = anonymous.json().await.unwrap();
    assert_eq!(body["error"]["code"], "unauthorized");
    assert_eq!(
        body["error"]["message"],
        format!("Missing API key. Use the Local API token shown in {PRODUCT_NAME}.")
    );
    let wrong = client
        .post(format!("{proxy}/v1/messages"))
        .header("x-api-key", "guess")
        .json(&json!({ "model": "openai/gpt-oss-20b" }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status().as_u16(), 401);
    let body: Value = wrong.json().await.unwrap();
    assert_eq!(body["type"], json!("error"));
    let anonymous_count = client
        .post(format!("{proxy}/v1/messages/count_tokens"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous_count.status().as_u16(), 401);
    for path in [
        "/v1/messages",
        "/v1/messages/count_tokens",
        "/v1/chat/completions",
    ] {
        let cross = client
            .post(format!("{proxy}{path}"))
            .bearer_auth("codex-token")
            .json(&json!({ "model": "openai/gpt-oss-20b" }))
            .send()
            .await
            .unwrap();
        assert_eq!(cross.status().as_u16(), 403, "{path}");
    }
    assert_eq!(events.recv().await.unwrap().status, 401);
}

#[tokio::test]
async fn requests_fail_closed_until_a_verified_session_with_a_catalog_and_key() {
    let (state, _events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();
    let send = |client: reqwest::Client, proxy: String| async move {
        client
            .post(format!("{proxy}/v1/chat/completions"))
            .bearer_auth("opencode-token")
            .json(&json!({ "model": "openai/gpt-oss-20b", "messages": [] }))
            .send()
            .await
            .unwrap()
    };
    assert_eq!(
        send(client.clone(), proxy.clone()).await.status().as_u16(),
        503
    );

    state.publish(Session {
        generation: 1,
        epoch: 1,
        session_id: Some("test-session".to_string()),
        service: Some(http_service(&upstream)),
        verified: true,
        catalog: None,
    });
    assert_eq!(
        send(client.clone(), proxy.clone()).await.status().as_u16(),
        503
    );

    verified(&state, &upstream, 1, 1).await;
    let response = send(client.clone(), proxy.clone()).await;
    assert_eq!(response.status().as_u16(), 503);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], json!("api_key_missing"));

    // A new epoch (identity update) or generation (restart) revokes the
    // session, and a fetch started under the old epoch is refused.
    state.set_api_key(Some("sk-real".to_string()));
    state.publish(Session {
        generation: 1,
        epoch: 2,
        session_id: Some("test-session".to_string()),
        service: Some(http_service(&upstream)),
        verified: false,
        catalog: None,
    });
    assert_eq!(
        send(client.clone(), proxy.clone()).await.status().as_u16(),
        503
    );
    assert!(
        state.fetch_catalog(1, 1).await.is_err(),
        "stale epoch refused"
    );
    assert!(state.fetch_catalog(1, 2).await.is_ok());
}

#[tokio::test]
async fn verified_catalog_models_are_forwarded_with_the_real_key() {
    let (state, mut events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));
    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();

    let unknown = client
        .post(format!("{proxy}/v1/chat/completions"))
        .bearer_auth("opencode-token")
        .json(&json!({ "model": "gpt-5", "messages": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status().as_u16(), 404);
    assert_eq!(events.recv().await.unwrap().model.as_deref(), Some("gpt-5"));

    let responses = client
        .post(format!("{proxy}/v1/responses"))
        .bearer_auth("codex-token")
        .json(&json!({ "model": "openai/gpt-oss-20b", "input": "hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(responses.status().as_u16(), 200);

    let forwarded = client
        .post(format!("{proxy}/v1/chat/completions"))
        .bearer_auth("opencode-token")
        .header("anthropic-beta", "keep-me")
        .header("x-aci-tag", "client-controlled")
        .header("proxy-connection", "keep-alive")
        .header("accept-encoding", "gzip")
        .json(&json!({ "model": "openai/gpt-oss-20b", "messages": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(forwarded.status().as_u16(), 200);
    assert_eq!(forwarded.headers()["x-receipt-id"], "rcpt-1");
    let echo: Value = forwarded.json().await.unwrap();
    assert_eq!(echo["authorization"], json!("Bearer sk-real"));
    assert_eq!(echo["x-api-key"], json!(""));
    assert_eq!(echo["anthropic-beta"], json!("keep-me"));
    assert_eq!(echo["x-aci-tag"], json!(""));
    assert_eq!(echo["proxy-connection"], json!(""));
    assert_eq!(echo["accept-encoding"], json!("identity"));

    let counted = client
        .post(format!("{proxy}/v1/messages/count_tokens"))
        .bearer_auth("claude-token")
        .json(&json!({ "model": "openai/gpt-oss-20b" }))
        .send()
        .await
        .unwrap();
    assert_eq!(counted.status().as_u16(), 200);
    let echo: Value = counted.json().await.unwrap();
    assert_eq!(echo["authorization"], json!("Bearer sk-real"));
}

#[tokio::test]
async fn systemone_is_local_tools_only_and_uses_catalog_membership() {
    let (state, _events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));

    let mut session = state.session();
    session.catalog.as_mut().unwrap().models[0]
        .remote
        .extra
        .insert("output_modalities".to_string(), json!(["decisions"]));
    state.publish(session);

    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();
    let body = r#"{"model":"openai/gpt-oss-20b","state":{"step":1},"questions":[]}"#;
    let response = client
        .post(format!("{proxy}/v1/systemone"))
        .bearer_auth("local-tools-token")
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let forwarded: Value = response.json().await.unwrap();
    assert_eq!(forwarded["authorization"], json!("Bearer sk-real"));
    assert_eq!(forwarded["path"], "/v1/systemone");
    assert_eq!(forwarded["body"], body);

    let mut session = state.session();
    session.catalog.as_mut().unwrap().models[0]
        .remote
        .extra
        .insert("output_modalities".to_string(), json!(["text"]));
    state.publish(session);
    let chat_model = client
        .post(format!("{proxy}/v1/systemone"))
        .bearer_auth("local-tools-token")
        .json(&json!({"model":"openai/gpt-oss-20b"}))
        .send()
        .await
        .unwrap();
    assert_eq!(chat_model.status(), StatusCode::BAD_REQUEST);
    let error: Value = chat_model.json().await.unwrap();
    assert_eq!(error["error"]["code"], "model_endpoint_unavailable");

    let coding_agent = client
        .post(format!("{proxy}/v1/systemone"))
        .bearer_auth("codex-token")
        .json(&json!({"model":"openai/gpt-oss-20b"}))
        .send()
        .await
        .unwrap();
    assert_eq!(coding_agent.status(), StatusCode::FORBIDDEN);
    let error: Value = coding_agent.json().await.unwrap();
    assert_eq!(error["error"]["code"], "forbidden");

    let unknown = client
        .post(format!("{proxy}/v1/systemone"))
        .bearer_auth("local-tools-token")
        .json(&json!({"model":"unknown/model","state":{},"questions":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    let error: Value = unknown.json().await.unwrap();
    assert_eq!(error["error"]["code"], "model_not_found");
}

#[tokio::test]
async fn images_are_local_tools_only_and_require_advertised_image_output() {
    let (state, mut events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));
    let mut session = state.session();
    let model = &mut session.catalog.as_mut().unwrap().models[0];
    model
        .remote
        .extra
        .insert("output_modalities".into(), json!(["image"]));
    state.publish(session);

    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();
    let body =
        r#"{"model":"openai/gpt-oss-20b", "prompt":"A quiet lake", "response_format":"b64_json"}"#;
    let response = client
        .post(format!("{proxy}/v1/images/generations?trace=true"))
        .bearer_auth("local-tools-token")
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-receipt-id"], "rcpt-1");
    let forwarded: Value = response.json().await.unwrap();
    assert_eq!(forwarded["authorization"], "Bearer sk-real");
    assert_eq!(forwarded["path"], "/v1/images/generations?trace=true");
    assert_eq!(forwarded["body"], body);
    let initial = events.recv().await.unwrap();
    let usage = events.recv().await.unwrap();
    assert_eq!(usage.request_id, initial.request_id);
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.output_tokens, None);
    assert_eq!(usage.cost_usd, None);

    for token in ["codex-token", "claude-token", "opencode-token"] {
        let response = client
            .post(format!("{proxy}/v1/images/generations"))
            .bearer_auth(token)
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let error: Value = response.json().await.unwrap();
        assert_eq!(error["error"]["code"], "forbidden");
    }
    for modalities in [Some(json!(["text"])), None] {
        let mut session = state.session();
        let extra = &mut session.catalog.as_mut().unwrap().models[0].remote.extra;
        if let Some(modalities) = modalities {
            extra.insert("output_modalities".into(), modalities);
        } else {
            extra.remove("output_modalities");
        }
        state.publish(session);
        let response = client
            .post(format!("{proxy}/v1/images/generations"))
            .bearer_auth("local-tools-token")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error: Value = response.json().await.unwrap();
        assert_eq!(error["error"]["code"], "model_endpoint_unavailable");
    }
    let unknown = client
        .post(format!("{proxy}/v1/images/generations"))
        .bearer_auth("local-tools-token")
        .json(&json!({"model":"unknown/model", "prompt":"A quiet lake"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    let error: Value = unknown.json().await.unwrap();
    assert_eq!(error["error"]["code"], "model_not_found");
}

#[tokio::test]
async fn speech_rerank_and_image_edit_routes_are_local_tools_only() {
    let (state, mut events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));
    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();
    let cases = [
        (
            "/v1/audio/speech",
            "speech",
            r#"{"model":"openai/gpt-oss-20b","input":"Hello","voice":"alloy"}"#,
            "application/json",
        ),
        (
            "/v1/rerank",
            "rerank",
            r#"{"model":"openai/gpt-oss-20b","query":"hello","documents":["hello"]}"#,
            "application/json",
        ),
        (
            "/v1/images/edits",
            "image",
            "--edit-boundary\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nopenai/gpt-oss-20b\r\n--edit-boundary--\r\n",
            "multipart/form-data; boundary=edit-boundary",
        ),
    ];
    for (path, modality, body, content_type) in cases {
        let mut session = state.session();
        let model = &mut session.catalog.as_mut().unwrap().models[0];
        model
            .remote
            .extra
            .insert("output_modalities".into(), json!([modality]));
        model
            .remote
            .extra
            .insert("supported_endpoints".into(), json!([path]));
        state.publish(session);
        for token in ["codex-token", "claude-token", "opencode-token"] {
            let response = client
                .post(format!("{proxy}{path}"))
                .bearer_auth(token)
                .header("content-type", content_type)
                .body(body)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path} / {token}");
        }
        let response = client
            .post(format!("{proxy}{path}"))
            .bearer_auth("local-tools-token")
            .header("content-type", content_type)
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()["x-receipt-id"], "rcpt-1");
        let forwarded: Value = response.json().await.unwrap();
        assert_eq!(forwarded["path"], path);
        assert_eq!(forwarded["authorization"], "Bearer sk-real");
        let _ = events.recv().await;
        let _ = events.recv().await;
    }
}

#[tokio::test]
async fn transcriptions_gate_tokens_and_models_and_preserve_multipart_bytes_and_carrier() {
    let (state, mut events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));
    let mut session = state.session();
    let model = &mut session.catalog.as_mut().unwrap().models[0];
    model
        .remote
        .extra
        .insert("output_modalities".into(), json!(["transcription"]));
    state.publish(session);
    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();
    // Put the binary file first to exercise draining before model extraction.
    let mut body = b"--audio-boundary\r\nContent-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF\x00\xff\x80\r\n".to_vec();
    body.extend_from_slice(b"--audio-boundary\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nopenai/gpt-oss-20b\r\n--audio-boundary--\r\n");
    let content_type = "multipart/form-data; boundary=\"audio-boundary\"";
    let carrier = r#"{"aci_verified":true,"aci_session_ids":["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]}"#;
    let response = client
        .post(format!("{proxy}/v1/audio/transcriptions?trace=true"))
        .bearer_auth("local-tools-token")
        .header("content-type", content_type)
        .header("x-aci-provider", carrier)
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-receipt-id"], "rcpt-1");
    let forwarded: Value = response.json().await.unwrap();
    assert_eq!(forwarded["path"], "/v1/audio/transcriptions?trace=true");
    assert_eq!(forwarded["authorization"], "Bearer sk-real");
    assert_eq!(forwarded["content-type"], content_type);
    assert_eq!(forwarded["x-aci-provider"], carrier);
    assert_eq!(forwarded["body_bytes"], json!(body));
    let initial = events.recv().await.unwrap();
    assert_eq!(initial.model.as_deref(), Some("openai/gpt-oss-20b"));
    assert!(initial.left_device);
    let _usage = events.recv().await.unwrap();

    let response = client
        .post(format!("{proxy}/v1/audio/transcriptions"))
        .bearer_auth("codex-token")
        .header("content-type", content_type)
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(!events.recv().await.unwrap().left_device);

    let mut session = state.session();
    session.catalog.as_mut().unwrap().models[0]
        .remote
        .extra
        .insert("output_modalities".into(), json!(["text"]));
    state.publish(session);
    let response = client
        .post(format!("{proxy}/v1/audio/transcriptions"))
        .bearer_auth("local-tools-token")
        .header("content-type", content_type)
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let error: Value = response.json().await.unwrap();
    assert_eq!(error["error"]["code"], "model_endpoint_unavailable");
    assert!(!events.recv().await.unwrap().left_device);

    for connection in ["X-ACI-Provider", "Content-Type"] {
        let response = client
            .post(format!("{proxy}/v1/audio/transcriptions"))
            .bearer_auth("local-tools-token")
            .header("content-type", content_type)
            .header("x-aci-provider", carrier)
            .header("connection", connection)
            .body(body.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(!events.recv().await.unwrap().left_device);
    }
}

#[tokio::test]
async fn large_image_responses_pass_through_and_record_usage() {
    let (state, mut events) = state();
    state.set_tokens(tokens());
    let payload = Bytes::from(format!(
        r#"{{"created":1,"data":[{{"b64_json":"{}"}}],"usage":{{"input_tokens":12,"output_tokens":34,"cost":"0.02"}}}}"#,
        "A".repeat(MAX_USAGE_CAPTURE_BYTES + 1024)
    ));
    let expected = payload.clone();
    let upstream = spawn(
        Router::new()
            .route(
                "/v1/images/generations",
                post(move || {
                    let payload = payload.clone();
                    async move {
                        Response::builder()
                            .status(StatusCode::CREATED)
                            .header(header::CONTENT_TYPE, "application/json")
                            .header("x-receipt-id", "image-receipt")
                            .body(Body::from(payload))
                            .unwrap()
                    }
                }),
            )
            .route(
                "/v1/models",
                get(|| async {
                    Json(json!({"data":[{"id":"image-model", "output_modalities":["image"]}]}))
                }),
            ),
    )
    .await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));
    let proxy = spawn(router(state)).await;
    let response = reqwest::Client::new()
        .post(format!("{proxy}/v1/images/generations"))
        .bearer_auth("local-tools-token")
        .json(&json!({"model":"image-model", "prompt":"A quiet lake"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(response.headers()["x-receipt-id"], "image-receipt");
    assert_eq!(response.bytes().await.unwrap(), expected);
    let initial = events.recv().await.unwrap();
    let usage = events.recv().await.unwrap();
    assert_eq!(usage.request_id, initial.request_id);
    assert_eq!(usage.path, "/v1/images/generations");
    assert_eq!(usage.agent.as_deref(), Some(LOCAL_TOOLS_AGENT));
    assert_eq!(usage.receipt_id.as_deref(), Some("image-receipt"));
    assert!(!usage.streamed);
    assert!(usage.left_device);
    assert_eq!(usage.input_tokens, Some(12));
    assert_eq!(usage.output_tokens, Some(34));
    assert_eq!(usage.cost_usd, Some(0.02));
    assert_eq!(usage.image_count, Some(1));
}

#[tokio::test]
async fn send_failures_are_not_reported_as_local_rejections() {
    let (state, mut events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));

    // Drop every connection unanswered. A closed port would do on Unix, but Windows
    // takes seconds to refuse a loopback connection, past the test call timeout.
    let unavailable = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unavailable_url = format!("http://{}", unavailable.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((connection, _)) = unavailable.accept().await {
            drop(connection);
        }
    });
    state.publish(Session {
        service: Some(http_service(&unavailable_url)),
        ..state.session()
    });

    let proxy = spawn(router(state)).await;
    let response = reqwest::Client::new()
        .post(format!("{proxy}/v1/responses"))
        .bearer_auth("codex-token")
        .json(&json!({ "model": "openai/gpt-oss-20b", "input": "hello" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 502);
    let event = events.recv().await.unwrap();
    assert!(event.left_device);
    assert_eq!(event.session_id, "test-session");
    assert_eq!(event.agent.as_deref(), Some("codex"));
    assert_eq!(event.model.as_deref(), Some("openai/gpt-oss-20b"));
}

struct PanicService;

impl VerifiedService for PanicService {
    fn call(
        self: Arc<Self>,
        _request: Request<Body>,
        _context: Option<ForwardContext>,
    ) -> VerifiedResponse {
        panic!("synthetic verifier panic")
    }
}

struct HangingService;

impl VerifiedService for HangingService {
    fn call(
        self: Arc<Self>,
        _request: Request<Body>,
        _context: Option<ForwardContext>,
    ) -> VerifiedResponse {
        Box::pin(std::future::pending())
    }
}

fn configure_inference(state: &ProxyState, service: Arc<dyn VerifiedService>) {
    state.set_tokens(tokens());
    state.set_api_key(Some("test-key".into()));
    state.publish(Session {
        generation: 7,
        session_id: Some("test-session".into()),
        verified: true,
        service: Some(service),
        catalog: Some(Catalog::from_remote(&json!({"data": [{"id": "test-model"}]}), 1).unwrap()),
        ..Session::default()
    });
}

async fn inference(state: Arc<ProxyState>) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, "Bearer codex-token".parse().unwrap());
    let path = "/v1/responses";
    relay(
        state,
        headers,
        Uri::from_static(path),
        Body::from(r#"{"model":"test-model"}"#),
        Surface::Responses,
        path,
    )
    .await
}

#[tokio::test]
async fn inference_holds_the_last_slot_until_the_response_is_consumed_or_dropped() {
    let (state, _events) = state();
    let _others = state
        .in_flight
        .clone()
        .try_acquire_many_owned(MAX_IN_FLIGHT as u32 - 1)
        .unwrap();
    let upstream = mock_upstream().await;
    configure_inference(&state, http_service(&upstream));
    let send = || inference(state.clone());
    let first = send().await;
    assert_eq!(first.status(), StatusCode::OK);
    let busy = send().await;
    assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(busy.headers()[header::RETRY_AFTER], "1");
    drop(first);
    let second = send().await;
    assert_eq!(second.status(), StatusCode::OK);
    let mut stream = second.into_body().into_data_stream();
    while let Some(chunk) = stream.next().await {
        chunk.unwrap();
    }
    assert_eq!(send().await.status(), StatusCode::OK);
}

async fn verifier_failure(service: Arc<dyn VerifiedService>) -> (Response, ProxyEvent) {
    let (state, mut events) = state();
    configure_inference(&state, service);
    let response = inference(state).await;
    (response, events.recv().await.unwrap())
}

#[tokio::test]
async fn cancellation_while_waiting_for_headers_records_one_unconfirmed_request() {
    let (state, mut events) = state();
    configure_inference(&state, Arc::new(HangingService));
    let mut request = Box::pin(inference(state));
    assert!(futures_util::poll!(&mut request).is_pending());
    drop(request);
    let event = events.try_recv().unwrap();
    assert_eq!(
        event.response_interruption,
        Some(ResponseInterruption::ClientCancelled)
    );
    assert_eq!(event.status, 0);
    assert!(event.left_device);
    assert!(event.receipt_id.is_none());
    assert!(events.try_recv().is_err());
    assert_eq!(events.capacity(), events.max_capacity());
}

#[tokio::test]
async fn busy_usage_queue_refuses_before_calling_the_verifier() {
    let (sender, mut events) = mpsc::channel(2);
    sender.try_send(ProxyEvent::default()).unwrap();
    let state = ProxyState::new(sender.clone(), Duration::ZERO).unwrap();
    configure_inference(&state, Arc::new(PanicService));
    let response = inference(state).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "1");
    events.try_recv().unwrap();
    assert_eq!(sender.capacity(), 2);
}

#[tokio::test]
async fn verifier_panic_returns_502_and_records_activity() {
    let (response, event) = verifier_failure(Arc::new(PanicService)).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "upstream_unreachable");
    assert_eq!(event.status, 502);
    assert!(event.left_device);
    assert_eq!(event.generation, 7);
}

#[tokio::test]
async fn verifier_hang_returns_504_and_records_activity() {
    let (response, event) = verifier_failure(Arc::new(HangingService)).await;
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "upstream_timeout");
    assert_eq!(event.status, 504);
    assert!(event.left_device);
}

/// The proxy relays: for every inference path the upstream sees the same
/// method, path, query, and body bytes the agent sent, and the agent gets
/// the upstream's status, content type, and streamed bytes back unchanged.
#[tokio::test]
async fn every_path_is_relayed_without_rewriting_request_or_response() {
    let (state, _events) = state();
    state.set_tokens(tokens());
    let echo = |method: axum::http::Method,
                uri: axum::http::Uri,
                _headers: HeaderMap,
                body: Bytes| async move {
        let body = String::from_utf8_lossy(&body);
        (
            StatusCode::ACCEPTED,
            [(header::CONTENT_TYPE, "text/event-stream")],
            format!("event: echo\ndata: {method} {uri}\n\ndata: {body}\n\n"),
        )
    };
    let upstream = spawn(
        Router::new()
            .route("/v1/chat/completions", post(echo))
            .route("/v1/messages", post(echo))
            .route("/v1/responses", post(echo))
            .route("/v1/responses/compact", post(echo))
            .route("/v1/messages/count_tokens", post(echo))
            .route(
                "/v1/models",
                get(|| async { Json(json!({ "data": [{ "id": "openai/gpt-oss-20b" }] })) }),
            ),
    )
    .await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));
    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();
    // Field order, whitespace, and unknown members are the agent's; the
    // proxy only reads `model`.
    let body =
        r#"{"stream": true, "model":"openai/gpt-oss-20b", "input": [{"x": 1}], "extra": null}"#;
    for (path, token) in [
        ("/v1/chat/completions", "opencode-token"),
        ("/v1/messages", "claude-token"),
        ("/v1/responses", "codex-token"),
        ("/v1/responses/compact", "codex-token"),
        ("/v1/messages/count_tokens", "claude-token"),
    ] {
        let response = client
            .post(format!("{proxy}{path}?beta=true&v=2"))
            .bearer_auth(token)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 202, "{path}");
        assert_eq!(
            response.headers()["content-type"],
            "text/event-stream",
            "{path}"
        );
        let text = response.text().await.unwrap();
        assert!(
            text.starts_with(&format!("event: echo\ndata: POST {path}?beta=true&v=2")),
            "{path}: {text}"
        );
        assert!(
            text.contains(&format!("\n\ndata: {body}\n\n")),
            "{path}: {text}"
        );
    }
}

#[test]
fn usage_capture_parses_streamed_and_json_usage_without_inventing_values() {
    let mut stream = UsageCapture::new(true, Surface::Responses);
    stream.push(b"event: response.completed\ndata: {\"response\":{\"usage\":{\"input_tokens\":12,");
    stream.push(
        b"\"output_tokens\":5,\"input_tokens_details\":{\"cached_tokens\":3},\"cost\":\"0.004\"}}}\n\n",
    );
    let usage = stream.finish();
    assert_eq!(usage.input_tokens, Some(12));
    assert_eq!(usage.output_tokens, Some(5));
    assert_eq!(usage.cache_read_tokens, Some(3));
    assert_eq!(usage.cost_usd, Some(0.004));

    let mut json = UsageCapture::new(false, Surface::ChatCompletions);
    json.push(br#"{"usage":{"prompt_tokens":21,"completion_tokens":8,"cache_creation_input_tokens":4,"prompt_tokens_details":{"cached_tokens":7},"cost":-1}}"#);
    let usage = json.finish();
    assert_eq!(usage.input_tokens, Some(21));
    assert_eq!(usage.output_tokens, Some(8));
    assert_eq!(usage.cache_read_tokens, Some(7));
    assert_eq!(usage.cache_write_tokens, Some(4));
    assert_eq!(usage.cost_usd, None);

    let mut messages = UsageCapture::new(true, Surface::Messages);
    messages.push(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":144,\"cache_read_input_tokens\":32,\"cache_creation_input_tokens\":8}}}\n\n");
    messages.push(b"event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":21}}\n\n");
    let usage = messages.finish();
    assert_eq!(usage.input_tokens, Some(144));
    assert_eq!(usage.output_tokens, Some(21));
    assert_eq!(usage.cache_read_tokens, Some(32));
    assert_eq!(usage.cache_write_tokens, Some(8));
}

#[test]
fn usage_capture_records_billed_images_and_audio_seconds() {
    let mut images = UsageCapture::new(false, Surface::Images);
    images.push(br#"{"data":[{"b64_json":"QQ=="},{"b64_json":"Qg=="}],"usage":{"input_tokens":0,"output_tokens":0,"cost":"0.08"}}"#);
    let usage = images.finish();
    assert_eq!(usage.image_count, Some(2));
    assert_eq!(usage.input_tokens, Some(0));
    assert_eq!(usage.cost_usd, Some(0.08));

    // Embeddings also answer with `data`; those are vectors, not images.
    let mut embeddings = UsageCapture::new(false, Surface::Embeddings);
    embeddings.push(br#"{"data":[{"embedding":[0.1]}],"usage":{"prompt_tokens":3}}"#);
    assert_eq!(embeddings.finish().image_count, None);

    let mut audio = UsageCapture::new(false, Surface::AudioTranscriptions);
    audio.push(br#"{"text":"hi","usage":{"type":"duration","seconds":65,"cost":0.0065}}"#);
    let usage = audio.finish();
    assert_eq!(usage.audio_seconds, Some(65));
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.cost_usd, Some(0.0065));

    // A non-array `data` is not an item list and leaves the usage readable.
    let mut odd = UsageCapture::new(false, Surface::Images);
    odd.push(br#"{"data":{"url":"x"},"usage":{"input_tokens":4,"cost":"0.01"}}"#);
    let usage = odd.finish();
    assert_eq!(usage.image_count, None);
    assert_eq!(usage.input_tokens, Some(4));
    assert_eq!(usage.cost_usd, Some(0.01));

    let mut tokens = UsageCapture::new(false, Surface::AudioTranscriptions);
    tokens.push(br#"{"text":"hi","usage":{"type":"tokens","seconds":65,"input_tokens":9}}"#);
    let usage = tokens.finish();
    assert_eq!(usage.audio_seconds, None);
    assert_eq!(usage.input_tokens, Some(9));
}

#[test]
fn oversized_usage_body_stays_unknown() {
    let mut capture = UsageCapture::new(false, Surface::Responses);
    capture.push(&vec![b'x'; MAX_USAGE_CAPTURE_BYTES + 1]);
    let usage = capture.finish();
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.output_tokens, None);
    assert_eq!(usage.cost_usd, None);
}

#[test]
fn image_and_embedding_usage_capture_accepts_the_response_limit_and_discards_overflow() {
    let suffix = br#""}],"usage":{"prompt_tokens":3,"cost":"0.03"}}"#;
    let chunk = [b'A'; 64 * 1024];
    for (surface, prefix) in [
        (Surface::Images, &br#"{"data":[{"b64_json":""#[..]),
        (Surface::Embeddings, &br#"{"data":[{"embedding":""#[..]),
    ] {
        for overflow in [false, true] {
            let mut capture = UsageCapture::new(false, surface);
            capture.push(prefix);
            let mut remaining = MAX_BUFFERED_USAGE_CAPTURE_BYTES - prefix.len() - suffix.len();
            while remaining > 0 {
                let len = remaining.min(chunk.len());
                capture.push(&chunk[..len]);
                remaining -= len;
            }
            capture.push(suffix);
            if overflow {
                capture.push(b" ");
                assert_eq!(capture.body.capacity(), 0);
            }
            let usage = capture.finish();
            assert_eq!(usage.cost_usd, if overflow { None } else { Some(0.03) });
            assert_eq!(usage.input_tokens, if overflow { None } else { Some(3) });
            assert_eq!(usage.output_tokens, None);
        }
    }
}

#[test]
fn large_responses_preserve_usage_without_reading_output_as_usage() {
    let mut stream = UsageCapture::new(true, Surface::Responses);
    let event = format!(
        "data: {}\n\n",
        json!({
            "response": {"output": "x".repeat(256 * 1024),
                "usage": {"input_tokens": 1200, "output_tokens": 450}}
        })
    );
    for chunk in event.as_bytes().chunks(997) {
        stream.push(chunk);
    }
    let usage = stream.finish();
    assert_eq!(usage.input_tokens, Some(1200));
    assert_eq!(usage.output_tokens, Some(450));

    let mut body = UsageCapture::new(false, Surface::Responses);
    body.push(
        json!({"output": "x".repeat(2 * 1024 * 1024),
        "usage": {"input_tokens": 800, "output_tokens": 400}})
        .to_string()
        .as_bytes(),
    );
    assert_eq!(body.finish().output_tokens, Some(400));
    assert!(decode_usage(br#"{"output":{"usage":{"input_tokens":99}}}"#).is_none());
}

#[test]
fn oversized_sse_lines_are_discarded_before_the_next_event() {
    let mut stream = UsageCapture::new(true, Surface::Responses);
    stream.push(b"data: {\"usage\":{\"input_tokens\":999}}");
    stream.push(&vec![b' '; desktop_core::sse::MAX_LINE_BYTES]);
    stream.push(b"invalid\n\n");
    assert!(stream.latest.input_tokens.is_none());
    stream.push(b"data: {\"usage\":{\"input_tokens\":42}}\n\n");
    assert_eq!(stream.finish().input_tokens, Some(42));
}

#[tokio::test]
async fn usage_is_recorded_when_the_consumer_stops_before_eof() {
    let (sender, mut events) = mpsc::channel(2);
    let state = ProxyState::new(sender.clone(), Duration::ZERO).unwrap();
    let payload = Bytes::from_static(
        b"data: {\"response\":{\"usage\":{\"input_tokens\":123,\"output_tokens\":45}}}\n\n",
    );
    let expected = payload.clone();
    let upstream = spawn(Router::new().route(
        "/v1/responses",
        post(move || {
            let payload = payload.clone();
            async move {
                let stream =
                    futures_util::stream::once(async move { Ok::<_, std::io::Error>(payload) })
                        .chain(futures_util::stream::pending());
                Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(stream))
                    .unwrap()
            }
        }),
    ))
    .await;
    configure_inference(&state, http_service(&upstream));
    let response = inference(state).await;
    let initial = events.recv().await.unwrap();
    let mut body = response.into_body().into_data_stream();
    let received = tokio::time::timeout(Duration::from_secs(3), async {
        let mut bytes = Vec::new();
        while bytes.len() < expected.len() {
            bytes.extend_from_slice(&body.next().await.unwrap().unwrap());
        }
        bytes
    })
    .await
    .unwrap();
    assert_eq!(received.as_slice(), expected.as_ref());
    // Saturate all remaining capacity before the synchronous Drop callback.
    sender.try_send(initial.clone()).unwrap();
    assert_eq!(sender.capacity(), 0);
    drop(body);
    events.try_recv().unwrap();
    let recorded = events
        .try_recv()
        .expect("Dropping the response must publish captured usage");
    assert_eq!(recorded.request_id, initial.request_id);
    assert_eq!(recorded.session_id, initial.session_id);
    assert_eq!(recorded.input_tokens, Some(123));
    assert_eq!(recorded.output_tokens, Some(45));
    assert!(recorded.verified.is_none());
}

/// A token revoked (or a key removed) while the body is still arriving
/// must fail the request before it is sent upstream.
#[tokio::test]
async fn credentials_revoked_mid_body_fail_before_send() {
    let (state, _events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));
    let proxy = spawn(router(state.clone())).await;

    // Stream a body slowly: first chunk now, the rest after revocation.
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(2);
    tx.send(Ok(Bytes::from_static(
        b"{\"model\":\"openai/gpt-oss-20b\",",
    )))
    .await
    .unwrap();
    let revoke_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        revoke_state.set_tokens(revoke_state.tokens().without("opencode"));
        tx.send(Ok(Bytes::from_static(b"\"messages\":[]}")))
            .await
            .unwrap();
    });
    let response = reqwest::Client::new()
        .post(format!("{proxy}/v1/chat/completions"))
        .bearer_auth("opencode-token")
        .header("content-type", "application/json")
        .body(reqwest::Body::wrap_stream(tokio_stream_from_receiver(rx)))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 503);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], json!("credentials_changed"));
}

fn tokio_stream_from_receiver(
    mut rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> {
    futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

/// Helpers are gated like inference: unknown or missing model, and a
/// surface the service stopped declaring, are refused.
#[tokio::test]
async fn helper_endpoints_require_a_verified_catalog_model() {
    let (state, _events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));
    let proxy = spawn(router(state.clone())).await;
    let client = reqwest::Client::new();
    let count = |body: Value| {
        client
            .post(format!("{proxy}/v1/messages/count_tokens"))
            .bearer_auth("claude-token")
            .json(&body)
            .send()
    };
    assert_eq!(
        count(json!({ "model": "gpt-5" }))
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        count(json!({ "messages": [] }))
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        count(json!({ "model": "openai/gpt-oss-20b" }))
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
}

#[tokio::test]
async fn token_revocation_interrupts_a_stream_after_its_first_chunk() {
    let finish = Arc::new(tokio::sync::Notify::new());
    let upstream = spawn(
        Router::new()
            .route(
                "/v1/models",
                get(|| async { Json(json!({"data":[{"id":"model"}]})) }),
            )
            .route(
                "/v1/chat/completions",
                post(move || {
                    let finish = finish.clone();
                    async move {
                        Body::from_stream(async_stream::stream! {
                            yield Ok::<_, std::io::Error>(Bytes::from_static(b"first"));
                            finish.notified().await;
                            yield Ok::<_, std::io::Error>(Bytes::from_static(b"last"));
                        })
                    }
                }),
            ),
    )
    .await;
    let (state, mut events) = state();
    state.set_tokens(tokens());
    state.set_api_key(Some("test-key".into()));
    verified(&state, &upstream, 1, 1).await;
    let proxy = spawn(router(state.clone())).await;
    let response = reqwest::Client::new()
        .post(format!("{proxy}/v1/chat/completions"))
        .bearer_auth("opencode-token")
        .json(&json!({"model":"model"}))
        .send()
        .await
        .unwrap();
    let mut stream = response.bytes_stream();
    assert_eq!(stream.next().await.unwrap().unwrap().as_ref(), b"first");
    state.set_tokens(state.tokens().without("opencode"));
    let next = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap();
    assert!(next.is_none_or(|item| item.is_err()));
    drop(stream);
    let failure = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.status == 502 {
                break event;
            }
        }
    })
    .await
    .unwrap();
    assert!(failure.left_device);
    assert!(failure.detail.contains("revoked"));
    assert_eq!(
        failure.response_interruption,
        Some(ResponseInterruption::ProtectionRevoked)
    );
}

#[tokio::test]
async fn agent_scan_and_catalog_refresh_preserve_admitted_requests() {
    let (state, _events) = state();
    state.set_tokens(tokens());
    let upstream = mock_upstream().await;
    verified(&state, &upstream, 1, 1).await;
    state.set_api_key(Some("sk-real".to_string()));
    let reached = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    *state.pause.lock().unwrap() = Some((reached.clone(), resume.clone()));
    let proxy = spawn(router(state.clone())).await;
    let request = tokio::spawn(async move {
        reqwest::Client::new()
            .post(format!("{proxy}/v1/chat/completions"))
            .bearer_auth("opencode-token")
            .json(&json!({ "model": "openai/gpt-oss-20b", "messages": [] }))
            .send()
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(5), reached.notified())
        .await
        .unwrap();
    state.set_tokens(tokens());
    let mut session = state.session();
    session.catalog =
        Some(Catalog::from_remote(&json!({"data": [{"id": "replacement"}]}), 2).unwrap());
    state.publish(session);
    assert!(check_catalog(&state, Some("openai/gpt-oss-20b"), Surface::ChatCompletions).is_err());
    resume.notify_one();
    let response = tokio::time::timeout(Duration::from_secs(5), request)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

/// A revocation that lands after the final checks but before the send
/// must deliver nothing to the upstream.
#[tokio::test]
async fn revocation_after_the_final_check_delivers_nothing() {
    let revocations: [fn(&ProxyState); 4] = [
        |state| state.set_api_key(None),
        |state| state.set_tokens(state.tokens().without("opencode")),
        |state| {
            let mut session = state.session();
            session.epoch += 1;
            state.publish(session);
        },
        |state| {
            let mut session = state.session();
            session.verified = false;
            session.catalog = None;
            state.publish(session);
        },
    ];
    for revoke in revocations {
        let (state, _events) = state();
        state.set_tokens(tokens());
        let delivered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = delivered.clone();
        let upstream = spawn(
            Router::new()
                .route(
                    "/v1/chat/completions",
                    post(move || {
                        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        async { Json(json!({})) }
                    }),
                )
                .route(
                    "/v1/models",
                    get(|| async {
                        Json(json!({
                            "data": [{ "id": "openai/gpt-oss-20b" }]
                        }))
                    }),
                ),
        )
        .await;
        verified(&state, &upstream, 1, 1).await;
        state.set_api_key(Some("sk-real".to_string()));
        let reached = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        *state.pause.lock().unwrap() = Some((reached.clone(), resume.clone()));
        let proxy = spawn(router(state.clone())).await;
        let request = tokio::spawn(async move {
            reqwest::Client::new()
                .post(format!("{proxy}/v1/chat/completions"))
                .bearer_auth("opencode-token")
                .json(&json!({ "model": "openai/gpt-oss-20b", "messages": [] }))
                .send()
                .await
                .unwrap()
        });
        reached.notified().await;
        revoke(&state);
        resume.notify_one();
        let response = request.await.unwrap();
        assert_eq!(response.status().as_u16(), 503);
        assert_eq!(delivered.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
}
