//! Gateway entrypoint.
//!
//! The runtime key provider and quoter are backed by dstack KMS and
//! the dstack TDX quote API through the Rust dstack SDK. There is no
//! ephemeral-key or stub-quote startup path.
//!
//! Configuration. `PRIVATE_AI_GATEWAY_CONFIG_PATH` points at the static gateway
//! JSON config. Gateway policy belongs in that file, not in environment
//! fallbacks. See `docs/configuration-reference.md` for the full config and env
//! reference.
//!
//! | Setting | Environment variable |
//! | --- | --- |
//! | Gateway config path | `PRIVATE_AI_GATEWAY_CONFIG_PATH` |
//!
//! Gateway-owned writable files are derived from `state_dir` in the static
//! config: the active upstream database `upstreams.json` and the
//! attested-session log `sessions.jsonl`.
//!
//! When the static config includes a `middleware` section, the gateway runs the
//! middleware: it consults the control plane at `middleware.control_url`
//! and calls the service directly. Without the section the gateway serves the
//! upstream directly.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use aci_verify::decode_hex_32;
use private_ai_gateway::aci::keys::{KeyProvider, Quoter};
use private_ai_gateway::aci::types::{ServiceCapabilities, SourceProvenance, TlsSpki};
use private_ai_gateway::aci::upstream::{
    PrivatemodeProxyDeployment, DEFAULT_UPSTREAM_CONNECT_TIMEOUT_SECONDS,
    DEFAULT_UPSTREAM_READ_TIMEOUT_SECONDS,
};
use private_ai_gateway::aci::verifier::DEFAULT_VERIFIER_REQUEST_TIMEOUT_SECONDS;
use private_ai_gateway::aggregator::accepted_releases::{
    AcceptedReleases, AcceptedReleasesConfig, AcceptedReleasesPuller, RefreshOutcome,
};
use private_ai_gateway::aggregator::service::{
    AciService, AciServiceConfig, Clock, InMemoryReceiptStore, SystemClock, UpstreamVerifier,
    DEFAULT_ATTESTED_SESSION_TTL_SECONDS, DEFAULT_KEYSET_NOT_AFTER_SECONDS,
};
use private_ai_gateway::aggregator::session_store::JsonlSessionStore;
use private_ai_gateway::aggregator::upstream_config::{
    parse_config_text, PullRefreshOutcome, UpstreamConfigManager, UpstreamConfigPuller,
    UpstreamPullConfig, UpstreamRuntimeOptions, UpstreamVerifierMode,
};
use private_ai_gateway::dstack::{DstackAciProvider, DstackAciProviderConfig};
use private_ai_gateway::http::{build_router_with_admin, build_router_with_admin_and_middleware};
use private_ai_gateway::middleware::{Middleware, MiddlewareConfig, PrefixHashKey};
use rand::Rng;
use rustls::pki_types::{pem::PemObject, CertificateDer};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use x509_parser::prelude::parse_x509_certificate;

const GIT_LAUNCHER_CONFIG_PATH: &str = "/etc/git-launcher/gateway.conf";

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Read a secret mounted as a file, such as a Compose secret. Errors name the
/// path only.
fn secret_file_non_empty(path: &str) -> Result<String, String> {
    let value = std::fs::read_to_string(path)
        .map_err(|err| format!("failed to read secret file {path}: {}", err.kind()))?;
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("secret file {path} is empty"));
    }
    Ok(value.to_string())
}

fn validate_sha256_secret_policy(
    name: &str,
    secret: Option<&str>,
    expected: Option<&str>,
) -> Result<(), String> {
    let Some(expected_bytes) = parse_sha256_policy(name, expected)? else {
        return Ok(());
    };
    let secret = secret.ok_or_else(|| format!("{name}_sha256 requires {name}"))?;
    let actual: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
    if actual != expected_bytes {
        return Err(format!("{name} does not match static {name}_sha256 policy"));
    }
    Ok(())
}

fn parse_sha256_policy(name: &str, expected: Option<&str>) -> Result<Option<[u8; 32]>, String> {
    expected
        .map(|value| {
            let value = value.trim();
            decode_hex_32(value.strip_prefix("sha256:").unwrap_or(value))
                .map_err(|err| format!("invalid {name}_sha256: {err}"))
        })
        .transpose()
}

