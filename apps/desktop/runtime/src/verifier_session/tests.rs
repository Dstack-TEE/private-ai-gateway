use super::*;
use desktop_core::contracts::ResponseInterruption;

struct HttpService {
    base_url: String,
    client: reqwest::Client,
}

impl agent_bridge::proxy::VerifiedService for HttpService {
    fn call(
        self: Arc<Self>,
        request: axum::http::Request<axum::body::Body>,
        _context: Option<agent_bridge::proxy::ForwardContext>,
    ) -> agent_bridge::proxy::VerifiedResponse {
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let bytes = axum::body::to_bytes(body, agent_bridge::proxy::MAX_BODY_BYTES)
                .await
                .unwrap();
            let mut upstream = self
                .client
                .request(parts.method, format!("{}{}", self.base_url, parts.uri));
            for (name, value) in &parts.headers {
                upstream = upstream.header(name, value);
            }
            let response = upstream.body(bytes).send().await.unwrap();
            let status = response.status();
            let headers = response.headers().clone();
            let mut builder = axum::response::Response::builder().status(status);
            for (name, value) in headers {
                if let Some(name) = name {
                    builder = builder.header(name, value);
                }
            }
            builder
                .body(axum::body::Body::from_stream(response.bytes_stream()))
                .unwrap()
        })
    }
}

fn http_service(base_url: &str) -> Arc<dyn agent_bridge::proxy::VerifiedService> {
    Arc::new(HttpService {
        base_url: base_url.to_string(),
        client: reqwest::Client::builder().no_proxy().build().unwrap(),
    })
}

struct WaitingSidecar;

