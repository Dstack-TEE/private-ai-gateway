//! Runtime upstream configuration.
//!
//! The aggregator has exactly one upstream configuration file. Startup
//! loads it if present; an empty or missing file means "no upstreams
//! configured yet". The admin API replaces that same file and swaps the
//! in-memory backend/verifier state atomically.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use rand::Rng;
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;
use tokio::time::Instant;

use serde::{Deserialize, Serialize};

use crate::aci::digest;
use crate::aci::receipt::VerificationResult;
use crate::aci::upstream::{
    ChutesSessionStore, PrivatemodeProxyDeployment, StreamingUsage, UpstreamBackend, UpstreamError,
    UpstreamRequest,
};
use crate::aggregator::service::{UpstreamVerificationRequest, UpstreamVerifier};

mod builders;
mod dynamic;
mod pull;
#[cfg(test)]
mod tests;
mod validation;

pub use pull::{PullRefreshOutcome, UpstreamConfigPuller, UpstreamPullConfig};
pub use validation::parse_config_text;

use builders::{build_chutes_provider_backend, build_state, config_digest};
use dynamic::{DynamicUpstreamBackend, DynamicUpstreamVerifier};
use validation::{
    read_config_file, session_refresh_seconds, snapshot_for, unique_upstream_models,
    validate_config, verification_refresh_seconds, verification_targets, write_config_file,
    UpstreamVerificationTarget,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UpstreamConfig {
    pub name: String,
    #[serde(default)]
    pub provider: UpstreamProvider,
    pub base_url: String,
    /// Per-upstream POST path the generic forwarder targets (e.g.
    /// `/v1/messages` for native Anthropic upstreams), appended to
    /// `base_url`. When omitted, chat-shaped surfaces
    /// (`/v1/chat/completions` and `/v1/messages`) target
    /// `/v1/chat/completions` (the OpenAI-compatible default) and other
    /// surfaces use the downstream path verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming_usage: Option<StreamingUsage>,
    pub models: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
    /// Use HTTP Basic authentication with `bearer_token`. Defaults to Bearer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub basic_auth: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_subjects: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_image_digests: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_dstack_kms_root_public_keys: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pccs_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_cache_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_request_timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_refresh_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_refresh_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chutes_e2ee_api_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chutes_chute_ids: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chutes_e2ee_discovery_rounds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chutes_e2ee_discovery_interval_seconds: Option<u64>,
    /// 0G chain RPC for provider records; may embed a credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zg_chain_rpc_url: Option<String>,
    /// 0G InferenceServing contract address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zg_serving_contract: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PublicUpstreamConfig {
    pub name: String,
    pub provider: UpstreamProvider,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub streaming_usage: Option<StreamingUsage>,
    pub models: BTreeMap<String, String>,
    pub bearer_token_configured: bool,
    pub basic_auth: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepted_subjects: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepted_image_digests: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepted_dstack_kms_root_public_keys: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pccs_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verifier_cache_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connect_timeout_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_timeout_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verifier_request_timeout_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_refresh_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_refresh_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chutes_e2ee_api_base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chutes_chute_ids: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chutes_e2ee_discovery_rounds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chutes_e2ee_discovery_interval_seconds: Option<u64>,
}

impl UpstreamConfig {
    pub fn redacted(&self) -> PublicUpstreamConfig {
        PublicUpstreamConfig {
            name: self.name.clone(),
            provider: self.provider,
            base_url: self.base_url.clone(),
            path: self.path.clone(),
            streaming_usage: self.streaming_usage,
            models: self.models.clone(),
            bearer_token_configured: self.bearer_token.is_some(),
            basic_auth: self.basic_auth,
            accepted_subjects: self.accepted_subjects.clone(),
            accepted_image_digests: self.accepted_image_digests.clone(),
            accepted_dstack_kms_root_public_keys: self.accepted_dstack_kms_root_public_keys.clone(),
            pccs_url: self.pccs_url.clone(),
            verifier_cache_seconds: self.verifier_cache_seconds,
            connect_timeout_seconds: self.connect_timeout_seconds,
            read_timeout_seconds: self.read_timeout_seconds,
            verifier_request_timeout_seconds: self.verifier_request_timeout_seconds,
            verification_refresh_seconds: self.verification_refresh_seconds,
            session_refresh_seconds: self.session_refresh_seconds,
            chutes_e2ee_api_base: self.chutes_e2ee_api_base.clone(),
            chutes_chute_ids: self.chutes_chute_ids.clone(),
            chutes_e2ee_discovery_rounds: self.chutes_e2ee_discovery_rounds,
            chutes_e2ee_discovery_interval_seconds: self.chutes_e2ee_discovery_interval_seconds,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum UpstreamProvider {
    #[default]
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
    /// Native Anthropic API: authenticates with `x-api-key` plus the
    /// required `anthropic-version` header instead of a Bearer token.
    Anthropic,
    AciService,
    Chutes,
    Tinfoil,
    NearAi,
    SecretAi,
    Privatemode,
    PhalaDirect,
    /// A per-model Intel TDX endpoint outside dstack, pinned by its measured TD
    /// (`accepted_subjects`), with mandatory NRAS-verified GPU evidence, and
    /// bound to its attested TLS SPKI.
    ArmetAi,
    /// 0G Private Computer's private tier through the 0G router, verified
    /// per provider and reached only over 0G's E2EE protocol.
    #[serde(rename = "0g-private-computer")]
    ZeroGPrivateComputer,
}

impl UpstreamProvider {
    /// The channel boundary this provider attests. Exhaustive so a new provider
    /// must choose its scope rather than inherit a default.
    pub(crate) fn attestation_scope(self) -> AttestationScope {
        match self {
            UpstreamProvider::NearAi
            | UpstreamProvider::Tinfoil
            | UpstreamProvider::SecretAi
            | UpstreamProvider::Privatemode => AttestationScope::PerRouter,
            UpstreamProvider::Chutes | UpstreamProvider::ZeroGPrivateComputer => {
                AttestationScope::PerInstance
            }
            UpstreamProvider::PhalaDirect | UpstreamProvider::ArmetAi => AttestationScope::PerModel,
            // Plain cloud APIs (OpenAI-compatible, Anthropic) have no verifier
            // and ACI service uses its own, so for all of these this only tunes
            // refresh probe granularity. Per-model is the safe default — it
            // never collapses channels. ACI's real scope is service-dependent
            // (router or model), resolved when ACI becomes a first-party router.
            UpstreamProvider::OpenAiCompatible
            | UpstreamProvider::Anthropic
            | UpstreamProvider::AciService => AttestationScope::PerModel,
        }
    }

    pub(super) fn shares_verification_across_models(self) -> bool {
        self.attestation_scope().is_per_router() && self != Self::NearAi
    }
}

/// The channel boundary a provider's attestation proves, and thus what identifies
/// its attested session: one shared channel for a router or a distinct channel
/// per model or serving instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttestationScope {
    PerRouter,
    PerModel,
    PerInstance,
}

impl AttestationScope {
    /// Routers share one channel across models, so verification is keyed on the
    /// channel alone (model dropped from the cache key).
    pub(crate) fn is_per_router(self) -> bool {
        matches!(self, AttestationScope::PerRouter)
    }

    /// Parse the scope token a provider verifier emits in its result.
    pub(crate) fn from_declared(token: &str) -> Option<Self> {
        match token {
            "router" => Some(Self::PerRouter),
            "model" => Some(Self::PerModel),
            "instance" => Some(Self::PerInstance),
            _ => None,
        }
    }

    /// The wire token for this scope (matches [`Self::from_declared`]).
    pub(crate) fn as_declared(self) -> &'static str {
        match self {
            Self::PerRouter => "router",
            Self::PerModel => "model",
            Self::PerInstance => "instance",
        }
    }
}

#[derive(Debug, Clone)]
pub enum UpstreamVerifierMode {
    None,
    Preverified,
    AciService,
}

impl UpstreamVerifierMode {
    pub fn parse(value: &str) -> Result<Self, UpstreamConfigError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "preverified" => Ok(Self::Preverified),
            "aci-service" => Ok(Self::AciService),
            other => Err(UpstreamConfigError::InvalidConfig(format!(
                "invalid upstream verifier mode {other:?}"
            ))),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UpstreamRuntimeOptions {
    pub max_buffered_response_bytes: usize,
    pub verifier_mode: UpstreamVerifierMode,
    pub accepted_subjects: Vec<String>,
    pub accepted_image_digests: Vec<String>,
    pub accepted_dstack_kms_root_public_keys: Vec<String>,
    pub pccs_url: Option<String>,
    pub verifier_cache_seconds: u64,
    pub connect_timeout_seconds: u64,
    pub read_timeout_seconds: u64,
    pub verifier_request_timeout_seconds: u64,
    /// Statically measured Privatemode sidecar policy. Dynamic upstream config
    /// may select this deployment but cannot replace its endpoint or pins.
    pub privatemode_proxy: Option<Arc<PrivatemodeProxyDeployment>>,
    /// Static gateway policy: admit a stale, non-revoked platform TCB. Upstream
    /// config cannot set it, so TCB policy stays in the attested config.
    pub allow_stale_tcb: bool,
    /// Static gateway policy: dstack KMS root CA public keys (DER SPKI hex) a
    /// PhalaDirect upstream may boot from. Empty rejects every PhalaDirect upstream.
    pub accepted_dstack_kms_root_ca_public_keys: Vec<String>,
    /// Static gateway policy: dstack app IDs (hex) a PhalaDirect upstream may
    /// run as, keyed by KMS root CA public key. `None` leaves the app ID
    /// unchecked; an empty map rejects every PhalaDirect upstream.
    pub accepted_dstack_app_ids: Option<BTreeMap<String, Vec<String>>>,
}

/// Connection details for fetching a model's attestation report from its
/// upstream node. Produced by [`UpstreamConfigManager::attestation_upstream_target`].
#[derive(Debug, Clone)]
pub struct AttestationUpstreamTarget {
    pub max_buffered_response_bytes: usize,
    pub upstream_name: String,
    pub provider: UpstreamProvider,
    /// Base URL with any trailing slash trimmed.
    pub base_url: String,
    /// The upstream's own model id (some providers need it as a query param).
    pub upstream_model_id: String,
    pub bearer_token: Option<String>,
    pub connect_timeout_seconds: u64,
    pub read_timeout_seconds: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpstreamConfigSnapshot {
    pub config_path: String,
    pub config_digest: String,
    pub upstreams: Vec<PublicUpstreamConfig>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UpstreamSessionRefreshResult {
    pub upstream_name: String,
    pub model_id: String,
    pub result: String,
    pub refreshed_nonces: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum UpstreamConfigError {
    #[error("failed to read upstream config {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("failed to write upstream config {path}: {source}")]
    Write {
        path: String,
        source: std::io::Error,
    },
    #[error("invalid upstream config: {0}")]
    InvalidConfig(String),
}

type UpstreamVerifiers = HashMap<String, Arc<dyn UpstreamVerifier>>;

struct ConfiguredUpstreams {
    config: Vec<UpstreamConfig>,
    config_digest: String,
    backend: Arc<dyn UpstreamBackend>,
    verifier: Option<Arc<dyn UpstreamVerifier>>,
    sessions: Arc<ProviderSessionRegistry>,
    verifiers: UpstreamVerifiers,
}

#[derive(Clone)]
pub struct UpstreamConfigManager {
    path: PathBuf,
    options: UpstreamRuntimeOptions,
    state: Arc<RwLock<Arc<ConfiguredUpstreams>>>,
    update_lock: Arc<Mutex<()>>,
    reload: watch::Sender<()>,
}

impl UpstreamConfigManager {
    pub fn load(
        path: impl Into<PathBuf>,
        options: UpstreamRuntimeOptions,
    ) -> Result<Self, UpstreamConfigError> {
        let path = path.into();
        let config = read_config_file(&path)?;
        let state = Arc::new(build_state(&config, &options, None)?);
        Ok(Self {
            path,
            options,
            state: Arc::new(RwLock::new(state)),
            update_lock: Arc::new(Mutex::new(())),
            reload: watch::channel(()).0,
        })
    }

    pub fn backend(&self) -> Arc<dyn UpstreamBackend> {
        Arc::new(DynamicUpstreamBackend {
            state: self.state.clone(),
        })
    }

    pub fn verifier(&self) -> Arc<dyn UpstreamVerifier> {
        Arc::new(DynamicUpstreamVerifier {
            state: self.state.clone(),
        })
    }

    /// Resolve `model` to the first configured upstream that serves it, with the
    /// connection details needed to fetch its attestation report. Carries the
    /// bearer token (so it is not derived from the redacted [`snapshot`]).
    /// Returns `None` when no configured upstream serves `model`.
    pub fn attestation_upstream_target(&self, model: &str) -> Option<AttestationUpstreamTarget> {
        let state = self.state.read().unwrap_or_else(|p| p.into_inner()).clone();
        let cfg = state.config.iter().find(|cfg| {
            cfg.models.contains_key(model) || cfg.models.values().any(|v| v == model)
        })?;
        // `model` is either a public alias (mapped to an upstream id) or already
        // an upstream model id.
        let upstream_model_id = cfg
            .models
            .get(model)
            .cloned()
            .unwrap_or_else(|| model.to_string());
        Some(AttestationUpstreamTarget {
            max_buffered_response_bytes: self.options.max_buffered_response_bytes,
            upstream_name: cfg.name.clone(),
            provider: cfg.provider,
            base_url: cfg.base_url.trim_end_matches('/').to_string(),
            upstream_model_id,
            bearer_token: cfg.bearer_token.clone(),
            connect_timeout_seconds: cfg
                .connect_timeout_seconds
                .unwrap_or(self.options.connect_timeout_seconds),
            read_timeout_seconds: cfg
                .read_timeout_seconds
                .unwrap_or(self.options.read_timeout_seconds),
        })
    }

    pub fn snapshot(&self) -> UpstreamConfigSnapshot {
        let state = self
            .state
            .read()
            .expect("upstream config manager state poisoned")
            .clone();
        snapshot_for(&self.path, &state)
    }

    pub fn replace(
        &self,
        config: Vec<UpstreamConfig>,
    ) -> Result<UpstreamConfigSnapshot, UpstreamConfigError> {
        self.replace_inner(config, false).map(Option::unwrap)
    }

    /// Validate and atomically install a config only when its digest differs.
    /// Pull polling uses this to avoid rewriting the secret-bearing state file
    /// on every unchanged response. The update lock also serializes an admin PUT
    /// racing a pull so an older build cannot overwrite a newer one after it.
    pub fn replace_if_changed(
        &self,
        config: Vec<UpstreamConfig>,
    ) -> Result<Option<UpstreamConfigSnapshot>, UpstreamConfigError> {
        self.replace_inner(config, true)
    }

    fn replace_inner(
        &self,
        config: Vec<UpstreamConfig>,
        skip_unchanged: bool,
    ) -> Result<Option<UpstreamConfigSnapshot>, UpstreamConfigError> {
        let _update = self
            .update_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        validate_config(&config)?;
        if skip_unchanged {
            // The digest depends only on the config, so compare before paying
            // for a full router/verifier build on every unchanged poll.
            let next_digest = config_digest(&config)?;
            let current = self
                .state
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if current.config_digest == next_digest {
                return Ok(None);
            }
        }
        let current = self
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let next = Arc::new(build_state(&config, &self.options, Some(&current))?);
        write_config_file(&self.path, &config)?;
        self.install_state(next.clone());
        Ok(Some(snapshot_for(&self.path, &next)))
    }

    fn install_state(&self, state: Arc<ConfiguredUpstreams>) {
        *self.state.write().unwrap_or_else(|p| p.into_inner()) = state;
        self.reload.send_replace(());
    }

    /// Whether a configured upstream serves `model` as a public model id.
    pub fn configures_model(&self, model: &str) -> bool {
        self.state
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .config
            .iter()
            .any(|cfg| cfg.models.contains_key(model))
    }

    pub fn current_verification_requests(
        &self,
        model: Option<&str>,
        upstream_name: Option<&str>,
        all_routes: bool,
    ) -> Vec<UpstreamVerificationRequest> {
        let state = self.state.read().unwrap_or_else(|p| p.into_inner()).clone();
        let routed_upstream = if !all_routes {
            if let Some(model) = model {
                let Ok(body) = serde_json::to_vec(&serde_json::json!({"model": model})) else {
                    return Vec::new();
                };
                let Ok(prepared) = state.backend.prepare(UpstreamRequest {
                    cache_salt: None,
                    form: None,
                    content_type: None,
                    body: body.into(),
                    path: None,
                    target_route_id: None,
                    headers: HashMap::new(),
                }) else {
                    return Vec::new();
                };
                Some(prepared.upstream_name)
            } else {
                None
            }
        } else {
            None
        };
        state
            .config
            .iter()
            .filter(|cfg| builders::provider_is_tee(cfg.provider))
            .filter(|cfg| upstream_name.is_none_or(|name| cfg.name == name))
            .filter(|cfg| {
                routed_upstream
                    .as_ref()
                    .is_none_or(|name| cfg.name == *name)
            })
            .flat_map(|cfg| {
                verification_targets(std::slice::from_ref(cfg))
                    .into_iter()
                    .filter(move |target| {
                        model.is_none_or(|model| {
                            if cfg.provider.shares_verification_across_models() {
                                cfg.models.contains_key(model)
                            } else {
                                cfg.models.get(model) == Some(&target.model_id)
                            }
                        })
                    })
            })
            .map(|target| target.request())
            .collect()
    }

    pub async fn run_verification_refresh(self: Arc<Self>, permits: Arc<Semaphore>) {
        let mut reload = self.reload.subscribe();
        let mut tasks = JoinSet::new();
        loop {
            reload.borrow_and_update();
            let state = self.state.read().unwrap_or_else(|p| p.into_inner()).clone();
            if let Some(verifier) = &state.verifier {
                for cfg in &state.config {
                    if !builders::has_verifier_route(cfg, &state.config, &self.options) {
                        continue;
                    }
                    let Some(period) = verification_refresh_seconds(cfg, &self.options) else {
                        continue;
                    };
                    let cache_seconds = cfg
                        .verifier_cache_seconds
                        .unwrap_or(self.options.verifier_cache_seconds);
                    let mut targets = verification_targets(std::slice::from_ref(cfg));
                    if cfg.provider == UpstreamProvider::AciService
                        || (matches!(
                            cfg.provider,
                            UpstreamProvider::OpenAiCompatible | UpstreamProvider::Anthropic
                        ) && matches!(
                            self.options.verifier_mode,
                            UpstreamVerifierMode::AciService
                        ))
                    {
                        // ACI-service verifiers keep one cache per service; refresh one representative.
                        targets.truncate(1);
                    }
                    tasks.spawn(refresh_upstream(
                        verifier.clone(),
                        targets,
                        Duration::from_secs(cache_seconds.saturating_sub(period)),
                        Duration::from_secs(period),
                        permits.clone(),
                        |min, max| rand::thread_rng().gen_range(min..=max),
                    ));
                }
            }
            loop {
                tokio::select! {
                    changed = reload.changed() => {
                        if changed.is_err() { return; }
                        break;
                    }
                    result = tasks.join_next(), if !tasks.is_empty() => {
                        if let Some(Err(err)) = result {
                            tracing::error!(error = %err, "upstream verification refresh task failed");
                        }
                    }
                }
            }
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
        }
    }

    pub fn session_refresh_interval_seconds(&self) -> Option<u64> {
        let state = self
            .state
            .read()
            .expect("upstream config manager state poisoned")
            .clone();
        state.verifier.as_ref()?;
        state
            .config
            .iter()
            .filter(|cfg| cfg.provider == UpstreamProvider::Chutes)
            .filter_map(session_refresh_seconds)
            .min()
    }

    pub async fn refresh_provider_sessions(&self) -> Vec<UpstreamSessionRefreshResult> {
        // Clone the `Arc` out of the lock (cheap) and read the config off it —
        // no need to deep-clone the whole config Vec each refresh tick.
        let state = self
            .state
            .read()
            .expect("upstream config manager state poisoned")
            .clone();
        let Some(verifier) = state.verifier.clone() else {
            return Vec::new();
        };
        let sessions = state.sessions.clone();

        let mut results = Vec::new();
        for cfg in state
            .config
            .iter()
            .filter(|cfg| cfg.provider == UpstreamProvider::Chutes)
            .filter(|cfg| session_refresh_seconds(cfg).is_some())
        {
            let Some(session_store) = sessions.chutes(&cfg.name) else {
                continue;
            };
            let backend = match build_chutes_provider_backend(cfg, &self.options, session_store) {
                Ok(backend) => backend,
                Err(err) => {
                    for model_id in unique_upstream_models(cfg) {
                        results.push(UpstreamSessionRefreshResult {
                            upstream_name: cfg.name.clone(),
                            model_id,
                            result: "failed".to_string(),
                            refreshed_nonces: 0,
                            reason: Some(err.to_string()),
                        });
                    }
                    continue;
                }
            };
            let url_origin = Some(cfg.base_url.trim_end_matches('/').to_string());
            for model_id in unique_upstream_models(cfg) {
                let request = UpstreamVerificationRequest {
                    upstream_name: cfg.name.clone(),
                    url_origin: url_origin.clone(),
                    model_id: model_id.clone(),
                    forwarded_body_hash: digest::sha256_hex(b""),
                    required: true,
                };
                let Some(event) = verifier
                    .cached(&request)
                    .filter(|event| event.result == VerificationResult::Verified)
                else {
                    results.push(UpstreamSessionRefreshResult {
                        upstream_name: cfg.name.clone(),
                        model_id,
                        result: "failed".to_string(),
                        refreshed_nonces: 0,
                        reason: Some("no current verification".to_string()),
                    });
                    continue;
                };
                match backend
                    .refresh_verified_sessions_for_model(&model_id, &event)
                    .await
                {
                    Ok(refreshed_nonces) => results.push(UpstreamSessionRefreshResult {
                        upstream_name: cfg.name.clone(),
                        model_id,
                        result: "refreshed".to_string(),
                        refreshed_nonces,
                        reason: None,
                    }),
                    Err(err) => {
                        if matches!(err, UpstreamError::ChannelBindingMismatch(_)) {
                            let refreshed_event = verifier.refresh(request).await;
                            if refreshed_event.result == VerificationResult::Verified {
                                results.push(UpstreamSessionRefreshResult {
                                    upstream_name: cfg.name.clone(),
                                    model_id,
                                    result: "refreshed_via_verifier".to_string(),
                                    refreshed_nonces: 0,
                                    reason: None,
                                });
                                continue;
                            }
                            results.push(UpstreamSessionRefreshResult {
                                upstream_name: cfg.name.clone(),
                                model_id,
                                result: "failed".to_string(),
                                refreshed_nonces: 0,
                                reason: refreshed_event.diagnostic,
                            });
                            continue;
                        }
                        results.push(UpstreamSessionRefreshResult {
                            upstream_name: cfg.name.clone(),
                            model_id,
                            result: "failed".to_string(),
                            refreshed_nonces: 0,
                            reason: Some(err.to_string()),
                        });
                    }
                }
            }
        }
        results
    }
}

#[derive(Default)]
struct ProviderSessionRegistry {
    chutes: HashMap<String, Arc<ChutesSessionStore>>,
}

impl ProviderSessionRegistry {
    fn new(
        config: &[UpstreamConfig],
        previous: Option<&ProviderSessionRegistry>,
        reused: &UpstreamVerifiers,
    ) -> Self {
        let chutes = config
            .iter()
            .filter(|cfg| cfg.provider == UpstreamProvider::Chutes)
            .map(|cfg| {
                let store = reused
                    .contains_key(&cfg.name)
                    .then(|| previous.and_then(|previous| previous.chutes(&cfg.name)))
                    .flatten()
                    .unwrap_or_else(|| Arc::new(ChutesSessionStore::new()));
                (cfg.name.clone(), store)
            })
            .collect();
        Self { chutes }
    }

    fn chutes(&self, upstream_name: &str) -> Option<Arc<ChutesSessionStore>> {
        self.chutes.get(upstream_name).cloned()
    }
}

struct VerificationTargetState {
    target: UpstreamVerificationTarget,
    not_before: Instant,
    last_start: Option<Instant>,
    succeeded: bool,
    failing: bool,
}

async fn refresh_upstream(
    verifier: Arc<dyn UpstreamVerifier>,
    targets: Vec<UpstreamVerificationTarget>,
    lead: Duration,
    period: Duration,
    permits: Arc<Semaphore>,
    sample_retry_delay: fn(Duration, Duration) -> Duration,
) {
    let started = Instant::now();
    let mut targets: Vec<_> = targets
        .into_iter()
        .map(|target| VerificationTargetState {
            target,
            not_before: started,
            last_start: None,
            succeeded: false,
            failing: false,
        })
        .collect();
    let select = |targets: &[VerificationTargetState]| {
        let now = Instant::now();
        let mut selected = None;
        let mut earliest_start = None;
        for (index, state) in targets.iter().enumerate() {
            let expiry = verifier
                .cache_remaining(&state.target.request())
                .map(|remaining| now + remaining);
            // Never-attempted cold targets come first. Warm targets that were
            // verified before this task started keep their cache-driven schedule.
            let (priority, due) = match (state.last_start, expiry) {
                (None, Some(expiry)) => {
                    let due = expiry
                        .checked_sub(lead)
                        .unwrap_or(expiry)
                        .max(state.not_before);
                    ((1, Some(expiry)), due)
                }
                (None, None) => ((0, None), state.not_before),
                (Some(last_start), Some(expiry)) => {
                    let priority = if state.failing {
                        (2, Some(last_start))
                    } else {
                        (1, Some(expiry))
                    };
                    let due = expiry
                        .checked_sub(lead)
                        .unwrap_or(expiry)
                        .max(state.not_before);
                    (priority, due)
                }
                (Some(last_start), None) => ((2, Some(last_start)), state.not_before),
            };
            earliest_start =
                Some(earliest_start.map_or(due, |earliest: Instant| earliest.min(due)));
            if due <= now && selected.as_ref().is_none_or(|(_, key)| priority < *key) {
                selected = Some((index, priority));
            }
        }
        (selected.map(|(index, _)| index), earliest_start)
    };
    loop {
        let (selected, earliest_start) = select(&targets);
        if selected.is_none() {
            let Some(due) = earliest_start else {
                return;
            };
            tokio::time::sleep_until(due).await;
            continue;
        }
        let Ok(permit) = permits.acquire().await else {
            return;
        };
        // Requests can replace caches and sibling deadlines can change while queued.
        let Some(index) = select(&targets).0 else {
            continue;
        };
        let state = &mut targets[index];
        let request = state.target.request();
        if state.succeeded && verifier.cache_remaining(&request).is_none() {
            tracing::warn!(upstream = %request.upstream_name, model = %request.model_id, "upstream verification cache was cold before refresh");
        }
        let refresh_started = Instant::now();
        state.last_start = Some(refresh_started);
        let event = verifier.refresh(request.clone()).await;
        drop(permit);
        let completed = Instant::now();
        if event.result == VerificationResult::Verified {
            state.succeeded = true;
            state.failing = false;
            state.not_before = refresh_started + period;
            if event.freshness_expires_at.is_some() {
                // The verifier already converted the deadline to a monotonic cache cap.
                if let Some(remaining) = verifier.cache_remaining(&request) {
                    let expiry = completed + remaining;
                    // A refresh started inside the lead may return the same deadline.
                    // In that case retry at expiry instead of immediately looping.
                    let due = expiry
                        .checked_sub(lead)
                        .filter(|due| *due > refresh_started)
                        .unwrap_or(expiry);
                    state.not_before = state.not_before.min(due);
                }
            }
        } else {
            state.not_before = if let Some(remaining) = verifier.cache_remaining(&request) {
                let mut delay = remaining;
                if !state.failing {
                    // Sample within the first half of the remaining validity to stagger retries.
                    let retry_delay = sample_retry_delay(remaining / 4, remaining / 2);
                    // Fall back to expiry when the sampled delay would be subsecond.
                    if retry_delay >= Duration::from_secs(1) {
                        delay = retry_delay;
                    }
                }
                completed + delay
            } else {
                refresh_started + period
            };
            state.failing = true;
        }
        if let Some(reason) = &event.diagnostic {
            tracing::warn!(upstream = %request.upstream_name, model = %request.model_id, verifier = %event.verifier_id, result = %event.result.as_str(), reason = %reason, "upstream verification refresh finished");
        } else {
            tracing::info!(upstream = %request.upstream_name, model = %request.model_id, verifier = %event.verifier_id, result = %event.result.as_str(), "upstream verification refresh finished");
        }
    }
}