fn invalid_input(message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message.into())
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GatewayConfigFile {
    bind: Option<String>,
    state_dir: Option<String>,
    upstream_config_seed_path: Option<String>,
    upstream_pull: Option<UpstreamPullConfig>,
    /// A signed list of accepted `phala-direct` releases: where it is
    /// published and which workflow must have signed it. Static so the
    /// attested config, not the mutable upstream table, names the signer.
    accepted_releases: Option<AcceptedReleasesConfig>,
    /// The list to start from. Required with `accepted_releases`: its
    /// `sequence` is the lowest this gateway will ever put in force.
    accepted_releases_seed_path: Option<String>,
    admin_token: Option<String>,
    admin_token_sha256: Option<String>,
    /// Keyset lifetime in seconds: `not_after` = seal time + this (§3.4),
    /// renewed in-process at half-life. Defaults to
    /// [`DEFAULT_KEYSET_NOT_AFTER_SECONDS`] (30 days).
    keyset_not_after_seconds: Option<u64>,
    /// Validity period for newly sealed sessions, independent of receipt retention.
    attested_session_ttl_seconds: u64,
    /// Optional policy-interpreted keyset `subject` (§3.1) — e.g. a dstack
    /// app-id URI. Never trusted by generic verifiers.
    subject: Option<String>,
    tls: GatewayTlsConfig,
    /// Inference runs inside this attested workload; the gateway forwards to
    /// no third party. Reported as `serving: "direct"`, and receipts then
    /// carry no `upstream.verified` event (§7.5).
    direct_serving: bool,
    /// Advertise and terminate E2EE: the v2 compatibility extension and the
    /// OHTTP gateway (v3). Enabled by default. Operators may disable it
    /// explicitly for a plaintext/TLS-only deployment.
    enable_e2ee: bool,
    dstack_endpoint: Option<String>,
    middleware: Option<MiddlewareConfig>,
    upstream_verification_concurrency: usize,
    max_buffered_response_bytes: usize,
    /// Deployment-owned Privatemode sidecar policy. Unlike upstream routes,
    /// this is static so the admin API cannot redirect plaintext to another
    /// proxy or change the measured proxy-image pin.
    privatemode_proxy: Option<PrivatemodeProxyConfig>,
    /// Admit PhalaDirect upstreams whose platform TCB is stale but not revoked.
    /// Static so the attested config, not the mutable upstream table, sets it.
    allow_stale_tcb: bool,
    /// dstack KMS root CA public keys (lowercase DER SPKI hex) a PhalaDirect
    /// upstream may boot from. Defaults to the published Phala Cloud KMSes;
    /// an explicit empty list rejects every PhalaDirect upstream.
    accepted_dstack_kms_root_ca_public_keys: Vec<String>,
    /// dstack app IDs (lowercase hex) a PhalaDirect upstream may run as, keyed
    /// by the root CA public key of the KMS that serves them. Unset leaves the
    /// app ID unchecked; an explicit empty map rejects every PhalaDirect upstream.
    accepted_dstack_app_ids: Option<BTreeMap<String, Vec<String>>>,
    /// Hostnames whose requests may reach non-TEE upstreams. Static so the
    /// attested config sets it; every other hostname is TEE-only.
    allow_non_tee_domains: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivatemodeProxyConfig {
    base_url: String,
    manifest_log_path: String,
    credential_path: String,
    credential_sha256: String,
    proxy_image_digest: String,
}

impl Default for GatewayConfigFile {
    fn default() -> Self {
        Self {
            bind: None,
            state_dir: None,
            upstream_config_seed_path: None,
            upstream_pull: None,
            accepted_releases: None,
            accepted_releases_seed_path: None,
            admin_token: None,
            admin_token_sha256: None,
            keyset_not_after_seconds: None,
            attested_session_ttl_seconds: DEFAULT_ATTESTED_SESSION_TTL_SECONDS,
            subject: None,
            tls: GatewayTlsConfig::default(),
            direct_serving: false,
            enable_e2ee: true,
            dstack_endpoint: None,
            middleware: None,
            upstream_verification_concurrency: 4,
            max_buffered_response_bytes:
                private_ai_gateway::aci::upstream::MAX_BUFFERED_UPSTREAM_RESPONSE_BYTES,
            privatemode_proxy: None,
            allow_stale_tcb: false,
            accepted_dstack_kms_root_ca_public_keys:
                private_ai_gateway::aci::verifier::PUBLISHED_DSTACK_KMS_ROOT_CA_PUBLIC_KEYS
                    .map(str::to_owned)
                    .to_vec(),
            accepted_dstack_app_ids: None,
            allow_non_tee_domains: Vec::new(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GatewayTlsConfig {
    domain_certificates: Vec<TlsDomainCertificateEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TlsDomainCertificateEntry {
    domain: String,
    certificate_path: String,
}

fn load_gateway_config(path: &str) -> Result<GatewayConfigFile, String> {
    let path = Path::new(path);
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read gateway config {}: {e}", path.display()))?;
    let config: GatewayConfigFile = serde_json::from_str(&text)
        .map_err(|e| format!("failed to parse gateway config {}: {e}", path.display()))?;
    if config.max_buffered_response_bytes == 0 {
        return Err("gateway max_buffered_response_bytes must be greater than zero".into());
    }
    if config.upstream_verification_concurrency == 0 {
        return Err(
            "gateway upstream_verification_concurrency must be greater than zero".to_string(),
        );
    }
    match (
        &config.accepted_releases,
        &config.accepted_releases_seed_path,
    ) {
        (Some(accepted_releases), Some(_)) => accepted_releases
            .validate()
            .map_err(|err| format!("gateway {err}"))?,
        (Some(_), None) => {
            return Err(
                "gateway accepted_releases requires accepted_releases_seed_path".to_string(),
            )
        }
        (None, Some(_)) => {
            return Err(
                "gateway accepted_releases_seed_path requires accepted_releases".to_string(),
            )
        }
        (None, None) => {}
    }
    for key in &config.accepted_dstack_kms_root_ca_public_keys {
        if !is_lowercase_hex(key) {
            return Err(format!(
                "gateway accepted_dstack_kms_root_ca_public_keys entry {key:?} is not lowercase hex"
            ));
        }
    }
    for (kms_root_ca, app_ids) in config.accepted_dstack_app_ids.iter().flatten() {
        if !config
            .accepted_dstack_kms_root_ca_public_keys
            .contains(kms_root_ca)
        {
            return Err(format!(
                "gateway accepted_dstack_app_ids key {kms_root_ca:?} is not in accepted_dstack_kms_root_ca_public_keys"
            ));
        }
        for app_id in app_ids {
            if app_id.len() != 40 || !is_lowercase_hex(app_id) {
                return Err(format!(
                    "gateway accepted_dstack_app_ids entry {app_id:?} is not a 20-byte lowercase hex app ID"
                ));
            }
        }
    }
    Ok(config)
}

fn is_lowercase_hex(value: &str) -> bool {
    !value.is_empty()
        && value.len().is_multiple_of(2)
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn resolve_state_dir(config_state_dir: Option<&str>) -> Result<PathBuf, String> {
    let state_dir = config_state_dir
        .unwrap_or("/var/lib/private-ai-gateway")
        .trim();
    if state_dir.is_empty() {
        return Err("gateway state_dir must not be empty".to_string());
    }
    Ok(PathBuf::from(state_dir))
}

fn upstream_config_path(state_dir: &Path) -> PathBuf {
    state_dir.join("upstreams.json")
}

fn session_log_path(state_dir: &Path) -> PathBuf {
    state_dir.join("sessions.jsonl")
}

fn validate_pull_token_separation(
    config: &GatewayConfigFile,
    admin_token: Option<&str>,
) -> Result<(), String> {
    let Some(pull) = &config.upstream_pull else {
        return Ok(());
    };
    if admin_token == Some(pull.token.as_str()) {
        return Err("upstream_pull.token must be distinct from admin_token".to_string());
    }
    if config
        .middleware
        .as_ref()
        .and_then(|middleware| middleware.control_token.as_deref())
        == Some(pull.token.as_str())
    {
        return Err(
            "upstream_pull.token must be distinct from middleware.control_token".to_string(),
        );
    }
    Ok(())
}

fn resolve_source_provenance() -> Result<SourceProvenance, String> {
    Ok(
        source_provenance_from_git_launcher_config(Path::new(GIT_LAUNCHER_CONFIG_PATH))?
            .unwrap_or_default(),
    )
}

fn source_provenance_from_git_launcher_config(
    path: &Path,
) -> Result<Option<SourceProvenance>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!(
                "failed to read git-launcher config {}: {err}",
                path.display()
            ));
        }
    };
    let mut repo_url = None;
    let mut repo_commit = None;
    let mut launcher_source = None;
    let mut source_sha256 = None;
    let mut build_output_sha256 = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "REPO_URL" if !value.is_empty() => repo_url = Some(value.to_string()),
            "COMMIT_SHA" if !value.is_empty() => repo_commit = Some(value.to_string()),
            "LAUNCHER_SOURCE" => launcher_source = Some(value.to_string()),
            // Empty when the deployment sets no source pin.
            "SOURCE_SHA256" if !value.is_empty() => source_sha256 = Some(value.to_string()),
            "BUILD_OUTPUT_SHA256" => build_output_sha256 = Some(value.to_string()),
            _ => {}
        }
    }
    let repo_url = repo_url
        .ok_or_else(|| format!("git-launcher config {} is missing REPO_URL", path.display()))?;
    let repo_commit = repo_commit.ok_or_else(|| {
        format!(
            "git-launcher config {} is missing COMMIT_SHA",
            path.display()
        )
    })?;
    validate_git_launcher_commit_sha(&repo_commit).map_err(|err| {
        format!(
            "git-launcher config {} has invalid COMMIT_SHA: {err}",
            path.display()
        )
    })?;
    let invalid = |key: &str, expected: &str| {
        format!(
            "git-launcher config {} has invalid {key}: expected {expected}",
            path.display()
        )
    };
    if launcher_source
        .as_deref()
        .is_some_and(|value| !is_launcher_source(value))
    {
        return Err(invalid(
            "LAUNCHER_SOURCE",
            "an https URL ending in @<40 lowercase hex commit>",
        ));
    }
    for (key, value) in [
        ("SOURCE_SHA256", &source_sha256),
        ("BUILD_OUTPUT_SHA256", &build_output_sha256),
    ] {
        if value
            .as_deref()
            .is_some_and(|value| !is_lower_hex(value, 64))
        {
            return Err(invalid(key, "64 lowercase hex characters"));
        }
    }
    // Same for every replica of a release, so it sits in the compared struct.
    let image_provenance = launcher_source.map(|launcher_source| {
        serde_json::json!({
            "launcher_source": launcher_source,
            "source_sha256": source_sha256,
        })
    });
    // An extension field: builds on two machines need not be byte-identical,
    // so the binary digest stays out of renewal-family identity (ACI §3.1).
    let mut extensions = serde_json::Map::new();
    if let Some(digest) = build_output_sha256 {
        extensions.insert("build_output_sha256".to_string(), digest.into());
    }
    Ok(Some(SourceProvenance {
        repo_url: Some(repo_url),
        repo_commit: Some(repo_commit),
        image_digest: None,
        image_provenance,
        extensions,
    }))
}

fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `https://<location>@<40-hex commit>`: the launcher's own source.
fn is_launcher_source(value: &str) -> bool {
    value
        .strip_prefix("https://")
        .and_then(|rest| rest.rsplit_once('@'))
        .is_some_and(|(location, commit)| {
            !location.is_empty()
                && !location.contains(char::is_whitespace)
                && is_lower_hex(commit, 40)
        })
}

fn validate_git_launcher_commit_sha(value: &str) -> Result<(), String> {
    if (value.len() == 40 || value.len() == 64) && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(());
    }
    Err("expected a full 40- or 64-character hexadecimal commit hash".to_string())
}

fn parse_domain_cert_entries(
    entries: &[TlsDomainCertificateEntry],
) -> Result<Vec<TlsSpki>, String> {
    let mut keys = Vec::new();
    let mut domains = std::collections::BTreeSet::new();
    for entry in entries {
        let domain = normalize_config_domain(&entry.domain)?;
        if !domains.insert(domain.clone()) {
            return Err(format!("TLS domain {domain:?} is duplicated"));
        }
        let certificate_path = entry.certificate_path.trim();
        if certificate_path.is_empty() {
            return Err(format!(
                "TLS domain certificate entry for {domain:?} has an empty certificate_path"
            ));
        }
        let mut key = tls_spki_from_cert_path(Path::new(certificate_path))?;
        key.domain = Some(domain);
        keys.push(key);
    }
    if keys.is_empty() {
        return Err("TLS domain config must contain at least one domain".to_string());
    }
    Ok(keys)
}

fn normalize_config_domain(raw: &str) -> Result<String, String> {
    let domain = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty()
        || domain.contains('/')
        || domain.contains(':')
        || domain.contains('=')
        || domain.contains(',')
        || domain.chars().any(char::is_whitespace)
    {
        return Err(format!("invalid TLS domain {raw:?}"));
    }
    Ok(domain)
}

fn tls_spki_from_cert_path(path: &Path) -> Result<TlsSpki, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("failed to read TLS certificate {}: {e}", path.display()))?;
    let der = leaf_certificate_der(&bytes)
        .map_err(|e| format!("failed to parse TLS certificate {}: {e}", path.display()))?;
    let (_, cert) = parse_x509_certificate(&der)
        .map_err(|e| format!("failed to parse X.509 certificate {}: {e}", path.display()))?;
    let digest = Sha256::digest(cert.public_key().raw);
    Ok(TlsSpki {
        domain: None,
        spki_sha256_hex: hex::encode(digest),
    })
}

fn leaf_certificate_der(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let certs = CertificateDer::pem_reader_iter(bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("invalid PEM certificate: {e}"))?;
    if let Some(cert) = certs.first() {
        return Ok(cert.as_ref().to_vec());
    }
    Ok(bytes.to_vec())
}

