//! Per-provider upstream verifiers that wrap the external bridge, plus the
//! origin/name routing verifier that dispatches to them.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::external::ExternalProviderVerifier;
#[cfg(test)]
use super::external::ProviderVerifierConfigError;
use crate::aci::receipt::{UpstreamVerifiedEvent, VerificationFailure, VerificationResult};
use crate::aci::upstream::ChutesSessionStore;
use crate::aggregator::service::{UpstreamVerificationRequest, UpstreamVerifier};
use crate::aggregator::upstream_config::UpstreamProvider;

#[derive(Debug, Clone)]
pub struct ChutesProviderVerifier {
    verifier: ExternalProviderVerifier,
}

impl ChutesProviderVerifier {
    pub(crate) const VERIFIER_ID: &'static str = "private-ai-verifier/chutes/v1";

    pub fn new(timeout_seconds: u64) -> Self {
        Self::new_with_cache(timeout_seconds, 0)
    }

    pub fn new_with_cache(timeout_seconds: u64, cache_ttl_seconds: u64) -> Self {
        Self {
            verifier: ExternalProviderVerifier::private_inference(
                "chutes",
                UpstreamProvider::Chutes.attestation_scope(),
                timeout_seconds,
                cache_ttl_seconds,
            ),
        }
    }

    pub fn new_with_cache_and_session_store(
        timeout_seconds: u64,
        cache_ttl_seconds: u64,
        session_store: Arc<ChutesSessionStore>,
    ) -> Self {
        Self {
            verifier: ExternalProviderVerifier::private_inference(
                "chutes",
                UpstreamProvider::Chutes.attestation_scope(),
                timeout_seconds,
                cache_ttl_seconds,
            )
            .with_chutes_session_store(session_store),
        }
    }

    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.verifier = self.verifier.with_option("chutes_api_key", api_key);
        self
    }

    pub fn with_basic_auth(mut self, enabled: bool) -> Self {
        self.verifier = self
            .verifier
            .with_option("chutes_basic_auth", enabled.to_string());
        self
    }

    pub fn with_e2ee_api_base(mut self, api_base: impl Into<String>) -> Self {
        self.verifier = self.verifier.with_option("chutes_e2ee_api_base", api_base);
        self
    }

    pub fn with_chute_ids(mut self, chute_ids: BTreeMap<String, String>) -> Self {
        for (model_id, chute_id) in chute_ids {
            self.verifier = self
                .verifier
                .with_option(format!("chutes_chute_id:{model_id}"), chute_id);
        }
        self
    }

    pub fn with_discovery_rounds(mut self, rounds: u64) -> Self {
        self.verifier = self
            .verifier
            .with_option("chutes_e2ee_discovery_rounds", rounds.to_string());
        self
    }

    pub fn with_discovery_interval_seconds(mut self, seconds: u64) -> Self {
        self.verifier = self.verifier.with_option(
            "chutes_e2ee_discovery_interval_seconds",
            seconds.to_string(),
        );
        self
    }

    #[cfg(test)]
    pub(super) fn with_command(
        command: Vec<String>,
        timeout_seconds: u64,
    ) -> Result<Self, ProviderVerifierConfigError> {
        Ok(Self {
            verifier: ExternalProviderVerifier::with_command(
                "chutes",
                UpstreamProvider::Chutes.attestation_scope(),
                command,
                timeout_seconds,
            )?,
        })
    }

    #[cfg(test)]
    pub(super) fn with_command_and_session_store(
        command: Vec<String>,
        timeout_seconds: u64,
        session_store: Arc<ChutesSessionStore>,
    ) -> Result<Self, ProviderVerifierConfigError> {
        Ok(Self {
            verifier: ExternalProviderVerifier::with_command(
                "chutes",
                UpstreamProvider::Chutes.attestation_scope(),
                command,
                timeout_seconds,
            )?
            .with_chutes_session_store(session_store),
        })
    }
}

#[async_trait]
impl UpstreamVerifier for ChutesProviderVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.verify(request).await
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.verifier.cached(request)
    }

    fn cache_remaining(&self, request: &UpstreamVerificationRequest) -> Option<Duration> {
        self.verifier.cache_remaining(request)
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.refresh(request).await
    }

    fn invalidate(&self, request: &UpstreamVerificationRequest) {
        self.verifier.invalidate(request);
    }
}

