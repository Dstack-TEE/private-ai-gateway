//! A signed list of accepted releases for `phala-direct` upstreams.
//!
//! Upstream routes and their `accepted_subjects` arrive at run time from the
//! service that configures this gateway. This module adds a check that does
//! not depend on that service: the static, measured config names a list
//! published elsewhere and the identity of the workflow that signs it, and the
//! gateway fetches the list, verifies the signature, and holds what the list
//! says against what an upstream attests.
//!
//! The list groups models into workloads. Each workload says which models it
//! serves, which releases are accepted, the dstack apps each release covers
//! with the compose hash it measures to there, and whether the check is
//! enforced. An app is named by its KMS and its app ID:
//!
//! ```json
//! {
//!   "schema": "accepted-releases/v1",
//!   "sequence": 7,
//!   "workloads": {
//!     "example": {
//!       "models": ["org/model"],
//!       "enforce": true,
//!       "releases": [
//!         {"release": "example/2026-01-01", "apps": [
//!           {"kms": "base", "app_id": "<40 hex>", "compose_hash": "<64 hex>"}
//!         ]}
//!       ]
//!     }
//!   }
//! }
//! ```
//!
//! The gateway holds an upstream to the compose hashes alone: any accepted
//! hash of the model counts, whichever app it was accepted for. The KMS and app
//! ID are checked for shape only.
//!
//! For a request that requires verification and names a model whose workload
//! is enforced, the upstream that serves it must be a verified `phala-direct`
//! upstream whose measured compose hash is one of that model's accepted
//! hashes. Anything else is refused before the request leaves the gateway.
//! The key is the model the client asked for, not the route chosen for it, so
//! no choice of route or upstream type can step around the check. It holds for
//! the names the list gives a model; a request under another name is not held
//! to the list.
//!
//! Enforcing a workload also keeps its models off every other provider. A
//! gateway that serves a model through several providers can set
//! `require_for_phala_direct` in its measured config instead. That check
//! follows the upstream, not the workload's `enforce`: a `phala-direct`
//! upstream serves a request that requires verification only on an accepted
//! hash, whatever name the client asked for, and other providers are left to
//! their own verifiers. The two checks are independent, and both apply.
//!
//! `sequence` only moves forward. The seed list shipped with the measured
//! config is the floor, so a gateway that lost its state cannot be handed an
//! older signed list in which a since-revoked release is still accepted.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::aci::receipt::{UpstreamVerifiedEvent, VerificationResult};
use crate::aci::verifier::PhalaDirectProviderVerifier;

const SCHEMA: &str = "accepted-releases/v1";
const PROVIDER: &str = "phala-direct";
const STATE_FILE: &str = "accepted-releases.json";

/// Where the list is published and who must have signed it.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AcceptedReleasesConfig {
    /// HTTPS URL of the list.
    pub url: String,
    /// Identity of the GitHub Actions workflow that signs the list, as it
    /// appears in the signing certificate:
    /// `https://github.com/<owner>/<repo>/.github/workflows/<file>@<ref>`.
    pub signer_identity: String,
    #[serde(default = "default_refresh_seconds")]
    pub refresh_seconds: u64,
    #[serde(default = "default_request_timeout_seconds")]
    pub request_timeout_seconds: u64,
    /// Refuse every `phala-direct` upstream whose compose hash the list does
    /// not accept, whatever each workload's `enforce` says.
    #[serde(default)]
    pub require_for_phala_direct: bool,
}

const fn default_refresh_seconds() -> u64 {
    300
}

const fn default_request_timeout_seconds() -> u64 {
    30
}

