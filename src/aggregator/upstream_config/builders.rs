//! Backend/verifier construction from upstream config.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use super::dynamic::EmptyUpstreamBackend;
use super::validation::{validate_config, verification_refresh_seconds};
use super::{
    ConfiguredUpstreams, ProviderSessionRegistry, UpstreamConfig, UpstreamConfigError,
    UpstreamProvider, UpstreamRuntimeOptions, UpstreamVerifierMode,
};
use crate::aci::digest;
use crate::aci::upstream::{
    CacheSaltField, ChutesProviderBackend, ChutesSessionStore, ModelRoute, ModelRouterBackend,
    NearAiBackend, OpenAICompatibleBackend, PrivatemodeProviderBackend, PrivatemodeProxyDeployment,
    UpstreamBackend, ZeroGProviderBackend,
};
use crate::aci::verifier::{
    AciServiceUpstreamVerifier, AciServiceVerifierPolicy, ArmetAiProviderVerifier,
    ChutesProviderVerifier, NearAiProviderVerifier, PhalaDirectProviderVerifier,
    PreverifiedUpstreamVerifier, PrivatemodeProviderVerifier, RoutingUpstreamVerifier,
    SecretAiProviderVerifier, TinfoilProviderVerifier, ZeroGProviderVerifier,
};
use crate::aggregator::service::UpstreamVerifier;

pub(super) fn build_state(
    config: &[UpstreamConfig],
    options: &UpstreamRuntimeOptions,
    previous: Option<&ConfiguredUpstreams>,
) -> Result<ConfiguredUpstreams, UpstreamConfigError> {
    validate_config(config)?;
    let reusable = previous.map_or_else(HashMap::new, |previous| {
        config
            .iter()
            .filter_map(|cfg| {
                let previous_cfg = previous.config.iter().find(|old| old.name == cfg.name)?;
                let verifier = previous.verifiers.get(&cfg.name)?;
                (has_verifier_route(cfg, config, options)
                    && has_verifier_route(previous_cfg, &previous.config, options)
                    && verifier_identity(cfg) == verifier_identity(previous_cfg))
                .then(|| (cfg.name.clone(), verifier.clone()))
            })
            .collect()
    });
    let sessions = Arc::new(ProviderSessionRegistry::new(
        config,
        previous.map(|state| state.sessions.as_ref()),
        &reusable,
    ));
    let backend: Arc<dyn UpstreamBackend> = if config.is_empty() {
        Arc::new(EmptyUpstreamBackend)
    } else {
        Arc::new(build_model_router(config, options, sessions.as_ref())?)
    };
    let (verifier, verifiers, rebuilt_verifier_count) =
        build_verifier_with_reuse(config, options, sessions.as_ref(), &reusable)?;
    if previous.is_some() {
        tracing::info!(
            reused_verifiers = reusable.len(),
            rebuilt_verifiers = rebuilt_verifier_count,
            "built upstream configuration for install"
        );
    }
    Ok(ConfiguredUpstreams {
        config: config.to_vec(),
        config_digest: config_digest(config)?,
        backend,
        verifier,
        sessions,
        verifiers,
    })
}

/// The runtime options are immutable for the process lifetime, so they do not
/// participate in this identity. Any new config field defaults to being part
/// of the identity unless it is explicitly cleared here because verifiers do
/// not read it.
fn verifier_identity(cfg: &UpstreamConfig) -> UpstreamConfig {
    let mut identity = cfg.clone();
    identity.models.clear();
    identity.path = None;
    identity.streaming_usage = None;
    identity.read_timeout_seconds = None;
    identity.session_refresh_seconds = None;
    identity
}