#[derive(Debug, Clone)]
pub struct TinfoilProviderVerifier {
    verifier: ExternalProviderVerifier,
}

impl TinfoilProviderVerifier {
    pub(crate) const RELEASE_SUBJECT_PREFIX: &str = "tinfoil-release:";

    pub fn new(timeout_seconds: u64) -> Self {
        Self::new_with_cache(timeout_seconds, 0)
    }

    pub fn new_with_cache(timeout_seconds: u64, cache_ttl_seconds: u64) -> Self {
        Self {
            verifier: ExternalProviderVerifier::private_inference(
                "tinfoil",
                UpstreamProvider::Tinfoil.attestation_scope(),
                timeout_seconds,
                cache_ttl_seconds,
            ),
        }
    }

    pub(crate) fn with_accepted_subjects(mut self, subjects: &[String]) -> Self {
        for subject in subjects
            .iter()
            .filter(|subject| subject.starts_with(Self::RELEASE_SUBJECT_PREFIX))
        {
            self.verifier = self
                .verifier
                .with_option(format!("tinfoil_accepted_subject:{subject}"), "true");
        }
        self
    }

    #[cfg(test)]
    pub(super) fn with_command(
        command: Vec<String>,
        timeout_seconds: u64,
    ) -> Result<Self, ProviderVerifierConfigError> {
        Ok(Self {
            verifier: ExternalProviderVerifier::with_command(
                "tinfoil",
                UpstreamProvider::Tinfoil.attestation_scope(),
                command,
                timeout_seconds,
            )?,
        })
    }
}

#[async_trait]
impl UpstreamVerifier for TinfoilProviderVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.verify(request).await
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.verifier.cached(request)
    }

    fn cache_remaining(&self, request: &UpstreamVerificationRequest) -> Option<Duration> {
        self.verifier.cache_remaining(request)
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.refresh(request).await
    }

    fn invalidate(&self, request: &UpstreamVerificationRequest) {
        self.verifier.invalidate(request);
    }
}

#[derive(Debug, Clone)]
pub struct NearAiProviderVerifier {
    verifier: ExternalProviderVerifier,
}

impl NearAiProviderVerifier {
    pub(crate) const VERIFIER_ID: &'static str = "private-ai-verifier/near-ai-gateway/v1";

    pub fn new(timeout_seconds: u64) -> Self {
        Self::new_with_cache(timeout_seconds, 0)
    }

    pub fn new_with_cache(timeout_seconds: u64, cache_ttl_seconds: u64) -> Self {
        Self {
            verifier: ExternalProviderVerifier::private_inference(
                "near-ai",
                UpstreamProvider::NearAi.attestation_scope(),
                timeout_seconds,
                cache_ttl_seconds,
            ),
        }
    }

    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.verifier = self.verifier.with_option("near_ai_api_key", api_key);
        self
    }

    pub(crate) fn with_refresh_lead(mut self, lead: Duration) -> Self {
        self.verifier = self.verifier.with_near_ai_refresh_lead(lead);
        self
    }

    #[cfg(test)]
    pub(super) fn with_command(
        command: Vec<String>,
        timeout_seconds: u64,
    ) -> Result<Self, ProviderVerifierConfigError> {
        Ok(Self {
            verifier: ExternalProviderVerifier::with_command(
                "near-ai",
                UpstreamProvider::NearAi.attestation_scope(),
                command,
                timeout_seconds,
            )?,
        })
    }
}

#[async_trait]
impl UpstreamVerifier for NearAiProviderVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.verify(request).await
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.verifier.cached(request)
    }

    fn cache_remaining(&self, request: &UpstreamVerificationRequest) -> Option<Duration> {
        self.verifier.cache_remaining(request)
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.refresh(request).await
    }

    fn invalidate(&self, request: &UpstreamVerificationRequest) {
        self.verifier.invalidate(request);
    }
}

/// Verifier for one SecretAI SecretVM origin. The external bridge verifies the
/// CPU quote, NVIDIA evidence, SPKI and nonce report-data bindings, and the
/// exact measured workload. An operator workload allowlist is optional.
#[derive(Debug, Clone)]
pub struct SecretAiProviderVerifier {
    verifier: ExternalProviderVerifier,
}