impl AcceptedReleasesConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !self.url.starts_with("https://") {
            return Err("accepted_releases.url must be an https URL".to_string());
        }
        // The same shape the verifier bridge accepts, so a value that passes
        // here is one a refresh can succeed with.
        let name = |part: &str| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        };
        let workflow = self
            .signer_identity
            .strip_prefix("https://github.com/")
            .and_then(|rest| rest.split_once("@refs/heads/"))
            .filter(|(path, branch)| {
                let parts: Vec<&str> = path.split('/').collect();
                matches!(parts.as_slice(), [owner, repo, ".github", "workflows", file]
                    if name(owner) && name(repo) && name(file)
                        && (file.ends_with(".yml") || file.ends_with(".yaml")))
                    && !branch.is_empty()
                    && !branch.contains("..")
                    && branch.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'/')
                    })
            });
        if workflow.is_none() {
            return Err("accepted_releases.signer_identity must be \
                 https://github.com/<owner>/<repo>/.github/workflows/<file>.yml@refs/heads/<branch>"
                .to_string());
        }
        if self.refresh_seconds == 0 {
            return Err("accepted_releases.refresh_seconds must be greater than zero".to_string());
        }
        if self.request_timeout_seconds == 0 {
            return Err(
                "accepted_releases.request_timeout_seconds must be greater than zero".to_string(),
            );
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListDocument {
    schema: String,
    sequence: u64,
    workloads: BTreeMap<String, WorkloadDocument>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkloadDocument {
    models: Vec<String>,
    enforce: bool,
    releases: Vec<ReleaseDocument>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseDocument {
    release: String,
    apps: Vec<AppDocument>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppDocument {
    kms: String,
    app_id: String,
    compose_hash: String,
}

fn lowercase_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelReleases {
    enforce: bool,
    /// Measured compose hash to the release it belongs to.
    releases: BTreeMap<String, String>,
}

/// One parsed list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedReleaseList {
    document: Value,
    sha256: String,
    sequence: u64,
    models: HashMap<String, ModelReleases>,
}

impl AcceptedReleaseList {
    /// Parse a list. Unknown members are refused, so a list this gateway
    /// would only partly understand is never put in force.
    pub fn parse(text: &str) -> Result<Self, String> {
        let document: ListDocument = serde_json::from_str(text)
            .map_err(|err| format!("accepted releases list is not valid: {err}"))?;
        if document.schema != SCHEMA {
            return Err(format!(
                "accepted releases list has schema {:?}, expected {SCHEMA:?}",
                document.schema
            ));
        }
        if document.sequence == 0 {
            return Err("accepted releases list needs a sequence of at least 1".to_string());
        }
        let mut models: HashMap<String, ModelReleases> = HashMap::new();
        for (name, workload) in &document.workloads {
            let mut releases = BTreeMap::new();
            for release in &workload.releases {
                if release.release.is_empty() {
                    return Err(format!("workload {name:?} has a release without a name"));
                }
                for app in &release.apps {
                    if app.kms.is_empty() || !lowercase_hex(&app.app_id, 40) {
                        return Err(format!(
                            "release {:?} has an app without a KMS or whose app ID is not 40 lowercase hex characters",
                            release.release
                        ));
                    }
                    if !lowercase_hex(&app.compose_hash, 64) {
                        return Err(format!(
                            "release {:?} has a compose hash that is not 64 lowercase hex characters",
                            release.release
                        ));
                    }
                    releases
                        .entry(app.compose_hash.clone())
                        .or_insert_with(|| release.release.clone());
                }
            }
            for model in &workload.models {
                let key = model.to_ascii_lowercase();
                if key.is_empty() {
                    return Err(format!("workload {name:?} has an empty model name"));
                }
                match models.get_mut(&key) {
                    // A model served by two workloads accepts the releases of
                    // both, and the two must agree on whether that is enforced.
                    Some(existing) => {
                        if existing.enforce != workload.enforce {
                            return Err(format!(
                                "model {model:?} is in two workloads that disagree on enforce"
                            ));
                        }
                        for (hash, release) in &releases {
                            existing
                                .releases
                                .entry(hash.clone())
                                .or_insert_with(|| release.clone());
                        }
                    }
                    None => {
                        models.insert(
                            key,
                            ModelReleases {
                                enforce: workload.enforce,
                                releases: releases.clone(),
                            },
                        );
                    }
                }
            }
        }
        Ok(Self {
            document: serde_json::from_str(text)
                .map_err(|err| format!("accepted releases list is not valid: {err}"))?,
            sha256: hex::encode(Sha256::digest(text.as_bytes())),
            sequence: document.sequence,
            models,
        })
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    fn model(&self, model: &str) -> Option<&ModelReleases> {
        self.models.get(&model.to_ascii_lowercase())
    }

    /// Whether `hash` is accepted for `model`, or for any model when the list
    /// does not name this one (an alias, say).
    fn accepts(&self, model: Option<&str>, hash: &str) -> bool {
        let hash = hash.to_ascii_lowercase();
        match model.and_then(|model| self.model(model)) {
            Some(listed) => listed.releases.contains_key(&hash),
            None => self
                .models
                .values()
                .any(|listed| listed.releases.contains_key(&hash)),
        }
    }
}

/// The compose hash a verified `phala-direct` event measured, and nothing for
/// any other event.
fn measured_compose_hash(event: &UpstreamVerifiedEvent) -> Option<&str> {
    if event.result != VerificationResult::Verified
        || event.provider_type.as_deref() != Some(PROVIDER)
        || event.verifier_id != PhalaDirectProviderVerifier::VERIFIER_ID
    {
        return None;
    }
    let claims = event.provider_claims.as_ref()?;
    if claims["compose_hash_verified"].as_bool() != Some(true) {
        return None;
    }
    claims["compose_hash"].as_str()
}

/// What a refresh did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshOutcome {
    Unchanged { sequence: u64 },
    Installed { sequence: u64, sha256: String },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptState {
    signer_identity: String,
    list: String,
}

#[derive(Debug)]
struct AcceptedReleasesState {
    current: Arc<AcceptedReleaseList>,
    /// When the list in force was last found signed as required (Unix
    /// seconds); `None` while it is still the seed from the measured config,
    /// or a list kept by a previous run that this one has not re-checked.
    verified_at: Option<u64>,
}

/// The list in force, shared by the request path and the refresh task.
#[derive(Debug)]
pub struct AcceptedReleases {
    state: RwLock<AcceptedReleasesState>,
    state_path: Option<PathBuf>,
    signer_identity: Option<String>,
    /// See [`AcceptedReleasesConfig::require_for_phala_direct`].
    require_for_phala_direct: bool,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn write_atomic(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)
}

impl AcceptedReleases {
    /// Start from the seed list, or from the list a previous run verified for
    /// `signer_identity` and kept in `state_dir` when that one is not older
    /// than the seed.
    pub fn open(seed_path: &Path, state_dir: &Path, signer_identity: &str) -> Result<Self, String> {
        let seed_text = std::fs::read_to_string(seed_path).map_err(|err| {
            format!(
                "failed to read accepted releases seed {}: {err}",
                seed_path.display()
            )
        })?;
        let seed = AcceptedReleaseList::parse(&seed_text)
            .map_err(|err| format!("accepted releases seed {}: {err}", seed_path.display()))?;
        let state_path = state_dir.join(STATE_FILE);
        let kept = match std::fs::read_to_string(&state_path) {
            Ok(text) => match serde_json::from_str::<KeptState>(&text) {
                Ok(kept) if kept.signer_identity == signer_identity => {
                    match AcceptedReleaseList::parse(&kept.list) {
                        Ok(list) => Some(list),
                        Err(err) => {
                            tracing::warn!(path = %state_path.display(), error = %err, "ignoring the kept accepted releases list");
                            None
                        }
                    }
                }
                Ok(_) => {
                    tracing::warn!(
                        path = %state_path.display(),
                        "ignoring the kept accepted releases list because its signer does not match"
                    );
                    None
                }
                Err(err) => {
                    tracing::warn!(path = %state_path.display(), error = %err, "ignoring the kept accepted releases list");
                    None
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                return Err(format!(
                    "failed to read kept accepted releases list {}: {err}",
                    state_path.display()
                ))
            }
        };
        let list = match kept {
            Some(list) if list.sequence >= seed.sequence => list,
            _ => seed,
        };
        Ok(Self {
            state: RwLock::new(AcceptedReleasesState {
                current: Arc::new(list),
                verified_at: None,
            }),
            state_path: Some(state_path),
            signer_identity: Some(signer_identity.to_string()),
            require_for_phala_direct: false,
        })
    }

    /// A fixed list held only in memory.
    pub fn fixed(list: AcceptedReleaseList) -> Self {
        Self {
            state: RwLock::new(AcceptedReleasesState {
                current: Arc::new(list),
                verified_at: None,
            }),
            state_path: None,
            signer_identity: None,
            require_for_phala_direct: false,
        }
    }

    /// Set [`AcceptedReleasesConfig::require_for_phala_direct`].
    pub fn with_required_for_phala_direct(mut self, required: bool) -> Self {
        self.require_for_phala_direct = required;
        self
    }

    pub fn current(&self) -> Arc<AcceptedReleaseList> {
        self.state
            .read()
            .expect("accepted releases lock poisoned")
            .current
            .clone()
    }

    /// Put a signature-verified list in force. A list with a lower sequence
    /// than the one in force is refused: that is how a revocation stays
    /// revoked.
    pub fn install(&self, text: &str) -> Result<RefreshOutcome, String> {
        let list = AcceptedReleaseList::parse(text)?;
        let outcome = {
            let mut state = self.state.write().expect("accepted releases lock poisoned");
            if list.sha256 == state.current.sha256 {
                state.verified_at = Some(now_secs());
                return Ok(RefreshOutcome::Unchanged {
                    sequence: state.current.sequence,
                });
            }
            // Different bytes need a higher sequence. Two signed lists that share
            // a sequence would otherwise let whoever serves the list choose
            // between them, and one of them may accept a release the other revoked.
            if list.sequence <= state.current.sequence {
                return Err(format!(
                    "accepted releases list has sequence {}, not newer than {} in force",
                    list.sequence, state.current.sequence
                ));
            }
            let outcome = RefreshOutcome::Installed {
                sequence: list.sequence,
                sha256: list.sha256.clone(),
            };
            state.current = Arc::new(list);
            state.verified_at = Some(now_secs());
            outcome
        };
        // Keeping the list for the next start is best effort: a full or
        // read-only state directory must not hold back a revocation or a new
        // release. The seed stays the floor either way.
        if let (Some(path), Some(signer_identity)) =
            (&self.state_path, self.signer_identity.as_ref())
        {
            let kept = KeptState {
                signer_identity: signer_identity.clone(),
                list: text.to_string(),
            };
            let persist = serde_json::to_vec(&kept)
                .map_err(std::io::Error::other)
                .and_then(|bytes| write_atomic(path, &bytes));
            if let Err(err) = persist {
                tracing::warn!(path = %path.display(), error = %err, "failed to keep the accepted releases list for the next start");
            }
        }
        Ok(outcome)
    }

    /// Why this upstream may not serve a request for `user_model`, or `None`
    /// when it may. Only a request that requires verification can be refused
    /// here: by the upstream, when `phala-direct` upstreams are held to the
    /// list, and by the model, when its workload is enforced.
    pub fn refusal(
        &self,
        user_model: Option<&str>,
        verification_required: bool,
        event: &UpstreamVerifiedEvent,
    ) -> Option<String> {
        if !verification_required {
            return None;
        }
        let list = self.current();
        let hash = measured_compose_hash(event);
        if self.require_for_phala_direct
            && event.provider_type.as_deref() == Some(PROVIDER)
            && !hash.is_some_and(|hash| list.accepts(user_model, hash))
        {
            return Some(format!(
                "phala-direct upstream {:?} runs no accepted release for model {:?} (accepted releases sequence {})",
                event.upstream_name,
                user_model.unwrap_or_default(),
                list.sequence
            ));
        }
        let user_model = user_model?;
        let model = list.model(user_model)?;
        if !model.enforce
            || hash.is_some_and(|hash| model.releases.contains_key(&hash.to_ascii_lowercase()))
        {
            return None;
        }
        Some(format!(
            "upstream {:?} is not an accepted release for model {user_model:?} (accepted releases sequence {})",
            event.upstream_name, list.sequence
        ))
    }

    /// The list in force, as served to clients: its digest and sequence,
    /// when this process last confirmed it was signed as required,
    /// and the document itself.
    pub fn published(&self) -> Value {
        let state = self.state.read().expect("accepted releases lock poisoned");
        json!({
            "sha256": state.current.sha256,
            "sequence": state.current.sequence,
            "verified_at": state.verified_at,
            "list": state.current.document,
        })
    }

    /// The request the verifier bridge answers for one refresh.
    pub fn bridge_request(&self, config: &AcceptedReleasesConfig) -> Value {
        let state = self.state.read().expect("accepted releases lock poisoned");
        json!({
            "accepted_releases": {
                "url": config.url,
                "signer_identity": config.signer_identity,
                "timeout_seconds": config.request_timeout_seconds,
                // Only a list this process has verified against the configured
                // signer is offered as known; a seed or a list kept from an
                // earlier run is signature-checked on the first refresh.
                "known_sha256": state.verified_at.map(|_| state.current.sha256.clone()),
            }
        })
    }

    /// Apply the bridge's answer to one refresh.
    pub fn apply(&self, answer: &Value) -> Result<RefreshOutcome, String> {
        match answer["result"].as_str() {
            Some("unchanged") => {
                let mut state = self.state.write().expect("accepted releases lock poisoned");
                if state.verified_at.is_none() {
                    return Err(
                        "accepted releases refresh returned unchanged before the list was verified"
                            .to_string(),
                    );
                }
                if answer["sha256"].as_str() != Some(state.current.sha256.as_str()) {
                    return Err(
                        "accepted releases refresh returned unchanged for another digest"
                            .to_string(),
                    );
                }
                state.verified_at = Some(now_secs());
                Ok(RefreshOutcome::Unchanged {
                    sequence: state.current.sequence,
                })
            }
            Some("verified") => {
                let text = answer["list"]
                    .as_str()
                    .ok_or("accepted releases refresh returned no list")?;
                // The digest the signature covered must be the digest of the
                // text put in force.
                let sha256 = hex::encode(Sha256::digest(text.as_bytes()));
                if answer["sha256"].as_str() != Some(sha256.as_str()) {
                    return Err(
                        "accepted releases refresh returned a list that does not match its digest"
                            .to_string(),
                    );
                }
                self.install(text)
            }
            Some("failed") => Err(answer["reason"]
                .as_str()
                .unwrap_or("accepted releases refresh failed")
                .to_string()),
            _ => Err("accepted releases refresh returned an unknown result".to_string()),
        }
    }
}

/// Fetches and verifies the list through the verifier bridge.
#[derive(Debug, Clone)]
pub struct AcceptedReleasesPuller {
    config: AcceptedReleasesConfig,
    releases: Arc<AcceptedReleases>,
}

impl AcceptedReleasesPuller {
    pub fn new(
        config: AcceptedReleasesConfig,
        releases: Arc<AcceptedReleases>,
    ) -> Result<Self, String> {
        config.validate()?;
        Ok(Self { config, releases })
    }

    pub fn refresh_seconds(&self) -> u64 {
        self.config.refresh_seconds
    }

    /// One refresh. On any failure the list in force stays in force.
    pub async fn refresh(&self) -> Result<RefreshOutcome, String> {
        let request = self.releases.bridge_request(&self.config);
        // Two fetches and a trust-root refresh, each bounded by the request
        // timeout, plus the bridge's own start-up.
        let timeout = self
            .config
            .request_timeout_seconds
            .saturating_mul(4)
            .saturating_add(30);
        let output = crate::aci::verifier::run_verifier_bridge(&request, timeout).await?;
        let answer: Value = serde_json::from_slice(&output)
            .map_err(|err| format!("accepted releases refresh returned invalid JSON: {err}"))?;
        self.releases.apply(&answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH_A: &str = "eca03e7986aa3b87c045937fea17a04a374fbfffecb83ac3fd16bc9b36ae170a";
    const HASH_B: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    fn app(index: usize, hash: &str) -> Value {
        json!({"kms": "base", "app_id": format!("{index:040x}"), "compose_hash": hash})
    }

    fn list(sequence: u64, enforce: bool, hashes: &[&str]) -> String {
        let apps: Vec<Value> = hashes
            .iter()
            .enumerate()
            .map(|(index, hash)| app(index, hash))
            .collect();
        json!({
            "schema": SCHEMA,
            "sequence": sequence,
            "workloads": {"embed": {
                "models": ["Org/Embed"],
                "enforce": enforce,
                "releases": [{"release": "embed/2026-01-01", "apps": apps}],
            }},
        })
        .to_string()
    }

    fn releases(text: &str) -> AcceptedReleases {
        AcceptedReleases::fixed(AcceptedReleaseList::parse(text).unwrap())
    }

    fn event(provider: &str, compose_hash: &str) -> UpstreamVerifiedEvent {
        UpstreamVerifiedEvent {
            upstream_name: "node".to_string(),
            provider_type: Some(provider.to_string()),
            verifier_id: PhalaDirectProviderVerifier::VERIFIER_ID.to_string(),
            result: VerificationResult::Verified,
            provider_claims: Some(
                json!({"compose_hash": compose_hash, "compose_hash_verified": true}),
            ),
            ..Default::default()
        }
    }

    #[test]
    fn the_published_fixture_parses() {
        let text = include_str!("../../tests/fixtures/accepted_releases/accepted-releases.json");
        let list = AcceptedReleaseList::parse(text).unwrap();
        assert_eq!(list.sequence(), 2);
        assert_eq!(
            list.sha256(),
            "6882bdc6ae3cb98d95c160d38cdb089f35f30c5fd3b2c84d403c537b48d6a21a"
        );
        let model = list
            .model("sentence-transformers/all-MiniLM-L6-v2")
            .unwrap();
        assert!(!model.enforce);
        assert_eq!(model.releases[HASH_A], "all-minilm-l6-v2/2026-12-07");
    }

    #[test]
    fn an_enforced_model_is_served_only_by_an_accepted_release() {
        let releases = releases(&list(1, true, &[HASH_A]));
        let model = Some("org/embed");
        assert_eq!(
            releases.refusal(model, true, &event(PROVIDER, HASH_A)),
            None
        );
        assert!(releases
            .refusal(model, true, &event(PROVIDER, HASH_B))
            .is_some());
        // The same accepted hash reported by another kind of upstream does not count.
        assert!(releases
            .refusal(model, true, &event("near-ai", HASH_A))
            .is_some());
        let mut unverified = event(PROVIDER, HASH_A);
        unverified.result = VerificationResult::Failed;
        assert!(releases.refusal(model, true, &unverified).is_some());
        let mut unmeasured = event(PROVIDER, HASH_A);
        unmeasured.provider_claims = Some(json!({"compose_hash": HASH_A}));
        assert!(releases.refusal(model, true, &unmeasured).is_some());
    }

    #[test]
    fn the_model_is_matched_without_regard_to_case() {
        let releases = releases(&list(1, true, &[HASH_A]));
        assert!(releases
            .refusal(Some("ORG/EMBED"), true, &event(PROVIDER, HASH_B))
            .is_some());
        assert_eq!(
            releases.refusal(
                Some("ORG/EMBED"),
                true,
                &event(PROVIDER, &HASH_A.to_ascii_uppercase())
            ),
            None
        );
    }

    #[test]
    fn nothing_else_is_refused() {
        let enforced = releases(&list(1, true, &[HASH_A]));
        let other = event(PROVIDER, HASH_B);
        // A model the list does not name, a request with no model, and a
        // request that does not require verification.
        assert_eq!(enforced.refusal(Some("org/other"), true, &other), None);
        assert_eq!(enforced.refusal(None, true, &other), None);
        assert_eq!(enforced.refusal(Some("org/embed"), false, &other), None);
        // A workload that is listed but not enforced.
        let recorded = releases(&list(1, false, &[HASH_A]));
        assert_eq!(recorded.refusal(Some("org/embed"), true, &other), None);
    }

    #[test]
    fn a_phala_direct_upstream_is_held_to_the_list_whatever_the_model_or_enforce() {
        let two = json!({"schema": SCHEMA, "sequence": 1, "workloads": {
            "a": {"models": ["org/a"], "enforce": false, "releases": [{"release": "a/1", "apps": [app(1, HASH_A)]}]},
            "b": {"models": ["org/b"], "enforce": false, "releases": [{"release": "b/1", "apps": [app(2, HASH_B)]}]},
        }})
        .to_string();
        let unlisted = "2".repeat(64);
        let held = releases(&two).with_required_for_phala_direct(true);
        let refused = |model, event: &UpstreamVerifiedEvent| held.refusal(model, true, event);

        assert_eq!(refused(Some("org/a"), &event(PROVIDER, HASH_A)), None);
        assert_eq!(
            refused(
                Some("ORG/A"),
                &event(PROVIDER, &HASH_A.to_ascii_uppercase())
            ),
            None
        );
        // A listed model takes only its own releases.
        assert!(refused(Some("org/a"), &event(PROVIDER, HASH_B)).is_some());
        // A name the list does not give takes any accepted release and nothing else.
        for alias in [Some("org/a-latest"), None] {
            assert_eq!(refused(alias, &event(PROVIDER, HASH_B)), None);
            assert!(refused(alias, &event(PROVIDER, &unlisted)).is_some());
        }
        // A hash that was not verified is not a measurement.
        let mut unmeasured = event(PROVIDER, HASH_A);
        unmeasured.provider_claims = Some(json!({"compose_hash": HASH_A}));
        assert!(refused(Some("org/a"), &unmeasured).is_some());
        let mut other_verifier = event(PROVIDER, HASH_A);
        other_verifier.verifier_id = "someone-else/v1".to_string();
        assert!(refused(Some("org/a"), &other_verifier).is_some());

        // Other providers, and requests that do not require verification, are left alone.
        assert_eq!(refused(Some("org/a"), &event("tinfoil", &unlisted)), None);
        assert_eq!(
            held.refusal(Some("org/a"), false, &event(PROVIDER, &unlisted)),
            None
        );
        // Off, the default, nothing here changes.
        assert_eq!(
            releases(&two).refusal(Some("org/a"), true, &event(PROVIDER, &unlisted)),
            None
        );
    }

    #[test]
    fn an_enforced_workload_keeps_its_own_rule_beside_the_upstream_one() {
        let held = releases(&list(1, true, &[HASH_A])).with_required_for_phala_direct(true);
        let model = Some("org/embed");
        assert_eq!(held.refusal(model, true, &event(PROVIDER, HASH_A)), None);
        assert!(held
            .refusal(model, true, &event("tinfoil", HASH_A))
            .is_some());
    }

    #[test]
    fn a_list_this_gateway_cannot_fully_read_is_refused() {
        for (change, expected) in [
            (r#""schema": "accepted-releases/v0""#, "schema"),
            (
                r#""schema": "accepted-releases/v1", "extra": 1"#,
                "unknown field",
            ),
        ] {
            let text =
                list(1, true, &[HASH_A]).replace(r#""schema":"accepted-releases/v1""#, change);
            let err = AcceptedReleaseList::parse(&text).unwrap_err();
            assert!(err.contains(expected), "{err}");
        }
        assert!(AcceptedReleaseList::parse(&list(0, true, &[HASH_A]))
            .unwrap_err()
            .contains("sequence"));
        assert!(AcceptedReleaseList::parse(&list(1, true, &["ABC"])).is_err());
        // An app needs a KMS, a 40-hex app ID and nothing else.
        let good = list(1, true, &[HASH_A]);
        let first_app = format!("{:040x}", 0);
        for (from, to, expected) in [
            (
                r#""kms":"base""#.to_string(),
                r#""kms":"""#.to_string(),
                "app ID",
            ),
            (
                format!(r#""app_id":"{first_app}""#),
                format!(r#""app_id":"0x{first_app}""#),
                "app ID",
            ),
            (
                r#""kms":"base""#.to_string(),
                r#""kms":"base","cvm":"x""#.to_string(),
                "unknown field",
            ),
        ] {
            let text = good.replace(&from, &to);
            assert_ne!(text, good);
            let err = AcceptedReleaseList::parse(&text).unwrap_err();
            assert!(err.contains(expected), "{err}");
        }
        // Hashes keyed by node name instead of a list of apps are refused.
        let by_node = json!({"schema": SCHEMA, "sequence": 1, "workloads": {"embed": {"models": ["m"], "enforce": true,
            "releases": [{"release": "embed/1", "compose_hashes": {"n": HASH_A}}]}}});
        assert!(AcceptedReleaseList::parse(&by_node.to_string()).is_err());
    }

    #[test]
    fn two_workloads_with_one_model_join_their_releases_and_must_agree_on_enforce() {
        let both = |enforce: bool| {
            json!({"schema": SCHEMA, "sequence": 1, "workloads": {
                "a": {"models": ["m"], "enforce": true, "releases": [{"release": "a/1", "apps": [app(1, HASH_A)]}]},
                "b": {"models": ["M"], "enforce": enforce, "releases": [{"release": "b/1", "apps": [app(2, HASH_B)]}]},
            }})
            .to_string()
        };
        let joined = releases(&both(true));
        assert_eq!(
            joined.refusal(Some("m"), true, &event(PROVIDER, HASH_A)),
            None
        );
        assert_eq!(
            joined.refusal(Some("m"), true, &event(PROVIDER, HASH_B)),
            None
        );
        assert!(AcceptedReleaseList::parse(&both(false))
            .unwrap_err()
            .contains("disagree on enforce"));
    }

    #[test]
    fn the_sequence_never_goes_back() {
        let dir = tempfile::tempdir().unwrap();
        let seed = dir.path().join("seed.json");
        std::fs::write(&seed, list(5, true, &[HASH_A])).unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir(&state).unwrap();
        let signer = "https://github.com/o/r/.github/workflows/sign.yml@refs/heads/main";
        let config = AcceptedReleasesConfig {
            url: "https://lists.example/accepted-releases.json".to_string(),
            signer_identity: signer.to_string(),
            refresh_seconds: 300,
            request_timeout_seconds: 30,
            require_for_phala_direct: false,
        };

        let releases = AcceptedReleases::open(&seed, &state, signer).unwrap();
        assert_eq!(releases.published()["verified_at"], Value::Null);
        // An older signed list, in which a revoked release would still be accepted.
        let err = releases
            .install(&list(4, true, &[HASH_A, HASH_B]))
            .unwrap_err();
        assert!(err.contains("not newer than 5"), "{err}");
        // Nor other bytes at the same sequence: whoever serves the list must
        // not get to choose between two signed lists.
        let err = releases
            .install(&list(5, true, &[HASH_A, HASH_B]))
            .unwrap_err();
        assert!(err.contains("not newer than 5"), "{err}");
        assert!(releases
            .refusal(Some("org/embed"), true, &event(PROVIDER, HASH_B))
            .is_some());

        let newer = list(6, true, &[HASH_B]);
        let newer_sha256 = hex::encode(Sha256::digest(newer.as_bytes()));
        assert!(matches!(
            releases.install(&newer).unwrap(),
            RefreshOutcome::Installed { sequence: 6, .. }
        ));
        assert_eq!(
            releases.refusal(Some("org/embed"), true, &event(PROVIDER, HASH_B)),
            None
        );
        assert!(releases
            .refusal(Some("org/embed"), true, &event(PROVIDER, HASH_A))
            .is_some());

        // The verified list survives a restart for the same signer, but the
        // new process still verifies the signature once before offering it as
        // known_sha256.
        let reopened = AcceptedReleases::open(&seed, &state, signer).unwrap();
        assert_eq!(reopened.current().sequence(), 6);
        assert_eq!(reopened.published()["verified_at"], Value::Null);
        assert_eq!(
            reopened.bridge_request(&config)["accepted_releases"]["known_sha256"],
            Value::Null
        );
        assert!(reopened
            .apply(&json!({"result": "unchanged", "sha256": newer_sha256}))
            .unwrap_err()
            .contains("before the list was verified"));
        assert_eq!(
            reopened
                .apply(&json!({"result": "verified", "sha256": newer_sha256, "list": newer}))
                .unwrap(),
            RefreshOutcome::Unchanged { sequence: 6 }
        );
        assert!(reopened.published()["verified_at"].is_u64());
        assert_eq!(
            reopened.bridge_request(&config)["accepted_releases"]["known_sha256"],
            newer_sha256.as_str()
        );
        assert_eq!(
            reopened
                .apply(&json!({"result": "unchanged", "sha256": newer_sha256}))
                .unwrap(),
            RefreshOutcome::Unchanged { sequence: 6 }
        );

        // Changing signer_identity ignores the kept list from the old signer.
        let other_signer = "https://github.com/o/other/.github/workflows/sign.yml@refs/heads/main";
        assert_eq!(
            AcceptedReleases::open(&seed, &state, other_signer)
                .unwrap()
                .current()
                .sequence(),
            5
        );

        // A newer seed stays the floor.
        std::fs::write(&seed, list(7, true, &[HASH_A])).unwrap();
        assert_eq!(
            AcceptedReleases::open(&seed, &state, signer)
                .unwrap()
                .current()
                .sequence(),
            7
        );
    }

    #[test]
    fn a_refresh_answer_is_applied_only_when_it_holds_together() {
        let releases = releases(&list(1, true, &[HASH_A]));
        let config = AcceptedReleasesConfig {
            url: "https://lists.example/accepted-releases.json".to_string(),
            signer_identity: "https://github.com/o/r/.github/workflows/sign.yml@refs/heads/main"
                .to_string(),
            refresh_seconds: 300,
            request_timeout_seconds: 30,
            require_for_phala_direct: false,
        };
        config.validate().unwrap();
        // The seed's digest is not offered as already verified.
        assert_eq!(
            releases.bridge_request(&config)["accepted_releases"]["known_sha256"],
            Value::Null
        );
        assert!(releases
            .apply(&json!({"result": "unchanged", "sha256": releases.current().sha256()}))
            .unwrap_err()
            .contains("before the list was verified"));

        let text = list(2, true, &[HASH_B]);
        let sha256 = hex::encode(Sha256::digest(text.as_bytes()));
        let wrong = json!({"result": "verified", "sha256": "00", "list": text});
        assert!(releases
            .apply(&wrong)
            .unwrap_err()
            .contains("does not match"));
        let failed = json!({"result": "failed", "reason": "no attestation"});
        assert_eq!(releases.apply(&failed).unwrap_err(), "no attestation");
        assert_eq!(releases.current().sequence(), 1);

        let good = json!({"result": "verified", "sha256": sha256, "list": text});
        assert!(matches!(
            releases.apply(&good).unwrap(),
            RefreshOutcome::Installed { sequence: 2, .. }
        ));
        assert_eq!(
            releases.bridge_request(&config)["accepted_releases"]["known_sha256"],
            sha256.as_str()
        );
        assert!(releases
            .apply(&json!({"result": "unchanged", "sha256": "00"}))
            .unwrap_err()
            .contains("another digest"));
        assert!(releases
            .apply(&json!({"result": "unchanged"}))
            .unwrap_err()
            .contains("another digest"));
        assert_eq!(
            releases
                .apply(&json!({"result": "unchanged", "sha256": sha256}))
                .unwrap(),
            RefreshOutcome::Unchanged { sequence: 2 }
        );
    }

    #[test]
    fn the_config_must_name_an_https_list_and_a_workflow_identity() {
        let config = |url: &str, identity: &str| AcceptedReleasesConfig {
            url: url.to_string(),
            signer_identity: identity.to_string(),
            refresh_seconds: 300,
            request_timeout_seconds: 30,
            require_for_phala_direct: false,
        };
        let identity = "https://github.com/o/r/.github/workflows/sign.yml@refs/heads/main";
        assert!(config("https://x.example/l.json", identity)
            .validate()
            .is_ok());
        assert!(config("http://x.example/l.json", identity)
            .validate()
            .is_err());
        for bad in [
            "https://github.com/o/r",
            "https://example.com/o/r/.github/workflows/sign.yml@refs/heads/main",
            "https://github.com/o/r/.github/workflows/sign.yml@main",
            // A tag: the bridge only fetches for a workflow on a branch.
            "https://github.com/o/r/.github/workflows/sign.yml@refs/tags/v1",
            "https://github.com/o/r/.github/workflows/sign.txt@refs/heads/main",
            "https://github.com/o/r/x/.github/workflows/sign.yml@refs/heads/main",
            "https://github.com/o/../r/.github/workflows/sign.yml@refs/heads/main",
        ] {
            assert!(
                config("https://x.example/l.json", bad).validate().is_err(),
                "{bad}"
            );
        }
    }
}