#[tokio::test]
async fn late_catalog_failure_cannot_override_a_newer_success_or_security_stop() {
    use axum::{routing::get, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let app = Router::new().route(
        "/v1/models",
        get({
            let calls = calls.clone();
            let reached = reached.clone();
            let release = release.clone();
            move || {
                let index = calls.fetch_add(1, Ordering::SeqCst);
                let reached = reached.clone();
                let release = release.clone();
                async move {
                    if index.is_multiple_of(2) {
                        reached.notify_one();
                        release.notified().await;
                        return Json(serde_json::json!({"error":"old request failed"}));
                    }
                    Json(serde_json::json!({"data":[{"id":"current-model"}]}))
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    ));
    {
        let mut runtime = manager.lock().unwrap();
        runtime.identity_ready = true;
        runtime.service = Some(http_service(&base));
    }
    proxy.publish(Session {
        service: Some(http_service(&base)),
        ..Session::default()
    });
    for stop in [false, true] {
        let pending = {
            let manager = manager.clone();
            tokio::spawn(async move { manager.refresh_catalog().await })
        };
        tokio::time::timeout(Duration::from_secs(2), reached.notified())
            .await
            .unwrap();
        if stop {
            manager.stop().unwrap();
        } else {
            manager.refresh_catalog().await.unwrap();
        }
        release.notify_one();
        pending.await.unwrap().unwrap();
        let state = manager.snapshot();
        assert!(state.error.is_none());
        assert_eq!(proxy.session().verified, !stop);
        assert_eq!(
            state.status,
            if stop {
                VerificationStatus::Stopped
            } else {
                VerificationStatus::Verified
            }
        );
        if !stop {
            assert_eq!(state.catalog.unwrap().models[0].id, "current-model");
        }
    }
    server.abort();
    let _ = server.await;
}
/// The backend refreshes on a timer, so a refresh must neither raise an
/// error over a working session nor clear one something else reported.
#[tokio::test]
async fn a_refresh_of_a_verified_session_changes_only_its_catalog() {
    use axum::{routing::get, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/v1/models",
        get({
            let calls = calls.clone();
            move || {
                let body = match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => serde_json::json!({"data": [{"id": "first"}]}),
                    1 => serde_json::json!({"error": "unavailable"}),
                    _ => serde_json::json!({"data": [{"id": "second"}]}),
                };
                async move { Json(body) }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    ));
    {
        let mut runtime = manager.lock().unwrap();
        runtime.identity_ready = true;
        runtime.service = Some(http_service(&base));
    }
    proxy.publish(Session {
        service: Some(http_service(&base)),
        ..Session::default()
    });
    manager.refresh_catalog().await.unwrap();
    manager.report_error("agents failed".into());

    manager.refresh_catalog().await.unwrap_err();
    let kept = manager.snapshot();
    assert_eq!(kept.status, VerificationStatus::Verified);
    assert_eq!(kept.error.as_deref(), Some("agents failed"));
    assert_eq!(kept.catalog.unwrap().models[0].id, "first");
    assert!(proxy.session().verified);

    let refreshed = manager.refresh_catalog().await.unwrap();
    assert_eq!(refreshed.error.as_deref(), Some("agents failed"));
    let catalog = refreshed.catalog.unwrap();
    assert_eq!(catalog.models[0].id, "second");
    assert_eq!(catalog.removed, ["first"]);
    assert!(proxy.session().catalog.unwrap().get("second").is_some());
    server.abort();
    let _ = server.await;
}

struct WaitingTask;
impl VerifierTask for WaitingTask {
    fn stop(&mut self) -> Result<(), String> {
        Ok(())
    }
}

struct StopTrackingTask(Arc<std::sync::atomic::AtomicBool>);

impl VerifierTask for StopTrackingTask {
    fn stop(&mut self) -> Result<(), String> {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

struct StopTrackingLauncher(Arc<std::sync::atomic::AtomicBool>);

impl VerifierLauncher for StopTrackingLauncher {
    fn spawn(
        &self,
        _: VerifierConfig,
        _: VerifierEventSink,
        _: tokio::sync::mpsc::Sender<ProxyEvent>,
    ) -> Result<Box<dyn VerifierTask>, String> {
        Ok(Box::new(StopTrackingTask(self.0.clone())))
    }
}

impl VerifierLauncher for WaitingSidecar {
    fn spawn(
        &self,
        _: VerifierConfig,
        _: VerifierEventSink,
        _: tokio::sync::mpsc::Sender<ProxyEvent>,
    ) -> Result<Box<dyn VerifierTask>, String> {
        Ok(Box::new(WaitingTask))
    }
}

/// A verified session against `app`, which serves the gateway's model lists.
async fn embedding_session(
    app: axum::Router,
) -> (
    Arc<SessionManager>,
    Arc<ProxyState>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (events, _received) = tokio::sync::mpsc::channel(16);
    let proxy = ProxyState::new(events, Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    ));
    let remote_url = "https://rapid.inference.phala.com".to_string();
    manager
        .start(StartConfig {
            remote_url: remote_url.clone(),
        })
        .unwrap();
    let identity = identity_event(json!({
        "tee_type": "tdx", "trust_level": "hardware_verified",
        "keyset_digest": "sha256:keyset", "keyset_not_after": 2_000_000_000_u64,
        "source_provenance": {},
        "service_capabilities": {"serving": "aggregator", "supported_e2ee_versions": []},
        "verification": {"checks": []}
    }));
    manager
        .handle_event(
            proxy.session().generation,
            VerifierEvent::Ready {
                identity,
                remote_url,
                service: http_service(&base),
            },
        )
        .unwrap();
    (manager, proxy, server)
}

/// The revision and model ids of the first shown catalog that `done` accepts.
async fn shown_catalog(
    manager: &SessionManager,
    done: impl Fn(&[String]) -> bool,
) -> (String, Vec<String>) {
    let shown = |state: &AppState| {
        state.catalog.as_ref().map(|catalog| {
            let ids: Vec<_> = catalog
                .models
                .iter()
                .map(|model| model.id.clone())
                .collect();
            (catalog.revision.clone(), ids)
        })
    };
    let mut states = manager.subscribe();
    let state = tokio::time::timeout(
        Duration::from_secs(2),
        states.wait_for(|state| shown(state).is_some_and(|(_, ids)| done(&ids))),
    )
    .await
    .unwrap()
    .unwrap()
    .clone();
    shown(&state).unwrap()
}

/// Serves `chat` and, from the embedding list, `embed-<n>` for the n-th
/// read; the first read answers only once `release` is notified.
fn embedding_lists(release: Arc<tokio::sync::Notify>, main_ok: fn(usize) -> bool) -> axum::Router {
    use axum::{http::StatusCode, response::IntoResponse, routing::get, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let main_reads = Arc::new(AtomicUsize::new(0));
    let embedding_reads = Arc::new(AtomicUsize::new(0));
    Router::new()
        .route(
            "/v1/models",
            get(move || {
                let read = main_reads.fetch_add(1, Ordering::SeqCst);
                async move {
                    if main_ok(read) {
                        Json(json!({"data": [{"id": "chat"}]})).into_response()
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR.into_response()
                    }
                }
            }),
        )
        .route(
            "/v1/embeddings/models",
            get(move || {
                let read = embedding_reads.fetch_add(1, Ordering::SeqCst);
                let release = release.clone();
                async move {
                    if read == 0 {
                        release.notified().await;
                    }
                    Json(json!({"data": [
                        {"id": format!("embed-{read}"), "output_modalities": ["embeddings"]},
                        {"id": "chat"}
                    ]}))
                }
            }),
        )
}

#[tokio::test]
async fn the_embedding_model_list_joins_the_shown_catalog_only() {
    let release = Arc::new(tokio::sync::Notify::new());
    release.notify_one();
    let (manager, proxy, server) = embedding_session(embedding_lists(release, |_| true)).await;
    let (revision, ids) = shown_catalog(&manager, |ids| ids.len() == 2).await;

    assert_eq!(ids, ["chat", "embed-0"]);
    // Agents call no embedding models: the proxy's catalog and revision
    // stay those of the main list.
    let catalog = proxy.session().catalog.unwrap();
    assert_eq!(catalog.models.len(), 1);
    assert_ne!(catalog.revision, revision);

    // Another service's embedding models are not carried over to it.
    manager.set_service_configuration(
        StartConfig {
            remote_url: "https://other.example".into(),
        },
        Vec::new(),
        String::new(),
        true,
    );
    assert!(manager.lock().unwrap().embedding_models.is_empty());
    server.abort();
}

#[tokio::test]
async fn an_older_embedding_read_never_replaces_a_newer_one() {
    let release = Arc::new(tokio::sync::Notify::new());
    let (manager, _proxy, server) =
        embedding_session(embedding_lists(release.clone(), |_| true)).await;
    shown_catalog(&manager, |ids| ids == ["chat"]).await;
    manager.refresh_catalog().await.unwrap();
    shown_catalog(&manager, |ids| ids == ["chat", "embed-1"]).await;

    release.notify_one();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (_, ids) = shown_catalog(&manager, |_| true).await;
    assert_eq!(ids, ["chat", "embed-1"]);
    server.abort();
}

#[tokio::test]
async fn a_failed_refresh_keeps_the_pending_embedding_read() {
    let release = Arc::new(tokio::sync::Notify::new());
    let (manager, _proxy, server) =
        embedding_session(embedding_lists(release.clone(), |read| read == 0)).await;
    shown_catalog(&manager, |ids| ids == ["chat"]).await;
    assert!(manager.refresh_catalog().await.is_err());

    release.notify_one();
    shown_catalog(&manager, |ids| ids == ["chat", "embed-0"]).await;
    server.abort();
}

#[tokio::test]
async fn a_stalled_embedding_catalog_leaves_start_refresh_and_chat_available() {
    use agent_bridge::tokens::{TokenSet, LOCAL_TOOLS_AGENT};
    use axum::{
        body::Body,
        http::{header, Request, StatusCode},
        routing::{get, post},
        Json, Router,
    };
    use tower::ServiceExt;

    let reading_embeddings = Arc::new(tokio::sync::Notify::new());
    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({"data": [{"id": "chat"}]})) }),
        )
        .route(
            "/v1/embeddings/models",
            get({
                let reading_embeddings = reading_embeddings.clone();
                move || async move {
                    reading_embeddings.notify_one();
                    std::future::pending::<StatusCode>().await
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|| async { Json(json!({"choices": []})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (events, _received) = tokio::sync::mpsc::channel(16);
    let proxy = ProxyState::new(events, Duration::ZERO).unwrap();
    let mut tokens = TokenSet::default();
    tokens.insert("local-token".into(), LOCAL_TOOLS_AGENT.into());
    proxy.set_tokens(tokens);
    proxy.set_api_key(Some("profile-key".into()));
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    ));
    let remote_url = "https://rapid.inference.phala.com".to_string();
    let started = manager
        .start(StartConfig {
            remote_url: remote_url.clone(),
        })
        .unwrap();
    let identity = identity_event(json!({
        "tee_type": "tdx", "trust_level": "hardware_verified",
        "keyset_digest": "sha256:keyset", "keyset_not_after": 2_000_000_000_u64,
        "source_provenance": {},
        "service_capabilities": {"serving": "aggregator", "supported_e2ee_versions": []},
        "verification": {"checks": []}
    }));
    let generation = proxy.session().generation;
    manager
        .handle_event(
            generation,
            VerifierEvent::Ready {
                identity: identity.clone(),
                remote_url,
                service: http_service(&base),
            },
        )
        .unwrap();
    let deadline = Duration::from_secs(2);
    let wait_verified =
        || manager.wait_for_verification(started.session_id.as_deref().unwrap(), deadline);
    assert_eq!(
        wait_verified().await.unwrap().status,
        VerificationStatus::Verified
    );

    let local = agent_bridge::proxy::router(proxy);
    let request = |path, model| {
        Request::post(path)
            .header(header::AUTHORIZATION, "Bearer local-token")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"model": model}).to_string()))
            .unwrap()
    };
    let embeddings = tokio::spawn(local.clone().oneshot(request("/v1/embeddings", "embed")));
    tokio::time::timeout(deadline, reading_embeddings.notified())
        .await
        .unwrap();
    let chat = || {
        local
            .clone()
            .oneshot(request("/v1/chat/completions", "chat"))
    };
    assert_eq!(
        tokio::time::timeout(deadline, chat())
            .await
            .unwrap()
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        tokio::time::timeout(deadline, manager.refresh_catalog())
            .await
            .unwrap()
            .unwrap()
            .status,
        VerificationStatus::Verified
    );
    assert!(!embeddings.is_finished());

    manager
        .handle_event(
            generation,
            VerifierEvent::IdentityUpdated {
                identity: IdentityEvent {
                    keyset_digest: "sha256:replacement".into(),
                    ..identity
                },
            },
        )
        .unwrap();
    assert_eq!(
        wait_verified().await.unwrap().status,
        VerificationStatus::Verified
    );
    let response = tokio::time::timeout(deadline, embeddings)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(response.headers().contains_key(header::RETRY_AFTER));
    assert_eq!(
        tokio::time::timeout(deadline, chat())
            .await
            .unwrap()
            .unwrap()
            .status(),
        StatusCode::OK
    );

    manager.stop().unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn ready_event_loads_catalog_before_opening_the_session() {
    use axum::{routing::get, Json, Router};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/v1/models",
                get(|| async { Json(serde_json::json!({"data":[{"id":"test-model"}]})) }),
            ),
        )
        .await
        .unwrap();
    });
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    ));
    let started = manager
        .start(StartConfig {
            remote_url: "https://rapid.inference.phala.com".into(),
        })
        .unwrap();
    let identity = identity_event(serde_json::json!({
        "tee_type": "tdx",
        "trust_level": "hardware_verified",
        "keyset_digest": "sha256:keyset",
        "keyset_not_after": 2_000_000_000_u64,
        "tls_spki": null,
        "source_provenance": {},
        "service_capabilities": {
            "serving": "aggregator",
            "supported_e2ee_versions": []
        },
        "verification": { "checks": [{
            "id": "id-1", "section": "9.1(1)", "title": "Hardware quote",
            "status": "pass", "detail": "TDX quote verified"
        }]}
    }));
    manager
        .handle_event(
            proxy.session().generation,
            VerifierEvent::Ready {
                identity,
                remote_url: "https://rapid.inference.phala.com".into(),
                service: http_service(&base),
            },
        )
        .unwrap();
    // The identity alone does not verify; the catalog read is still to run.
    let identified = manager.snapshot();
    assert_eq!(identified.status, VerificationStatus::Verifying);
    assert!(identified.identity.is_some() && identified.checks.len() == 1);
    assert!(!proxy.session().verified);
    let state = manager
        .wait_for_verification(
            started.session_id.as_deref().unwrap(),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(state.status, VerificationStatus::Verified);
    assert_eq!(state.catalog.unwrap().models[0].id, "test-model");
    assert!(proxy.session().verified);
    let renewed = identity_event(serde_json::json!({
        "tee_type": "tdx",
        "trust_level": "hardware_verified",
        "keyset_digest": "sha256:renewed",
        "keyset_not_after": 2_100_000_000_u64,
        "tls_spki": null,
        "source_provenance": {},
        "service_capabilities": {
            "serving": "aggregator",
            "supported_e2ee_versions": []
        },
        "verification": { "checks": [] }
    }));
    let before_epoch = manager.lock().unwrap().epoch;
    manager
        .handle_event(
            proxy.session().generation,
            VerifierEvent::IdentityRenewed { identity: renewed },
        )
        .unwrap();
    let after = manager.snapshot();
    let after_epoch = manager.lock().unwrap().epoch;
    assert_eq!(after.status, VerificationStatus::Verified);
    assert_eq!(after_epoch, before_epoch);
    assert!(after.catalog.is_some());
    assert!(proxy.session().verified);
    manager.stop().unwrap();
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn a_failed_reverification_retires_the_verifier_for_a_retry() {
    use axum::{routing::get, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/v1/models",
        get({
            let calls = calls.clone();
            move || {
                let id = format!("model-{}", calls.fetch_add(1, Ordering::SeqCst));
                async move { Json(serde_json::json!({"data": [{"id": id}]})) }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    ));
    let started = manager
        .start(StartConfig {
            remote_url: "https://rapid.inference.phala.com".into(),
        })
        .unwrap();
    let session_id = started.session_id.unwrap();
    let generation = proxy.session().generation;
    let identity = IdentityEvent {
        tee_type: "tdx".into(),
        trust_level: "hardware_verified".into(),
        keyset_digest: "sha256:initial".into(),
        keyset_not_after: 2_000_000_000,
        tls_spki: None,
        source_provenance: IdentitySourceProvenance::default(),
        service_capabilities: ServiceCapabilities::default(),
        verification: serde_json::json!({"checks": []}),
    };
    manager
        .handle_event(
            generation,
            VerifierEvent::Ready {
                identity: identity.clone(),
                remote_url: base.clone(),
                service: http_service(&base),
            },
        )
        .unwrap();
    manager
        .wait_for_verification(&session_id, Duration::from_secs(2))
        .await
        .unwrap();
    let verified_epoch = proxy.session().epoch;

    manager
        .handle_event(
            generation,
            VerifierEvent::Blocked {
                code: None,
                reason: "re-verification failed: network unavailable".into(),
            },
        )
        .unwrap();
    // Agents are refused from here on, so no request can make this verifier
    // verify again: it is retired and recovery starts a fresh one.
    let lost = manager.snapshot();
    assert_eq!(lost.status, VerificationStatus::Error);
    assert!(lost.catalog.is_none());
    assert!(lost.reconnecting && crate::recovery::should_retry(&lost));
    assert!(!proxy.session().verified);
    assert!(!manager.is_running().unwrap());

    // What the retired verifier still reports cannot reopen the session.
    for event in [
        VerifierEvent::IdentityRenewed {
            identity: identity.clone(),
        },
        VerifierEvent::IdentityUpdated { identity },
    ] {
        manager.handle_event(generation, event).unwrap();
        assert_eq!(manager.snapshot().status, VerificationStatus::Error);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(proxy.session().epoch > verified_epoch);
    manager.stop().unwrap();
    server.abort();
    let _ = server.await;
}

/// A failure the verifier authored, such as an unreachable host, answers the
/// caller waiting on a profile verification as it is.
#[tokio::test]
async fn an_authored_verifier_failure_answers_the_waiting_caller() {
    use desktop_core::protocol::{self, ErrorCode};

    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    ));
    let started = manager
        .begin_verification(
            StartConfig {
                remote_url: "https://unreachable.invalid".into(),
            },
            false,
        )
        .unwrap();
    let failure = protocol::Error::new(
        ErrorCode::ServiceConnectionFailed,
        "Cannot reach unreachable.invalid. Check the endpoint URL and your network connection.",
    );
    manager
        .handle_event(
            proxy.session().generation,
            VerifierEvent::Fatal {
                error: failure.clone().into(),
                verification: None,
            },
        )
        .unwrap();
    let error = manager
        .wait_for_verification(
            started.session_id.as_deref().unwrap(),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
    assert_eq!(protocol::Error::from(error), failure);
    assert_eq!(
        manager.snapshot().error.as_deref(),
        Some(failure.message.as_str())
    );
    manager.stop().unwrap();
}

/// A service that answers but fails a check, here channel binding (id-6),
/// keeps forwarding closed and is retried; the state names the failed check
/// and the authored reason, which also answers a waiting caller. A retry
/// keeps showing them until a verified identity replaces them.
#[tokio::test]
async fn a_failed_channel_binding_is_recorded_and_stays_closed() {
    use desktop_core::protection::{Protection, ProtectionPhase};
    use desktop_core::protocol::{self, ErrorCode};

    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    ));
    let started = manager
        .start(StartConfig {
            remote_url: "https://tee.example".into(),
        })
        .unwrap();
    let failure = protocol::Error::new(
        ErrorCode::ServiceVerificationFailed,
        "Service verification failed: id-6 … protection stays off.",
    );
    let verification = serde_json::json!({"checks": [
        {"id": "id-2", "section": "9.1(2)", "title": "binding chain", "status": "pass", "detail": "ok"},
        {"id": "id-6", "section": "9.1(6)", "title": "channel bound to the attested keyset", "status": "fail",
         "detail": "observed SPKI sha256:ab is NOT an attested entry clients pin"},
    ]});
    manager
        .handle_event(
            proxy.session().generation,
            VerifierEvent::Fatal {
                error: failure.clone().into(),
                verification: Some(verification),
            },
        )
        .unwrap();

    let error = manager
        .wait_for_verification(
            started.session_id.as_deref().unwrap(),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
    assert_eq!(protocol::Error::from(error), failure);
    let state = manager.snapshot();
    assert_eq!(state.status, VerificationStatus::Error);
    assert!(state.verification_failed);
    assert_eq!(state.error.as_deref(), Some(failure.message.as_str()));
    let failed: Vec<_> = state
        .checks
        .iter()
        .filter(|check| check.status == "fail")
        .collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(
        (failed[0].id.as_str(), failed[0].section.as_str()),
        ("id-6", "9.1(6)")
    );
    assert!(!proxy.session().verified);
    assert!(crate::recovery::should_retry(&state));
    assert_eq!(
        Protection::of(&state).phase,
        ProtectionPhase::VerificationFailed
    );

    // The verifier ends; a retry in progress still shows the failure.
    let generation = proxy.session().generation;
    manager
        .terminated(generation, Some("rejected".into()))
        .unwrap();
    manager
        .start(StartConfig {
            remote_url: "https://tee.example".into(),
        })
        .unwrap();
    let retrying = manager.snapshot();
    assert_eq!(retrying.status, VerificationStatus::Verifying);
    assert!(retrying.reconnecting && retrying.verification_failed);
    assert_eq!(retrying.error.as_deref(), Some(failure.message.as_str()));
    assert!(retrying.checks.iter().any(|check| check.id == "id-6"));
    assert_eq!(
        Protection::of(&retrying).phase,
        ProtectionPhase::VerificationFailed
    );
    assert!(!proxy.session().verified);

    // A verified identity replaces it.
    let identity = identity_event(serde_json::json!({
        "tee_type": "tdx",
        "trust_level": "hardware_verified",
        "keyset_digest": "sha256:keyset",
        "keyset_not_after": 2_000_000_000_u64,
        "tls_spki": null,
        "source_provenance": {},
        "service_capabilities": {"serving": "aggregator", "supported_e2ee_versions": []},
        "verification": {"checks": [
            {"id": "id-6", "section": "9.1(6)", "title": "channel", "status": "pass", "detail": "ok"},
        ]},
    }));
    manager
        .handle_event(
            proxy.session().generation,
            VerifierEvent::Ready {
                identity,
                remote_url: "https://tee.example".into(),
                service: http_service("http://127.0.0.1:1"),
            },
        )
        .unwrap();
    let identified = manager.snapshot();
    assert!(!identified.verification_failed && identified.error.is_none());
    assert!(identified.checks.iter().all(|check| check.status == "pass"));
    assert_eq!(
        Protection::of(&identified).phase,
        ProtectionPhase::Reconnecting
    );
    manager.stop().unwrap();
}

#[test]
fn unexpected_termination_revokes_forwarding_and_requests_reconnect() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        executor.handle().clone(),
        AppState::default(),
    ));
    manager
        .start(StartConfig {
            remote_url: "https://rapid.inference.phala.com".into(),
        })
        .unwrap();
    let generation = proxy.session().generation;
    manager
        .handle_event(
            generation,
            VerifierEvent::Terminated {
                error: Some("panic".into()),
            },
        )
        .unwrap();
    let state = manager.snapshot();
    assert_eq!(state.status, VerificationStatus::Error);
    assert_eq!(
        state.error.as_deref(),
        Some("Verifier task stopped unexpectedly: panic")
    );
    assert!(state.reconnecting && crate::recovery::should_retry(&state));
    assert!(!manager.is_running().unwrap());
    assert!(!proxy.session().verified);
}