fn resolve_tls_public_keys(config: &GatewayTlsConfig) -> Result<Option<Vec<TlsSpki>>, String> {
    if !config.domain_certificates.is_empty() {
        return parse_domain_cert_entries(&config.domain_certificates).map(Some);
    }
    Ok(None)
}

fn seed_upstream_config_if_empty(
    target_path: &Path,
    seed_path: Option<&str>,
) -> Result<(), std::io::Error> {
    let Some(seed_path) = seed_path else {
        return Ok(());
    };
    let seed_path = Path::new(seed_path);
    let target_has_config = match std::fs::read_to_string(target_path) {
        Ok(text) => !text.trim().is_empty(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => {
            return Err(std::io::Error::new(
                err.kind(),
                format!(
                    "failed to read upstream config {} before applying seed: {err}",
                    target_path.display()
                ),
            ));
        }
    };
    if target_has_config {
        tracing::info!(
            target = %target_path.display(),
            seed = %seed_path.display(),
            "upstream config already exists; seed config not applied"
        );
        return Ok(());
    }

    let seed_text = std::fs::read_to_string(seed_path).map_err(|err| {
        std::io::Error::new(
            err.kind(),
            format!(
                "failed to read upstream config seed {}: {err}",
                seed_path.display()
            ),
        )
    })?;
    parse_config_text(&seed_text).map_err(|err| {
        invalid_input(format!(
            "invalid upstream config seed {}: {err}",
            seed_path.display()
        ))
    })?;
    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(target_path, seed_text)?;
    tracing::info!(
        target = %target_path.display(),
        seed = %seed_path.display(),
        "seeded initial upstream config"
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let gateway_config_path = env_non_empty("PRIVATE_AI_GATEWAY_CONFIG_PATH").ok_or_else(|| {
        invalid_input("PRIVATE_AI_GATEWAY_CONFIG_PATH must point to the static gateway config file")
    })?;
    let gateway_config = load_gateway_config(&gateway_config_path)?;

    let bind = gateway_config
        .bind
        .clone()
        .unwrap_or_else(|| "127.0.0.1:8086".to_string());
    let state_dir = resolve_state_dir(gateway_config.state_dir.as_deref())?;
    std::fs::create_dir_all(&state_dir).map_err(|err| {
        invalid_input(format!(
            "failed to create gateway state directory {}: {err}",
            state_dir.display()
        ))
    })?;
    let upstream_config_path = upstream_config_path(&state_dir);
    let session_log_path = session_log_path(&state_dir);
    let upstream_config_seed_path = gateway_config.upstream_config_seed_path.clone();
    let upstream_pull_config = gateway_config.upstream_pull.clone();
    let admin_token = match env_non_empty("PRIVATE_AI_GATEWAY_ADMIN_TOKEN") {
        Some(token) => Some(token),
        None => match env_non_empty("PRIVATE_AI_GATEWAY_ADMIN_TOKEN_FILE") {
            Some(path) => Some(secret_file_non_empty(&path).map_err(invalid_input)?),
            None => gateway_config.admin_token.clone(),
        },
    };
    validate_sha256_secret_policy(
        "admin_token",
        admin_token.as_deref(),
        gateway_config.admin_token_sha256.as_deref(),
    )
    .map_err(invalid_input)?;
    let source_provenance = resolve_source_provenance()?;
    let tls_public_keys = resolve_tls_public_keys(&gateway_config.tls)?;
    let dstack_endpoint = gateway_config.dstack_endpoint.clone();
    let middleware_config = gateway_config.middleware.clone();
    if gateway_config.direct_serving && middleware_config.is_some() {
        return Err(invalid_input(
            "direct_serving asserts spec 4.1 single-workload serving, which the \
             middleware (aggregator) topology contradicts; unset one",
        )
        .into());
    }
    validate_pull_token_separation(&gateway_config, admin_token.as_deref())
        .map_err(invalid_input)?;
    let privatemode_proxy = gateway_config
        .privatemode_proxy
        .as_ref()
        .map(|config| {
            PrivatemodeProxyDeployment::new(
                &config.base_url,
                &config.manifest_log_path,
                &config.credential_path,
                &config.credential_sha256,
                &config.proxy_image_digest,
            )
            .map(Arc::new)
            .map_err(|err| invalid_input(err.to_string()))
        })
        .transpose()?;

    let provider = Arc::new(
        DstackAciProvider::new(dstack_endpoint, DstackAciProviderConfig::default()).await?,
    );
    let keys: Arc<dyn KeyProvider> = provider.clone();
    let quoter: Arc<dyn Quoter> = provider.clone();
    seed_upstream_config_if_empty(&upstream_config_path, upstream_config_seed_path.as_deref())?;
    let upstream_config = Arc::new(UpstreamConfigManager::load(
        upstream_config_path.clone(),
        UpstreamRuntimeOptions {
            max_buffered_response_bytes: gateway_config.max_buffered_response_bytes,
            verifier_mode: UpstreamVerifierMode::None,
            accepted_subjects: Vec::new(),
            accepted_image_digests: Vec::new(),
            accepted_dstack_kms_root_public_keys: Vec::new(),
            pccs_url: None,
            verifier_cache_seconds: 300,
            connect_timeout_seconds: DEFAULT_UPSTREAM_CONNECT_TIMEOUT_SECONDS,
            read_timeout_seconds: DEFAULT_UPSTREAM_READ_TIMEOUT_SECONDS,
            verifier_request_timeout_seconds: DEFAULT_VERIFIER_REQUEST_TIMEOUT_SECONDS,
            privatemode_proxy,
            allow_stale_tcb: gateway_config.allow_stale_tcb,
            accepted_dstack_kms_root_ca_public_keys: gateway_config
                .accepted_dstack_kms_root_ca_public_keys
                .clone(),
            accepted_dstack_app_ids: gateway_config.accepted_dstack_app_ids.clone(),
        },
    )?);
    if gateway_config.accepted_dstack_app_ids.is_none() {
        tracing::warn!(
            "accepted_dstack_app_ids is unset; phala-direct accepts any app booted from an accepted KMS"
        );
    }
    let upstream_puller = match upstream_pull_config {
        Some(config) => {
            let puller = UpstreamConfigPuller::new(upstream_config.clone(), config)
                .map_err(invalid_input)?;
            // Try once before constructing the service so a new replica with an
            // empty seed can serve the current catalog immediately. Failure is
            // fail-open only with respect to the last valid local config; the
            // background task keeps retrying and never replaces it with empty or
            // invalid data.
            let initial_pull_succeeded = match puller.refresh().await {
                Ok(outcome) => {
                    log_pull_outcome(&outcome);
                    true
                }
                Err(err) => {
                    if upstream_config.snapshot().upstreams.is_empty() {
                        return Err(invalid_input(format!(
                            "initial gateway config pull failed and no local upstream config is available: {err}"
                        ))
                        .into());
                    }
                    tracing::warn!(error = %err, "initial gateway config pull failed; retaining local config");
                    false
                }
            };
            Some((puller, initial_pull_succeeded))
        }
        None => None,
    };
    let accepted_releases_puller = match (
        gateway_config.accepted_releases.clone(),
        gateway_config.accepted_releases_seed_path.as_deref(),
    ) {
        (Some(config), Some(seed_path)) => {
            let releases = Arc::new(
                AcceptedReleases::open(Path::new(seed_path), &state_dir, &config.signer_identity)
                    .map_err(invalid_input)?,
            );
            let puller =
                AcceptedReleasesPuller::new(config, releases.clone()).map_err(invalid_input)?;
            // Try once before serving so a new replica starts from the list
            // now published. On failure the seed, or the list a previous run
            // verified, stays in force and the background task keeps trying.
            let first = tokio::time::timeout(
                Duration::from_secs(INITIAL_ACCEPTED_RELEASES_REFRESH_SECONDS),
                puller.refresh(),
            )
            .await
            .unwrap_or_else(|_| Err("timed out".to_string()));
            let initial_refresh_succeeded = match first {
                Ok(outcome) => {
                    log_accepted_releases_outcome(&outcome);
                    true
                }
                Err(err) => {
                    tracing::warn!(error = %err, sequence = releases.current().sequence(), "initial accepted releases refresh failed; retaining the list in force");
                    false
                }
            };
            Some((releases, puller, initial_refresh_succeeded))
        }
        _ => None,
    };
    let accepted_releases = accepted_releases_puller
        .as_ref()
        .map(|(releases, _, _)| releases.clone());
    let upstream = upstream_config.backend();
    let receipt_store = Arc::new(InMemoryReceiptStore::default());
    let upstream_verifier: Arc<dyn UpstreamVerifier> = upstream_config.verifier();

    // Keyset lifetime (§3.4): seal time plus a configurable duration. A
    // background task re-seals the keyset with a later expiry once half of
    // this lifetime has passed, so a long-running replica never expires.
    let keyset_not_after_seconds = gateway_config
        .keyset_not_after_seconds
        .unwrap_or(DEFAULT_KEYSET_NOT_AFTER_SECONDS);
    if keyset_not_after_seconds == 0 {
        return Err(invalid_input("keyset_not_after_seconds must be greater than zero").into());
    }
    let keyset_not_after = SystemClock
        .now_secs()
        .saturating_add(keyset_not_after_seconds);

    let provenance_unknown = source_provenance.is_unknown();
    let config = AciServiceConfig {
        max_buffered_response_bytes: gateway_config.max_buffered_response_bytes,
        tee_type: "tdx".to_string(),
        source_provenance,
        keyset_not_after,
        subject: gateway_config.subject.clone(),
        service_capabilities: ServiceCapabilities {
            supported_multipart_constraint_endpoints: vec![
                private_ai_gateway::aggregator::service::AUDIO_TRANSCRIPTIONS_PATH.into(),
                private_ai_gateway::aggregator::service::IMAGES_EDITS_PATH.into(),
            ],
            supported_e2ee_versions: if gateway_config.enable_e2ee {
                vec!["2".to_string(), "2.1".to_string(), "3".to_string()]
            } else {
                Vec::new()
            },
            serving: if gateway_config.direct_serving {
                "direct".to_string()
            } else {
                "aggregator".to_string()
            },
            tee_only: None,
        },
        attested_session_ttl_seconds: gateway_config.attested_session_ttl_seconds,
        receipt_ttl_seconds: 3600,
        allow_test_keys: false,
        tls_public_keys,
        allow_non_tee_domains: gateway_config.allow_non_tee_domains.clone(),
        accepted_releases,
    };

    let service_inner = AciService::new_with_upstream_verifier(
        keys,
        quoter,
        upstream,
        upstream_verifier,
        receipt_store,
        config,
        Arc::new(SystemClock),
    )?;
    let session_store = Arc::new(
        JsonlSessionStore::open(&session_log_path, SystemClock.now_secs()).map_err(|err| {
            invalid_input(format!(
                "failed to open gateway session log {}: {err}",
                session_log_path.display()
            ))
        })?,
    );
    tracing::info!(session_log = %session_log_path.display(), "persisting attested sessions to JSONL log");
    // Reclaim the duplicate/expired lines accumulated while the process was down
    // before serving, then keep the file bounded on a periodic cadence.
    let kept = compact_session_log(session_store.clone())
        .await
        .map_err(|err| {
            invalid_input(format!(
                "failed to compact gateway session log {} on startup: {err}",
                session_log_path.display()
            ))
        })?;
    tracing::info!(
        session_log = %session_log_path.display(),
        kept,
        "compacted attested-session log on startup"
    );
    spawn_session_log_compaction(session_store.clone(), session_log_path.clone());
    let service_inner = service_inner.with_session_store(session_store);
    let service = Arc::new(service_inner);
    tracing::info!(
        workload_keyset_digest = %service.workload_keyset_digest(),
        not_after = keyset_not_after,
        "sealed workload keyset"
    );
    spawn_keyset_renewal(service.clone(), keyset_not_after_seconds);
    if provenance_unknown {
        // §4.1: a conformant verifier rejects a report without provenance, so
        // a deployment without git-launcher metadata fails every client.
        tracing::warn!(
            "no source provenance (git-launcher metadata missing): conformant verifiers \
             will reject this deployment's attestation report (spec 4.1)"
        );
    }
    if service.supported_e2ee_versions().is_empty() {
        // This warning is reachable only when an operator explicitly opts out
        // of the default E2EE paths.
        tracing::warn!(
            "E2EE is off (enable_e2ee is false): v2 requests are rejected and the \
             OHTTP gateway is not served. \
             Core ACI remains available over a keyset-bound TLS channel; \
             the legacy dstack-vllm-proxy path is unaffected"
        );
        if service.keyset().tls_public_keys.is_empty() {
            // §1.1/§3.1: with no TLS pin and no E2EE termination, no client
            // channel can be bound to the attested keyset at all.
            tracing::warn!(
                "no TLS keys in the keyset either (tls.domain_certificates unset): \
                 clients have no way to bind their channel to this workload (spec 1.1)"
            );
        }
    }
    spawn_upstream_lifecycle(
        upstream_config.clone(),
        gateway_config.upstream_verification_concurrency,
    );
    if let Some((puller, initial_pull_succeeded)) = upstream_puller {
        spawn_upstream_pull(puller, initial_pull_succeeded);
    }
    if let Some((_, puller, initial_refresh_succeeded)) = accepted_releases_puller {
        spawn_accepted_releases_refresh(puller, initial_refresh_succeeded);
    }

    let app = if let Some(middleware_config) = middleware_config {
        let prefix_hash_key = PrefixHashKey::new(provider.prefix_hash_key().await?);
        let cache_salt_key =
            private_ai_gateway::middleware::CacheSaltKey::new(provider.cache_salt_key().await?);
        let middleware = Arc::new(
            Middleware::new(prefix_hash_key, cache_salt_key, &middleware_config)
                .map_err(invalid_input)?,
        );
        tracing::info!(
            control_url = %middleware_config.control_url,
            "private-ai-gateway middleware enabled"
        );
        build_router_with_admin_and_middleware(service, upstream_config, admin_token, middleware)
    } else {
        build_router_with_admin(service, upstream_config, admin_token)
    };

    tracing::info!(%bind, "private-ai-gateway listening");
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    private_ai_gateway::http::app::serve_with_write_idle_timeout(listener, app).await?;
    Ok(())
}

fn log_pull_outcome(outcome: &PullRefreshOutcome) {
    match outcome {
        PullRefreshOutcome::Updated {
            upstream_count: 0,
            config_digest,
        } => tracing::warn!(
            upstreams = 0,
            config_digest = %config_digest,
            "gateway config pull installed an empty config; this replica now serves no upstreams"
        ),
        PullRefreshOutcome::Updated {
            upstream_count,
            config_digest,
        } => tracing::info!(
            upstreams = upstream_count,
            config_digest = %config_digest,
            "gateway config pull installed an update"
        ),
        PullRefreshOutcome::Unchanged {
            upstream_count,
            config_digest,
        } => tracing::info!(
            upstreams = upstream_count,
            config_digest = %config_digest,
            "gateway config pull unchanged"
        ),
    }
}

fn spawn_upstream_pull(puller: UpstreamConfigPuller, initial_pull_succeeded: bool) {
    tokio::spawn(async move {
        let refresh_seconds = puller.refresh_seconds();
        let initial_failure_delay = 5_u64.min(refresh_seconds);
        let mut failure_delay_seconds = initial_failure_delay;
        let mut next_delay_seconds = if initial_pull_succeeded {
            jittered_refresh_seconds(refresh_seconds)
        } else {
            initial_failure_delay
        };
        loop {
            tokio::time::sleep(Duration::from_secs(next_delay_seconds)).await;
            match puller.refresh().await {
                Ok(outcome) => {
                    log_pull_outcome(&outcome);
                    failure_delay_seconds = initial_failure_delay;
                    next_delay_seconds = jittered_refresh_seconds(refresh_seconds);
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        retry_seconds = failure_delay_seconds,
                        "gateway config pull failed; retaining current config"
                    );
                    next_delay_seconds = failure_delay_seconds;
                    failure_delay_seconds = failure_delay_seconds
                        .saturating_mul(2)
                        .min(60)
                        .min(refresh_seconds);
                }
            }
        }
    });
}

/// How long startup waits for the first accepted releases refresh. The list
/// already in force serves meanwhile, so a slow or unreachable list host
/// delays startup by no more than this.
const INITIAL_ACCEPTED_RELEASES_REFRESH_SECONDS: u64 = 20;

fn log_accepted_releases_outcome(outcome: &RefreshOutcome) {
    match outcome {
        RefreshOutcome::Installed { sequence, sha256 } => tracing::info!(
            sequence,
            sha256 = %sha256,
            "accepted releases refresh installed a verified list"
        ),
        RefreshOutcome::Unchanged { sequence } => {
            tracing::debug!(sequence, "accepted releases unchanged")
        }
    }
}

fn spawn_accepted_releases_refresh(
    puller: AcceptedReleasesPuller,
    initial_refresh_succeeded: bool,
) {
    tokio::spawn(async move {
        let refresh_seconds = puller.refresh_seconds();
        let initial_failure_delay = 5_u64.min(refresh_seconds);
        let mut failure_delay_seconds = initial_failure_delay;
        let mut next_delay_seconds = if initial_refresh_succeeded {
            jittered_refresh_seconds(refresh_seconds)
        } else {
            initial_failure_delay
        };
        loop {
            tokio::time::sleep(Duration::from_secs(next_delay_seconds)).await;
            match puller.refresh().await {
                Ok(outcome) => {
                    log_accepted_releases_outcome(&outcome);
                    failure_delay_seconds = initial_failure_delay;
                    next_delay_seconds = jittered_refresh_seconds(refresh_seconds);
                }
                Err(err) => {
                    let retry = jittered_refresh_seconds(failure_delay_seconds);
                    tracing::warn!(
                        error = %err,
                        retry_seconds = retry,
                        "accepted releases refresh failed; retaining the list in force"
                    );
                    next_delay_seconds = retry;
                    failure_delay_seconds =
                        failure_delay_seconds.saturating_mul(2).min(refresh_seconds);
                }
            }
        }
    });
}

fn jittered_refresh_seconds(refresh_seconds: u64) -> u64 {
    // Stable polls are jittered by ±10% so replicas with the same measured
    // config do not all ask the control API to build the secret response at once.
    let jitter_span = (refresh_seconds / 10).max(1);
    let jitter = rand::thread_rng().gen_range(0..=jitter_span * 2);
    refresh_seconds
        .saturating_sub(jitter_span)
        .saturating_add(jitter)
        .max(1)
}

fn spawn_upstream_lifecycle(upstream_config: Arc<UpstreamConfigManager>, concurrency: usize) {
    let permits = Arc::new(tokio::sync::Semaphore::new(concurrency));
    tokio::spawn(upstream_config.clone().run_verification_refresh(permits));

    let session_config = upstream_config;
    tokio::spawn(async move {
        loop {
            let Some(seconds) = session_config.session_refresh_interval_seconds() else {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            };
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            let results = session_config.refresh_provider_sessions().await;
            for result in results {
                match result.reason {
                    Some(reason) => tracing::warn!(
                        upstream = %result.upstream_name,
                        model = %result.model_id,
                        result = %result.result,
                        refreshed_nonces = result.refreshed_nonces,
                        reason = %reason,
                        "upstream provider session refresh finished"
                    ),
                    None => tracing::info!(
                        upstream = %result.upstream_name,
                        model = %result.model_id,
                        result = %result.result,
                        refreshed_nonces = result.refreshed_nonces,
                        "upstream provider session refresh finished"
                    ),
                }
            }
        }
    });
}

/// Upper bound on how often the background task checks whether the keyset is
/// due for renewal. Shorter lifetimes are checked at a quarter of the lifetime.
const KEYSET_RENEWAL_CHECK_INTERVAL_SECONDS: u64 = 3600;

fn spawn_keyset_renewal(service: Arc<AciService>, lifetime_seconds: u64) {
    let check_seconds = KEYSET_RENEWAL_CHECK_INTERVAL_SECONDS.min((lifetime_seconds / 4).max(1));
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(check_seconds)).await;
            match service.renew_keyset_if_due(lifetime_seconds) {
                Ok(Some(not_after)) => tracing::info!(
                    workload_keyset_digest = %service.workload_keyset_digest(),
                    not_after,
                    "renewed workload keyset"
                ),
                Ok(None) => {}
                Err(err) => tracing::error!(error = %err, "workload keyset renewal failed"),
            }
        }
    });
}