fn build_model_router(
    config: &[UpstreamConfig],
    options: &UpstreamRuntimeOptions,
    sessions: &ProviderSessionRegistry,
) -> Result<ModelRouterBackend, UpstreamConfigError> {
    let mut router = ModelRouterBackend::new("model-router");
    for cfg in config {
        let backend = build_provider_backend(cfg, options, sessions)?;
        for (public_model, upstream_model) in &cfg.models {
            router
                .add_route(
                    ModelRoute::new(
                        public_model.clone(),
                        upstream_model.clone(),
                        backend.clone(),
                        format!("{}:{public_model}", cfg.name),
                    )
                    .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?
                    .with_path(cfg.path.clone())
                    .with_streaming_usage(cfg.streaming_usage)
                    .with_cache_salt_field(provider_cache_salt_field(cfg.provider))
                    // NEAR's native JSON contains only text, without duration.
                    .with_force_verbose_json(cfg.provider == UpstreamProvider::NearAi)
                    .with_is_tee(Some(provider_is_tee(cfg.provider))),
                )
                .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?;
        }
    }
    Ok(router)
}

/// Cache controls are an explicit provider capability, not inferred from an
/// OpenAI-compatible wire format. Tags match `UpstreamProvider`'s serde names.
pub(super) fn provider_cache_salt_field(provider: UpstreamProvider) -> Option<CacheSaltField> {
    match provider {
        UpstreamProvider::Chutes => Some(CacheSaltField::CacheSalt("chutes")),
        UpstreamProvider::Privatemode => Some(CacheSaltField::CacheSalt("privatemode")),
        UpstreamProvider::Tinfoil => Some(CacheSaltField::UserCacheSecret("tinfoil")),
        UpstreamProvider::PhalaDirect => Some(CacheSaltField::CacheSalt("phala-direct")),
        UpstreamProvider::NearAi => Some(CacheSaltField::CacheSalt("near-ai")),
        UpstreamProvider::ArmetAi => Some(CacheSaltField::CacheSalt("armet-ai")),
        UpstreamProvider::ZeroGPrivateComputer => {
            Some(CacheSaltField::CacheSalt("0g-private-computer"))
        }
        UpstreamProvider::OpenAiCompatible
        | UpstreamProvider::Anthropic
        | UpstreamProvider::AciService
        | UpstreamProvider::SecretAi => None,
    }
}

/// Whether a provider route may serve `provider.aci_verified` requests. Plain
/// OpenAI-compatible cloud APIs have no provider attestation and are therefore
/// ineligible for that constraint.
pub(super) fn provider_is_tee(provider: UpstreamProvider) -> bool {
    match provider {
        UpstreamProvider::OpenAiCompatible | UpstreamProvider::Anthropic => false,
        UpstreamProvider::AciService
        | UpstreamProvider::Chutes
        | UpstreamProvider::Tinfoil
        | UpstreamProvider::NearAi
        | UpstreamProvider::SecretAi
        | UpstreamProvider::Privatemode
        | UpstreamProvider::PhalaDirect
        | UpstreamProvider::ArmetAi
        | UpstreamProvider::ZeroGPrivateComputer => true,
    }
}

pub(super) fn has_verifier_route(
    cfg: &UpstreamConfig,
    config: &[UpstreamConfig],
    options: &UpstreamRuntimeOptions,
) -> bool {
    provider_is_tee(cfg.provider)
        || match options.verifier_mode {
            UpstreamVerifierMode::None => false,
            UpstreamVerifierMode::Preverified => true,
            UpstreamVerifierMode::AciService => {
                !config.iter().any(|cfg| provider_is_tee(cfg.provider))
                    || cfg
                        .accepted_subjects
                        .as_ref()
                        .is_some_and(|ids| !ids.is_empty())
                    || cfg
                        .accepted_image_digests
                        .as_ref()
                        .is_some_and(|ids| !ids.is_empty())
            }
        }
}