#[test]
fn explicit_stop_stops_the_task_and_ends_the_session() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let usage = Arc::new(UsageStore::memory().unwrap());
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        usage.clone(),
        Arc::new(StopTrackingLauncher(stopped.clone())),
        executor.handle().clone(),
        AppState::default(),
    ));
    manager
        .start(StartConfig {
            remote_url: "https://rapid.inference.phala.com".into(),
        })
        .unwrap();
    let state = manager.stop().unwrap();
    assert_eq!(state.status, VerificationStatus::Stopped);
    assert!(stopped.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!manager.is_running().unwrap());
    assert!(proxy.session().session_id.is_none());
    assert!(usage.active_session().unwrap().is_none());
}

#[tokio::test(start_paused = true)]
async fn silent_verifier_times_out_without_stopping_a_completed_verification() {
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    ));
    let config = StartConfig {
        remote_url: "https://rapid.inference.phala.com".into(),
    };
    manager.start(config.clone()).unwrap();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(46)).await;
    tokio::task::yield_now().await;
    assert_eq!(manager.snapshot().status, VerificationStatus::Verifying);
    tokio::time::advance(Duration::from_secs(75)).await;
    tokio::task::yield_now().await;
    assert_eq!(manager.snapshot().status, VerificationStatus::Error);
    assert!(crate::recovery::should_retry(&manager.snapshot()));
    assert!(!proxy.session().verified);
    manager.start(config).unwrap();
    let generation = proxy.session().generation;
    let mut complete = manager.snapshot();
    complete.status = VerificationStatus::Verified;
    manager.restore_snapshot(complete);
    manager
        .fail_if(
            generation,
            Some(VerificationStatus::Verifying),
            "late timeout".into(),
        )
        .unwrap();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::task::yield_now().await;
    assert_eq!(manager.snapshot().status, VerificationStatus::Verified);
    manager.stop().unwrap();
}

