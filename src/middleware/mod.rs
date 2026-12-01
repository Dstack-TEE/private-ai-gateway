//! The gateway's optional middleware.
//!
//! When the gateway's optional `middleware` config section is present, the
//! gateway consults the control plane, applies request/response transforms, and
//! forwards completions through the service in-process, and it relays model
//! catalogs from the control plane.

pub mod admission;
pub mod audio;
pub mod cache_salt;
pub mod completion;
pub mod config;
pub mod control;
pub mod errors;
pub mod image_edits;
pub mod images;
pub mod media;
pub mod pricing;
pub mod reasoning;
pub mod request_features;
pub mod request_transform;
pub mod rerank;
pub mod response_transform;
pub mod speech;
pub(crate) mod sse;
pub mod stream_transform;
pub mod types;

use std::collections::HashSet;

use axum::{
    http::{header::CONTENT_TYPE, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};

pub use cache_salt::CacheSaltKey;
pub use completion::CompletionInput;
pub use config::MiddlewareConfig;
pub use control::{hash_api_key, ControlClient};
pub use request_features::PrefixHashKey;

use std::sync::Arc;

use crate::aggregator::service::AciService;
use errors::Surface;

/// Validate buffered JSON metadata and return its upstream allowlist, when applicable.
pub(crate) fn validate_buffered(
    endpoint: request_transform::Endpoint,
    params: &serde_json::Value,
) -> Result<Option<serde_json::Value>, images::RequestError> {
    use request_transform::Endpoint;
    let body = match endpoint {
        Endpoint::ImagesGenerations => {
            images::validate_request(params)?;
            images::upstream_body(params)
        }
        Endpoint::AudioSpeech => {
            speech::validate_request(params)?;
            speech::upstream_body(params)
        }
        Endpoint::Rerank => {
            rerank::validate_request(params)?;
            rerank::upstream_body(params)
        }
        _ => return Ok(None),
    };
    Ok(Some(body))
}

/// Stamp the gateway's request id under the header the surface's SDK reads.
/// It is the id the gateway logs and bills under, so a caller can quote it
/// when a request needs tracing.
pub(crate) fn apply_request_id_header(response: &mut Response, path: &str, request_id: &str) {
    let name = if path == crate::aggregator::service::SYSTEMONE_PATH {
        "x-typesafe-request-id"
    } else {
        match errors::surface_for_path(path) {
            Surface::Anthropic => "request-id",
            Surface::Openai => "x-request-id",
        }
    };
    if let Ok(value) = HeaderValue::from_str(request_id) {
        response.headers_mut().insert(name, value);
    }
}

/// Middleware handle held by the gateway's app state.
pub struct Middleware {
    control: ControlClient,
    sse_keepalive_ms: Option<u64>,
    /// See `MiddlewareConfig::send_request_features`; `None` means on.
    send_request_features: bool,
    /// Keys the consult `prefixHash`; see `request_features::PrefixHashKey`.
    prefix_hash_key: PrefixHashKey,
    cache_salt_key: CacheSaltKey,
    /// Normalized (lowercased) TEE-only host set; see `MiddlewareConfig::tee_only_domains`.
    tee_only_domains: HashSet<String>,
}

impl Middleware {
    pub fn new(
        prefix_hash_key: PrefixHashKey,
        cache_salt_key: CacheSaltKey,
        config: &MiddlewareConfig,
    ) -> Result<Self, String> {
        Ok(Self {
            control: ControlClient::new(config)?,
            sse_keepalive_ms: config.sse_keepalive_ms,
            send_request_features: config.send_request_features.unwrap_or(true),
            prefix_hash_key,
            cache_salt_key,
            tee_only_domains: config
                .tee_only_domains
                .iter()
                .map(|d| d.trim().to_ascii_lowercase())
                .filter(|d| !d.is_empty())
                .collect(),
        })
    }

    /// Whether `host` (an already-normalized `Host` domain from
    /// `request_host_domain`) is a TEE-only host. On these hosts the catalog is
    /// forced to `?tee=true` and completions are forced to attested serving.
    pub fn is_tee_only_domain(&self, host: &str) -> bool {
        self.tee_only_domains.contains(host)
    }

    /// Whether any TEE-only host is configured. A request whose host cannot
    /// be resolved must not bypass those hosts (§1.2 fail closed).
    pub fn has_tee_only_domains(&self) -> bool {
        !self.tee_only_domains.is_empty()
    }

    /// Relay a `/v1/...` catalog request to the control plane, which serves
    /// catalogs without the `/v1` prefix. The control body is returned verbatim
    /// with its status and a forced JSON content type. `api_key_hash` is the
    /// hash of the caller's key, when the request carried one.
    pub async fn handle_catalog(&self, v1_path: &str, api_key_hash: Option<&str>) -> Response {
        let control_path = v1_path.strip_prefix("/v1").unwrap_or(v1_path);
        match self.control.catalog_get(control_path, api_key_hash).await {
            Ok(catalog) => {
                let status =
                    StatusCode::from_u16(catalog.status).unwrap_or(StatusCode::BAD_GATEWAY);
                let mut headers = HeaderMap::new();
                headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                (status, headers, catalog.body).into_response()
            }
            Err(err) => {
                tracing::error!(error = %err, path = control_path, "control catalog request failed");
                control_unavailable_response()
            }
        }
    }

    /// Whether the control-plane catalog at `v1_path` lists `model` by `id`.
    /// Fails closed: an unreachable control plane, a non-200 status, or a body
    /// that is not an OpenAI-shaped model list is an error response.
    pub async fn catalog_lists_model(
        &self,
        v1_path: &str,
        api_key_hash: Option<&str>,
        model: &str,
    ) -> Result<bool, Response> {
        #[derive(serde::Deserialize)]
        struct Catalog {
            data: Vec<Entry>,
        }
        #[derive(serde::Deserialize)]
        struct Entry {
            id: String,
        }
        let control_path = v1_path.strip_prefix("/v1").unwrap_or(v1_path);
        let catalog = match self.control.catalog_get(control_path, api_key_hash).await {
            Ok(catalog) if catalog.status == 200 => catalog,
            Ok(catalog) => {
                tracing::error!(
                    status = catalog.status,
                    path = control_path,
                    "control catalog returned non-200"
                );
                return Err(control_unavailable_response());
            }
            Err(err) => {
                tracing::error!(error = %err, path = control_path, "control catalog request failed");
                return Err(control_unavailable_response());
            }
        };
        match serde_json::from_slice::<Catalog>(&catalog.body) {
            Ok(catalog) => Ok(catalog.data.iter().any(|entry| entry.id == model)),
            Err(err) => {
                tracing::error!(error = %err, path = control_path, "control catalog is not a model list");
                Err(control_unavailable_response())
            }
        }
    }

    /// Run the completion flow: consult the control plane, shape
    /// candidate bodies, forward through the service, and finalize the response.
    pub async fn handle_completion(
        &self,
        service: &Arc<AciService>,
        input: CompletionInput,
    ) -> Response {
        let request_id = input.request_id.clone();
        let endpoint_path = input.endpoint_path;
        let mut response = completion::run(
            &self.control,
            service,
            self.sse_keepalive_ms,
            self.send_request_features,
            &self.prefix_hash_key,
            &self.cache_salt_key,
            input,
        )
        .await;
        apply_request_id_header(&mut response, endpoint_path, &request_id);
        response
    }
}

fn control_unavailable_response() -> Response {
    errors::error_response(
        Surface::Openai,
        502,
        errors::error_type(Surface::Openai, 502),
        "control plane unavailable",
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::to_bytes, routing::get, Json, Router};
    use serde_json::json;
    use tokio::net::TcpListener;

    fn new_middleware(config: &MiddlewareConfig) -> Result<Middleware, String> {
        Middleware::new(
            PrefixHashKey::new([7; 32]),
            CacheSaltKey::new([8; 32]),
            config,
        )
    }

    // Spawn a minimal stub control plane and return its base URL.
    async fn spawn_stub_control() -> String {
        let app = Router::new().route(
            "/models",
            get(|| async { Json(json!({ "data": ["alpha", "beta"] })) }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn handle_catalog_relays_control_response() {
        let base_url = spawn_stub_control().await;
        let middleware = new_middleware(&MiddlewareConfig {
            control_url: base_url,
            control_token: None,
            control_timeout_ms: Some(2_000),
            control_post_timeout_ms: Some(2_000),
            sse_keepalive_ms: None,
            send_request_features: None,
            tee_only_domains: Vec::new(),
        })
        .unwrap();

        let response = middleware.handle_catalog("/v1/models", None).await;
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, json!({ "data": ["alpha", "beta"] }));
    }

    #[tokio::test]
    async fn handle_catalog_reports_control_unavailable() {
        let middleware = new_middleware(&MiddlewareConfig {
            control_url: "http://127.0.0.1:1".to_string(),
            control_token: None,
            control_timeout_ms: Some(200),
            control_post_timeout_ms: Some(200),
            sse_keepalive_ms: None,
            send_request_features: None,
            tee_only_domains: Vec::new(),
        })
        .unwrap();

        let response = middleware.handle_catalog("/v1/models", None).await;
        assert_eq!(response.status().as_u16(), 502);
    }

    #[test]
    fn is_tee_only_domain_matches_normalized_hosts() {
        let middleware = new_middleware(&MiddlewareConfig {
            control_url: "http://control.invalid".to_string(),
            control_token: None,
            control_timeout_ms: Some(200),
            control_post_timeout_ms: Some(200),
            sse_keepalive_ms: None,
            send_request_features: None,
            tee_only_domains: vec!["Tee.Example.com".to_string(), "  ".to_string()],
        })
        .unwrap();
        // Config entries are lowercased on load; the lookup key is an
        // already-normalized host from `request_host_domain`.
        assert!(middleware.is_tee_only_domain("tee.example.com"));
        assert!(!middleware.is_tee_only_domain("api.example.com"));
        // Blank entries are dropped, so an empty host never matches.
        assert!(!middleware.is_tee_only_domain(""));
    }
}
