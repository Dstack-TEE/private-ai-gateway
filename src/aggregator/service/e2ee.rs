use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::config::normalize_downstream_domain;
use super::e2ee_crypto::{
    decrypt_request_payload, legacy_public_keys_match, normalize_legacy_public_key_for_replay,
    request_body_digest, request_key_aad, validate_aci_e2ee_nonce, validate_aci_payload_model,
    E2eeFieldCrypto,
};
use super::wire::{E2eeAadMode, E2eeDecryptor, RequestSecret};
use super::{
    AciService, E2eeError, E2eePreparedRequest, E2eeReplayKey, E2eeRequestContext,
    E2eeRequestParts, ServiceError,
};

use crate::aci::e2ee::{
    is_aci_e2ee_suite, is_aci_e2ee_v2_1_suite, normalize_aci_e2ee_public_key_hex, E2eeKdf,
    E2EE_ALGO_LEGACY_ECDSA, E2EE_ALGO_LEGACY_ED25519, E2EE_REQUEST_SECRET_LEN, E2EE_VERSION_V1,
    E2EE_VERSION_V2, E2EE_VERSION_V2_1,
};
use crate::aci::identity::{attestation_statement, report_data, SealedWorkloadKeyset};
use crate::aci::keys::{LEGACY_ALGO_ECDSA, LEGACY_ALGO_ED25519};
use crate::aci::types::{
    AttestationEnvelope, AttestationReport, KeyedPublicKey, ServiceCapabilities,
};

const E2EE_TIMESTAMP_WINDOW_SECONDS: u64 = 300;

impl AciService {
    pub async fn attestation_report(
        &self,
        nonce: Option<String>,
    ) -> Result<AttestationReport, ServiceError> {
        self.attestation_report_for_domain(nonce, None, self.is_tee_only_host(None))
            .await
    }

    /// Build a fresh attestation report and annotate it with the downstream
    /// TLS binding selected for `domain`, when the configured keyset contains
    /// an exact domain match. `tee_only` is what the request's route serves.
    pub async fn attestation_report_for_domain(
        &self,
        nonce: Option<String>,
        domain: Option<&str>,
        tee_only: bool,
    ) -> Result<AttestationReport, ServiceError> {
        let keyset = self.current_keyset();
        let statement = attestation_statement(keyset.digest(), nonce.as_deref())?;
        let rd = report_data(&statement);
        let quote = self.quoter.get_quote(rd).await?;
        self.assemble_report(&keyset, &rd, quote, domain, tee_only)
    }

    /// Legacy dstack-vllm-proxy compatibility report. The quote binds
    /// `report_data = identity(32) ‖ nonce(32)` exactly as the proxy does, so
    /// old clients verify against this gateway:
    ///
    /// * `signing_algo`: `ecdsa` → identity starts with the 20-byte secp256k1
    ///   Ethereum address; `ed25519` → the 32-byte ed25519 public key. (Same
    ///   key the shim surfaces as `signing_address`.)
    /// * `version`: 1 → identity is the signing key right-padded to 32 bytes;
    ///   2 → identity is `SHA256(signing_key ‖ tls_spki_fingerprint)`.
    pub async fn legacy_attestation_report_for_domain(
        &self,
        signing_algo: Option<&str>,
        version: u32,
        nonce: Option<&str>,
        domain: Option<&str>,
        tee_only: bool,
    ) -> Result<AttestationReport, ServiceError> {
        let rd = self.legacy_report_data(signing_algo, version, nonce, domain)?;
        let quote = self.quoter.get_quote_raw(rd).await?;
        self.assemble_report(&self.current_keyset(), &rd, quote, domain, tee_only)
    }