#[test]
fn keyset_change_requests_fresh_verification_without_ending_the_session() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let usage = Arc::new(UsageStore::memory().unwrap());
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        usage.clone(),
        Arc::new(WaitingSidecar),
        executor.handle().clone(),
        AppState::default(),
    ));
    manager
        .start(StartConfig {
            remote_url: "https://rapid.inference.phala.com".into(),
        })
        .unwrap();
    manager
        .handle_event(
            proxy.session().generation,
            VerifierEvent::Blocked {
                code: Some("keyset_changed".into()),
                reason: "rotation".into(),
            },
        )
        .unwrap();
    let state = manager.snapshot();
    assert_eq!(state.status, VerificationStatus::Error);
    assert!(state.reconnecting && crate::recovery::should_retry(&state));
    assert!(!manager.is_running().unwrap());
    assert!(!proxy.session().verified);
    assert!(usage.active_session().unwrap().is_some());
}

#[test]
fn a_lost_verification_keeps_the_session_until_stopped() {
    for verification_only in [false, true] {
        let executor = tokio::runtime::Runtime::new().unwrap();
        let (events, _) = tokio::sync::mpsc::channel(8);
        let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
        let usage = Arc::new(UsageStore::memory().unwrap());
        let manager = Arc::new(SessionManager::new(
            proxy.clone(),
            usage.clone(),
            Arc::new(WaitingSidecar),
            executor.handle().clone(),
            AppState::default(),
        ));
        let config = StartConfig {
            remote_url: "https://rapid.inference.phala.com".into(),
        };
        manager.start(config.clone()).unwrap();
        if verification_only {
            manager.stop_with_reconnect(true).unwrap();
            manager.begin_verification(config, true).unwrap();
        }
        let generation = proxy.session().generation;
        manager
            .handle_event(
                generation,
                VerifierEvent::Blocked {
                    code: None,
                    reason: "identity rejected".into(),
                },
            )
            .unwrap();
        assert!(usage.active_session().unwrap().is_some());
        assert!(!manager.is_running().unwrap());
        manager
            .handle_event(
                generation,
                VerifierEvent::Blocked {
                    code: Some("keyset_changed".into()),
                    reason: "late rotation".into(),
                },
            )
            .unwrap();
        assert!(usage.active_session().unwrap().is_some());
        manager
            .handle_event(
                generation,
                VerifierEvent::Fatal {
                    error: "task failed".into(),
                    verification: None,
                },
            )
            .unwrap();
        manager.terminated(generation, None).unwrap();
        manager
            .fail(generation, "event sink failed".into())
            .unwrap();
        let state = manager.snapshot();
        assert_eq!(state.status, VerificationStatus::Error);
        assert_eq!(state.configuration_verification, verification_only);
        assert_eq!(crate::recovery::should_retry(&state), !verification_only);
        assert!(!proxy.session().verified);
        // A retry or relaunch resumes the session; only a stop ends it.
        assert!(state.session_active);
        manager.stop().unwrap();
        assert!(usage.active_session().unwrap().is_none());
    }
}