/// How often the background task rewrites the attested-session log from its live
/// index. The live set is tiny (one entry per channel), so an hourly rewrite
/// keeps the file bounded without churning it.
const SESSION_LOG_COMPACTION_INTERVAL_SECONDS: u64 = 3600;

fn spawn_session_log_compaction(store: Arc<JsonlSessionStore>, session_log_path: PathBuf) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(SESSION_LOG_COMPACTION_INTERVAL_SECONDS)).await;
            match compact_session_log(store.clone()).await {
                Ok(kept) => tracing::info!(
                    session_log = %session_log_path.display(),
                    kept,
                    "compacted attested-session log"
                ),
                Err(err) => tracing::warn!(
                    session_log = %session_log_path.display(),
                    error = %err,
                    "attested-session log compaction failed"
                ),
            }
        }
    });
}

async fn compact_session_log(store: Arc<JsonlSessionStore>) -> Result<usize, String> {
    tokio::task::spawn_blocking(move || store.compact(SystemClock.now_secs()))
        .await
        .map_err(|err| format!("compaction task failed: {err}"))?
        .map_err(|err| err.to_string())
}

#[cfg(test)]
mod tests {
    use private_ai_gateway::aggregator::upstream_config::{parse_config_text, UpstreamProvider};

    use super::{
        load_gateway_config, parse_sha256_policy, resolve_state_dir, resolve_tls_public_keys,
        secret_file_non_empty, seed_upstream_config_if_empty, session_log_path,
        source_provenance_from_git_launcher_config, upstream_config_path,
        validate_pull_token_separation, validate_sha256_secret_policy, SourceProvenance,
        DEFAULT_ATTESTED_SESSION_TTL_SECONDS,
    };