    /// Build `identity(32) ‖ nonce(32)`. The nonce is the raw 32 bytes when it
    /// decodes as 32-byte hex, otherwise `sha256(nonce)` — both forms the
    /// legacy verifier accepts. An absent nonce leaves the trailing 32 bytes
    /// zeroed.
    fn legacy_report_data(
        &self,
        signing_algo: Option<&str>,
        version: u32,
        nonce: Option<&str>,
        domain: Option<&str>,
    ) -> Result<[u8; 64], ServiceError> {
        let signing_key = self.legacy_signing_key_bytes(signing_algo)?;
        let mut rd = [0u8; 64];
        if version >= 2 {
            // v2 identity = SHA256(signing_key ‖ TLS SPKI fingerprint).
            let cert_fingerprint = self.legacy_tls_spki_fingerprint(domain)?;
            let mut hasher = Sha256::new();
            hasher.update(&signing_key);
            hasher.update(cert_fingerprint);
            rd[..32].copy_from_slice(&hasher.finalize());
        } else {
            // v1 identity = signing key right-padded to 32 bytes.
            rd[..signing_key.len()].copy_from_slice(&signing_key);
        }
        if let Some(nonce) = nonce {
            let nonce_bytes = match hex::decode(nonce) {
                Ok(bytes) if bytes.len() == 32 => bytes,
                _ => Sha256::digest(nonce.as_bytes()).to_vec(),
            };
            rd[32..].copy_from_slice(&nonce_bytes);
        }
        Ok(rd)
    }

    /// The signing-key identity bytes the legacy report_data binds, matching the
    /// `signing_address` the shim reports: the 20-byte secp256k1 Ethereum
    /// address for `ecdsa`, or the 32-byte ed25519 public key for `ed25519`.
    /// Legacy keys come from [`crate::aci::keys::KeyProvider::legacy_e2ee_keys`];
    /// they are not part of the ACI keyset.
    fn legacy_signing_key_bytes(
        &self,
        signing_algo: Option<&str>,
    ) -> Result<Vec<u8>, ServiceError> {
        let signing_algo = signing_algo
            .unwrap_or(LEGACY_ALGO_ECDSA)
            .to_ascii_lowercase();
        let legacy_keys = self.keys.legacy_e2ee_keys();
        let key_err =
            |msg: &str| ServiceError::Key(crate::aci::keys::KeyError::Crypto(msg.to_string()));
        match signing_algo.as_str() {
            LEGACY_ALGO_ECDSA => {
                let key = legacy_keys
                    .iter()
                    .find(|key| key.algo == E2EE_ALGO_LEGACY_ECDSA)
                    .ok_or_else(|| {
                        key_err("no secp256k1 legacy key for legacy report_data binding")
                    })?;
                let address = crate::aci::keys::ethereum_address_from_uncompressed_public_key(
                    &key.public_key_hex,
                )?;
                hex::decode(address.trim_start_matches("0x"))
                    .map_err(|e| key_err(&format!("invalid signing address hex: {e}")))
            }
            LEGACY_ALGO_ED25519 => {
                let key = legacy_keys
                    .iter()
                    .find(|key| key.algo == E2EE_ALGO_LEGACY_ED25519)
                    .ok_or_else(|| {
                        key_err("no ed25519 legacy key for legacy report_data binding")
                    })?;
                hex::decode(&key.public_key_hex)
                    .map_err(|e| key_err(&format!("invalid ed25519 public key hex: {e}")))
            }
            other => Err(ServiceError::Key(
                crate::aci::keys::KeyError::UnsupportedAlgo(other.to_string()),
            )),
        }
    }

    /// The 32-byte TLS SPKI fingerprint bound by an attestation-v2 report, for
    /// the request's `domain`. Errors when no matching TLS key is published
    /// (v2 cannot be produced without one — matching the proxy).
    fn legacy_tls_spki_fingerprint(&self, domain: Option<&str>) -> Result<[u8; 32], ServiceError> {
        let key_err = |msg: String| ServiceError::Key(crate::aci::keys::KeyError::Crypto(msg));
        let keyset = self.current_keyset();
        let spki_hex = domain
            .and_then(normalize_downstream_domain)
            .and_then(|domain| {
                keyset
                    .keyset()
                    .tls_public_keys
                    .iter()
                    .find(|key| key.domain.as_deref() == Some(domain.as_str()))
            })
            .map(|key| key.spki_sha256_hex.clone())
            .ok_or_else(|| {
                key_err(
                    "attestation version 2 requires a published TLS SPKI for the request host"
                        .to_string(),
                )
            })?;
        let bytes =
            hex::decode(&spki_hex).map_err(|e| key_err(format!("invalid TLS SPKI hex: {e}")))?;
        bytes
            .try_into()
            .map_err(|_| key_err("TLS SPKI fingerprint is not 32 bytes".to_string()))
    }