#[test]
fn reconnection_preserves_session_history_but_requires_fresh_verification() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        executor.handle().clone(),
        AppState::default(),
    ));
    let config = StartConfig {
        remote_url: "https://rapid.inference.phala.com".into(),
    };
    manager.restore_snapshot(AppState {
        status: VerificationStatus::Verified,
        config: config.clone(),
        session_id: Some("same-session".into()),
        session_active: true,
        protected_since: Some(123),
        session_usage: UsageSummary {
            requests: 7,
            ..Default::default()
        },
        ..Default::default()
    });
    manager.stop_with_reconnect(true).unwrap();
    let retired_generation = proxy.session().generation;
    let resumed = manager.start(config.clone()).unwrap();
    assert_eq!(resumed.session_id.as_deref(), Some("same-session"));
    assert_eq!(resumed.protected_since, Some(123));
    assert_eq!(resumed.session_usage.requests, 7);
    assert!(resumed.reconnecting);
    assert!(resumed.identity.is_none() && resumed.catalog.is_none());
    assert!(!proxy.session().verified);
    assert!(proxy.session().generation > retired_generation);
    manager.terminated(retired_generation, None).unwrap();
    assert_eq!(manager.snapshot().status, VerificationStatus::Verifying);
    manager
        .fail(proxy.session().generation, "Transport interrupted".into())
        .unwrap();
    let recovered = SessionManager::new(
        proxy.clone(),
        manager.usage.clone(),
        Arc::new(WaitingSidecar),
        executor.handle().clone(),
        AppState::default(),
    )
    .snapshot();
    assert_eq!(recovered.session_id, resumed.session_id);
    assert_eq!(recovered.protected_since, Some(123));
    assert!(recovered.session_active && recovered.identity.is_none());
    assert_eq!(recovered.status, VerificationStatus::Stopped);
    let retried = manager.start(config.clone()).unwrap();
    assert_eq!(retried.session_id, resumed.session_id);
    assert_eq!(retried.session_usage.requests, 7);
    assert!(retried.session_active);
    manager.stop_with_reconnect(true).unwrap();
    let candidate = StartConfig {
        remote_url: "https://rapid.api.redpill.ai".into(),
    };
    let verification = manager.begin_verification(candidate.clone(), true).unwrap();
    assert_eq!(verification.session_id, resumed.session_id);
    assert!(verification.configuration_verification && verification.session_active);
    manager.stop_with_reconnect(true).unwrap();
    let switched = manager.start(candidate).unwrap();
    assert_eq!(switched.session_id, resumed.session_id);
    assert_eq!(switched.protected_since, Some(123));
    manager.stop().unwrap();
    assert!(proxy.session().session_id.is_none());
    assert!(manager.usage.active_session().unwrap().is_none());
    let fresh = manager.start(config).unwrap();
    assert_ne!(fresh.session_id.as_deref(), Some("same-session"));
    assert_eq!(fresh.session_usage.requests, 0);
    assert!(fresh.protected_since.is_some() && !fresh.reconnecting);
    assert!(fresh.session_active);
    manager.stop().unwrap();
}

#[test]
fn stopping_preserves_usage_but_not_the_protection_clock() {
    let mut state = AppState {
        protected_since: Some(123),
        ..AppState::default()
    };
    state.session_usage.requests = 7;
    let stopped = SessionManager::carried(&state);
    assert_eq!(stopped.protected_since, None);
    assert_eq!(stopped.session_usage.requests, 7);
}

fn record(manager: &SessionManager, event: ProxyEvent) {
    manager.record_proxy_events(vec![event]).unwrap();
}

