//! Dynamic backend/verifier wrappers over the swappable upstream config state.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde_json::json;

use super::{ConfiguredUpstreams, UpstreamProvider};
use crate::aci::receipt::{UpstreamVerifiedEvent, VerificationFailure, VerificationResult};
use crate::aci::upstream::{
    PreparedUpstreamRequest, SseProtocol, UpstreamBackend, UpstreamError, UpstreamRequest,
    UpstreamResponse, UpstreamStreamResponse,
};
use crate::aggregator::service::{UpstreamVerificationRequest, UpstreamVerifier};
use crate::endpoint::Endpoint;

pub(super) struct EmptyUpstreamBackend;

#[async_trait]
impl UpstreamBackend for EmptyUpstreamBackend {
    fn response_protocol(
        &self,
        _req: &PreparedUpstreamRequest,
        _operation: Endpoint,
    ) -> Option<SseProtocol> {
        None
    }

    fn name(&self) -> &str {
        "unconfigured"
    }

    fn url_origin(&self) -> Option<&str> {
        None
    }

    fn prepare(&self, _req: UpstreamRequest) -> Result<PreparedUpstreamRequest, UpstreamError> {
        Err(UpstreamError::Routing(
            "no upstreams configured".to_string(),
        ))
    }

    async fn forward(&self, _req: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        Err(UpstreamError::Routing(
            "no upstreams configured".to_string(),
        ))
    }

    async fn forward_stream(
        &self,
        _req: UpstreamRequest,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        Err(UpstreamError::Routing(
            "no upstreams configured".to_string(),
        ))
    }

    async fn models(&self) -> Result<UpstreamResponse, UpstreamError> {
        Ok(UpstreamResponse {
            status_code: 200,
            body: serde_json::to_vec(&json!({"object": "list", "data": []}))
                .map_err(|e| UpstreamError::Routing(e.to_string()))?,
            headers: HashMap::from([("content-type".to_string(), "application/json".to_string())]),
            served_instance_id: None,
            response_attestation: None,
        })
    }
}

pub(super) struct DynamicUpstreamBackend {
    pub(super) state: Arc<RwLock<Arc<ConfiguredUpstreams>>>,
}

impl DynamicUpstreamBackend {
    fn backend(&self) -> Arc<dyn UpstreamBackend> {
        self.state
            .read()
            .expect("upstream config manager state poisoned")
            .backend
            .clone()
    }
}

#[async_trait]
impl UpstreamBackend for DynamicUpstreamBackend {
    fn response_protocol(
        &self,
        req: &PreparedUpstreamRequest,
        operation: Endpoint,
    ) -> Option<SseProtocol> {
        self.backend().response_protocol(req, operation)
    }

    fn name(&self) -> &str {
        "dynamic-upstream-config"
    }

    fn url_origin(&self) -> Option<&str> {
        None
    }

    fn prepare(&self, req: UpstreamRequest) -> Result<PreparedUpstreamRequest, UpstreamError> {
        self.backend().prepare(req)
    }

    fn route_provider(&self, route_id: &str) -> Option<UpstreamProvider> {
        self.backend().route_provider(route_id)
    }

    fn requires_verified_binding(&self, req: &PreparedUpstreamRequest) -> bool {
        self.backend().requires_verified_binding(req)
    }

    async fn forward(&self, req: UpstreamRequest) -> Result<UpstreamResponse, UpstreamError> {
        self.backend().forward(req).await
    }

    async fn forward_prepared(
        &self,
        req: PreparedUpstreamRequest,
    ) -> Result<UpstreamResponse, UpstreamError> {
        self.backend().forward_prepared(req).await
    }

    async fn forward_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamResponse, UpstreamError> {
        self.backend().forward_verified_prepared(req, event).await
    }

    async fn models(&self) -> Result<UpstreamResponse, UpstreamError> {
        self.backend().models().await
    }

    async fn forward_stream(
        &self,
        req: UpstreamRequest,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        self.backend().forward_stream(req).await
    }

    async fn forward_stream_prepared(
        &self,
        req: PreparedUpstreamRequest,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        self.backend().forward_stream_prepared(req).await
    }