    fn assemble_report(
        &self,
        keyset: &SealedWorkloadKeyset,
        report_data_bytes: &[u8],
        quote: crate::aci::keys::Quote,
        domain: Option<&str>,
        tee_only: bool,
    ) -> Result<AttestationReport, ServiceError> {
        let mut evidence = json!({
            "quote": hex::encode(&quote.raw_quote),
            "quote_report_data": hex::encode(&quote.report_data),
            "event_log": quote.event_log,
            "vm_config": quote.vm_config,
            "app_compose": quote.app_compose,
        });
        if let Some(app_compose) = quote.app_compose {
            evidence["app_compose"] = Value::String(app_compose);
        }
        let key_custody = self.keys.key_custody_evidence();
        if !key_custody.is_null() {
            evidence["key_custody"] = key_custody;
        }
        if self.requires_host_for_downstream_tls_binding() {
            // Domain-scoped TLS keys publish one SPKI per public hostname. The
            // report must therefore be requested through a known Host so the
            // relying client pins the SPKI for that same hostname.
            let domain = domain.ok_or(ServiceError::DownstreamTlsDomainMissing)?;
            let binding = self
                .downstream_tls_binding(domain)
                .ok_or_else(|| ServiceError::DownstreamTlsDomainUnknown(domain.to_string()))?;
            evidence["downstream_tls_binding"] = binding;
        } else if let Some(binding) = domain.and_then(|domain| self.downstream_tls_binding(domain))
        {
            evidence["downstream_tls_binding"] = binding;
        }

        Ok(AttestationReport {
            api_version: "aci/1".to_string(),
            workload_keyset_digest: keyset.digest().to_string(),
            attestation: AttestationEnvelope {
                tee_type: self.config.tee_type.clone(),
                workload_keyset: keyset.to_value(),
                report_data_hex: hex::encode(report_data_bytes),
                source_provenance: self.config.source_provenance.clone(),
                evidence,
            },
            service_capabilities: ServiceCapabilities {
                tee_only: Some(tee_only),
                ..self.config.service_capabilities.clone()
            },
        })
    }

    pub(super) fn downstream_tls_binding(&self, domain: &str) -> Option<Value> {
        let domain = normalize_downstream_domain(domain)?;
        self.current_keyset()
            .keyset()
            .tls_public_keys
            .iter()
            .find(|key| key.domain.as_deref() == Some(domain.as_str()))
            .map(|key| {
                json!({
                    "domain": domain,
                    "spki_sha256": key.spki_sha256_hex,
                })
            })
    }

    fn requires_host_for_downstream_tls_binding(&self) -> bool {
        self.current_keyset()
            .keyset()
            .tls_public_keys
            .iter()
            .any(|key| key.domain.is_some())
    }