#[tokio::test]
async fn late_usage_after_stop_counts_for_its_session_without_reopening_activity() {
    let (sender, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(sender, Duration::ZERO).unwrap();
    let manager = SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState {
            session_id: Some("active".into()),
            ..AppState::default()
        },
    );
    let late = ProxyEvent {
        generation: proxy.session().generation,
        session_id: "active".into(),
        request_id: "late".into(),
        path: "/v1/responses".into(),
        status: 200,
        input_tokens: Some(31),
        receipt: Some("{}".into()),
        verified: Some(true),
        left_device: true,
        ..ProxyEvent::default()
    };
    manager.stop().unwrap();
    let current = ProxyEvent {
        generation: proxy.session().generation,
        request_id: "current".into(),
        ..late.clone()
    };
    let previous = ProxyEvent {
        session_id: "previous".into(),
        request_id: "previous".into(),
        ..late.clone()
    };
    manager
        .record_proxy_events(vec![late, current, previous])
        .unwrap();
    let state = manager.snapshot();
    assert_eq!(state.activity.len(), 1);
    assert_eq!(state.activity[0].id, "current");
    assert_eq!(state.session_usage.input_tokens, 62);
    assert_eq!(
        manager.usage.receipt("late").unwrap(),
        Some(Some("{}".into()))
    );
    assert_eq!(
        manager
            .usage
            .session_summary("previous")
            .unwrap()
            .input_tokens,
        31
    );
}

#[tokio::test]
async fn cleared_requests_stay_deleted_through_late_usage_verdict_and_rollback() {
    let (sender, _events) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(sender, Duration::ZERO).unwrap();
    let manager = SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState {
            session_id: Some("session".into()),
            ..AppState::default()
        },
    );
    let mut event = ProxyEvent {
        usage_epoch: proxy.usage_epoch(),
        session_id: "session".into(),
        request_id: "before".into(),
        path: "/v1/responses".into(),
        status: 200,
        left_device: true,
        ..ProxyEvent::default()
    };
    record(&manager, event.clone());
    let snapshot = manager.snapshot();
    assert_eq!(snapshot.session_usage.requests, 1);
    assert_eq!(manager.clear_usage().unwrap(), 1);
    event.input_tokens = Some(512);
    let new = ProxyEvent {
        usage_epoch: proxy.usage_epoch(),
        request_id: "after".into(),
        input_tokens: Some(42),
        ..event.clone()
    };
    let verdict = ProxyEvent {
        receipt: Some("{}".into()),
        verified: Some(true),
        ..event.clone()
    };
    manager
        .record_proxy_events(vec![event, new, verdict])
        .unwrap();
    manager.restore_snapshot(snapshot);
    let state = manager.snapshot();
    assert_eq!(state.session_usage.input_tokens, 42);
    assert_eq!(state.activity.len(), 1);
    assert_eq!(state.activity[0].id, "after");
    assert_eq!(manager.usage.receipt("before").unwrap(), None);
    assert_eq!(
        manager.usage.session_summary("session").unwrap().requests,
        1
    );
}