fn build_provider_backend(
    cfg: &UpstreamConfig,
    options: &UpstreamRuntimeOptions,
    sessions: &ProviderSessionRegistry,
) -> Result<Arc<dyn UpstreamBackend>, UpstreamConfigError> {
    let connect_timeout_seconds = cfg
        .connect_timeout_seconds
        .unwrap_or(options.connect_timeout_seconds);
    let read_timeout_seconds = cfg
        .read_timeout_seconds
        .unwrap_or(options.read_timeout_seconds);
    match cfg.provider {
        UpstreamProvider::Chutes => {
            let session_store = sessions.chutes(&cfg.name).ok_or_else(|| {
                UpstreamConfigError::InvalidConfig(format!(
                    "missing Chutes provider session store for upstream {:?}",
                    cfg.name
                ))
            })?;
            Ok(Arc::new(build_chutes_provider_backend(
                cfg,
                options,
                session_store,
            )?))
        }
        UpstreamProvider::Privatemode => {
            let backend = PrivatemodeProviderBackend::new_with_timeouts(
                privatemode_deployment(cfg, options)?,
                connect_timeout_seconds,
                read_timeout_seconds,
            )
            .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?
            .with_name(cfg.name.clone())
            .with_max_buffered_response_bytes(options.max_buffered_response_bytes);
            Ok(Arc::new(backend))
        }
        UpstreamProvider::ZeroGPrivateComputer => Ok(Arc::new(
            ZeroGProviderBackend::new_with_timeouts(
                cfg.base_url.clone(),
                cfg.bearer_token.clone().unwrap_or_default(),
                connect_timeout_seconds,
                read_timeout_seconds,
            )
            .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?
            .with_name(cfg.name.clone())
            .with_max_buffered_response_bytes(options.max_buffered_response_bytes),
        )),
        UpstreamProvider::OpenAiCompatible
        | UpstreamProvider::Anthropic
        | UpstreamProvider::AciService
        | UpstreamProvider::Tinfoil
        | UpstreamProvider::NearAi
        | UpstreamProvider::SecretAi
        | UpstreamProvider::PhalaDirect
        | UpstreamProvider::ArmetAi => {
            let mut backend = OpenAICompatibleBackend::new_with_timeouts(
                cfg.base_url.clone(),
                connect_timeout_seconds,
                read_timeout_seconds,
            )
            .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?
            .with_name(cfg.name.clone())
            .with_max_buffered_response_bytes(options.max_buffered_response_bytes);
            if cfg.provider == UpstreamProvider::Anthropic {
                backend = backend.with_anthropic_protocol();
                if let Some(token) = &cfg.bearer_token {
                    backend = backend.with_anthropic_api_key(token.clone());
                }
            } else if let Some(token) = &cfg.bearer_token {
                backend = backend.with_bearer_token(token.clone());
            }
            backend = backend.with_basic_auth(cfg.basic_auth);
            if cfg.provider == UpstreamProvider::NearAi && !cfg.basic_auth {
                if let Some(token) = cfg.bearer_token.as_ref().filter(|token| !token.is_empty()) {
                    return Ok(Arc::new(
                        NearAiBackend::new(backend, cfg.base_url.clone(), token.clone())
                            .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?,
                    ));
                }
            }
            Ok(Arc::new(backend))
        }
    }
}

pub(super) fn build_chutes_provider_backend(
    cfg: &UpstreamConfig,
    options: &UpstreamRuntimeOptions,
    session_store: Arc<ChutesSessionStore>,
) -> Result<ChutesProviderBackend, UpstreamConfigError> {
    let connect_timeout_seconds = cfg
        .connect_timeout_seconds
        .unwrap_or(options.connect_timeout_seconds);
    let read_timeout_seconds = cfg
        .read_timeout_seconds
        .unwrap_or(options.read_timeout_seconds);
    let mut backend = ChutesProviderBackend::new_with_timeouts(
        cfg.base_url.clone(),
        connect_timeout_seconds,
        read_timeout_seconds,
    )
    .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?
    .with_name(cfg.name.clone())
    .with_max_buffered_response_bytes(options.max_buffered_response_bytes)
    .with_session_store(session_store);
    if let Some(token) = &cfg.bearer_token {
        backend = backend.with_bearer_token(token.clone());
    }
    backend = backend.with_basic_auth(cfg.basic_auth);
    if let Some(base_url) = &cfg.chutes_e2ee_api_base {
        backend = backend.with_e2ee_api_base(base_url.clone());
    }
    if let Some(chute_ids) = &cfg.chutes_chute_ids {
        backend = backend.with_chute_ids(chute_ids.clone());
    }
    Ok(backend)
}