    async fn forward_stream_verified_prepared(
        &self,
        req: PreparedUpstreamRequest,
        event: &UpstreamVerifiedEvent,
    ) -> Result<UpstreamStreamResponse, UpstreamError> {
        self.backend()
            .forward_stream_verified_prepared(req, event)
            .await
    }

    async fn chutes_attestation_report(
        &self,
        model: &str,
    ) -> Result<serde_json::Value, UpstreamError> {
        self.backend().chutes_attestation_report(model).await
    }
}

pub(super) struct DynamicUpstreamVerifier {
    pub(super) state: Arc<RwLock<Arc<ConfiguredUpstreams>>>,
}

#[async_trait]
impl UpstreamVerifier for DynamicUpstreamVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        let verifier = self
            .state
            .read()
            .expect("upstream config manager state poisoned")
            .verifier
            .clone();
        match verifier {
            Some(verifier) => verifier.verify(request).await,
            None => UpstreamVerifiedEvent {
                upstream_name: request.upstream_name,
                model_id: request.model_id,
                url_origin: request.url_origin,
                verifier_id: "none".to_string(),
                result: VerificationResult::Failed,
                required: request.required,
                failure: VerificationFailure::NoVerifier,
                ..Default::default()
            },
        }
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.state
            .read()
            .expect("upstream config manager state poisoned")
            .verifier
            .as_ref()?
            .cached(request)
    }

    fn cache_remaining(
        &self,
        request: &UpstreamVerificationRequest,
    ) -> Option<std::time::Duration> {
        self.state
            .read()
            .expect("upstream config manager state poisoned")
            .verifier
            .as_ref()?
            .cache_remaining(request)
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        let verifier = self
            .state
            .read()
            .expect("upstream config manager state poisoned")
            .verifier
            .clone();
        match verifier {
            Some(verifier) => verifier.refresh(request).await,
            None => UpstreamVerifiedEvent {
                upstream_name: request.upstream_name,
                model_id: request.model_id,
                url_origin: request.url_origin,
                verifier_id: "none".to_string(),
                result: VerificationResult::Failed,
                required: request.required,
                failure: VerificationFailure::NoVerifier,
                ..Default::default()
            },
        }
    }

    async fn reverify_instance(
        &self,
        request: UpstreamVerificationRequest,
        previous: &UpstreamVerifiedEvent,
        instance_id: &str,
    ) -> Option<UpstreamVerifiedEvent> {
        let verifier = self
            .state
            .read()
            .expect("upstream config manager state poisoned")
            .verifier
            .clone()?;
        verifier
            .reverify_instance(request, previous, instance_id)
            .await
    }

    fn invalidate(&self, request: &UpstreamVerificationRequest) {
        let verifier = self
            .state
            .read()
            .expect("upstream config manager state poisoned")
            .verifier
            .clone();
        if let Some(verifier) = verifier {
            verifier.invalidate(request);
        }
    }

    fn invalidate_mismatch(
        &self,
        request: &UpstreamVerificationRequest,
        previous: &UpstreamVerifiedEvent,
    ) {
        let verifier = self
            .state
            .read()
            .expect("upstream config manager state poisoned")
            .verifier
            .clone();
        if let Some(verifier) = verifier {
            verifier.invalidate_mismatch(request, previous);
        }
    }

    async fn reverify_mismatch(
        &self,
        request: UpstreamVerificationRequest,
        previous: &UpstreamVerifiedEvent,
    ) -> UpstreamVerifiedEvent {
        let verifier = self
            .state
            .read()
            .expect("upstream config manager state poisoned")
            .verifier
            .clone();
        match verifier {
            Some(verifier) => verifier.reverify_mismatch(request, previous).await,
            None => UpstreamVerifiedEvent {
                upstream_name: request.upstream_name,
                model_id: request.model_id,
                url_origin: request.url_origin,
                verifier_id: "none".to_string(),
                result: VerificationResult::Failed,
                required: request.required,
                failure: VerificationFailure::NoVerifier,
                ..Default::default()
            },
        }
    }
}