#[tokio::test]
async fn a_verdict_saves_the_checked_receipt_with_its_record() {
    let (events, _) = tokio::sync::mpsc::channel(8);
    let manager = SessionManager::new(
        ProxyState::new(events, std::time::Duration::ZERO).unwrap(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    );
    let generation = manager.lock().unwrap().generation;
    let receipt = r#"{"api_version":"aci/1","receipt_id":"rcpt-1"}"#;

    record(
        &manager,
        ProxyEvent {
            usage_epoch: 0,
            generation,
            request_id: "request-1".to_string(),
            session_id: "session-1".to_string(),
            agent: Some("codex".to_string()),
            method: "POST".to_string(),
            path: "/v1/responses".to_string(),
            model: Some("test-model".to_string()),
            status: 200,
            streamed: true,
            receipt_id: Some("rcpt-1".to_string()),
            receipt: Some(receipt.to_string()),
            verified: Some(true),
            detail: "receipt verified".to_string(),
            at: 1,
            local_policy_applied: Some(true),
            rewritten: Some(false),
            left_device: true,
            ..ProxyEvent::default()
        },
    );

    assert_eq!(
        manager.usage.receipt("request-1").unwrap(),
        Some(Some(receipt.to_string()))
    );
}

#[tokio::test]
async fn response_interruption_survives_usage_updates_and_revocation_takes_precedence() {
    let (events, _) = tokio::sync::mpsc::channel(8);
    let manager = SessionManager::new(
        ProxyState::new(events, std::time::Duration::ZERO).unwrap(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(WaitingSidecar),
        Handle::current(),
        AppState::default(),
    );
    let generation = manager.lock().unwrap().generation;
    let event = |status, response_interruption| ProxyEvent {
        usage_epoch: 0,
        generation,
        request_id: "request-1".into(),
        session_id: "session-1".into(),
        agent: Some("codex".into()),
        method: "POST".into(),
        path: "/v1/responses".into(),
        status,
        streamed: true,
        receipt_id: Some("rcpt-1".into()),
        response_interruption,
        detail: String::new(),
        at: 1,
        left_device: true,
        ..ProxyEvent::default()
    };
    let check = |expected| {
        let stored = manager.usage.get("request-1").unwrap().unwrap();
        let current = &manager.snapshot().activity[0];
        assert_eq!(stored.response_interruption, Some(expected));
        assert_eq!(current.response_interruption, Some(expected));
        assert_eq!(stored.status, current.status);
        assert_eq!(stored.verified, None);
        assert_eq!(current.verified, None);
    };

    record(
        &manager,
        event(200, Some(ResponseInterruption::ClientCancelled)),
    );
    record(&manager, event(200, None));
    check(ResponseInterruption::ClientCancelled);

    record(
        &manager,
        event(502, Some(ResponseInterruption::ProtectionRevoked)),
    );
    record(
        &manager,
        event(200, Some(ResponseInterruption::ClientCancelled)),
    );
    check(ResponseInterruption::ProtectionRevoked);
    assert_eq!(manager.usage.get("request-1").unwrap().unwrap().status, 502);
}

use serde_json::json;

fn identity_event(value: serde_json::Value) -> IdentityEvent {
    serde_json::from_value(value).unwrap()
}

fn receipt_activity(id: &str, session_id: &str, status: u16, detail: &str) -> RequestActivity {
    RequestActivity {
        id: id.to_string(),
        session_id: session_id.to_string(),
        method: "POST".to_string(),
        path: "/v1/messages".to_string(),
        model: Some("openai/gpt-oss-20b".to_string()),
        status,
        streamed: true,
        receipt_id: Some("rcpt-merge".to_string()),
        verified: Some(status < 400),
        response_interruption: None,
        detail: detail.to_string(),
        at: 101,
        agent: Some("claude-code".to_string()),
        local_policy_applied: Some(true),
        rewritten: Some(true),
        left_device: true,
        input_tokens: None,
        output_tokens: None,
        cache_read_tokens: None,
        cache_write_tokens: None,
        cost_usd: None,
        image_count: None,
        audio_seconds: None,
        speech_characters: None,
    }
}

#[test]
fn proxy_receipt_and_usage_events_merge_into_one_complete_activity() {
    let store = UsageStore::memory().unwrap();
    let merge_activity = |state: &mut AppState, item| {
        let change = store.record(&[(item, None)]).unwrap().pop().unwrap();
        show_activity(state, change.current);
    };
    let mut state = AppState::default();
    merge_activity(
        &mut state,
        RequestActivity {
            id: "req-merge".to_string(),
            session_id: "session-merge".to_string(),
            method: "POST".to_string(),
            path: "/v1/messages".to_string(),
            model: Some("openai/gpt-oss-20b".to_string()),
            status: 200,
            streamed: true,
            receipt_id: Some("rcpt-merge".to_string()),
            verified: None,
            response_interruption: None,
            detail: "Awaiting receipt verification".to_string(),
            at: 100,
            agent: Some("claude-code".to_string()),
            local_policy_applied: None,
            rewritten: None,
            left_device: true,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            cost_usd: None,
            image_count: None,
            audio_seconds: None,
            speech_characters: None,
        },
    );

    let verdict = receipt_activity("req-merge", "session-merge", 200, "receipt verified");
    merge_activity(&mut state, verdict.clone());

    merge_activity(
        &mut state,
        RequestActivity {
            id: "req-merge".to_string(),
            session_id: "session-merge".to_string(),
            method: "POST".to_string(),
            path: "/v1/messages".to_string(),
            model: Some("openai/gpt-oss-20b".to_string()),
            status: 200,
            streamed: true,
            receipt_id: None,
            verified: None,
            response_interruption: None,
            detail: String::new(),
            at: 102,
            agent: Some("claude-code".to_string()),
            local_policy_applied: None,
            rewritten: None,
            left_device: true,
            input_tokens: Some(1_024),
            output_tokens: Some(256),
            cache_read_tokens: Some(512),
            cache_write_tokens: Some(64),
            cost_usd: Some(0.0042),
            image_count: None,
            audio_seconds: None,
            speech_characters: None,
        },
    );

    assert_eq!(state.activity.len(), 1);
    let item = &state.activity[0];
    assert_eq!(item.id, "req-merge");
    assert_eq!(item.at, 100);
    assert_eq!(item.receipt_id.as_deref(), Some("rcpt-merge"));
    assert_eq!(item.verified, Some(true));
    assert_eq!(item.local_policy_applied, Some(true));
    assert_eq!(item.rewritten, Some(true));
    assert_eq!(item.input_tokens, Some(1_024));
    assert_eq!(item.output_tokens, Some(256));
    assert_eq!(item.cache_read_tokens, Some(512));
    assert_eq!(item.cache_write_tokens, Some(64));
    assert_eq!(item.cost_usd, Some(0.0042));
    let mut timeout = item.clone();
    timeout.status = 504;
    timeout.detail = "Client delivery timed out".into();
    merge_activity(&mut state, timeout);
    merge_activity(&mut state, verdict.clone());
    assert_eq!(state.activity[0].status, 504);
    assert_eq!(state.activity[0].detail, "Client delivery timed out");
    assert_eq!(state.activity[0].input_tokens, Some(1_024));
    let mut pending = state.activity[0].clone();
    pending.id = "req-proof".into();
    pending.status = 502;
    pending.detail.clear();
    pending.verified = None;
    merge_activity(&mut state, pending);
    let withheld = receipt_activity(
        "req-proof",
        "session-merge",
        502,
        "Response withheld: receipt verification failed",
    );
    merge_activity(&mut state, withheld);
    let proof = state
        .activity
        .iter()
        .find(|item| item.id == "req-proof")
        .unwrap();
    assert_eq!(proof.status, 502);
    assert_eq!(
        proof.detail,
        "Response withheld: receipt verification failed"
    );
    assert_eq!(proof.verified, Some(false));
}

/// Clients keep the newest state by its sequence, so every state the manager
/// publishes or returns names this backend and none goes back, including
/// across a start, a stop and a restored snapshot, which rebuild the state.
#[test]
fn published_and_returned_states_carry_this_backend_and_an_increasing_sequence() {
    let executor = tokio::runtime::Runtime::new().unwrap();
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy,
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(StopTrackingLauncher(Arc::new(
            std::sync::atomic::AtomicBool::new(false),
        ))),
        executor.handle().clone(),
        AppState::default(),
    ));
    let published = manager.subscribe();
    let instance = Some(crate::api::version().instance_id.clone());
    let initial = manager.snapshot();
    let started = manager
        .start(StartConfig {
            remote_url: "https://rapid.inference.phala.com".into(),
        })
        .unwrap();
    let stopped = manager.stop().unwrap();
    manager.restore_snapshot(initial.clone());
    let restored = manager.snapshot();
    let states = [&initial, &started, &stopped, &restored];
    for state in states {
        assert_eq!(state.backend_instance, instance);
    }
    for pair in states.windows(2) {
        assert!(pair[0].sequence < pair[1].sequence, "{pair:?}");
    }
    // A snapshot is the published state, content and sequence together.
    assert_eq!(
        serde_json::to_value(&*published.borrow()).unwrap(),
        serde_json::to_value(&restored).unwrap()
    );
}

/// Losing the verifier, whether its task ends or the manager fails it,
/// revokes the proxy session under a new epoch while the protection session
/// goes on; a failure of an older generation changes nothing.
#[test]
fn termination_and_failure_revoke_the_session_under_a_new_epoch() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let executor = tokio::runtime::Runtime::new().unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let (events, _) = tokio::sync::mpsc::channel(8);
    let proxy = ProxyState::new(events, std::time::Duration::ZERO).unwrap();
    let manager = Arc::new(SessionManager::new(
        proxy.clone(),
        Arc::new(UsageStore::memory().unwrap()),
        Arc::new(StopTrackingLauncher(stopped.clone())),
        executor.handle().clone(),
        AppState::default(),
    ));
    let config = StartConfig {
        remote_url: "https://rapid.inference.phala.com".into(),
    };
    let revoked = |epoch| {
        let session = proxy.session();
        let state = manager.subscribe().borrow().clone();
        assert_eq!(session.epoch, epoch);
        assert_eq!(session.session_id, state.session_id);
        assert!(session.session_id.is_some());
        assert!(!session.verified && session.service.is_none() && session.catalog.is_none());
        assert_eq!(state.status, VerificationStatus::Error);
        assert!(state.progress.is_none() && state.catalog.is_none());
        assert!(state.session_active && state.reconnecting);
        state
    };

    manager.start(config.clone()).unwrap();
    let generation = proxy.session().generation;
    manager
        .handle_event(generation, VerifierEvent::Terminated { error: None })
        .unwrap();
    assert_eq!(proxy.session().generation, generation);
    let state = revoked(1);
    assert_eq!(
        state.error.as_deref(),
        Some("Verifier stopped unexpectedly")
    );
    // A task that ended by itself is not stopped again.
    assert!(!stopped.load(Ordering::SeqCst));

    manager.start(config).unwrap();
    let generation = proxy.session().generation;
    manager
        .fail(generation, "The verifier failed".into())
        .unwrap();
    assert_eq!(proxy.session().generation, generation);
    let state = revoked(2);
    assert_eq!(state.error.as_deref(), Some("The verifier failed"));
    assert!(stopped.load(Ordering::SeqCst));

    manager
        .fail(generation - 1, "Stale failure".into())
        .unwrap();
    assert_eq!(manager.subscribe().borrow().error, state.error);
    assert_eq!(proxy.session().epoch, 2);
}

