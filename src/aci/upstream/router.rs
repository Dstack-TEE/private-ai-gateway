//! Model-routing backend: dispatches each request to a per-model backend.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;

use super::openai::{request_model_id, rewrite_request_model};
use super::{
    CacheSaltField, PreparedUpstreamRequest, StreamingUsage, UpstreamBackend, UpstreamError,
    UpstreamRequest, UpstreamResponse, UpstreamStreamResponse,
};
use crate::aci::receipt::UpstreamVerifiedEvent;
use crate::aggregator::upstream_config::UpstreamProvider;
use crate::endpoint::Endpoint;

pub struct ModelRoute {
    pub force_verbose_json: bool,
    pub public_model_id: String,
    pub upstream_model_id: String,
    pub upstream: Arc<dyn UpstreamBackend>,
    pub route_id: String,
    /// Per-upstream POST path (e.g. `/v1/messages` for native Anthropic
    /// upstreams). `None` resolves chat-shaped surfaces to
    /// `/v1/chat/completions` and leaves other surfaces on the
    /// caller-supplied path. See [`ModelRouterBackend::prepare`] for the
    /// resolution.
    pub path: Option<String>,
    /// Usage flags requested from this configured upstream deployment.
    pub streaming_usage: Option<StreamingUsage>,
    /// Middleware cache field supported by this provider deployment.
    pub cache_salt_field: Option<CacheSaltField>,
    /// Whether this route's provider is an attested (TEE) provider. `None`
    /// means unclassified and therefore ineligible for requests constrained by
    /// `provider.aci_verified`. See [`PreparedUpstreamRequest::is_tee`].
    pub is_tee: Option<bool>,
    /// The configured provider of this route's upstream, when stated.
    pub provider: Option<UpstreamProvider>,
}

impl ModelRoute {
    pub fn new(
        public_model_id: impl Into<String>,
        upstream_model_id: impl Into<String>,
        upstream: Arc<dyn UpstreamBackend>,
        route_id: impl Into<String>,
    ) -> Result<Self, UpstreamError> {
        let public_model_id = public_model_id.into();
        let upstream_model_id = upstream_model_id.into();
        let route_id = route_id.into();
        if public_model_id.trim().is_empty() {
            return Err(UpstreamError::Routing(
                "public model id must not be empty".to_string(),
            ));
        }
        if upstream_model_id.trim().is_empty() {
            return Err(UpstreamError::Routing(
                "upstream model id must not be empty".to_string(),
            ));
        }
        if route_id.trim().is_empty() {
            return Err(UpstreamError::Routing(
                "route id must not be empty".to_string(),
            ));
        }
        Ok(Self {
            force_verbose_json: false,
            public_model_id,
            upstream_model_id,
            upstream,
            route_id,
            path: None,
            streaming_usage: None,
            cache_salt_field: None,
            is_tee: None,
            provider: None,
        })
    }

    /// Set the per-upstream POST path. A leading `/` is enforced. `None`
    /// leaves the caller-supplied downstream path untouched.
    pub fn with_path(mut self, path: Option<String>) -> Self {
        self.path = path.map(|mut p| {
            if !p.starts_with('/') {
                p.insert(0, '/');
            }
            p
        });
        self
    }

    pub fn with_force_verbose_json(mut self, enabled: bool) -> Self {
        self.force_verbose_json = enabled;
        self
    }

    pub fn with_streaming_usage(mut self, policy: Option<StreamingUsage>) -> Self {
        self.streaming_usage = policy;
        self
    }

    pub fn with_cache_salt_field(mut self, field: Option<CacheSaltField>) -> Self {
        self.cache_salt_field = field;
        self
    }

    /// Classify whether this route's provider is attested (TEE).
    pub fn with_is_tee(mut self, is_tee: Option<bool>) -> Self {
        self.is_tee = is_tee;
        self
    }

    pub fn with_provider(mut self, provider: UpstreamProvider) -> Self {
        self.provider = Some(provider);
        self
    }
}

/// Model-id router for OpenAI-compatible request bodies.
///
/// A route maps one public model id to one concrete upstream and one
/// upstream-accepted model id. The rewrite happens in [`Self::prepare`],
/// before upstream verification and receipt hashing, so the receipt
/// covers the exact bytes sent to the selected upstream.
pub struct ModelRouterBackend {
    name: String,
    routes: HashMap<String, ModelRoute>,
    default_routes: HashMap<String, String>,
    order: Vec<String>,
}