impl SecretAiProviderVerifier {
    pub fn new(timeout_seconds: u64) -> Self {
        Self::new_with_cache(timeout_seconds, 0)
    }

    pub fn new_with_cache(timeout_seconds: u64, cache_ttl_seconds: u64) -> Self {
        Self {
            verifier: ExternalProviderVerifier::private_inference(
                "secret-ai",
                UpstreamProvider::SecretAi.attestation_scope(),
                timeout_seconds,
                cache_ttl_seconds,
            ),
        }
    }

    pub fn with_accepted_subjects(
        mut self,
        workload_ids: impl IntoIterator<Item = String>,
    ) -> Self {
        for workload_id in workload_ids {
            self.verifier = self.verifier.with_option(
                format!("secret_ai_accepted_workload_id:{workload_id}"),
                "true",
            );
        }
        self
    }

    #[cfg(test)]
    pub(super) fn with_command(
        command: Vec<String>,
        timeout_seconds: u64,
    ) -> Result<Self, ProviderVerifierConfigError> {
        Ok(Self {
            verifier: ExternalProviderVerifier::with_command(
                "secret-ai",
                UpstreamProvider::SecretAi.attestation_scope(),
                command,
                timeout_seconds,
            )?,
        })
    }
}

#[async_trait]
impl UpstreamVerifier for SecretAiProviderVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.verify(request).await
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.verifier.cached(request)
    }

    fn cache_remaining(&self, request: &UpstreamVerificationRequest) -> Option<Duration> {
        self.verifier.cache_remaining(request)
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.refresh(request).await
    }

    fn invalidate(&self, request: &UpstreamVerificationRequest) {
        self.verifier.invalidate(request);
    }
}

/// Verifier for per-model Phala Inference Guard or dstack-vllm-proxy endpoints.
/// The external bridge checks the version 2 report's dstack TDX quote, measured
/// compose, and report_data binding (signing address + nonce + custom-domain
/// TLS SPKI). It returns a `tls_spki_sha256` channel binding the
/// [`OpenAICompatibleBackend`] pins on the forward connection.
///
/// (Named "direct" because it is expected to be superseded by an ACI-compatible
/// server; see [`AciServiceUpstreamVerifier`].)
/// Root CA public keys (DER SPKI hex) of the Phala, Base, Ethereum and Fast Ethereum KMSes
/// published at cloud.phala.com/reference-values. The default PhalaDirect KMS
/// allowlist; the static gateway config can replace it.
pub const PUBLISHED_DSTACK_KMS_ROOT_CA_PUBLIC_KEYS: [&str; 4] = [
    "3059301306072a8648ce3d020106082a8648ce3d03010703420004e8e325a477b0bf22800dc927a46c68638938d283fe73d1f9028eeac7028193f3470122193875f598b7addc503e534712ab437b4120776bbac32ddf8897f844ee",
    "3059301306072a8648ce3d020106082a8648ce3d030107034200048bf84f52911056474c207cb50b4e8010d984f8975ea57b8f0c8b17502181c283e93a68a9864ad19f629508cc699f125be3871ec2e26ab0597e5bca4e29b7425f",
    "3059301306072a8648ce3d020106082a8648ce3d03010703420004daad2c8833eae6d5912fdc9b1d088caa771120fab387a019acced35f40951561a97621078a66008aaa15c51420086960be14b24dc326b5c012038fdd68812710",
    "3059301306072a8648ce3d020106082a8648ce3d03010703420004ea1c6e8bc884ba04d64ca8ffe6ceb7d9e23d8e85fb261f31e31dd60bde7a28181ce327c6989d3263a2ca9abbe81dfa218dd7027df22eab479176396b0f4c637e",
];

#[derive(Debug, Clone)]
pub struct PhalaDirectProviderVerifier {
    verifier: ExternalProviderVerifier,
}

impl PhalaDirectProviderVerifier {
    pub(crate) const VERIFIER_ID: &'static str = "private-ai-verifier/phala-direct/v1";

    pub fn new(timeout_seconds: u64) -> Self {
        Self::new_with_cache(timeout_seconds, 0)
    }