    const TEST_CERT_PEM: &str = r#"-----BEGIN CERTIFICATE-----
MIIDEzCCAfugAwIBAgIURSrXHU8qZulH+2txkz9ZX8PE2rUwDQYJKoZIhvcNAQEL
BQAwGTEXMBUGA1UEAwwOdGlwLXRlc3QubG9jYWwwHhcNMjYwNTE0MDA1OTM5WhcN
MjYwNTE1MDA1OTM5WjAZMRcwFQYDVQQDDA50aXAtdGVzdC5sb2NhbDCCASIwDQYJ
KoZIhvcNAQEBBQADggEPADCCAQoCggEBAI3UiI+obpuYMBYkyASSEh1ZAqEu7IU8
qnmQ5qfHaKMIBzpjAfxvOheXS+GaD+BPNDYSTH0gpFP1yA3FDO102YVetpc7nWQz
NMc1KU3XdBRAnkyMsHxDKsrcKPxtq63kWEjHosFaqIy+TazYHu92ipj39Wl4a7x1
eXASjBTKqhDlV4cnyLzXhw6d1wu/haRK2F06xfb9E3YD/dT7nRE7pDXq8HHidLCm
AwhRVwvpva+IaG1SfbInNEr336fFdNnz3Ku+8iIKPLU5STNF9Uh4jKNOgFgiUCM1
05fqVg5BkY/sj1XKIGyOo8f91P/TxJxUwOzjyqQnVgtwkH/TiHA61SsCAwEAAaNT
MFEwHQYDVR0OBBYEFHRvjDiOr8T9EutZ2o0yl2Ld0NypMB8GA1UdIwQYMBaAFHRv
jDiOr8T9EutZ2o0yl2Ld0NypMA8GA1UdEwEB/wQFMAMBAf8wDQYJKoZIhvcNAQEL
BQADggEBAFUxaxsNlvobJSV8CzPfYuwyM2w6gz5WArB8u1iZy3ScdzeQUu7JDVh/
cF7WlABDhuz++CEzjLszdAOP5mHJgYHEHHie+NqWrhgrT+rhskhoIK+mtb5ZKrgm
iizx/oNcBA9Zv9/STHzG8M4QpbGH5aRUwXiFUNHrckD9h89+s71sk6B18CxnEp2Y
H9j+YJx37yIZZeYPMXl/5K6NPIH1z3TfNL9AxaZASO2KMT7Y8y2bUp+HGW6MpqCP
5P+TqdVfn/HjL1eTdxIPH6HGK4cL0CO5D333Jhvv8zv1hmr6TRdoLbMiQVJ1jmDC
kBH1U3IsAJyU8UbZqzFEUGG7Ro3vdOQ=
-----END CERTIFICATE-----
"#;

    fn write_temp_cert() -> tempfile::NamedTempFile {
        use std::io::Write;

        let mut cert = tempfile::NamedTempFile::new().unwrap();
        cert.write_all(TEST_CERT_PEM.as_bytes()).unwrap();
        cert
    }

    #[test]
    fn admin_token_file_is_trimmed_and_digest_bound() {
        let (_path_dir, path) = temp_path("gateway-admin-token");
        std::fs::write(&path, "admin token\n").unwrap();
        let token = secret_file_non_empty(path.to_str().unwrap()).unwrap();
        assert_eq!(token, "admin token");
        let digest = private_ai_gateway::aci::digest::sha256_hex(b"admin token");
        validate_sha256_secret_policy("admin_token", Some(&token), Some(&digest)).unwrap();
        let err = validate_sha256_secret_policy("admin_token", Some("different"), Some(&digest))
            .unwrap_err();
        assert!(err.contains("does not match static admin_token_sha256"));

        std::fs::write(&path, " \n").unwrap();
        assert!(secret_file_non_empty(path.to_str().unwrap()).is_err());
    }

    #[test]
    fn sha256_policy_accepts_bare_and_prefixed_digests() {
        let prefixed = private_ai_gateway::aci::digest::sha256_hex(b"admin token");
        let digest = prefixed.strip_prefix("sha256:").unwrap();
        let parsed = parse_sha256_policy("admin_token", Some(digest))
            .unwrap()
            .unwrap();
        assert_eq!(parsed.as_slice(), hex::decode(digest).unwrap());

        assert_eq!(
            parse_sha256_policy("admin_token", Some(&prefixed)).unwrap(),
            Some(parsed)
        );
        let err = parse_sha256_policy("admin_token", Some("00")).unwrap_err();
        assert!(err.contains("expected 32 bytes"));
    }

    // Keep the directory guard in the caller, including for paths that start absent.
    fn temp_path(name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(format!("{name}.json"));
        (directory, path)
    }