#[cfg(test)]
pub(super) fn build_verifier(
    config: &[UpstreamConfig],
    options: &UpstreamRuntimeOptions,
    sessions: &ProviderSessionRegistry,
) -> Result<Option<Arc<dyn UpstreamVerifier>>, UpstreamConfigError> {
    build_verifier_with_reuse(config, options, sessions, &HashMap::new())
        .map(|(verifier, _, _)| verifier)
}

type VerifierBuild = (
    Option<Arc<dyn UpstreamVerifier>>,
    HashMap<String, Arc<dyn UpstreamVerifier>>,
    usize,
);

fn build_verifier_with_reuse(
    config: &[UpstreamConfig],
    options: &UpstreamRuntimeOptions,
    sessions: &ProviderSessionRegistry,
    reused: &HashMap<String, Arc<dyn UpstreamVerifier>>,
) -> Result<VerifierBuild, UpstreamConfigError> {
    let mut router = RoutingUpstreamVerifier::new();
    let mut verifiers = HashMap::new();
    let mut rebuilt_verifier_count = 0;
    let mut has_routes = false;
    for cfg in config {
        if !has_verifier_route(cfg, config, options) {
            continue;
        }
        if let Some(verifier) = reused.get(&cfg.name) {
            router = router.add_route(
                cfg.name.clone(),
                cfg.base_url.trim_end_matches('/').to_string(),
                verifier.clone(),
            );
            verifiers.insert(cfg.name.clone(), verifier.clone());
            has_routes = true;
            continue;
        }
        let cache_seconds = cfg
            .verifier_cache_seconds
            .unwrap_or(options.verifier_cache_seconds);
        let request_timeout_seconds = cfg
            .verifier_request_timeout_seconds
            .unwrap_or(options.verifier_request_timeout_seconds);
        let verifier: Arc<dyn UpstreamVerifier> = match cfg.provider {
            UpstreamProvider::OpenAiCompatible | UpstreamProvider::Anthropic => {
                match options.verifier_mode {
                    UpstreamVerifierMode::None => continue,
                    UpstreamVerifierMode::Preverified => Arc::new(
                        PreverifiedUpstreamVerifier::new("preverified/out-of-band/v1"),
                    ),
                    UpstreamVerifierMode::AciService => build_aci_service_verifier(cfg, options)?,
                }
            }
            UpstreamProvider::AciService => build_aci_service_verifier(cfg, options)?,
            UpstreamProvider::Chutes => {
                let session_store = sessions.chutes(&cfg.name).ok_or_else(|| {
                    UpstreamConfigError::InvalidConfig(format!(
                        "missing Chutes provider session store for upstream {:?}",
                        cfg.name
                    ))
                })?;
                let mut verifier = ChutesProviderVerifier::new_with_cache_and_session_store(
                    request_timeout_seconds,
                    cache_seconds,
                    session_store,
                );
                if let Some(token) = &cfg.bearer_token {
                    verifier = verifier.with_api_key(token.clone());
                }
                verifier = verifier.with_basic_auth(cfg.basic_auth);
                if let Some(base_url) = &cfg.chutes_e2ee_api_base {
                    verifier = verifier.with_e2ee_api_base(base_url.clone());
                }
                if let Some(chute_ids) = &cfg.chutes_chute_ids {
                    verifier = verifier.with_chute_ids(chute_ids.clone());
                }
                if let Some(rounds) = cfg.chutes_e2ee_discovery_rounds {
                    verifier = verifier.with_discovery_rounds(rounds);
                }
                if let Some(interval) = cfg.chutes_e2ee_discovery_interval_seconds {
                    verifier = verifier.with_discovery_interval_seconds(interval);
                }
                Arc::new(verifier)
            }
            UpstreamProvider::Tinfoil => Arc::new(
                TinfoilProviderVerifier::new_with_cache(request_timeout_seconds, cache_seconds)
                    .with_accepted_subjects(cfg.accepted_subjects.as_deref().unwrap_or_default()),
            ),
            UpstreamProvider::NearAi => {
                let mut verifier =
                    NearAiProviderVerifier::new_with_cache(request_timeout_seconds, cache_seconds);
                if let Some(period) = verification_refresh_seconds(cfg, options) {
                    verifier = verifier.with_refresh_lead(Duration::from_secs(
                        cache_seconds.saturating_sub(period),
                    ));
                }
                if let Some(token) = &cfg.bearer_token {
                    verifier = verifier.with_api_key(token.clone());
                }
                Arc::new(verifier)
            }
            UpstreamProvider::SecretAi => {
                let accepted_subjects = cfg.accepted_subjects.as_deref().unwrap_or_default();
                if accepted_subjects.is_empty() {
                    tracing::warn!(upstream = %cfg.name, "SecretAI has no accepted_subjects workload pin configured");
                }
                let verifier = SecretAiProviderVerifier::new_with_cache(
                    request_timeout_seconds,
                    cache_seconds,
                )
                .with_accepted_subjects(accepted_subjects.iter().cloned());
                Arc::new(verifier)
            }
            UpstreamProvider::Privatemode => Arc::new(
                PrivatemodeProviderVerifier::new(
                    privatemode_deployment(cfg, options)?,
                    cfg.connect_timeout_seconds
                        .unwrap_or(options.connect_timeout_seconds),
                    request_timeout_seconds,
                    cache_seconds,
                )
                .map_err(|err| UpstreamConfigError::InvalidConfig(err.to_string()))?,
            ),
            UpstreamProvider::PhalaDirect => {
                let mut verifier = PhalaDirectProviderVerifier::new_with_cache(
                    request_timeout_seconds,
                    cache_seconds,
                )
                .with_accepted_subjects(cfg.accepted_subjects.clone().unwrap_or_default())
                .with_allow_stale_tcb(options.allow_stale_tcb)
                .with_accepted_kms_root_ca_public_keys(
                    options
                        .accepted_dstack_kms_root_ca_public_keys
                        .iter()
                        .cloned(),
                )
                .with_accepted_app_ids(options.accepted_dstack_app_ids.as_ref());
                if let Some(token) = &cfg.bearer_token {
                    verifier = verifier.with_bearer_token(token.clone());
                }
                Arc::new(verifier)
            }
            // Validation guarantees the token, RPC, contract and subjects are present.
            UpstreamProvider::ZeroGPrivateComputer => Arc::new(
                ZeroGProviderVerifier::new(
                    cfg.base_url.clone(),
                    cfg.bearer_token.clone().unwrap_or_default(),
                    cfg.zg_chain_rpc_url.clone().unwrap_or_default(),
                    cfg.zg_serving_contract.clone().unwrap_or_default(),
                    cfg.pccs_url.clone().or_else(|| options.pccs_url.clone()),
                    request_timeout_seconds,
                    cache_seconds,
                )
                .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?
                .with_accepted_subjects(cfg.accepted_subjects.clone().unwrap_or_default()),
            ),
            UpstreamProvider::ArmetAi => {
                let mut verifier =
                    ArmetAiProviderVerifier::new_with_cache(request_timeout_seconds, cache_seconds)
                        .with_accepted_subjects(cfg.accepted_subjects.clone().unwrap_or_default());
                if let Some(token) = &cfg.bearer_token {
                    verifier = verifier.with_bearer_token(token.clone());
                }
                Arc::new(verifier)
            }
        };
        router = router.add_route(
            cfg.name.clone(),
            cfg.base_url.trim_end_matches('/').to_string(),
            verifier.clone(),
        );
        verifiers.insert(cfg.name.clone(), verifier);
        rebuilt_verifier_count += 1;
        has_routes = true;
    }
    Ok((
        has_routes.then(|| Arc::new(router) as Arc<dyn UpstreamVerifier>),
        verifiers,
        rebuilt_verifier_count,
    ))
}