    pub fn new_with_cache(timeout_seconds: u64, cache_ttl_seconds: u64) -> Self {
        Self {
            verifier: ExternalProviderVerifier::private_inference(
                "phala-direct",
                UpstreamProvider::PhalaDirect.attestation_scope(),
                timeout_seconds,
                cache_ttl_seconds,
            ),
        }
    }

    /// Bearer token sent on the attestation report request (the proxy's
    /// `/v1/attestation/report` endpoint requires authorization).
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.verifier = self
            .verifier
            .with_option("phala_direct_bearer_token", token);
        self
    }

    /// Optional measured compose pins (`dstack-compose:sha256:<hex>`).
    pub fn with_accepted_subjects(mut self, subjects: impl IntoIterator<Item = String>) -> Self {
        for subject in subjects {
            self.verifier = self
                .verifier
                .with_option(format!("phala_direct_accepted_subject:{subject}"), "true");
        }
        self
    }

    /// Admit a stale, non-revoked platform TCB. The bridge otherwise requires `UpToDate`.
    pub fn with_allow_stale_tcb(mut self, allow_stale: bool) -> Self {
        if allow_stale {
            self.verifier = self.verifier.with_option("allow_stale_tcb", "true");
        }
        self
    }

    /// KMS root CA public keys (DER SPKI hex) the CVM may boot its keys from.
    /// The bridge rejects every upstream when none are given.
    pub fn with_accepted_kms_root_ca_public_keys(
        mut self,
        keys: impl IntoIterator<Item = String>,
    ) -> Self {
        for key in keys {
            self.verifier = self.verifier.with_option(
                format!("accepted_dstack_kms_root_ca_public_key:{key}"),
                "true",
            );
        }
        self
    }

    /// dstack app IDs (hex) the CVM may run as, keyed by the root CA public key
    /// of the KMS that serves them. `None` leaves the app ID unchecked; an
    /// empty map makes the bridge reject every upstream.
    pub fn with_accepted_app_ids(
        mut self,
        app_ids: Option<&BTreeMap<String, Vec<String>>>,
    ) -> Self {
        let Some(app_ids) = app_ids else {
            return self;
        };
        self.verifier = self
            .verifier
            .with_option("accepted_dstack_app_ids_enforced", "true");
        for (kms_root_ca, ids) in app_ids {
            for app_id in ids {
                self.verifier = self.verifier.with_option(
                    format!("accepted_dstack_app_id:{kms_root_ca}:{app_id}"),
                    "true",
                );
            }
        }
        self
    }

    #[cfg(test)]
    pub(super) fn with_command(
        command: Vec<String>,
        timeout_seconds: u64,
    ) -> Result<Self, ProviderVerifierConfigError> {
        Ok(Self {
            verifier: ExternalProviderVerifier::with_command(
                "phala-direct",
                UpstreamProvider::PhalaDirect.attestation_scope(),
                command,
                timeout_seconds,
            )?,
        })
    }
}

#[async_trait]
impl UpstreamVerifier for PhalaDirectProviderVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.verify(request).await
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.verifier.cached(request)
    }

    fn cache_remaining(&self, request: &UpstreamVerificationRequest) -> Option<Duration> {
        self.verifier.cache_remaining(request)
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.refresh(request).await
    }

    fn invalidate(&self, request: &UpstreamVerificationRequest) {
        self.verifier.invalidate(request);
    }
}

/// Verifier for `ArmetAi` upstreams: a per-model Intel TDX endpoint that is
/// not dstack-based. The external bridge fetches a nonce-bound report, verifies
/// the quote with dcap-qvl, requires the verified report_data to commit to the
/// nonce, TLS SPKI, GPU evidence and model id, requires the measured TD
/// (MRTD/RTMR0..3 and launch configuration) to match an operator pin, and
/// requires NRAS-verified GPU evidence. It returns a `tls_spki_sha256` binding that the
/// [`OpenAICompatibleBackend`] pins on the forward connection.
#[derive(Debug, Clone)]
pub struct ArmetAiProviderVerifier {
    verifier: ExternalProviderVerifier,
}

impl ArmetAiProviderVerifier {
    pub fn new(timeout_seconds: u64) -> Self {
        Self::new_with_cache(timeout_seconds, 0)
    }