impl ModelRouterBackend {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            routes: HashMap::new(),
            default_routes: HashMap::new(),
            order: Vec::new(),
        }
    }

    pub fn add_route(&mut self, route: ModelRoute) -> Result<(), UpstreamError> {
        if self.routes.contains_key(&route.route_id) {
            return Err(UpstreamError::Routing(format!(
                "duplicate route id {:?}",
                route.route_id
            )));
        }
        if !self.default_routes.contains_key(&route.public_model_id) {
            self.order.push(route.public_model_id.clone());
            self.default_routes
                .insert(route.public_model_id.clone(), route.route_id.clone());
        }
        self.routes.insert(route.route_id.clone(), route);
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    fn route_for(&self, public_model_id: &str) -> Result<&ModelRoute, UpstreamError> {
        let route_id = self.default_routes.get(public_model_id).ok_or_else(|| {
            UpstreamError::Routing(format!("no upstream route for model {public_model_id:?}"))
        })?;
        self.route_for_id(route_id)
    }

    fn route_for_id(&self, route_id: &str) -> Result<&ModelRoute, UpstreamError> {
        self.routes
            .get(route_id)
            .ok_or_else(|| UpstreamError::Routing(format!("unknown target route {route_id:?}")))
    }

    fn route_from_prepared(
        &self,
        req: &PreparedUpstreamRequest,
    ) -> Result<&ModelRoute, UpstreamError> {
        let route_id = req.route_id.as_deref().ok_or_else(|| {
            UpstreamError::Routing("prepared router request is missing route id".to_string())
        })?;
        self.route_for_id(route_id)
    }
}