    pub fn prepare_e2ee_v2_request(
        &self,
        parts: E2eeRequestParts<'_>,
        body: &[u8],
        endpoint_path: &str,
    ) -> Result<E2eePreparedRequest, E2eeError> {
        if parts.signing_algo.is_some() {
            return self.prepare_legacy_e2ee_request(parts, body, endpoint_path);
        }

        let version = parts.version.ok_or(E2eeError::HeaderMissing)?;
        let (aad_mode, version) = match version {
            E2EE_VERSION_V2 => {
                // A v2 request never carries the v2.1 request key: a client that
                // sends one expects v2.1's protection, which v2 does not give.
                if parts.request_key.is_some() {
                    return Err(E2eeError::InvalidVersion);
                }
                (E2eeAadMode::AciV2, E2EE_VERSION_V2)
            }
            E2EE_VERSION_V2_1 => (E2eeAadMode::AciV2_1, E2EE_VERSION_V2_1),
            _ => return Err(E2eeError::InvalidVersion),
        };
        let client_public_key = parts.client_public_key.ok_or(E2eeError::HeaderMissing)?;
        let model_public_key = parts.model_public_key.ok_or(E2eeError::HeaderMissing)?;
        let nonce = parts.nonce.ok_or(E2eeError::HeaderMissing)?;
        let timestamp = parts.timestamp.ok_or(E2eeError::HeaderMissing)?;
        let request_key = match aad_mode {
            E2eeAadMode::AciV2_1 => Some(parts.request_key.ok_or(E2eeError::HeaderMissing)?),
            _ => None,
        };

        validate_aci_e2ee_nonce(nonce)?;
        let timestamp = timestamp
            .parse::<u64>()
            .map_err(|_| E2eeError::InvalidTimestamp)?;
        if self.clock.now_secs().abs_diff(timestamp) > E2EE_TIMESTAMP_WINDOW_SECONDS {
            return Err(E2eeError::InvalidTimestamp);
        }

        // The client selects a suite by the `algo` of the keyset entry it
        // encrypts to (§7): a v2 suite for v2, a v2.1 entry for v2.1. Match
        // `X-Model-Pub-Key` against each such entry under that suite's own
        // normalization; the first match fixes the suite.
        let selects = match aad_mode {
            E2eeAadMode::AciV2_1 => is_aci_e2ee_v2_1_suite,
            _ => is_aci_e2ee_suite,
        };
        let keyset = self.current_keyset();
        let selected_key = keyset
            .keyset()
            .e2ee_public_keys
            .iter()
            .find(|key| {
                selects(&key.algo)
                    && normalize_aci_e2ee_public_key_hex(&key.algo, model_public_key)
                        .ok()
                        .zip(normalize_aci_e2ee_public_key_hex(&key.algo, &key.public_key_hex).ok())
                        .is_some_and(|(supplied, stored)| supplied == stored)
            })
            .ok_or(E2eeError::ModelKeyMismatch)?;
        let client_public_key_hex =
            normalize_aci_e2ee_public_key_hex(&selected_key.algo, client_public_key)
                .map_err(|_| E2eeError::InvalidPublicKey)?;
        let model_public_key_hex =
            normalize_aci_e2ee_public_key_hex(&selected_key.algo, model_public_key)
                .map_err(|_| E2eeError::InvalidPublicKey)?;

        let mut payload: Value =
            serde_json::from_slice(body).map_err(|_| E2eeError::DecryptionFailed)?;
        let request_model = validate_aci_payload_model(&payload)?;
        let request_secret = match request_key {
            Some(request_key) => Some(self.open_e2ee_request_key(
                selected_key,
                request_key,
                &payload,
                &request_model,
                &client_public_key_hex,
                nonce,
                timestamp,
            )?),
            None => None,
        };
        let kdf = match &request_secret {
            Some(secret) => E2eeKdf::V2_1Field {
                request_secret: &secret.0,
            },
            None => E2eeKdf::V2,
        };
        let crypto = E2eeFieldCrypto {
            keys: self.keys.as_ref(),
            decryptor: E2eeDecryptor::Aci {
                key_id: selected_key.key_id.as_str(),
                kdf,
            },
            algo: selected_key.algo.as_str(),
            aad_mode,
            model: &request_model,
            nonce: Some(nonce),
            timestamp: Some(timestamp),
        };
        decrypt_request_payload(&crypto, endpoint_path, &mut payload)?;
        self.claim_e2ee_replay(model_public_key_hex, nonce.to_ascii_lowercase(), timestamp)?;
        let decrypted_body =
            serde_json::to_vec(&payload).map_err(|_| E2eeError::DecryptionFailed)?;
        Ok(E2eePreparedRequest {
            decrypted_body,
            context: E2eeRequestContext {
                version: version.to_string(),
                algo: selected_key.algo.clone(),
                aad_mode,
                request_model,
                client_public_key_hex,
                nonce: Some(nonce.to_string()),
                timestamp: Some(timestamp),
                request_secret,
            },
        })
    }

    /// Open the v2.1 `X-E2EE-Request-Key` header and check that it was made
    /// for exactly this body. Its plaintext is the 32-byte request secret
    /// followed by the 32-byte body digest.
    #[allow(clippy::too_many_arguments)]
    fn open_e2ee_request_key(
        &self,
        selected_key: &KeyedPublicKey,
        request_key: &str,
        payload: &Value,
        request_model: &str,
        client_public_key_hex: &str,
        nonce: &str,
        timestamp: u64,
    ) -> Result<RequestSecret, E2eeError> {
        let aad = request_key_aad(
            &selected_key.algo,
            request_model,
            client_public_key_hex,
            nonce,
            timestamp,
        )?;
        let plaintext = self
            .keys
            .decrypt_e2ee(
                &selected_key.key_id,
                request_key,
                &aad,
                E2eeKdf::V2_1RequestKey,
            )
            .map_err(|_| E2eeError::DecryptionFailed)?;
        if plaintext.len() != 2 * E2EE_REQUEST_SECRET_LEN {
            return Err(E2eeError::DecryptionFailed);
        }
        let (secret, digest) = plaintext.split_at(E2EE_REQUEST_SECRET_LEN);
        if digest != request_body_digest(payload)?.as_slice() {
            return Err(E2eeError::BodyMismatch);
        }
        Ok(RequestSecret(
            secret.try_into().expect("request secret length is checked"),
        ))
    }