    pub fn new_with_cache(timeout_seconds: u64, cache_ttl_seconds: u64) -> Self {
        Self {
            verifier: ExternalProviderVerifier::private_inference(
                "armet-ai",
                UpstreamProvider::ArmetAi.attestation_scope(),
                timeout_seconds,
                cache_ttl_seconds,
            ),
        }
    }

    /// Bearer token sent on the attestation report request, when the provider
    /// requires authorization there.
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.verifier = self.verifier.with_option("armet_ai_bearer_token", token);
        self
    }

    /// Measurement pins (`tdx-measurement:sha256:<hex>`). The bridge fails
    /// closed when none are configured.
    pub fn with_accepted_subjects(mut self, subjects: impl IntoIterator<Item = String>) -> Self {
        for subject in subjects {
            self.verifier = self.verifier.with_option(
                format!("armet_ai_accepted_subject:{}", subject.to_ascii_lowercase()),
                "true",
            );
        }
        self
    }

    #[cfg(test)]
    pub(super) fn with_command(
        command: Vec<String>,
        timeout_seconds: u64,
    ) -> Result<Self, ProviderVerifierConfigError> {
        Ok(Self {
            verifier: ExternalProviderVerifier::with_command(
                "armet-ai",
                UpstreamProvider::ArmetAi.attestation_scope(),
                command,
                timeout_seconds,
            )?,
        })
    }

    #[cfg(test)]
    pub(super) fn with_command_and_cache(
        command: Vec<String>,
        timeout_seconds: u64,
        cache_ttl_seconds: u64,
    ) -> Result<Self, ProviderVerifierConfigError> {
        Ok(Self {
            verifier: ExternalProviderVerifier::with_command_and_cache(
                "armet-ai",
                UpstreamProvider::ArmetAi.attestation_scope(),
                command,
                timeout_seconds,
                cache_ttl_seconds,
            )?,
        })
    }
}

#[async_trait]
impl UpstreamVerifier for ArmetAiProviderVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.verify(request).await
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.verifier.cached(request)
    }

    fn cache_remaining(&self, request: &UpstreamVerificationRequest) -> Option<Duration> {
        self.verifier.cache_remaining(request)
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.refresh(request).await
    }

    fn invalidate(&self, request: &UpstreamVerificationRequest) {
        self.verifier.invalidate(request);
    }
}

/// Verifier for `TrustedRouter` upstreams: a Google Cloud Confidential Space
/// gateway origin. The external bridge fetches a fresh nonce-bound OIDC RS256
/// JWT from `/attestation`, verifies its signature against Google's JWKS,
/// checks Confidential Space security posture (`secboot`, `dbgstat`, `swname`,
/// `hwmodel`, non-revoked TCB), requires `submods.container.image_digest` to
/// match an operator pin (`accepted_subjects`), requires `eat_nonce` to bind
/// both the challenge nonce and the live TLS leaf certificate on that same
/// connection, and emits the leaf's `tls_spki_sha256` with router scope.
#[derive(Debug, Clone)]
pub struct TrustedRouterProviderVerifier {
    verifier: ExternalProviderVerifier,
}

impl TrustedRouterProviderVerifier {
    pub fn new(timeout_seconds: u64) -> Self {
        Self::new_with_cache(timeout_seconds, 0)
    }

    pub fn new_with_cache(timeout_seconds: u64, cache_ttl_seconds: u64) -> Self {
        Self {
            verifier: ExternalProviderVerifier::private_inference(
                "trustedrouter",
                UpstreamProvider::TrustedRouter.attestation_scope(),
                timeout_seconds,
                cache_ttl_seconds,
            ),
        }
    }

    /// Measured container image digest pins (`gcp-cs-image:sha256:<hex>`).
    /// The bridge fails closed when none are configured.
    pub fn with_accepted_subjects(mut self, subjects: impl IntoIterator<Item = String>) -> Self {
        for subject in subjects {
            self.verifier = self.verifier.with_option(
                format!(
                    "trustedrouter_accepted_subject:{}",
                    subject.to_ascii_lowercase()
                ),
                "true",
            );
        }
        self
    }

    #[cfg(test)]
    pub(super) fn with_command(
        command: Vec<String>,
        timeout_seconds: u64,
    ) -> Result<Self, ProviderVerifierConfigError> {
        Ok(Self {
            verifier: ExternalProviderVerifier::with_command(
                "trustedrouter",
                UpstreamProvider::TrustedRouter.attestation_scope(),
                command,
                timeout_seconds,
            )?,
        })
    }