#[async_trait]
impl UpstreamBackend for ModelRouterBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn url_origin(&self) -> Option<&str> {
        None
    }

    fn route_provider(&self, route_id: &str) -> Option<UpstreamProvider> {
        self.routes.get(route_id)?.provider
    }

    fn prepare(&self, req: UpstreamRequest) -> Result<PreparedUpstreamRequest, UpstreamError> {
        let body_model_id = request_model_id(&req.body).ok_or_else(|| {
            UpstreamError::InvalidRequest(
                "request body must contain a string model field".to_string(),
            )
        })?;
        let route = match req.target_route_id.as_deref() {
            Some(route_id) => self.route_for_id(route_id)?,
            None => self.route_for(&body_model_id)?,
        };
        let mut request = req;
        request.body = rewrite_request_model(&request.body, &route.upstream_model_id)?.into();
        if route.force_verbose_json
            && request.form.as_ref().is_some_and(|form| {
                matches!(
                    **form,
                    crate::middleware::media::MediaForm::Transcription { .. }
                )
            })
        {
            let mut metadata: serde_json::Value = serde_json::from_slice(&request.body)
                .map_err(|e| UpstreamError::InvalidRequest(e.to_string()))?;
            metadata["response_format"] = json!("verbose_json");
            request.body = serde_json::to_vec(&metadata)
                .map_err(|e| UpstreamError::InvalidRequest(e.to_string()))?
                .into();
        }
        // The chat-shaped downstream surfaces (`/v1/chat/completions` and the
        // Anthropic `/v1/messages`) are converted to the upstream's chat
        // request format before they reach here, so both must target the
        // upstream's chat path rather than the downstream surface path: a
        // configured per-upstream path when set (e.g. native Anthropic
        // upstreams use `/v1/messages`), otherwise the OpenAI-compatible
        // `/v1/chat/completions`. The path is resolved explicitly (rather than
        // deferred to the backend default) so the forwarded request is
        // deterministic. Other surfaces (`/v1/completions`, `/v1/embeddings`,
        // `/v1/responses`) keep the caller-supplied path so they route to the
        // matching upstream path.
        let on_chat_surface = request
            .path
            .as_deref()
            .map(|path| path == "/v1/chat/completions" || path == "/v1/messages")
            .unwrap_or(true);
        if on_chat_surface {
            request.path = Some(
                route
                    .path
                    .clone()
                    .unwrap_or_else(|| "/v1/chat/completions".to_string()),
            );
        }
        if let Some(policy) = route.streaming_usage {
            policy.apply(&mut request)?;
        }
        // Consume even on unsupported routes, so no user secret reaches a
        // provider backend. Re-preparing a request cannot apply the salt twice.
        if let (Some(salt), Some(field)) = (request.cache_salt.take(), route.cache_salt_field) {
            field.apply(&mut request, salt)?;
        }
        Ok(PreparedUpstreamRequest {
            request,
            upstream_name: route.upstream.name().to_string(),
            url_origin: route.upstream.url_origin().map(str::to_string),
            model_id: route.upstream_model_id.clone(),
            route_id: Some(route.route_id.clone()),
            is_tee: route.is_tee,
        })
    }

    fn response_protocol(
        &self,
        req: &PreparedUpstreamRequest,
        operation: Endpoint,
    ) -> Option<super::SseProtocol> {
        self.route_from_prepared(req)
            .ok()?
            .upstream
            .response_protocol(req, operation)
    }

    fn requires_verified_binding(&self, req: &PreparedUpstreamRequest) -> bool {
        self.route_from_prepared(req)
            .is_ok_and(|route| route.upstream.requires_verified_binding(req))
    }

    async fn forward(&self, req: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        let prepared = self.prepare(req)?;
        self.forward_prepared(prepared).await
    }

    async fn forward_prepared(
        &self,
        req: PreparedUpstreamRequest,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let route = self.route_from_prepared(&req)?;
        route.upstream.forward(req.request).await
    }

    async fn forward_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let route = self.route_from_prepared(&req)?;
        route.upstream.forward_verified_prepared(req, event).await
    }

    async fn forward_stream(
        &self,
        req: UpstreamRequest,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        let prepared = self.prepare(req)?;
        self.forward_stream_prepared(prepared).await
    }

    async fn forward_stream_prepared(
        &self,
        req: PreparedUpstreamRequest,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        let route = self.route_from_prepared(&req)?;
        route.upstream.forward_stream(req.request).await
    }

    async fn forward_stream_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        let route = self.route_from_prepared(&req)?;
        route
            .upstream
            .forward_stream_verified_prepared(req, event)
            .await
    }

    async fn models(&self) -> Result<UpstreamResponse, UpstreamError> {
        let data = self
            .order
            .iter()
            .filter_map(|public| self.default_routes.get(public))
            .filter_map(|route_id| self.routes.get(route_id))
            .map(|route| {
                json!({
                    "id": route.public_model_id,
                    "object": "model",
                    "owned_by": self.name.as_str(),
                })
            })
            .collect::<Vec<_>>();
        let body = serde_json::to_vec(&json!({
            "object": "list",
            "data": data,
        }))
        .map_err(|e| UpstreamError::Routing(e.to_string()))?;
        Ok(UpstreamResponse {
            status_code: 200,
            body,
            headers: HashMap::from([("content-type".to_string(), "application/json".to_string())]),
            served_instance_id: None,
            response_attestation: None,
        })
    }

    async fn chutes_attestation_report(
        &self,
        model: &str,
    ) -> Result<serde_json::Value, UpstreamError> {
        let route = self.route_for(model)?;
        // The backend resolves the chute by its own upstream model id, the same
        // value the inference path forwards after rewriting the request model.
        route
            .upstream
            .chutes_attestation_report(&route.upstream_model_id)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) struct StubBackend {
        pub(super) name: &'static str,
    }

    #[async_trait]
    impl UpstreamBackend for StubBackend {
        fn response_protocol(
            &self,
            _req: &crate::aci::upstream::PreparedUpstreamRequest,
            _operation: Endpoint,
        ) -> Option<crate::aci::upstream::SseProtocol> {
            None
        }

        fn name(&self) -> &str {
            self.name
        }

        fn url_origin(&self) -> Option<&str> {
            None
        }

        async fn forward(&self, _req: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
            Err(UpstreamError::Transport("not used".to_string()))
        }
    }

    #[test]
    fn cache_salt_respects_resolved_path_and_preserves_direct_requests() {
        use crate::middleware::CacheSaltKey;
        let mut router = ModelRouterBackend::new("router");
        router
            .add_route(
                ModelRoute::new(
                    "public",
                    "public",
                    Arc::new(StubBackend { name: "stub" }),
                    "route",
                )
                .unwrap()
                .with_cache_salt_field(Some(CacheSaltField::CacheSalt("chutes"))),
            )
            .unwrap();
        let original = json!({"model":"public","cache_salt":"caller","user_cache_secret":"raw"});
        for path in [
            "/v1/chat/completions",
            "/completions",
            "/v1/responses",
            "/v1/messages",
            "/v1/embeddings",
            "/v1/images/generations",
            "/v1/audio/transcriptions",
            "/v1/systemone",
        ] {
            let input = UpstreamRequest {
                body: serde_json::to_vec(&original).unwrap().into(),
                path: Some(path.into()),
                ..Default::default()
            };
            let direct = router.prepare(input.clone()).unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&direct.request.body).unwrap(),
                original
            );
            let middleware = router
                .prepare(UpstreamRequest {
                    cache_salt: Some(CacheSaltKey::new([7; 32]).derive(1, None)),
                    ..input
                })
                .unwrap();
            assert!(middleware.request.cache_salt.is_none());
            let body: serde_json::Value = serde_json::from_slice(&middleware.request.body).unwrap();
            if [
                "/v1/chat/completions",
                "/completions",
                "/v1/responses",
                "/v1/messages",
            ]
            .contains(&path)
            {
                assert_eq!(body["cache_salt"].as_str().unwrap().len(), 64);
                assert!(body.get("user_cache_secret").is_none());
                let once = middleware.request.body.clone();
                assert_eq!(
                    router.prepare(middleware.request).unwrap().request.body,
                    once
                );
            } else {
                assert_eq!(body, original);
            }
        }
        // The configured upstream path, rather than the downstream chat path,
        // controls injection.
        let mut custom = ModelRouterBackend::new("router");
        custom
            .add_route(
                ModelRoute::new(
                    "public",
                    "public",
                    Arc::new(StubBackend { name: "stub" }),
                    "route",
                )
                .unwrap()
                .with_path(Some("/v1/embeddings".into()))
                .with_cache_salt_field(Some(CacheSaltField::CacheSalt("chutes"))),
            )
            .unwrap();
        let prepared = custom
            .prepare(UpstreamRequest {
                body: serde_json::to_vec(&original).unwrap().into(),
                path: Some("/v1/chat/completions".into()),
                cache_salt: Some(CacheSaltKey::new([7; 32]).derive(1, None)),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&prepared.request.body).unwrap(),
            original
        );
    }

    #[test]
    fn streaming_usage_is_owned_by_the_selected_deployment() {
        let mut router = ModelRouterBackend::new("router");
        for (id, policy) in [
            ("a", Some(StreamingUsage::Continuous)),
            ("b", Some(StreamingUsage::Final)),
            ("c", None),
        ] {
            router
                .add_route(
                    ModelRoute::new(
                        "public",
                        format!("model-{id}"),
                        Arc::new(StubBackend { name: "fixture" }),
                        id,
                    )
                    .unwrap()
                    .with_streaming_usage(policy),
                )
                .unwrap();
        }
        let body = serde_json::to_vec(&json!({"model":"public", "stream":true,
            "stream_options":{"include_usage":false,"continuous_usage_stats":false,"custom":7}}))
        .unwrap();
        for (id, include, continuous) in
            [("a", true, true), ("b", true, false), ("c", false, false)]
        {
            let prepared = router
                .prepare(UpstreamRequest {
                    body: body.clone().into(),
                    target_route_id: Some(id.into()),
                    ..Default::default()
                })
                .unwrap();
            let actual: serde_json::Value = serde_json::from_slice(&prepared.request.body).unwrap();
            assert_eq!(actual["model"], format!("model-{id}"));
            assert_eq!(actual["stream_options"]["include_usage"], include);
            assert_eq!(
                actual["stream_options"]["continuous_usage_stats"],
                continuous
            );
            assert_eq!(actual["stream_options"]["custom"], 7);
        }
    }

    #[test]
    fn streaming_usage_respects_wire_surface_and_stream_boolean() {
        for (downstream, configured, eligible) in [
            ("/v1/chat/completions", None, true),
            ("/v1/messages", None, true),
            ("/v1/messages", Some("/v1/messages"), false),
            ("/v1/chat/completions", Some("/chat/completions"), true),
            ("/v1/completions", None, true),
            ("/v1/responses", None, false),
            ("/v1/embeddings", None, false),
        ] {
            for stream in [json!(true), json!(false), json!("true"), json!(null)] {
                let mut router = ModelRouterBackend::new("router");
                router
                    .add_route(
                        ModelRoute::new(
                            "public",
                            "actual",
                            Arc::new(StubBackend { name: "fixture" }),
                            "a",
                        )
                        .unwrap()
                        .with_path(configured.map(str::to_string))
                        .with_streaming_usage(Some(StreamingUsage::Continuous)),
                    )
                    .unwrap();
                let body = serde_json::to_vec(&json!({"model":"public", "stream":stream})).unwrap();
                let prepared = router
                    .prepare(UpstreamRequest {
                        body: body.into(),
                        path: Some(downstream.into()),
                        ..Default::default()
                    })
                    .unwrap();
                let actual: serde_json::Value =
                    serde_json::from_slice(&prepared.request.body).unwrap();
                if eligible && stream == json!(true) {
                    assert_eq!(
                        actual["stream_options"],
                        json!({"include_usage":true,"continuous_usage_stats":true})
                    );
                } else {
                    assert!(actual.get("stream_options").is_none());
                }
            }
        }
    }

    #[test]
    fn model_router_routes_duplicate_public_models_by_route_id() {
        let mut router = ModelRouterBackend::new("model-router");
        router
            .add_route(
                ModelRoute::new(
                    "openai/gpt-oss-120b",
                    "near-model",
                    Arc::new(StubBackend { name: "near-ai" }),
                    "near-ai:openai/gpt-oss-120b",
                )
                .unwrap(),
            )
            .unwrap();
        router
            .add_route(
                ModelRoute::new(
                    "openai/gpt-oss-120b",
                    "secret-model",
                    Arc::new(StubBackend {
                        name: "secretai-107",
                    }),
                    "secretai-107:openai/gpt-oss-120b",
                )
                .unwrap(),
            )
            .unwrap();

        let body = br#"{"model":"openai/gpt-oss-120b","messages":[]}"#.to_vec();
        let default_prepared = router
            .prepare(UpstreamRequest {
                body: body.clone().into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(default_prepared.upstream_name, "near-ai");
        assert_eq!(
            request_model_id(&default_prepared.request.body).as_deref(),
            Some("near-model")
        );

        let targeted_prepared = router
            .prepare(UpstreamRequest {
                body: body.into(),
                target_route_id: Some("secretai-107:openai/gpt-oss-120b".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(targeted_prepared.upstream_name, "secretai-107");
        assert_eq!(
            request_model_id(&targeted_prepared.request.body).as_deref(),
            Some("secret-model")
        );
    }

    fn single_route_router(path: Option<String>) -> ModelRouterBackend {
        let mut router = ModelRouterBackend::new("model-router");
        router
            .add_route(
                ModelRoute::new(
                    "openai/gpt-4o",
                    "gpt-4o",
                    Arc::new(StubBackend { name: "openai" }),
                    "openai:gpt-4o",
                )
                .unwrap()
                .with_path(path),
            )
            .unwrap();
        router
    }

    fn prepared_path(router: &ModelRouterBackend, surface: &str) -> Option<String> {
        let body = br#"{"model":"openai/gpt-4o","messages":[]}"#.to_vec();
        router
            .prepare(UpstreamRequest {
                body: body.into(),
                path: Some(surface.to_string()),
                ..Default::default()
            })
            .unwrap()
            .request
            .path
    }

    #[test]
    fn chat_surfaces_resolve_to_chat_completions_for_openai_upstreams() {
        // OpenAI-compatible upstreams configure no per-route path; both chat
        // surfaces must resolve to /v1/chat/completions rather than forwarding
        // the downstream /v1/messages path (which the upstream does not serve,
        // causing an empty-body 500).
        let router = single_route_router(None);
        assert_eq!(
            prepared_path(&router, "/v1/chat/completions").as_deref(),
            Some("/v1/chat/completions")
        );
        assert_eq!(
            prepared_path(&router, "/v1/messages").as_deref(),
            Some("/v1/chat/completions")
        );
    }

    #[test]
    fn chat_surfaces_use_configured_path_for_native_anthropic() {
        // Native Anthropic upstreams pin /v1/messages; both chat surfaces map
        // onto it.
        let router = single_route_router(Some("/v1/messages".to_string()));
        assert_eq!(
            prepared_path(&router, "/v1/chat/completions").as_deref(),
            Some("/v1/messages")
        );
        assert_eq!(
            prepared_path(&router, "/v1/messages").as_deref(),
            Some("/v1/messages")
        );
    }

    #[test]
    fn non_chat_surfaces_keep_caller_path() {
        // Passthrough surfaces are not converted to the chat format, so they
        // must reach the matching upstream path verbatim.
        let router = single_route_router(None);
        assert_eq!(
            prepared_path(&router, "/v1/embeddings").as_deref(),
            Some("/v1/embeddings")
        );
        assert_eq!(
            prepared_path(&router, "/v1/responses").as_deref(),
            Some("/v1/responses")
        );
    }
}
