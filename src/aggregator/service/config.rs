use super::ServiceError;
use crate::aci::types::{ServiceCapabilities, SourceProvenance, TlsSpki};

/// Default validity period for newly sealed attested sessions.
pub const DEFAULT_ATTESTED_SESSION_TTL_SECONDS: u64 = 3600;

/// Default keyset lifetime: seal time + 30 days (§3.4 bounded lifetime).
/// The launcher computes `keyset_not_after` from this unless configured and
/// renews the keyset with the same lifetime at half-life.
pub const DEFAULT_KEYSET_NOT_AFTER_SECONDS: u64 = 30 * 24 * 60 * 60;

/// Validate source provenance before it is serialized in an attestation report.
/// The binary derives runtime provenance from git-launcher; unknown provenance
/// is valid and omitted from the wire report.
pub fn validate_source_provenance(sp: &SourceProvenance) -> Result<(), ServiceError> {
    if sp.is_unknown() {
        return Ok(());
    }
    let has_repo = sp.repo_url.as_deref().is_some_and(|s| !s.is_empty())
        && sp.repo_commit.as_deref().is_some_and(|s| !s.is_empty());
    let has_image = sp.image_digest.as_deref().is_some_and(|s| !s.is_empty());
    if has_repo || has_image {
        Ok(())
    } else {
        Err(ServiceError::InvalidSourceProvenance)
    }
}

pub(super) fn normalize_downstream_domain(raw: &str) -> Option<String> {
    let domain = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty()
        || domain.contains('/')
        || domain.contains(':')
        || domain.contains('=')
        || domain.contains(',')
        || domain.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(domain)
}

/// The hostname [`AciServiceConfig::for_test`] allows to reach non-TEE upstreams.
pub const TEST_NON_TEE_HOST: &str = "non-tee.test";

/// Configuration accepted by [`super::AciService::new`].
pub struct AciServiceConfig {
    /// Operator limit for buffered upstream bodies.
    pub max_buffered_response_bytes: usize,
    pub tee_type: String,
    /// Runtime source provenance. The binary populates this from
    /// `/etc/git-launcher/gateway.conf`; missing launcher metadata is
    /// represented by `SourceProvenance::default()`.
    pub source_provenance: SourceProvenance,
    /// Absolute keyset expiry (§3.1 `not_after`): launch time plus a
    /// configurable duration ([`DEFAULT_KEYSET_NOT_AFTER_SECONDS`] default).
    pub keyset_not_after: u64,
    /// Optional policy-interpreted keyset `subject` (§3.1).
    pub subject: Option<String>,
    pub service_capabilities: ServiceCapabilities,
    /// Validity period for newly sealed attested sessions.
    pub attested_session_ttl_seconds: u64,
    /// How long receipts stay queryable in the in-memory store.
    pub receipt_ttl_seconds: u64,
    pub allow_test_keys: bool,
    /// Overrides the TLS-SPKI digests reported by the key provider.
    /// Production deployments should derive this from the mounted
    /// client-facing TLS certificate path when plaintext HTTPS
    /// terminates for this workload.
    pub tls_public_keys: Option<Vec<TlsSpki>>,
    /// Hostnames whose requests may reach non-TEE upstreams. Every other
    /// hostname, and a request without one, is TEE-only.
    pub allow_non_tee_domains: Vec<String>,
    /// The signed list of accepted `phala-direct` releases, when the static
    /// config names one. See [`crate::aggregator::accepted_releases`].
    pub accepted_releases:
        Option<std::sync::Arc<crate::aggregator::accepted_releases::AcceptedReleases>>,
}

impl AciServiceConfig {
    pub fn for_test() -> Self {
        Self {
            max_buffered_response_bytes: crate::aci::upstream::MAX_BUFFERED_UPSTREAM_RESPONSE_BYTES,
            tee_type: "tdx".to_string(),
            source_provenance: SourceProvenance {
                repo_url: Some("https://github.com/Dstack-TEE/private-ai-gateway".to_string()),
                repo_commit: Some("deadbeef".to_string()),
                image_digest: None,
                image_provenance: None,
                extensions: Default::default(),
            },
            keyset_not_after: 2_000_000_000,
            subject: None,
            service_capabilities: ServiceCapabilities::default(),
            attested_session_ttl_seconds: DEFAULT_ATTESTED_SESSION_TTL_SECONDS,
            receipt_ttl_seconds: 3600,
            allow_test_keys: true,
            tls_public_keys: None,
            allow_non_tee_domains: vec![TEST_NON_TEE_HOST.to_string()],
            accepted_releases: None,
        }
    }
}

/// Identifier the service records alongside a receipt so a relying party
/// can prove it was the original requester (§7.6).
///
/// The aggregator never stores raw bearer tokens; it stores the SHA-256
/// digest of whatever credential the requester presented at chat time.
/// Lookups must present the same credential, whose digest must match.
/// Receipts with `None` owner are anonymous and publicly retrievable;
/// in production a deployment should require auth on `POST
/// /v1/chat/completions`, after which every receipt is owned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptOwner {
    pub auth_token_sha256: String,
}

impl ReceiptOwner {
    /// Build the receipt-owner record from a raw `Authorization: Bearer ...`
    /// token. The raw bytes are hashed immediately and never kept.
    pub fn from_bearer(token: &str) -> Self {
        Self {
            auth_token_sha256: crate::aci::digest::sha256_hex(token.as_bytes()),
        }
    }
}