    #[test]
    fn gateway_config_parses_accepted_releases_and_requires_a_seed() {
        let (_config_path_dir, config_path) = temp_path("gateway-config-accepted-releases");
        let load = |body: &str| {
            std::fs::write(&config_path, body).unwrap();
            load_gateway_config(config_path.to_str().unwrap())
        };
        let source = r#""accepted_releases": {
            "url": "https://lists.example/accepted-releases.json",
            "signer_identity": "https://github.com/o/r/.github/workflows/sign.yml@refs/heads/main"
        }"#;
        let seed = r#""accepted_releases_seed_path": "/gateway/accepted-releases.json""#;

        let config = load(&format!("{{{source}, {seed}}}")).unwrap();
        let accepted_releases = config.accepted_releases.unwrap();
        assert_eq!(accepted_releases.refresh_seconds, 300);
        assert_eq!(accepted_releases.request_timeout_seconds, 30);

        // The seed is the floor a signed list is held to; neither works alone.
        assert!(load(&format!("{{{source}}}"))
            .unwrap_err()
            .contains("requires accepted_releases_seed_path"));
        assert!(load(&format!("{{{seed}}}"))
            .unwrap_err()
            .contains("requires accepted_releases"));
        assert!(load(&format!(
            "{{{}, {seed}}}",
            source.replace("https://lists.example", "http://lists.example")
        ))
        .unwrap_err()
        .contains("https URL"));
        // No gateway-level switch: enforcement is the signed list's to state.
        assert!(load(&format!(
            "{{{}, {seed}}}",
            source.replace(r#""url""#, r#""enforce": true, "url""#)
        ))
        .unwrap_err()
        .contains("unknown field"));
    }

    #[test]
    fn gateway_config_parses_state_dir() {
        let (_config_path_dir, config_path) = temp_path("gateway-config-state-dir");
        std::fs::write(
            &config_path,
            r#"{
                "state_dir": "/gateway/state"
            }"#,
        )
        .unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();