    #[cfg(test)]
    pub(super) fn with_command_and_cache(
        command: Vec<String>,
        timeout_seconds: u64,
        cache_ttl_seconds: u64,
    ) -> Result<Self, ProviderVerifierConfigError> {
        Ok(Self {
            verifier: ExternalProviderVerifier::with_command_and_cache(
                "trustedrouter",
                UpstreamProvider::TrustedRouter.attestation_scope(),
                command,
                timeout_seconds,
                cache_ttl_seconds,
            )?,
        })
    }
}

#[async_trait]
impl UpstreamVerifier for TrustedRouterProviderVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.verify(request).await
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.verifier.cached(request)
    }

    fn cache_remaining(&self, request: &UpstreamVerificationRequest) -> Option<Duration> {
        self.verifier.cache_remaining(request)
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifier.refresh(request).await
    }

    fn invalidate(&self, request: &UpstreamVerificationRequest) {
        self.verifier.invalidate(request);
    }
}

struct RoutedUpstreamVerifier {
    origin: String,
    verifier: Arc<dyn UpstreamVerifier>,
}

pub struct RoutingUpstreamVerifier {
    by_name: HashMap<String, RoutedUpstreamVerifier>,
}

impl RoutingUpstreamVerifier {
    pub fn new() -> Self {
        Self {
            by_name: HashMap::new(),
        }
    }

    pub fn add_route(
        mut self,
        name: impl Into<String>,
        origin: impl Into<String>,
        verifier: Arc<dyn UpstreamVerifier>,
    ) -> Self {
        self.by_name.insert(
            name.into(),
            RoutedUpstreamVerifier {
                origin: origin.into(),
                verifier,
            },
        );
        self
    }

    fn verifier_for(
        &self,
        request: &UpstreamVerificationRequest,
    ) -> Result<&Arc<dyn UpstreamVerifier>, String> {
        let route = self.by_name.get(&request.upstream_name).ok_or_else(|| {
            format!(
                "no verifier configured for selected upstream {:?}",
                request.upstream_name
            )
        })?;
        let requested_origin = request.url_origin.as_deref().ok_or_else(|| {
            format!(
                "selected upstream {:?} is missing its URL origin",
                request.upstream_name
            )
        })?;
        if requested_origin != route.origin {
            return Err(format!(
                "selected upstream {:?} requested origin {:?}, expected {:?}",
                request.upstream_name, requested_origin, route.origin
            ));
        }
        Ok(&route.verifier)
    }

    fn failed_event(request: UpstreamVerificationRequest, reason: String) -> UpstreamVerifiedEvent {
        UpstreamVerifiedEvent {
            upstream_name: request.upstream_name,
            model_id: request.model_id,
            url_origin: request.url_origin,
            verifier_id: "routing-upstream-verifier/v1".to_string(),
            result: VerificationResult::Failed,
            required: request.required,
            failure: VerificationFailure::NoVerifier,
            diagnostic: Some(reason),
            ..Default::default()
        }
    }
}

impl Default for RoutingUpstreamVerifier {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl UpstreamVerifier for RoutingUpstreamVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        match self.verifier_for(&request) {
            Ok(verifier) => verifier.verify(request).await,
            Err(reason) => Self::failed_event(request, reason),
        }
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.verifier_for(request).ok()?.cached(request)
    }

    fn cache_remaining(&self, request: &UpstreamVerificationRequest) -> Option<Duration> {
        self.verifier_for(request).ok()?.cache_remaining(request)
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        match self.verifier_for(&request) {
            Ok(verifier) => verifier.refresh(request).await,
            Err(reason) => Self::failed_event(request, reason),
        }
    }

    async fn reverify_instance(
        &self,
        request: UpstreamVerificationRequest,
        previous: &UpstreamVerifiedEvent,
        instance_id: &str,
    ) -> Option<UpstreamVerifiedEvent> {
        self.verifier_for(&request)
            .ok()?
            .reverify_instance(request, previous, instance_id)
            .await
    }

    fn invalidate(&self, request: &UpstreamVerificationRequest) {
        if let Ok(verifier) = self.verifier_for(request) {
            verifier.invalidate(request);
        }
    }
}
