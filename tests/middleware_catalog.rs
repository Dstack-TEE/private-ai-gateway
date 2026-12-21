//! Router-level tests for the in-process middleware catalog relay.
//!
//! Proves that a router built with the in-process middleware routes the model
//! catalog endpoints to the control plane, and that direct-upstream mode keeps
//! its unchanged sub-catalog behavior (404).

use std::sync::Arc;

mod common;

use axum::{
    body::{to_bytes, Body},
    extract::RawQuery,
    http::{HeaderMap, HeaderValue, Request, StatusCode},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use private_ai_gateway::aggregator::service::{
    AciService, AciServiceConfig, FixedClock, InMemoryReceiptStore, TEST_NON_TEE_HOST,
};
use private_ai_gateway::aggregator::upstream_config::{
    UpstreamConfigManager, UpstreamRuntimeOptions, UpstreamVerifierMode,
};
use private_ai_gateway::http::{build_router_with_admin, build_router_with_admin_and_middleware};
use private_ai_gateway::middleware::{hash_api_key, Middleware, MiddlewareConfig, PrefixHashKey};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tower::ServiceExt;

use common::{StaticKeyProvider, StubQuoter};

/// A middleware with a fixed prefix-hash key; the gateway derives the real
/// key from dstack KMS.
fn new_middleware(config: &MiddlewareConfig) -> Result<Middleware, String> {
    Middleware::new(
        PrefixHashKey::new([7; 32]),
        private_ai_gateway::middleware::CacheSaltKey::new([8; 32]),
        config,
    )
}

fn runtime_options() -> UpstreamRuntimeOptions {
    UpstreamRuntimeOptions {
        max_buffered_response_bytes:
            private_ai_gateway::aci::upstream::MAX_BUFFERED_UPSTREAM_RESPONSE_BYTES,
        verifier_mode: UpstreamVerifierMode::Preverified,
        accepted_subjects: vec![],
        accepted_image_digests: vec![],
        accepted_dstack_kms_root_public_keys: vec![],
        pccs_url: None,
        verifier_cache_seconds: 300,
        connect_timeout_seconds: 10,
        read_timeout_seconds: 600,
        verifier_request_timeout_seconds: 60,
        privatemode_proxy: None,
        allow_stale_tcb: false,
        accepted_dstack_kms_root_ca_public_keys: Vec::new(),
        accepted_dstack_app_ids: None,
    }
}

fn build_service() -> (
    tempfile::TempDir,
    Arc<AciService>,
    Arc<UpstreamConfigManager>,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("upstreams.json");
    let manager = Arc::new(UpstreamConfigManager::load(&path, runtime_options()).unwrap());
    let service = Arc::new(
        AciService::new_with_upstream_verifier(
            Arc::new(StaticKeyProvider::default()),
            Arc::new(StubQuoter::default()),
            manager.backend(),
            manager.verifier(),
            Arc::new(InMemoryReceiptStore::default()),
            AciServiceConfig::for_test(),
            Arc::new(FixedClock(1_700_000_000)),
        )
        .unwrap(),
    );
    (directory, service, manager)
}

// Spawn a stub control plane that labels each catalog so the test can prove the
// relay reached the right path, and echoes the query string it received so the
// test can prove catalog filters (e.g. `?zdr=true`) survive the relay. The
// control plane serves catalogs without the `/v1` prefix.
async fn spawn_stub_control() -> String {
    fn key_hash(headers: &HeaderMap) -> Value {
        headers
            .get("x-api-key-hash")
            .and_then(|value| value.to_str().ok())
            .map_or(Value::Null, |hash| json!(hash))
    }
    let app = Router::new()
        .route(
            "/models",
            get(|headers: HeaderMap, RawQuery(q): RawQuery| async move {
                Json(json!({ "data": ["m1"], "source": "control-models", "query": q, "keyHash": key_hash(&headers) }))
            }),
        )
        .route(
            "/models/*rest",
            get(|headers: HeaderMap, RawQuery(q): RawQuery| async move {
                Json(json!({ "data": ["ns"], "source": "control-sub", "query": q, "keyHash": key_hash(&headers) }))
            }),
        )
        .route(
            "/embeddings/models",
            get(|headers: HeaderMap, RawQuery(q): RawQuery| async move {
                Json(json!({ "data": ["e1"], "source": "control-embeddings", "query": q, "keyHash": key_hash(&headers) }))
            }),
        )
        .route(
            "/providers",
            get(|headers: HeaderMap, RawQuery(q): RawQuery| async move {
                Json(json!({ "data": ["p1"], "source": "control-providers", "query": q, "keyHash": key_hash(&headers) }))
            }),
        )
        .route(
            "/endpoints/zdr",
            get(|headers: HeaderMap, RawQuery(q): RawQuery| async move {
                Json(json!({ "data": ["z1"], "source": "control-zdr-endpoints", "query": q, "keyHash": key_hash(&headers) }))
            }),
        )
        .route(
            "/usage",
            get(|headers: HeaderMap| async move {
                Json(json!({ "keyHash": key_hash(&headers) }))
            }),
        )
        .fallback(|| async { Json(json!({ "source": "control-other" })) });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

async fn spawn_usage_status_control(status: StatusCode) -> String {
    let app = Router::new().route(
        "/usage",
        get(move || async move {
            let mut response = (status, Json(json!({ "source": "control-usage" }))).into_response();
            response
                .headers_mut()
                .insert("cache-control", HeaderValue::from_static("no-store"));
            response
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

async fn get_json(app: Router, uri: &str) -> (StatusCode, Value) {
    let resp = app
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("host", TEST_NON_TEE_HOST)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn relays_catalogs_from_control() {
    let control_url = spawn_stub_control().await;
    let middleware = Arc::new(
        new_middleware(&MiddlewareConfig {
            control_url,
            control_token: None,
            control_timeout_ms: Some(2_000),
            control_post_timeout_ms: Some(2_000),
            sse_keepalive_ms: None,
            send_request_features: None,
            provider_names: Default::default(),
        })
        .unwrap(),
    );
    let (_directory, service, manager) = build_service();
    let app = build_router_with_admin_and_middleware(service, manager, None, middleware);

    let (status, body) = get_json(app.clone(), "/v1/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["source"], "control-models");

    let (status, body) = get_json(app.clone(), "/v1/models/my-namespace").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["source"], "control-sub");

    let (status, body) = get_json(app.clone(), "/v1/embeddings/models").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["source"], "control-embeddings");

    let (status, body) = get_json(app.clone(), "/v1/providers").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["source"], "control-providers");

    let (status, body) = get_json(app, "/v1/endpoints/zdr?zdr=true").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["source"], "control-zdr-endpoints");
    assert_eq!(body["query"], "zdr=true");
}

// Catalog filters live in the control plane (`?zdr=true` restricts the catalog
// to zero-data-retention providers). The gateway must relay the query string
// verbatim — dropping it would silently serve an unfiltered catalog to a client
// that asked to filter.
#[tokio::test]
async fn relays_catalog_query_string_to_control() {
    let control_url = spawn_stub_control().await;
    let middleware = Arc::new(
        new_middleware(&MiddlewareConfig {
            control_url,
            control_token: None,
            control_timeout_ms: Some(2_000),
            control_post_timeout_ms: Some(2_000),
            sse_keepalive_ms: None,
            send_request_features: None,
            provider_names: Default::default(),
        })
        .unwrap(),
    );
    let (_directory, service, manager) = build_service();
    let app = build_router_with_admin_and_middleware(service, manager, None, middleware);

    let (status, body) = get_json(app.clone(), "/v1/models?zdr=true").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["query"], "zdr=true");

    // Multiple params survive intact; the gateway does not parse or reorder them.
    let (_, body) = get_json(app.clone(), "/v1/models?zdr=true&foo=bar").await;
    assert_eq!(body["query"], "zdr=true&foo=bar");

    // Sub-catalogs relay it too, alongside the path.
    let (_, body) = get_json(app.clone(), "/v1/models/my-namespace?zdr=true").await;
    assert_eq!(body["source"], "control-sub");
    assert_eq!(body["query"], "zdr=true");

    // Every catalog route relays it — embeddings included. Missing one would
    // serve an unfiltered catalog to a client that asked to filter.
    let (_, body) = get_json(app.clone(), "/v1/embeddings/models?zdr=true").await;
    assert_eq!(body["source"], "control-embeddings");
    assert_eq!(body["query"], "zdr=true");

    // No query string means no trailing `?` is invented.
    let (_, body) = get_json(app, "/v1/models").await;
    assert_eq!(body["query"], Value::Null);
}

// The control plane answers a catalog for the caller, so every catalog route
// relays the hash of the key the request carried, and only the hash. A request
// with no key relays none.
#[tokio::test]
async fn relays_caller_key_hash_to_control() {
    let control_url = spawn_stub_control().await;
    let middleware = Arc::new(
        new_middleware(&MiddlewareConfig {
            control_url,
            control_token: None,
            control_timeout_ms: Some(2_000),
            control_post_timeout_ms: Some(2_000),
            sse_keepalive_ms: None,
            send_request_features: None,
            provider_names: Default::default(),
        })
        .unwrap(),
    );
    let (_directory, service, manager) = build_service();
    let app = build_router_with_admin_and_middleware(service, manager, None, middleware);

    for uri in [
        "/v1/models",
        "/v1/models/my-namespace",
        "/v1/embeddings/models",
        "/v1/providers",
        "/v1/endpoints/zdr",
        "/v1/usage",
    ] {
        let request = Request::builder()
            .uri(uri)
            .header("authorization", "Bearer sk-caller")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["keyHash"], hash_api_key("sk-caller"), "{uri}");

        let (_, body) = get_json(app.clone(), uri).await;
        assert_eq!(body["keyHash"], Value::Null, "{uri}");
    }
}

// A host is TEE-only unless configured otherwise, so a catalog requested there
// must reach the control plane with `tee=true`, whatever the client asked for.
#[tokio::test]
async fn forces_the_tee_filter_on_a_tee_only_host() {
    let control_url = spawn_stub_control().await;
    let middleware = Arc::new(
        new_middleware(&MiddlewareConfig {
            control_url,
            control_token: None,
            control_timeout_ms: Some(2_000),
            control_post_timeout_ms: Some(2_000),
            sse_keepalive_ms: None,
            send_request_features: None,
            provider_names: Default::default(),
        })
        .unwrap(),
    );
    let (_directory, service, manager) = build_service();
    let app = build_router_with_admin_and_middleware(service, manager, None, middleware);

    for path in [
        "/v1/models",
        "/v1/embeddings/models",
        "/v1/providers",
        "/v1/endpoints/zdr",
    ] {
        let request = Request::builder()
            .uri(format!("{path}?tee=false"))
            .header("host", "tee.example")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["query"], "tee=true", "{path}");
    }
}

#[tokio::test]
async fn relays_usage_status_and_cache_control() {
    for status in [StatusCode::UNAUTHORIZED, StatusCode::SERVICE_UNAVAILABLE] {
        let control_url = spawn_usage_status_control(status).await;
        let middleware = Arc::new(
            new_middleware(&MiddlewareConfig {
                control_url,
                control_token: None,
                control_timeout_ms: Some(2_000),
                control_post_timeout_ms: Some(2_000),
                sse_keepalive_ms: None,
                send_request_features: None,
                provider_names: Default::default(),
            })
            .unwrap(),
        );
        let (_directory, service, manager) = build_service();
        let app = build_router_with_admin_and_middleware(service, manager, None, middleware);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/v1/usage")
                    .header("host", TEST_NON_TEE_HOST)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(
            response
                .headers()
                .get("cache-control")
                .and_then(|value| value.to_str().ok()),
            Some("no-store")
        );
    }
}

#[tokio::test]
async fn sub_catalog_paths_outside_the_catalog_tree_are_not_relayed() {
    let control_url = spawn_stub_control().await;
    let middleware = Arc::new(
        new_middleware(&MiddlewareConfig {
            control_url,
            control_token: None,
            control_timeout_ms: Some(2_000),
            control_post_timeout_ms: Some(2_000),
            sse_keepalive_ms: None,
            send_request_features: None,
            provider_names: Default::default(),
        })
        .unwrap(),
    );
    let (_directory, service, manager) = build_service();
    let app = build_router_with_admin_and_middleware(service, manager, None, middleware);

    for uri in [
        "/v1/models/../other",
        "/v1/models/..%2Fother",
        "/v1/models/%2e%2e/other",
        "/v1/models/%2E%2E%2Fother",
        "/v1/models/ns/../../other",
        "/v1/models/ns/..",
        "/v1/models/./ns",
        "/v1/models/..%5Cother",
        "/v1/models/ns//other",
        "/v1/models/ns/",
        "/v1/models/ns%3Ftee=false",
        "/v1/models/ns%23other",
        "/v1/models/ns%25other",
        "/v1/models/ns%20other",
    ] {
        let (status, body) = get_json(app.clone(), uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(body["source"], Value::Null, "{uri}");
    }

    for uri in [
        "/v1/models/my-namespace",
        "/v1/models/providers/some.provider_1",
        "/v1/models/ns/model-1.5:free",
    ] {
        let (status, body) = get_json(app.clone(), uri).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(body["source"], "control-sub", "{uri}");
    }
}

#[tokio::test]
async fn direct_mode_sub_catalogs_remain_not_found() {
    let (_directory, service, manager) = build_service();
    let app = build_router_with_admin(service, manager, None);

    let (status, _) = get_json(app.clone(), "/v1/models/my-namespace").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = get_json(app.clone(), "/v1/embeddings/models").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    for uri in ["/v1/providers", "/v1/endpoints/zdr", "/v1/usage"] {
        let (status, _) = get_json(app.clone(), uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
}