/// The static, measured sidecar a Privatemode route may select. Mutable route
/// config names it by origin but cannot replace it.
fn privatemode_deployment(
    cfg: &UpstreamConfig,
    options: &UpstreamRuntimeOptions,
) -> Result<Arc<PrivatemodeProxyDeployment>, UpstreamConfigError> {
    let deployment = options.privatemode_proxy.clone().ok_or_else(|| {
        UpstreamConfigError::InvalidConfig(format!(
            "Privatemode upstream {:?} requires static privatemode_proxy gateway config",
            cfg.name
        ))
    })?;
    if cfg.base_url.trim_end_matches('/') != deployment.base_url() {
        return Err(UpstreamConfigError::InvalidConfig(format!(
            "Privatemode upstream {:?} base_url {:?} does not match static proxy endpoint {:?}",
            cfg.name,
            cfg.base_url,
            deployment.base_url()
        )));
    }
    Ok(deployment)
}

fn build_aci_service_verifier(
    cfg: &UpstreamConfig,
    options: &UpstreamRuntimeOptions,
) -> Result<Arc<dyn UpstreamVerifier>, UpstreamConfigError> {
    let policy = AciServiceVerifierPolicy::new(
        cfg.accepted_subjects
            .clone()
            .unwrap_or_else(|| options.accepted_subjects.clone()),
        cfg.accepted_image_digests
            .clone()
            .unwrap_or_else(|| options.accepted_image_digests.clone()),
        cfg.accepted_dstack_kms_root_public_keys
            .clone()
            .unwrap_or_else(|| options.accepted_dstack_kms_root_public_keys.clone()),
    )
    .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?;
    let cache_seconds = cfg
        .verifier_cache_seconds
        .unwrap_or(options.verifier_cache_seconds);
    let connect_timeout_seconds = cfg
        .connect_timeout_seconds
        .unwrap_or(options.connect_timeout_seconds);
    let request_timeout_seconds = cfg
        .verifier_request_timeout_seconds
        .unwrap_or(options.verifier_request_timeout_seconds);
    let pccs_url = cfg.pccs_url.clone().or_else(|| options.pccs_url.clone());
    match pccs_url {
        Some(pccs_url) => Ok(Arc::new(
            AciServiceUpstreamVerifier::new_with_timeouts(
                cfg.base_url.clone(),
                pccs_url,
                policy,
                cache_seconds,
                connect_timeout_seconds,
                request_timeout_seconds,
            )
            .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?
            .with_max_buffered_response_bytes(options.max_buffered_response_bytes),
        )),
        None => Ok(Arc::new(
            AciServiceUpstreamVerifier::with_default_pccs_and_timeouts(
                cfg.base_url.clone(),
                policy,
                cache_seconds,
                connect_timeout_seconds,
                request_timeout_seconds,
            )
            .map_err(|e| UpstreamConfigError::InvalidConfig(e.to_string()))?
            .with_max_buffered_response_bytes(options.max_buffered_response_bytes),
        )),
    }
}

pub(super) fn config_digest(config: &[UpstreamConfig]) -> Result<String, UpstreamConfigError> {
    // A local version stamp over the serialized config, not a protocol artifact.
    let bytes = serde_json::to_vec(config).map_err(|e| {
        UpstreamConfigError::InvalidConfig(format!("failed to serialize upstream config: {e}"))
    })?;
    Ok(digest::sha256_hex(&bytes))
}