    pub(super) fn prepare_legacy_e2ee_request(
        &self,
        parts: E2eeRequestParts<'_>,
        body: &[u8],
        endpoint_path: &str,
    ) -> Result<E2eePreparedRequest, E2eeError> {
        let signing_algo = parts
            .signing_algo
            .ok_or(E2eeError::HeaderMissing)?
            .trim()
            .to_ascii_lowercase();
        if !matches!(
            signing_algo.as_str(),
            E2EE_ALGO_LEGACY_ECDSA | E2EE_ALGO_LEGACY_ED25519
        ) {
            return Err(E2eeError::InvalidSigningAlgo);
        }
        let client_public_key = parts.client_public_key.ok_or(E2eeError::HeaderMissing)?;
        let model_public_key = parts.model_public_key.ok_or(E2eeError::HeaderMissing)?;
        // Legacy keys never appear in the §3.1 keyset; the provider resolves
        // them for this compatibility surface.
        self.keys
            .legacy_e2ee_keys()
            .into_iter()
            .find(|key| {
                key.algo == signing_algo
                    && legacy_public_keys_match(
                        &signing_algo,
                        &key.public_key_hex,
                        model_public_key,
                    )
            })
            .ok_or(E2eeError::ModelKeyMismatch)?;

        // The AAD-bound legacy variant (LegacyV2) is removed. Reject requests
        // that ask for it — via `X-E2EE-Version: 2` or the nonce/timestamp it
        // required — so they fail loudly rather than silently decrypting with no
        // AAD. Reaching the ACI path means dropping `X-Signing-Algo` entirely
        // (it routes here whenever present) and encrypting to a v2 §4 suite via
        // `X-Model-Pub-Key` + `X-E2EE-Version: 2`.
        let version_header = parts.version.unwrap_or("").trim();
        if (!version_header.is_empty() && version_header != E2EE_VERSION_V1)
            || parts.nonce.is_some_and(|n| !n.trim().is_empty())
            || parts.timestamp.is_some_and(|t| !t.trim().is_empty())
            || parts.request_key.is_some()
        {
            return Err(E2eeError::InvalidVersion);
        }

        let mut payload: Value =
            serde_json::from_slice(body).map_err(|_| E2eeError::DecryptionFailed)?;
        let request_model = validate_aci_payload_model(&payload)?;
        let crypto = E2eeFieldCrypto {
            keys: self.keys.as_ref(),
            decryptor: E2eeDecryptor::Legacy {
                signing_algo: &signing_algo,
            },
            algo: &signing_algo,
            aad_mode: E2eeAadMode::LegacyV1,
            model: &request_model,
            nonce: None,
            timestamp: None,
        };
        decrypt_request_payload(&crypto, endpoint_path, &mut payload)?;
        let decrypted_body =
            serde_json::to_vec(&payload).map_err(|_| E2eeError::DecryptionFailed)?;
        let client_public_key_hex =
            normalize_legacy_public_key_for_replay(&signing_algo, client_public_key)?;
        Ok(E2eePreparedRequest {
            decrypted_body,
            context: E2eeRequestContext {
                version: E2EE_VERSION_V1.to_string(),
                algo: signing_algo,
                aad_mode: E2eeAadMode::LegacyV1,
                request_model,
                client_public_key_hex,
                nonce: None,
                timestamp: None,
                request_secret: None,
            },
        })
    }

    pub(super) fn claim_e2ee_replay(
        &self,
        model_public_key_hex: String,
        nonce: String,
        timestamp: u64,
    ) -> Result<(), E2eeError> {
        let mut guard = self
            .e2ee_replay
            .write()
            .expect("E2EE replay cache poisoned");
        let now = self.clock.now_secs();
        if now.abs_diff(timestamp) > E2EE_TIMESTAMP_WINDOW_SECONDS {
            return Err(E2eeError::InvalidTimestamp);
        }
        guard.retain(|_, accepted_through| *accepted_through >= now);
        let key = E2eeReplayKey {
            model_public_key_hex,
            nonce,
        };
        if guard.contains_key(&key) {
            return Err(E2eeError::ReplayDetected);
        }
        // Retain through the inclusive timestamp acceptance boundary.
        guard.insert(key, timestamp.saturating_add(E2EE_TIMESTAMP_WINDOW_SECONDS));
        Ok(())
    }
}