/// A stop keeps the session, the settings and the last verified catalog,
/// and resets the verification. The fixture names every field, so a new
/// `AppState` field fails to compile here until it is sorted into one.
#[test]
fn a_stop_keeps_the_session_and_settings_but_not_the_verification() {
    use desktop_core::contracts::{ConfidentialProfile, ConfigFiles, ProfileAuth, ServiceProvider};
    let previous = AppState {
        backend_instance: Some("instance".into()),
        sequence: 7,
        client_key_revision: 2,
        client_key_available: Some(false),
        backend_connected: Some(true),
        app_outdated: None,
        wake_monitor_available: Some(true),
        status: VerificationStatus::Verified,
        configuration_verification: true,
        progress: Some("Reading the verified model list".into()),
        remote_url: Some("https://tee.example".into()),
        proxy_url: Some("http://127.0.0.1:4180".into()),
        endpoint_error: Some("Port in use".into()),
        identity: Some(parse_identity(&identity_event(json!({
            "tee_type": "tdx",
            "trust_level": "hardware_verified",
            "keyset_digest": "sha256:keyset",
            "keyset_not_after": 2_000_000_000,
            "tls_spki": null,
            "source_provenance": {},
            "service_capabilities": { "serving": "aggregator", "supported_e2ee_versions": [] },
            "verification": {}
        })))),
        checks: vec![VerificationCheck {
            id: "id-1".into(),
            section: "9.1(1)".into(),
            title: "Hardware quote".into(),
            status: "pass".into(),
            detail: "TDX quote verified".into(),
            warning: None,
        }],
        activity: vec![receipt_activity("request", "session", 200, "verified")],
        session_id: Some("session".into()),
        protected_since: Some(100),
        reconnecting: true,
        verification_failed: true,
        session_active: true,
        session_usage: UsageSummary {
            requests: 3,
            ..UsageSummary::default()
        },
        usage_revision: 4,
        error: Some("Verification failed".into()),
        config: StartConfig {
            remote_url: "https://tee.example".into(),
        },
        profiles: vec![ConfidentialProfile {
            id: "profile".into(),
            credential_ref: Some("credential-1".into()),
            name: "Profile".into(),
            provider: ServiceProvider::Custom,
            remote_url: "https://tee.example".into(),
            auth: ProfileAuth::ApiKey,
            credential_saved: true,
            verified_at: Some(1),
        }],
        active_profile_id: "profile".into(),
        local_api: ListenConfig {
            port: 5000,
            ..ListenConfig::default()
        },
        api_key_saved: true,
        catalog: Some(CatalogSummary {
            revision: "revision".into(),
            fetched_at: 1,
            models: Vec::new(),
            removed: vec!["gone".into()],
        }),
        web_ui: desktop_core::contracts::WebUiStatus {
            enabled: true,
            url: Some("http://127.0.0.1:4182".into()),
            ..Default::default()
        },
        config_files: ConfigFiles {
            revision: 5,
            ..ConfigFiles::default()
        },
        agents_revision: 6,
    };
    let reset = [
        "backendConnected",
        "status",
        "configurationVerification",
        "progress",
        "remoteUrl",
        "identity",
        "checks",
        "protectedSince",
        "reconnecting",
        "verificationFailed",
        "error",
    ];
    let json = |state: &AppState| serde_json::to_value(state).unwrap();
    let (fixture, carried, defaults) = (
        json(&previous),
        json(&SessionManager::carried(&previous)),
        json(&AppState::default()),
    );
    assert_eq!(fixture.as_object().unwrap().len(), 32);
    for (field, value) in fixture.as_object().unwrap() {
        // Differs from its default, so keeping it is observable.
        assert_ne!(Some(value), defaults.get(field), "{field}");
        let expected = if reset.contains(&field.as_str()) {
            defaults.get(field)
        } else {
            Some(value)
        };
        assert_eq!(carried.get(field), expected, "{field}");
    }
}

#[test]
fn catalog_summary_lists_the_paths_each_model_serves() {
    let catalog = Catalog::from_remote(
        &json!({ "data": [
            { "id": "kev-4b", "output_modalities": ["decisions"] },
            { "id": "chat", "output_modalities": ["text"], "uncensored": true },
            { "id": "legacy" },
            // A listed `supported_endpoints` decides over the modalities.
            { "id": "flux", "output_modalities": ["image"],
              "supported_endpoints": ["/v1/images/edits"] },
            { "id": "listed-chat", "supported_endpoints": ["/v1/chat/completions"],
              "uncensored": false }
        ]}),
        1,
    )
    .unwrap();
    let summary = catalog_summary(&catalog, None);
    let model = |id| summary.models.iter().find(|model| model.id == id).unwrap();
    let endpoints = |id| model(id).supported_endpoints.clone().unwrap();
    let text = ["/v1/chat/completions", "/v1/messages", "/v1/responses"];

    assert_eq!(endpoints("kev-4b"), ["/v1/systemone"]);
    assert_eq!(endpoints("chat"), text);
    // The Local API routes a model without modality metadata as text and
    // decisions.
    assert_eq!(
        endpoints("legacy"),
        [&text[..], &["/v1/systemone"]].concat()
    );
    assert_eq!(endpoints("flux"), ["/v1/images/edits"]);
    assert_eq!(endpoints("listed-chat"), text);
    assert_eq!(model("chat").uncensored, Some(true));
    assert_eq!(model("listed-chat").uncensored, Some(false));
    assert_eq!(model("legacy").uncensored, None);
}

#[test]
fn catalog_summary_carries_the_deprecation_date_in_unix_seconds() {
    let catalog = Catalog::from_remote(
        &json!({ "data": [
            { "id": "retiring", "deprecation_date": "2026-11-20T00:00:00Z" },
            { "id": "current" }
        ]}),
        1,
    )
    .unwrap();
    let summary = catalog_summary(&catalog, None);
    let date = |id| {
        summary
            .models
            .iter()
            .find(|model| model.id == id)
            .unwrap()
            .deprecation_date
    };
    assert_eq!(date("retiring"), Some(1_795_132_800));
    assert_eq!(date("current"), None);
}

#[test]
fn parsed_checks_keep_a_passed_check_warning() {
    let checks = events::parse_checks(Some(&serde_json::json!({"checks": [
        {"id": "id-1", "section": "9.1(1)", "title": "Quote", "status": "pass",
         "detail": "WARNING: TCB status OutOfDate requires attention",
         "warning": "TCB status OutOfDate requires attention"},
        {"id": "id-2", "section": "9.1(2)", "title": "Nonce", "status": "pass", "detail": "ok"},
    ]})));
    assert_eq!(
        checks[0].warning.as_deref(),
        Some("TCB status OutOfDate requires attention")
    );
    assert_eq!(checks[1].warning, None);
}