        assert_eq!(config.state_dir.as_deref(), Some("/gateway/state"));
        assert!(!config.allow_stale_tcb, "TCB policy is strict by default");
        assert_eq!(
            config.accepted_dstack_kms_root_ca_public_keys,
            private_ai_gateway::aci::verifier::PUBLISHED_DSTACK_KMS_ROOT_CA_PUBLIC_KEYS,
            "the published Phala Cloud KMSes are accepted by default"
        );
        assert!(
            config.accepted_dstack_app_ids.is_none(),
            "the app ID is unchecked by default"
        );
    }

    #[test]
    fn gateway_config_parses_allow_stale_tcb() {
        let (_config_path_dir, config_path) = temp_path("gateway-config-allow-stale-tcb");
        std::fs::write(&config_path, r#"{"allow_stale_tcb": true}"#).unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();

        assert!(config.allow_stale_tcb);
    }

    #[test]
    fn gateway_config_parses_accepted_kms_root_ca_public_keys() {
        const PHALA_KMS_CA: &str = "3059301306072a8648ce3d020106082a8648ce3d03010703420004e8e325a477b0bf22800dc927a46c68638938d283fe73d1f9028eeac7028193f3470122193875f598b7addc503e534712ab437b4120776bbac32ddf8897f844ee";
        let (_config_path_dir, config_path) = temp_path("gateway-config-kms-root-ca");
        std::fs::write(
            &config_path,
            format!(r#"{{"accepted_dstack_kms_root_ca_public_keys": ["{PHALA_KMS_CA}"]}}"#),
        )
        .unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();

        assert_eq!(
            config.accepted_dstack_kms_root_ca_public_keys,
            [PHALA_KMS_CA]
        );
    }

    #[test]
    fn gateway_config_parses_accepted_dstack_app_ids() {
        const PHALA_KMS_CA: &str = "3059301306072a8648ce3d020106082a8648ce3d03010703420004e8e325a477b0bf22800dc927a46c68638938d283fe73d1f9028eeac7028193f3470122193875f598b7addc503e534712ab437b4120776bbac32ddf8897f844ee";
        const APP_ID: &str = "0123456789abcdef0123456789abcdef01234567";
        let (_config_path_dir, config_path) = temp_path("gateway-config-app-ids");
        let load = |body: String| {
            std::fs::write(&config_path, body).unwrap();
            load_gateway_config(config_path.to_str().unwrap())
        };

        let config = load(format!(
            r#"{{"accepted_dstack_app_ids": {{"{PHALA_KMS_CA}": ["{APP_ID}"]}}}}"#
        ))
        .unwrap();
        assert_eq!(
            config.accepted_dstack_app_ids,
            Some(std::collections::BTreeMap::from([(
                PHALA_KMS_CA.to_string(),
                vec![APP_ID.to_string()]
            )]))
        );

        let config = load(r#"{"accepted_dstack_app_ids": {}}"#.to_string()).unwrap();
        assert_eq!(
            config.accepted_dstack_app_ids,
            Some(std::collections::BTreeMap::new()),
            "an explicit empty map is kept, so the bridge rejects every upstream"
        );

        let error = load(format!(
            r#"{{"accepted_dstack_kms_root_ca_public_keys": [], "accepted_dstack_app_ids": {{"{PHALA_KMS_CA}": ["{APP_ID}"]}}}}"#
        ))
        .unwrap_err();
        assert!(
            error.contains("is not in accepted_dstack_kms_root_ca_public_keys"),
            "{error}"
        );

        for bad in [
            format!("0x{APP_ID}"),
            APP_ID.to_uppercase(),
            APP_ID[..38].to_string(),
            String::new(),
        ] {
            let error = load(format!(
                r#"{{"accepted_dstack_app_ids": {{"{PHALA_KMS_CA}": ["{bad}"]}}}}"#
            ))
            .unwrap_err();
            assert!(
                error.contains("20-byte lowercase hex app ID"),
                "{bad}: {error}"
            );
        }
    }

    #[test]
    fn gateway_config_parses_upstream_pull_without_debugging_its_token() {
        let (_config_path_dir, config_path) = temp_path("gateway-config-upstream-pull");
        std::fs::write(
            &config_path,
            r#"{
                "upstream_pull": {
                    "url": "https://service.example/api/admin/gateway-upstreams/config",
                    "token": "pull-secret",
                    "refresh_seconds": 120,
                    "request_timeout_seconds": 30
                }
            }"#,
        )
        .unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();
        let pull = config.upstream_pull.expect("upstream_pull must parse");
        assert_eq!(pull.refresh_seconds, 120);
        let debug = format!("{pull:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("pull-secret"));
    }

    #[test]
    fn gateway_config_parses_static_privatemode_proxy_policy() {
        let (_config_path_dir, config_path) = temp_path("gateway-config-privatemode");
        std::fs::write(
            &config_path,
            format!(
                r#"{{
                    "privatemode_proxy": {{
                        "base_url": "http://privatemode-proxy:8080",
                        "manifest_log_path": "/run/privatemode-manifests/log.txt",
                        "credential_path": "/run/secrets/privatemode-api-key",
                        "credential_sha256": "{}",
                        "proxy_image_digest": "sha256:{}"
                    }}
                }}"#,
                "33".repeat(32),
                "22".repeat(32)
            ),
        )
        .unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();
        let proxy = config
            .privatemode_proxy
            .expect("static Privatemode policy should parse");
        assert_eq!(proxy.base_url, "http://privatemode-proxy:8080");
        assert_eq!(
            proxy.manifest_log_path,
            "/run/privatemode-manifests/log.txt"
        );
        assert_eq!(proxy.credential_path, "/run/secrets/privatemode-api-key");
        assert_eq!(proxy.credential_sha256, "33".repeat(32));
        assert_eq!(
            proxy.proxy_image_digest,
            format!("sha256:{}", "22".repeat(32))
        );
    }

    #[test]
    fn gateway_config_rejects_reused_pull_credentials() {
        for (name, body) in [
            (
                "admin",
                r#"{
                  "admin_token":"0123456789abcdef0123456789abcdef",
                  "upstream_pull":{
                    "url":"https://service.example/api/admin/gateway-upstreams/config",
                    "token":"0123456789abcdef0123456789abcdef"
                  }
                }"#,
            ),
            (
                "control",
                r#"{
                  "upstream_pull":{
                    "url":"https://service.example/api/admin/gateway-upstreams/config",
                    "token":"0123456789abcdef0123456789abcdef"
                  },
                  "middleware":{
                    "control_url":"https://control.example",
                    "control_token":"0123456789abcdef0123456789abcdef"
                  }
                }"#,
            ),
        ] {
            let (_config_path_dir, config_path) = temp_path(&format!("reused-pull-{name}"));
            std::fs::write(&config_path, body).unwrap();
            let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();
            let err =
                validate_pull_token_separation(&config, config.admin_token.as_deref()).unwrap_err();
            assert!(err.contains("must be distinct"));
        }
        let (_config_path_dir, config_path) = temp_path("reused-pull-env-admin");
        std::fs::write(
            &config_path,
            r#"{"upstream_pull":{"url":"https://service.example/config","token":"0123456789abcdef0123456789abcdef"}}"#,
        )
        .unwrap();
        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();
        assert!(
            validate_pull_token_separation(&config, Some("0123456789abcdef0123456789abcdef"))
                .is_err()
        );
    }

    #[test]
    fn gateway_config_parses_middleware_section() {
        let (_config_path_dir, config_path) = temp_path("gateway-config-middleware");
        std::fs::write(
            &config_path,
            r#"{
                "middleware": {
                    "control_url": "https://control.example",
                    "control_token": "secret"
                }
            }"#,
        )
        .unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();

        let middleware = config.middleware.expect("middleware section must parse");
        assert_eq!(middleware.control_url, "https://control.example");
        assert_eq!(middleware.control_token.as_deref(), Some("secret"));
        // Optional timeouts default to None and fall back inside the client.
        assert_eq!(middleware.control_timeout_ms, None);
    }

    #[test]
    fn gateway_buffered_response_limit_defaults_overrides_and_rejects_zero() {
        let (_directory, path) = temp_path("buffered-response-limit");
        for (body, expected) in [
            (
                "{}",
                private_ai_gateway::aci::upstream::MAX_BUFFERED_UPSTREAM_RESPONSE_BYTES,
            ),
            (r#"{"max_buffered_response_bytes":134217728}"#, 134217728),
        ] {
            std::fs::write(&path, body).unwrap();
            assert_eq!(
                load_gateway_config(path.to_str().unwrap())
                    .unwrap()
                    .max_buffered_response_bytes,
                expected
            );
        }
        std::fs::write(&path, r#"{"max_buffered_response_bytes":0}"#).unwrap();
        assert!(load_gateway_config(path.to_str().unwrap())
            .unwrap_err()
            .contains("max_buffered_response_bytes must be greater than zero"));
    }

    #[test]
    fn gateway_config_rejects_zero_verification_concurrency() {
        let (_path_dir, path) = temp_path("verification-concurrency");
        std::fs::write(&path, r#"{"upstream_verification_concurrency":0}"#).unwrap();
        let err = load_gateway_config(path.to_str().unwrap()).unwrap_err();
        assert!(err.contains("upstream_verification_concurrency must be greater than zero"));
    }

    #[test]
    fn gateway_config_defaults_and_deserializes_session_ttl() {
        for (body, expected) in [
            ("{}", DEFAULT_ATTESTED_SESSION_TTL_SECONDS),
            (r#"{"attested_session_ttl_seconds":17}"#, 17),
        ] {
            let (_dir, path) = temp_path("session-ttl");
            std::fs::write(&path, body).unwrap();
            let config = load_gateway_config(path.to_str().unwrap()).unwrap();
            assert_eq!(config.attested_session_ttl_seconds, expected);
        }
        for value in ["-1", "1.5", "18446744073709551616", "null", "\"3600\""] {
            let (_dir, path) = temp_path("invalid-session-ttl");
            std::fs::write(
                &path,
                format!(r#"{{"attested_session_ttl_seconds":{value}}}"#),
            )
            .unwrap();
            assert!(
                load_gateway_config(path.to_str().unwrap()).is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn gateway_config_rejects_removed_fields() {
        for (name, body) in [
            ("receipt-ttl", r#"{"receipt_ttl_seconds": 3600}"#),
            (
                "upstream-verifier",
                r#"{"upstream_verifier": {"mode": "none"}}"#,
            ),
            (
                "source-provenance",
                r#"{"source_provenance": {"repo_url": "https://example.com/repo", "repo_commit": "deadbeef"}}"#,
            ),
            (
                "tls-certificate-paths",
                r#"{"tls": {"certificate_paths": ["/cert.pem"]}}"#,
            ),
            (
                "keyset-epoch-window",
                r#"{"keyset_epoch_window_seconds": 1209600}"#,
            ),
        ] {
            let (_config_path_dir, config_path) = temp_path(name);
            std::fs::write(&config_path, body).unwrap();

            let err = load_gateway_config(config_path.to_str().unwrap())
                .expect_err("removed gateway config field must be rejected");

            assert!(
                err.contains("unknown field"),
                "unexpected parse error for {name}: {err}"
            );
        }
    }

    #[test]
    fn source_provenance_parses_git_launcher_pin() {
        let (_config_path_dir, config_path) = temp_path("git-launcher-config");
        std::fs::write(
            &config_path,
            r#"
                # fetched by git-launcher before entrypoint.sh runs
                REPO_URL=https://github.com/Dstack-TEE/private-ai-gateway.git
                COMMIT_SHA=0123456789abcdef0123456789abcdef01234567
                WORK_DIR=/var/lib/git-launcher/private-ai-gateway
            "#,
        )
        .unwrap();

        let provenance = source_provenance_from_git_launcher_config(&config_path)
            .unwrap()
            .unwrap();

        assert_eq!(
            provenance.repo_url.as_deref(),
            Some("https://github.com/Dstack-TEE/private-ai-gateway.git")
        );
        assert_eq!(
            provenance.repo_commit.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert!(provenance.image_digest.is_none());
        assert!(provenance.image_provenance.is_none());
        assert!(provenance.extensions.is_empty());
    }

    const LAUNCHER_PIN: &str = "REPO_URL=https://github.com/example/gateway.git\n\
        COMMIT_SHA=0123456789abcdef0123456789abcdef01234567\n";
    const LAUNCHER_SOURCE: &str =
        "https://github.com/example/launcher@89abcdef0123456789abcdef0123456789abcdef";

    fn parse_launcher_config(extra: &str) -> Result<SourceProvenance, String> {
        let (_config_path_dir, config_path) = temp_path("git-launcher-config-build");
        std::fs::write(&config_path, format!("{LAUNCHER_PIN}{extra}")).unwrap();
        source_provenance_from_git_launcher_config(&config_path).map(Option::unwrap)
    }

    #[test]
    fn source_provenance_reports_launcher_build_provenance() {
        let provenance = parse_launcher_config(&format!(
            "LAUNCHER_SOURCE={LAUNCHER_SOURCE}\nSOURCE_SHA256={}\nBUILD_OUTPUT_SHA256={}\n",
            "a".repeat(64),
            "b".repeat(64),
        ))
        .unwrap();

        assert_eq!(
            serde_json::to_value(&provenance).unwrap(),
            serde_json::json!({
                "repo_url": "https://github.com/example/gateway.git",
                "repo_commit": "0123456789abcdef0123456789abcdef01234567",
                "image_digest": null,
                "image_provenance": {
                    "launcher_source": LAUNCHER_SOURCE,
                    "source_sha256": "a".repeat(64),
                },
                "build_output_sha256": "b".repeat(64),
            })
        );
    }

    #[test]
    fn build_output_digest_stays_out_of_renewal_family_identity() {
        let config = |digest: &str| {
            parse_launcher_config(&format!(
                "LAUNCHER_SOURCE={LAUNCHER_SOURCE}\nSOURCE_SHA256=\nBUILD_OUTPUT_SHA256={digest}\n"
            ))
            .unwrap()
        };
        let left = config(&"b".repeat(64));
        let right = config(&"c".repeat(64));
        // An unpinned launcher writes an empty SOURCE_SHA256.
        assert_eq!(
            left.image_provenance.as_ref().unwrap()["source_sha256"],
            serde_json::Value::Null
        );

        // Verifiers compare the parsed struct, as served on the wire.
        let served = |p: &SourceProvenance| serde_json::to_value(p).unwrap();
        assert_ne!(served(&left), served(&right));
        let parse = |p: &SourceProvenance| -> SourceProvenance {
            serde_json::from_value(served(p)).unwrap()
        };
        assert_eq!(parse(&left), parse(&right));
    }

    #[test]
    fn source_provenance_rejects_incomplete_git_launcher_pin() {
        let (_config_path_dir, config_path) = temp_path("git-launcher-config-missing-commit");
        std::fs::write(
            &config_path,
            "REPO_URL=https://github.com/Dstack-TEE/private-ai-gateway.git\n",
        )
        .unwrap();

        let err = source_provenance_from_git_launcher_config(&config_path)
            .expect_err("incomplete git-launcher config must fail startup");

        assert!(err.contains("COMMIT_SHA"));
    }

    #[test]
    fn source_provenance_rejects_non_full_git_launcher_commit_pin() {
        let (_config_path_dir, config_path) = temp_path("git-launcher-config-short-commit");
        std::fs::write(
            &config_path,
            r#"
                REPO_URL=https://github.com/Dstack-TEE/private-ai-gateway.git
                COMMIT_SHA=main
            "#,
        )
        .unwrap();

        let err = source_provenance_from_git_launcher_config(&config_path)
            .expect_err("git-launcher config must pin a full commit hash");

        assert!(err.contains("full 40- or 64-character hexadecimal commit hash"));
    }

    #[test]
    fn source_provenance_is_unknown_when_git_launcher_pin_is_absent() {
        let (_config_path_dir, config_path) = temp_path("git-launcher-config-missing");

        let provenance = source_provenance_from_git_launcher_config(&config_path).unwrap();

        assert!(provenance.is_none());
    }

    #[test]
    fn gateway_state_paths_are_derived_from_state_dir() {
        let state_dir = std::path::PathBuf::from("/var/lib/private-ai-gateway");

        assert_eq!(
            resolve_state_dir(Some("/var/lib/private-ai-gateway")).unwrap(),
            state_dir
        );
        assert_eq!(
            upstream_config_path(&state_dir),
            state_dir.join("upstreams.json")
        );
        assert_eq!(
            session_log_path(&state_dir),
            state_dir.join("sessions.jsonl")
        );
        assert!(resolve_state_dir(Some("  ")).is_err());
    }

    #[test]
    fn gateway_config_parses_keyset_not_after_and_subject() {
        let (_config_path_dir, config_path) = temp_path("gateway-config-keyset-not-after");
        std::fs::write(
            &config_path,
            r#"{ "keyset_not_after_seconds": 1209600, "subject": "app-id:0x1234" }"#,
        )
        .unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();

        assert_eq!(config.keyset_not_after_seconds, Some(1_209_600));
        assert_eq!(config.subject.as_deref(), Some("app-id:0x1234"));
    }

    #[test]
    fn gateway_config_enables_e2ee_v2_by_default() {
        let (_config_path_dir, config_path) = temp_path("gateway-config-default-e2ee");
        std::fs::write(&config_path, "{}").unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();

        assert!(config.enable_e2ee);
        assert_eq!(config.upstream_verification_concurrency, 4);
    }

    #[test]
    fn gateway_config_allows_explicit_e2ee_opt_out() {
        let (_config_path_dir, config_path) = temp_path("gateway-config-disable-e2ee");
        std::fs::write(&config_path, r#"{ "enable_e2ee": false }"#).unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();

        assert!(!config.enable_e2ee);
    }

    #[test]
    fn parses_multi_upstream_model_routes() {
        let configs = parse_config_text(
            r#"[
                {
                    "name": "gpu-a",
                    "base_url": "https://gpu-a.example",
                    "models": {
                        "public-a": "upstream-a"
                    },
                    "accepted_subjects": ["app-id:0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"],
                    "accepted_dstack_kms_root_public_keys": ["02aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]
                }
            ]"#,
        )
        .unwrap();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].provider, UpstreamProvider::OpenAiCompatible);
        assert_eq!(configs[0].models["public-a"], "upstream-a");
    }

    #[test]
    fn parses_provider_owned_upstream_adapter() {
        let configs = parse_config_text(
            r#"[
                {
                    "name": "chutes-a",
                    "provider": "chutes",
                    "base_url": "https://llm.chutes.example",
                    "models": {
                        "public-a": "upstream-a"
                    },
                    "bearer_token": "fixture-token",
                    "verification_refresh_seconds": 240,
                    "session_refresh_seconds": 45,
                    "chutes_e2ee_api_base": "https://api.chutes.example",
                    "chutes_chute_ids": {
                        "upstream-a": "2ff25e81-4586-5ec8-b892-3a6f342693d7"
                    },
                    "chutes_e2ee_discovery_rounds": 3,
                    "chutes_e2ee_discovery_interval_seconds": 1
                }
            ]"#,
        )
        .unwrap();
        assert_eq!(configs[0].provider, UpstreamProvider::Chutes);
        assert_eq!(configs[0].bearer_token.as_deref(), Some("fixture-token"));
        assert_eq!(configs[0].verification_refresh_seconds, Some(240));
        assert_eq!(configs[0].session_refresh_seconds, Some(45));
        assert_eq!(
            configs[0].chutes_e2ee_api_base.as_deref(),
            Some("https://api.chutes.example")
        );
        assert_eq!(
            configs[0]
                .chutes_chute_ids
                .as_ref()
                .unwrap()
                .get("upstream-a")
                .map(String::as_str),
            Some("2ff25e81-4586-5ec8-b892-3a6f342693d7")
        );
        assert_eq!(configs[0].chutes_e2ee_discovery_rounds, Some(3));
        assert_eq!(configs[0].chutes_e2ee_discovery_interval_seconds, Some(1));
    }

    #[test]
    fn rejects_chutes_chute_id_for_unconfigured_upstream_model() {
        let err = parse_config_text(
            r#"[
                {
                    "name": "chutes-a",
                    "provider": "chutes",
                    "base_url": "https://llm.chutes.example",
                    "models": {
                        "public-a": "upstream-a"
                    },
                    "chutes_chute_ids": {
                        "other-model": "2ff25e81-4586-5ec8-b892-3a6f342693d7"
                    }
                }
            ]"#,
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("is not one of its upstream model ids"));
    }

    #[test]
    fn rejects_chutes_discovery_rounds_outside_supported_range() {
        let err = parse_config_text(
            r#"[
                {
                    "name": "chutes-a",
                    "provider": "chutes",
                    "base_url": "https://llm.chutes.example",
                    "models": {
                        "public-a": "upstream-a"
                    },
                    "chutes_e2ee_discovery_rounds": 0
                }
            ]"#,
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("chutes_e2ee_discovery_rounds must be between 1 and 10"));
    }

    #[test]
    fn empty_upstream_config_is_allowed() {
        assert!(parse_config_text("").unwrap().is_empty());
        assert!(parse_config_text("[]").unwrap().is_empty());
    }

    #[test]
    fn seeds_upstream_config_when_target_missing() {
        let (_target_dir, target) = temp_path("target");
        let (_seed_dir, seed) = temp_path("seed");
        std::fs::write(
            &seed,
            r#"[{"name":"gpu-a","base_url":"https://gpu-a.example","models":{"public-a":"upstream-a"}}]"#,
        )
        .unwrap();

        seed_upstream_config_if_empty(&target, Some(seed.to_str().unwrap())).unwrap();

        let seeded = std::fs::read_to_string(&target).unwrap();
        assert!(seeded.contains("\"public-a\""));
    }

    #[test]
    fn seed_does_not_overwrite_existing_upstream_config() {
        let (_target_dir, target) = temp_path("target-existing");
        let (_seed_dir, seed) = temp_path("seed-existing");
        std::fs::write(
            &target,
            r#"[{"name":"kept","base_url":"https://kept.example","models":{"kept":"kept"}}]"#,
        )
        .unwrap();
        std::fs::write(
            &seed,
            r#"[{"name":"seed","base_url":"https://seed.example","models":{"seed":"seed"}}]"#,
        )
        .unwrap();

        seed_upstream_config_if_empty(&target, Some(seed.to_str().unwrap())).unwrap();

        let kept = std::fs::read_to_string(&target).unwrap();
        assert!(kept.contains("\"kept\""));
        assert!(!kept.contains("\"seed\""));
    }

    #[test]
    fn seed_rejects_invalid_upstream_config() {
        let (_target_dir, target) = temp_path("target-invalid-seed");
        let (_seed_dir, seed) = temp_path("seed-invalid");
        std::fs::write(&seed, r#"[{"name":"","base_url":"","models":{}}]"#).unwrap();

        let err = seed_upstream_config_if_empty(&target, Some(seed.to_str().unwrap()))
            .expect_err("invalid seed must fail startup");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!target.exists());
    }

    #[test]
    fn rejects_duplicate_upstream_names() {
        let err = parse_config_text(
            r#"[
                {"name":"gpu-a","base_url":"https://a.example","models":{"a":"a"}},
                {"name":"gpu-a","base_url":"https://b.example","models":{"b":"b"}}
            ]"#,
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("upstream name \"gpu-a\" is duplicated"));
    }

    #[test]
    fn gateway_config_domain_certificates_parse_as_spki_digests() {
        let api_cert = write_temp_cert();
        let chat_cert = write_temp_cert();
        let (_config_path_dir, config_path) = temp_path("gateway-config-domain-certificates");
        std::fs::write(
            &config_path,
            format!(
                r#"{{
                    "tls": {{
                        "domain_certificates": [
                            {{"domain":"Api.Example.COM", "certificate_path":"{}"}},
                            {{"domain":"chat.example.com.", "certificate_path":"{}"}}
                        ]
                    }}
                }}"#,
                api_cert.path().display(),
                chat_cert.path().display()
            ),
        )
        .unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();
        let parsed = resolve_tls_public_keys(&config.tls).unwrap().unwrap();

        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].domain.as_deref(), Some("api.example.com"));
        assert_eq!(parsed[1].domain.as_deref(), Some("chat.example.com"));
        assert_eq!(
            parsed[0].spki_sha256_hex,
            "c6686007081874ef8a5e8f95b7620e16c0ff0c65235ff8efcf9350cd9c5cf9dd"
        );
    }

    #[test]
    fn rejects_duplicate_domain_tls_config_entries() {
        let cert = write_temp_cert();
        let (_config_path_dir, config_path) =
            temp_path("gateway-config-domain-certificates-duplicate");
        std::fs::write(
            &config_path,
            format!(
                r#"{{
                    "tls": {{
                        "domain_certificates": [
                            {{"domain":"api.example.com", "certificate_path":"{}"}},
                            {{"domain":"API.example.com", "certificate_path":"{}"}}
                        ]
                    }}
                }}"#,
                cert.path().display(),
                cert.path().display()
            ),
        )
        .unwrap();

        let config = load_gateway_config(config_path.to_str().unwrap()).unwrap();
        let err = resolve_tls_public_keys(&config.tls).unwrap_err();

        assert!(err.contains("duplicated"));
    }
}
