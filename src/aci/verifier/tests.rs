use std::sync::Arc;

use aci_verify::dstack::verify_dstack_app_compose;
use k256::ecdsa::SigningKey;
use serde_json::{json, Value};
use sha3::{Digest, Keccak256};

use super::aci_service::{declared_tls_channel_bindings, CachedAciServiceVerification};
use super::dstack::verify_dstack_kms_receipt_custody;
use super::external::ExternalProviderVerifier;
use super::*;
use crate::aci::keys::ALGO_ED25519;
use crate::aci::receipt::{
    ChannelBinding, UpstreamVerifiedEvent, VerificationFailure, VerificationResult,
};
use crate::aci::types::{
    AttestationEnvelope, AttestationReport, KeyedPublicKey, SourceProvenance, TlsSpki,
    WorkloadKeyset,
};
use crate::aci::upstream::ChutesSessionStore;
use crate::aggregator::service::{UpstreamVerificationRequest, UpstreamVerifier};
use crate::aggregator::upstream_config::AttestationScope;

pub(super) mod aci_service;
pub(super) mod session_pinning;
mod zero_g;

pub(super) fn signing_key(byte: u8) -> SigningKey {
    SigningKey::from_slice(&[byte; 32]).unwrap()
}

fn public_key_uncompressed_hex(key: &SigningKey) -> String {
    hex::encode(key.verifying_key().to_sec1_point(false).as_bytes())
}

pub(super) fn public_key_compressed_hex(key: &SigningKey) -> String {
    hex::encode(key.verifying_key().to_sec1_bytes())
}

pub(super) fn sign_recoverable(key: &SigningKey, message: &[u8]) -> String {
    let digest = Keccak256::digest(message);
    let (signature, recid) = key.sign_prehash_recoverable(&digest);
    let mut out = signature.to_bytes().to_vec();
    out.push(recid.to_byte());
    hex::encode(out)
}

fn report_binding(not_after: u64) -> ReportBinding {
    use crate::aci::identity::{attestation_statement, report_data, SealedWorkloadKeyset};
    let mut keyset = keyset_with_tls(Vec::new());
    keyset.not_after = not_after;
    let sealed = SealedWorkloadKeyset::seal(keyset).unwrap();
    let statement = attestation_statement(sealed.digest(), None).unwrap();
    aci_verify::report::verify_report_binding(
        &AttestationReport {
            api_version: "aci/1".to_string(),
            workload_keyset_digest: sealed.digest().to_string(),
            attestation: AttestationEnvelope {
                tee_type: "tdx".to_string(),
                workload_keyset: sealed.to_value(),
                report_data_hex: hex::encode(report_data(&statement)),
                source_provenance: SourceProvenance::default(),
                evidence: json!({}),
            },
            service_capabilities: Default::default(),
        },
        None,
    )
    .unwrap()
}

fn keyset_with_tls(tls_public_keys: Vec<TlsSpki>) -> WorkloadKeyset {
    WorkloadKeyset {
        subject: None,
        not_after: u64::MAX,
        receipt_signing_keys: Vec::new(),
        e2ee_public_keys: Vec::new(),
        tls_public_keys,
    }
}

/// A keyset + custody evidence for the receipt key derived from the shared
/// 32-byte KMS scalar in `receipt_scalar`: the keyset lists its Ed25519
/// public key, and the evidence publishes the k256 counterpart the KMS chain
/// covers.
pub(super) fn receipt_custody_fixture(
    receipt_scalar: [u8; 32],
    signature_chain: Vec<String>,
) -> (WorkloadKeyset, Value) {
    let ed25519 = ed25519_dalek::SigningKey::from_bytes(&receipt_scalar);
    let ed25519_public = hex::encode(ed25519.verifying_key().as_bytes());
    let kms_public = public_key_compressed_hex(&SigningKey::from_slice(&receipt_scalar).unwrap());
    let keyset = WorkloadKeyset {
        subject: Some("test-subject".to_string()),
        not_after: u64::MAX,
        receipt_signing_keys: vec![KeyedPublicKey {
            key_id: "receipt-1".to_string(),
            algo: ALGO_ED25519.to_string(),
            public_key_hex: ed25519_public.clone(),
        }],
        e2ee_public_keys: Vec::new(),
        tls_public_keys: Vec::new(),
    };
    let evidence = json!({
        "key_custody": {
            "provider": "dstack-kms",
            "keys": [{
                "role": "receipt",
                "path": "aci/receipt-ed25519/v1",
                "purpose": "aci.receipt.ed25519.v1",
                "algo": ALGO_ED25519,
                "public_key": ed25519_public,
                "kms_public_key": kms_public,
                "signature_chain": signature_chain,
            }]
        }
    });
    (keyset, evidence)
}

/// The scope token a stub verifier declares. Only routers declare a scope in
/// production (near.ai / Tinfoil / SecretAI); per-model and per-instance verifiers omit it
/// and the seam accepts `None`. Stubs mirror that so the real accept paths run.
fn declared_scope(provider: &str) -> Option<&'static str> {
    match provider {
        "near-ai" | "tinfoil" | "secret-ai" | "privatemode" => Some("router"),
        "armet-ai" => Some("model"),
        _ => None,
    }
}

fn provider_script(provider: &str, verifier_id: &str, binding: Value) -> Vec<String> {
    let mut output = json!({
        "result": "verified",
        "verifier_id": verifier_id,
        "evidence": {
            "digest": "sha256:a70b9a3cf4004870baf0343cec2e20dfd21db6f23ad27a26da9a625f399e1b1f",
            "data": "data:application/json;base64,eyJmaXh0dXJlIjoicHJvdmlkZXItbW9kZWwifQ==",
        },
        "channel_bindings": [binding],
        "provider_claims": {
            "fixture_provider": provider,
            "model_evidence_present": true,
        },
    });
    if let Some(scope) = declared_scope(provider) {
        output["attested_scope"] = json!(scope);
    }
    let output = output.to_string();
    let script = if provider == "near-ai" {
        format!(
            r#"payload="$(cat)"
case "$payload" in
  *'"provider":"near-ai"'*'"model_id":"provider-model"'*'"near_ai_api_key":"secret-token"'*) printf '%s' '{output}' ;;
  *) printf '%s' '{{"result":"failed","reason":"unexpected verifier input"}}' ;;
esac"#
        )
    } else {
        format!(
            r#"payload="$(cat)"
case "$payload" in
  *'"provider":"{provider}"'*'"model_id":"provider-model"'*) printf '%s' '{output}' ;;
  *) printf '%s' '{{"result":"failed","reason":"unexpected verifier input"}}' ;;
esac"#
        )
    };
    vec!["/bin/sh".to_string(), "-c".to_string(), script]
}

fn counting_provider_script(
    counter_path: &std::path::Path,
    provider: &str,
    verifier_id: &str,
    binding: Value,
) -> Vec<String> {
    let mut output = json!({
        "result": "verified",
        "verifier_id": verifier_id,
        "evidence": {
            "digest": "sha256:a70b9a3cf4004870baf0343cec2e20dfd21db6f23ad27a26da9a625f399e1b1f",
            "data": "data:application/json;base64,eyJmaXh0dXJlIjoicHJvdmlkZXItbW9kZWwifQ==",
        },
        "channel_bindings": [binding],
    });
    if let Some(scope) = declared_scope(provider) {
        output["attested_scope"] = json!(scope);
    }
    let output = output.to_string();
    let script = format!(
        r#"payload="$(cat)"
case "$payload" in
  *'"provider":"{provider}"'*'"model_id":"provider-model"'*)
    count="$(cat "$1" 2>/dev/null || printf '0')"
    count="$((count + 1))"
    printf '%s' "$count" > "$1"
    printf '%s' '{output}'
    ;;
  *) printf '%s' '{{"result":"failed","reason":"unexpected verifier input"}}' ;;
esac"#
    );
    vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        script,
        "provider-cache-test".to_string(),
        counter_path.display().to_string(),
    ]
}

async fn assert_provider_script_verifier(
    verifier: &dyn UpstreamVerifier,
    provider: &str,
    verifier_id: &str,
    expected_binding: ChannelBinding,
) {
    let event = verifier
        .verify(UpstreamVerificationRequest {
            upstream_name: "provider-upstream".to_string(),
            url_origin: Some("https://provider.example".to_string()),
            model_id: "provider-model".to_string(),
            forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
            required: true,
        })
        .await;

    assert_eq!(event.result, VerificationResult::Verified);
    assert_eq!(event.verifier_id, verifier_id);
    assert_eq!(event.channel_bindings, vec![expected_binding]);
    assert_eq!(
        event.provider_claims,
        Some(json!({
            "fixture_provider": provider,
            "model_evidence_present": true,
        }))
    );
}

#[tokio::test]
async fn chutes_provider_verifier_runs_provider_owned_external_verifier() {
    let verifier = ChutesProviderVerifier::with_command(
        provider_script(
            "chutes",
            "chutes/external-test/v1",
            json!({
                "type": "e2ee_public_key_sha256",
                "provider": "chutes",
                "key_id": "instance-a",
                "algorithm": "chutes-ml-kem-768",
                "public_key_sha256": "AA".repeat(32),
            }),
        ),
        5,
    )
    .unwrap();
    assert_provider_script_verifier(
        &verifier,
        "chutes",
        "chutes/external-test/v1",
        ChannelBinding::E2eePublicKeySha256 {
            provider: "chutes".to_string(),
            key_id: Some("instance-a".to_string()),
            algorithm: "chutes-ml-kem-768".to_string(),
            public_key_sha256: "aa".repeat(32),
        },
    )
    .await;
}

#[tokio::test]
async fn chutes_provider_verifier_records_provider_session_material() {
    let session_store = Arc::new(ChutesSessionStore::new());
    let output = json!({
        "result": "verified",
        "verifier_id": "chutes/external-test/v1",
        "evidence": {
            "digest": "sha256:a70b9a3cf4004870baf0343cec2e20dfd21db6f23ad27a26da9a625f399e1b1f",
            "data": "data:application/json;base64,eyJmaXh0dXJlIjoicHJvdmlkZXItbW9kZWwifQ==",
        },
        "channel_bindings": [{
            "type": "e2ee_public_key_sha256",
            "provider": "chutes",
            "key_id": "instance-a",
            "algorithm": "chutes-ml-kem-768",
            "public_key_sha256": "AA".repeat(32),
        }],
        "chutes_session": {
            "chute_id": "chute-a",
            "nonce_expires_in": 55,
            "instances": [{
                "instance_id": "instance-a",
                "e2e_pubkey": "fixture-pubkey",
                "public_key_sha256": "AA".repeat(32),
                "nonces": ["nonce-a", "nonce-b"],
            }]
        }
    })
    .to_string();
    let script = format!("cat >/dev/null; printf '%s' '{output}'");
    let verifier = ChutesProviderVerifier::with_command_and_session_store(
        vec!["/bin/sh".to_string(), "-c".to_string(), script],
        5,
        session_store.clone(),
    )
    .unwrap();
    let event = verifier
        .verify(UpstreamVerificationRequest {
            upstream_name: "provider-upstream".to_string(),
            url_origin: Some("https://provider.example".to_string()),
            model_id: "provider-model".to_string(),
            forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
            required: true,
        })
        .await;

    assert_eq!(event.result, VerificationResult::Verified);
    assert_eq!(session_store.pooled_nonce_count("chute-a"), 2);
}

#[tokio::test]
async fn tinfoil_provider_verifier_runs_provider_owned_external_verifier() {
    let verifier = TinfoilProviderVerifier::with_command(
        provider_script(
            "tinfoil",
            "tinfoil/external-test/v1",
            json!({
                "type": "tls_spki_sha256",
                "origin": "https://provider.example",
                "spki_sha256": "AA".repeat(32),
            }),
        ),
        5,
    )
    .unwrap();
    assert_provider_script_verifier(
        &verifier,
        "tinfoil",
        "tinfoil/external-test/v1",
        ChannelBinding::TlsSpkiSha256 {
            origin: "https://provider.example".to_string(),
            spki_sha256: "aa".repeat(32),
        },
    )
    .await;
}

#[tokio::test]
async fn secret_ai_provider_verifier_runs_embedded_bridge() {
    let verifier = SecretAiProviderVerifier::with_command(
        provider_script(
            "secret-ai",
            "private-ai-verifier/secret-ai/v1",
            json!({
                "type": "tls_spki_sha256",
                "origin": "https://provider.example",
                "spki_sha256": "AA".repeat(32),
            }),
        ),
        5,
    )
    .unwrap();
    assert_provider_script_verifier(
        &verifier,
        "secret-ai",
        "private-ai-verifier/secret-ai/v1",
        ChannelBinding::TlsSpkiSha256 {
            origin: "https://provider.example".to_string(),
            spki_sha256: "aa".repeat(32),
        },
    )
    .await;
}

#[tokio::test]
async fn secret_ai_provider_verifier_passes_workload_pin_to_the_bridge() {
    let output = json!({
        "result": "verified",
        "verifier_id": "private-ai-verifier/secret-ai/v1",
        "attested_scope": "router",
        "evidence": {
            "digest": "sha256:a70b9a3cf4004870baf0343cec2e20dfd21db6f23ad27a26da9a625f399e1b1f",
            "data": "data:application/json;base64,eyJmaXh0dXJlIjoicHJvdmlkZXItbW9kZWwifQ==",
        },
        "channel_bindings": [{
            "type": "tls_spki_sha256",
            "origin": "https://provider.example",
            "spki_sha256": "AA".repeat(32),
        }],
        "provider_claims": {
            "fixture_provider": "secret-ai",
            "model_evidence_present": true,
        },
    })
    .to_string();
    let script = format!(
        r#"payload="$(cat)"
case "$payload" in
  *'"secret_ai_accepted_workload_id:wid":"true"'*) printf '%s' '{output}' ;;
  *) printf '%s' '{{"result":"failed","reason":"missing workload pin"}}' ;;
esac"#
    );
    let verifier = SecretAiProviderVerifier::with_command(
        vec!["/bin/sh".to_string(), "-c".to_string(), script],
        5,
    )
    .unwrap()
    .with_accepted_subjects(["wid".to_string()]);

    assert_provider_script_verifier(
        &verifier,
        "secret-ai",
        "private-ai-verifier/secret-ai/v1",
        ChannelBinding::TlsSpkiSha256 {
            origin: "https://provider.example".to_string(),
            spki_sha256: "aa".repeat(32),
        },
    )
    .await;
}

#[tokio::test]
async fn near_ai_provider_verifier_runs_provider_owned_external_verifier() {
    let verifier = NearAiProviderVerifier::with_command(
        provider_script(
            "near-ai",
            "near-ai/external-test/v1",
            json!({
                "type": "tls_spki_sha256",
                "origin": "https://provider.example",
                "spki_sha256": "AA".repeat(32),
            }),
        ),
        5,
    )
    .unwrap()
    .with_api_key("secret-token");
    assert_provider_script_verifier(
        &verifier,
        "near-ai",
        "near-ai/external-test/v1",
        ChannelBinding::TlsSpkiSha256 {
            origin: "https://provider.example".to_string(),
            spki_sha256: "aa".repeat(32),
        },
    )
    .await;
}

#[tokio::test]
async fn routing_verifier_keeps_policy_isolated_for_shared_origins() {
    let origin = "https://shared.example";
    let router = RoutingUpstreamVerifier::new()
        .add_route(
            "route-a",
            origin,
            Arc::new(StaticUpstreamVerifier::verified("policy-a/v1")),
        )
        .add_route(
            "route-b",
            origin,
            Arc::new(StaticUpstreamVerifier::verified("policy-b/v1")),
        );
    let request = |name: &str, requested_origin: &str| UpstreamVerificationRequest {
        upstream_name: name.to_string(),
        url_origin: Some(requested_origin.to_string()),
        model_id: "provider-model".to_string(),
        forwarded_body_hash: "22".repeat(32),
        required: true,
    };

    let route_a = router.verify(request("route-a", origin)).await;
    let route_b = router.verify(request("route-b", origin)).await;
    assert_eq!(route_a.verifier_id, "policy-a/v1");
    assert_eq!(route_b.verifier_id, "policy-b/v1");

    let wrong_origin = router
        .verify(request("route-a", "https://other.example"))
        .await;
    assert_eq!(wrong_origin.result, VerificationResult::Failed);
    assert!(wrong_origin
        .diagnostic
        .as_deref()
        .is_some_and(|reason| reason.contains("expected \"https://shared.example\"")));
}

#[tokio::test]
async fn phala_direct_provider_verifier_runs_provider_owned_external_verifier() {
    let verifier = PhalaDirectProviderVerifier::with_command(
        provider_script(
            "phala-direct",
            "phala-direct/external-test/v1",
            json!({
                "type": "tls_spki_sha256",
                "origin": "https://provider.example",
                "spki_sha256": "AA".repeat(32),
            }),
        ),
        5,
    )
    .unwrap();
    assert_provider_script_verifier(
        &verifier,
        "phala-direct",
        "phala-direct/external-test/v1",
        ChannelBinding::TlsSpkiSha256 {
            origin: "https://provider.example".to_string(),
            spki_sha256: "aa".repeat(32),
        },
    )
    .await;
}

#[tokio::test]
async fn armet_ai_provider_verifier_runs_provider_owned_external_verifier() {
    let verifier = ArmetAiProviderVerifier::with_command(
        provider_script(
            "armet-ai",
            "armet-ai/external-test/v1",
            json!({
                "type": "tls_spki_sha256",
                "origin": "https://provider.example",
                "spki_sha256": "AA".repeat(32),
            }),
        ),
        5,
    )
    .unwrap();
    assert_provider_script_verifier(
        &verifier,
        "armet-ai",
        "armet-ai/external-test/v1",
        ChannelBinding::TlsSpkiSha256 {
            origin: "https://provider.example".to_string(),
            spki_sha256: "aa".repeat(32),
        },
    )
    .await;
}

fn armet_ai_request() -> UpstreamVerificationRequest {
    UpstreamVerificationRequest {
        upstream_name: "tdx-a".to_string(),
        url_origin: Some("https://provider.example".to_string()),
        model_id: "provider-model".to_string(),
        forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
        required: true,
    }
}

#[tokio::test]
async fn armet_ai_passes_pins_and_bearer_token_to_the_bridge() {
    // The pin must reach the bridge lowercased, and the bearer token under the
    // armet-ai option name; anything else is treated as an unpinned request.
    let subject = format!("tdx-measurement:sha256:{}", "ab".repeat(32));
    let output = json!({
        "result": "verified",
        "verifier_id": "armet-ai/options-test/v1",
        "evidence": {
            "digest": "sha256:a70b9a3cf4004870baf0343cec2e20dfd21db6f23ad27a26da9a625f399e1b1f",
            "data": "data:application/json;base64,eyJmaXh0dXJlIjoicHJvdmlkZXItbW9kZWwifQ==",
        },
        "attested_scope": "model",
        "channel_bindings": [{
            "type": "tls_spki_sha256",
            "origin": "https://provider.example",
            "spki_sha256": "AA".repeat(32),
        }],
    });
    let script = format!(
        r#"payload="$(cat)"
case "$payload" in
  *'"armet_ai_accepted_subject:{subject}":"true"'*) ;;
  *) printf '%s' '{{"result":"failed","reason":"pin missing"}}'; exit 0 ;;
esac
case "$payload" in
  *'"armet_ai_bearer_token":"tok"'*) printf '%s' '{output}' ;;
  *) printf '%s' '{{"result":"failed","reason":"bearer missing"}}' ;;
esac"#
    );
    let verifier = ArmetAiProviderVerifier::with_command(
        vec!["/bin/sh".to_string(), "-c".to_string(), script],
        5,
    )
    .unwrap()
    .with_accepted_subjects([format!("tdx-measurement:sha256:{}", "AB".repeat(32))])
    .with_bearer_token("tok");
    let event = verifier.verify(armet_ai_request()).await;
    assert_eq!(
        event.result,
        VerificationResult::Verified,
        "{:?}",
        event.diagnostic
    );
    assert_eq!(event.provider_type.as_deref(), Some("armet-ai"));
}

#[tokio::test]
async fn armet_ai_exposes_its_verifier_cache() {
    // The session list and the deadline-driven refresh read the verifier cache
    // through `cached` / `cache_remaining`; a wrapper that does not delegate
    // them hides every ArmetAI session from GET /v1/aci/sessions.
    let verifier = ArmetAiProviderVerifier::with_command_and_cache(
        provider_script(
            "armet-ai",
            "armet-ai/cache-test/v1",
            json!({
                "type": "tls_spki_sha256",
                "origin": "https://provider.example",
                "spki_sha256": "AA".repeat(32),
            }),
        ),
        5,
        60,
    )
    .unwrap();
    let request = armet_ai_request();
    assert!(verifier.cached(&request).is_none());
    assert!(verifier.cache_remaining(&request).is_none());

    let event = verifier.verify(request.clone()).await;
    assert_eq!(
        event.result,
        VerificationResult::Verified,
        "{:?}",
        event.diagnostic
    );
    let cached = verifier
        .cached(&request)
        .expect("verified result is cached");
    assert_eq!(cached.result, VerificationResult::Verified);
    assert!(verifier.cache_remaining(&request).is_some());

    verifier.invalidate(&request);
    assert!(verifier.cached(&request).is_none());
}

#[tokio::test]
async fn armet_ai_rejects_a_bridge_claiming_router_scope() {
    // A per-model TD must not be sealed as a shared router channel: that would
    // let one model's verification cover every model behind the origin.
    let output = json!({
        "result": "verified",
        "verifier_id": "armet-ai/scope-test/v1",
        "evidence": {
            "digest": "sha256:a70b9a3cf4004870baf0343cec2e20dfd21db6f23ad27a26da9a625f399e1b1f",
            "data": "data:application/json;base64,eyJmaXh0dXJlIjoicHJvdmlkZXItbW9kZWwifQ==",
        },
        "attested_scope": "router",
        "channel_bindings": [{
            "type": "tls_spki_sha256",
            "origin": "https://provider.example",
            "spki_sha256": "AA".repeat(32),
        }],
    });
    let script = format!("cat >/dev/null; printf '%s' '{output}'");
    let verifier = ArmetAiProviderVerifier::with_command(
        vec!["/bin/sh".to_string(), "-c".to_string(), script],
        5,
    )
    .unwrap();
    let event = verifier.verify(armet_ai_request()).await;
    assert_eq!(event.result, VerificationResult::Failed);
    assert!(
        event
            .diagnostic
            .as_deref()
            .is_some_and(|r| r.contains("per-model")),
        "{:?}",
        event.diagnostic
    );
}

#[tokio::test]
async fn provider_external_verifier_rejects_verified_without_binding() {
    let verifier = ChutesProviderVerifier::with_command(
        vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "cat >/dev/null; printf '%s' '{\"result\":\"verified\",\"verifier_id\":\"bad/v1\"}'"
                .to_string(),
        ],
        5,
    )
    .unwrap();
    let event = verifier
        .verify(UpstreamVerificationRequest {
            upstream_name: "provider-upstream".to_string(),
            url_origin: Some("https://provider.example".to_string()),
            model_id: "provider-model".to_string(),
            forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
            required: true,
        })
        .await;

    assert_eq!(event.result, VerificationResult::Failed);
    assert!(event
        .diagnostic
        .unwrap()
        .contains("without an enforceable channel binding"));
}

/// What a provider verifier says went wrong reaches the event as a cause from
/// the closed set, and its own words only as the diagnostic. A verifier that
/// could not run at all judged nothing.
#[tokio::test]
async fn external_provider_failure_names_a_cause_and_keeps_the_verifiers_words_apart() {
    let request = || UpstreamVerificationRequest {
        upstream_name: "provider-upstream".to_string(),
        url_origin: Some("https://provider.example".to_string()),
        model_id: "provider-model".to_string(),
        forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
        required: true,
    };
    let run = |script: &str| {
        ExternalProviderVerifier::with_command(
            "tinfoil",
            AttestationScope::PerRouter,
            vec!["/bin/sh".to_string(), "-c".to_string(), script.to_string()],
            5,
        )
        .unwrap()
    };

    let judged = run(
        r#"cat >/dev/null; printf '%s' '{"result":"failed","failure":"policy_rejected","reason":"TCB status is OutOfDate"}'"#,
    )
    .verify(request())
    .await;
    assert_eq!(judged.failure, VerificationFailure::PolicyRejected);
    assert_eq!(
        judged.diagnostic.as_deref(),
        Some("TCB status is OutOfDate")
    );

    let crashed = run("cat >/dev/null; echo boom >&2; exit 3")
        .verify(request())
        .await;
    assert_eq!(crashed.result, VerificationResult::Failed);
    assert_eq!(crashed.failure, VerificationFailure::EvidenceUnavailable);
}

#[tokio::test]
async fn tinfoil_freshness_caps_cache_and_rejects_expired_results() {
    use std::time::Duration;

    let request = UpstreamVerificationRequest {
        upstream_name: "tinfoil".into(),
        url_origin: Some("https://provider.example".into()),
        model_id: "provider-model".into(),
        forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
        required: true,
    };
    let verifier = |seconds: u64, ttl| {
        let output = json!({
            "result": "verified",
            "attested_scope": "router",
            "freshness_expires_at": seconds,
            "evidence": {
                "digest": "sha256:a70b9a3cf4004870baf0343cec2e20dfd21db6f23ad27a26da9a625f399e1b1f",
                "data": "data:application/json;base64,eyJmaXh0dXJlIjoicHJvdmlkZXItbW9kZWwifQ==",
            },
            "channel_bindings": [{
                "type": "tls_spki_sha256",
                "origin": "https://provider.example",
                "spki_sha256": "ab".repeat(32),
            }],
        });
        ExternalProviderVerifier::with_command_and_cache(
            "tinfoil",
            AttestationScope::PerRouter,
            vec![
                "/bin/sh".into(),
                "-c".into(),
                format!("cat >/dev/null; printf '%s' '{output}'"),
            ],
            5,
            ttl,
        )
        .unwrap()
    };
    for ttl in [0, 300] {
        let expired = verifier(current_unix_secs(), ttl);
        assert_eq!(
            expired.verify(request.clone()).await.result,
            VerificationResult::Failed
        );
        assert!(expired.cached(&request).is_none());
    }
    let capped = verifier(current_unix_secs() + 60, 300);
    assert_eq!(
        capped.verify(request.clone()).await.result,
        VerificationResult::Verified
    );
    tokio::time::pause();
    let remaining = capped.cache_remaining(&request).unwrap();
    assert!(remaining <= Duration::from_secs(60));
    assert!(remaining > Duration::from_secs(50));
    tokio::time::advance(remaining).await;
    assert!(capped.cached(&request).is_none());
    assert!(capped.cache_remaining(&request).is_none());
}

#[tokio::test]
async fn external_provider_verifier_caches_verified_bindings() {
    let directory = tempfile::tempdir().unwrap();
    let counter_path = directory.path().join("counter");
    let verifier = ExternalProviderVerifier::with_command_and_cache(
        "tinfoil",
        AttestationScope::PerRouter,
        counting_provider_script(
            &counter_path,
            "tinfoil",
            "tinfoil/external-test/v1",
            json!({
                "type": "tls_spki_sha256",
                "origin": "https://provider.example",
                "spki_sha256": "AA".repeat(32),
            }),
        ),
        5,
        300,
    )
    .unwrap();
    let request = UpstreamVerificationRequest {
        upstream_name: "provider-upstream".to_string(),
        url_origin: Some("https://provider.example".to_string()),
        model_id: "provider-model".to_string(),
        forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
        required: true,
    };
    let first = verifier.verify(request.clone()).await;
    // Legacy bridge output omits freshness_expires_at and keeps the configured TTL.
    let remaining = verifier.cache_remaining(&request).unwrap();
    assert!(remaining.as_secs() > 290 && remaining.as_secs() <= 300);
    let second_request = UpstreamVerificationRequest {
        forwarded_body_hash: format!("sha256:{}", "33".repeat(32)),
        required: false,
        ..request
    };
    let second = verifier.verify(second_request.clone()).await;

    assert_eq!(first.result, VerificationResult::Verified);
    assert_eq!(second.result, VerificationResult::Verified);
    assert!(!second.required);
    assert!(first.verification_round.is_some());
    assert_eq!(first.verification_round, second.verification_round);
    assert_eq!(
        std::fs::read_to_string(&counter_path).unwrap(),
        "1",
        "cached provider verifier should not run the external verifier twice"
    );

    verifier.invalidate(&second_request);
    let third = verifier.verify(second_request).await;
    assert_eq!(third.result, VerificationResult::Verified);
    assert_eq!(first.evidence, third.evidence);
    assert_ne!(first.verification_round, third.verification_round);
    assert_eq!(
        std::fs::read_to_string(&counter_path).unwrap(),
        "2",
        "invalidating the provider verifier cache should force a fresh external verifier run"
    );
}

#[tokio::test]
async fn provider_verifier_cache_respects_model_checks() {
    // NEAR AI must run its model selection check even with a cached router
    // channel verification for a different model.
    for (provider, scope, expected_runs) in [
        ("tinfoil", AttestationScope::PerRouter, "1"),
        ("near-ai", AttestationScope::PerRouter, "2"),
        ("phala-direct", AttestationScope::PerModel, "2"),
    ] {
        // The stub declares the provider's scope (routers) or omits it (per-model)
        // just like production, so the fail-closed seam accepts it.
        let mut output = json!({
            "result": "verified",
            "verifier_id": "router-cache-test/v1",
            "evidence": {
                "digest": "sha256:1002ddd41f83cd5c03a5996c33385a9e55666861f126b9ce8d0f920bab742123",
                "data": "data:application/json;base64,eyJmaXh0dXJlIjoicm91dGVyIn0=",
            },
            "channel_bindings": [{
                "type": "tls_spki_sha256",
                "origin": "https://router.example",
                "spki_sha256": "AA".repeat(32),
            }],
        });
        if let Some(token) = declared_scope(provider) {
            output["attested_scope"] = json!(token);
        }
        let output = output.to_string();
        // Counts every external run and verifies any model (unlike
        // counting_provider_script, which is pinned to one model_id).
        let script = format!(
            r#"cat >/dev/null
count="$(cat "$1" 2>/dev/null || printf '0')"
count="$((count + 1))"
printf '%s' "$count" > "$1"
printf '%s' '{output}'"#
        );
        let directory = tempfile::tempdir().unwrap();
        let counter_path = directory.path().join("counter");
        let verifier = ExternalProviderVerifier::with_command_and_cache(
            provider,
            scope,
            vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                script,
                "router-cache-test".to_string(),
                counter_path.display().to_string(),
            ],
            5,
            300,
        )
        .unwrap();
        let base = UpstreamVerificationRequest {
            upstream_name: "router-upstream".to_string(),
            url_origin: Some("https://router.example".to_string()),
            model_id: "model-a".to_string(),
            forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
            required: true,
        };
        let _ = verifier.verify(base.clone()).await;
        let second = verifier
            .verify(UpstreamVerificationRequest {
                model_id: "model-b".to_string(),
                ..base
            })
            .await;

        assert_eq!(second.result, VerificationResult::Verified);
        // The served event always reports the requesting model, even on reuse.
        assert_eq!(second.model_id, "model-b");
        assert_eq!(
            std::fs::read_to_string(&counter_path).unwrap(),
            expected_runs,
            "{provider}: external verifier runs"
        );
    }
}

#[tokio::test]
async fn near_ai_cold_verification_is_single_flight_per_model() {
    let directory = tempfile::tempdir().unwrap();
    let calls = directory.path().join("primary-calls");
    let release = directory.path().join("release");
    let output = json!({
        "result": "verified",
        "attested_scope": "router",
        "evidence": {
            "digest": crate::aci::digest::sha256_hex(b"evidence"),
            "data": "data:text/plain;base64,ZXZpZGVuY2U=",
        },
        "channel_bindings": [{
            "type": "tls_spki_sha256",
            "origin": "https://router.example",
            "spki_sha256": "ab".repeat(32),
        }],
    });
    let script = r#"case "$(cat)" in
  *'"model_id":"primary"'*)
    printf '1' >> "$1"
    while [ ! -f "$2" ]; do sleep 0.01; done
    ;;
esac
printf '%s' "$3""#;
    let verifier = ExternalProviderVerifier::with_command_and_cache(
        "near-ai",
        AttestationScope::PerRouter,
        vec![
            "/bin/sh".into(),
            "-c".into(),
            script.into(),
            "near-ai-single-flight-test".into(),
            calls.display().to_string(),
            release.display().to_string(),
            output.to_string(),
        ],
        20,
        300,
    )
    .unwrap();
    let request = UpstreamVerificationRequest {
        upstream_name: "router-upstream".into(),
        url_origin: Some("https://router.example".into()),
        model_id: "primary".into(),
        forwarded_body_hash: crate::aci::digest::sha256_hex(b""),
        required: true,
    };
    let (first, duplicate) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(verifier.verify(request.clone()), async {
            while !calls.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            let mut duplicate = Box::pin(verifier.verify(request.clone()));
            assert!(futures_util::poll!(&mut duplicate).is_pending());
            let sibling = verifier
                .verify(UpstreamVerificationRequest {
                    model_id: "sibling".into(),
                    ..request.clone()
                })
                .await;
            assert_eq!(sibling.result, VerificationResult::Verified);
            std::fs::write(&release, "").unwrap();
            duplicate.await
        })
    })
    .await
    .expect("cold sibling verification must complete while the primary is stalled");
    assert_eq!(first.result, VerificationResult::Verified);
    assert_eq!(duplicate.result, VerificationResult::Verified);
    assert_eq!(first.verification_round, duplicate.verification_round);
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "1");
}

#[tokio::test]
async fn near_ai_caches_model_failures_and_refreshes_healthy_siblings() {
    let directory = tempfile::tempdir().unwrap();
    let calls = directory.path().join("calls");
    let verified = json!({
        "result": "verified",
        "attested_scope": "router",
        "evidence": {
            "digest": crate::aci::digest::sha256_hex(b"evidence"),
            "data": "data:text/plain;base64,ZXZpZGVuY2U=",
        },
        "channel_bindings": [{
            "type": "tls_spki_sha256",
            "origin": "https://router.example",
            "spki_sha256": "ab".repeat(32),
        }],
    });
    let script = r#"payload="$(cat)"
case "$payload" in
  *'"upstream_name":"primary"'*'"model_id":"alias"'*)
    printf '%s\n' alias >> "$1"
    printf '%s' '{"result":"failed","failure":"binding_mismatch"}'
    ;;
  *'"model_id":"unavailable"'*)
    printf '%s\n' unavailable >> "$1"
    sleep 1
    printf '%s' '{"result":"failed","failure":"evidence_unavailable"}'
    ;;
  *)
    printf '%s\n' verified >> "$1"
    printf '%s' "$2"
    ;;
esac"#;
    let refresh_lead = std::time::Duration::from_secs(3);
    let verifier = ExternalProviderVerifier::with_command_and_cache(
        "near-ai",
        AttestationScope::PerRouter,
        vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            script.to_string(),
            "near-ai-negative-cache-test".to_string(),
            calls.display().to_string(),
            verified.to_string(),
        ],
        5,
        300,
    )
    .unwrap()
    .with_unavailable_ttl(NearAiProviderVerifier::EVIDENCE_UNAVAILABLE_TTL.min(refresh_lead));
    let request = |upstream_name: &str, model_id: &str| UpstreamVerificationRequest {
        upstream_name: upstream_name.to_string(),
        url_origin: Some("https://router.example".to_string()),
        model_id: model_id.to_string(),
        forwarded_body_hash: crate::aci::digest::sha256_hex(b""),
        required: true,
    };
    let alias = request("primary", "alias");
    let healthy = request("primary", "canonical");
    assert_eq!(
        verifier.verify(alias.clone()).await.failure,
        VerificationFailure::BindingMismatch
    );
    assert!(verifier.cached(&alias).is_none());
    assert!(verifier.cache_remaining(&alias).is_none());
    for sibling in [healthy.clone(), request("secondary", "alias")] {
        assert_eq!(
            verifier.verify(sibling).await.result,
            VerificationResult::Verified
        );
    }
    let unavailable = request("primary", "unavailable");
    let mut stalled = Box::pin(verifier.verify(unavailable.clone()));
    assert!(futures_util::poll!(&mut stalled).is_pending());
    let (failed, repeated, refreshed) = tokio::time::timeout(refresh_lead, async {
        assert_eq!(
            verifier.verify(healthy.clone()).await.result,
            VerificationResult::Verified
        );
        tokio::join!(
            stalled,
            verifier.verify(unavailable.clone()),
            verifier.refresh(healthy.clone()),
        )
    })
    .await
    .expect("healthy model must refresh within the refresh lead");
    assert_eq!(failed.failure, VerificationFailure::EvidenceUnavailable);
    assert_eq!(repeated.failure, VerificationFailure::EvidenceUnavailable);
    assert_eq!(refreshed.result, VerificationResult::Verified);
    assert!(verifier.cached(&unavailable).is_none());
    assert!(verifier.cache_remaining(&unavailable).is_none());
    let calls_before_expiry = std::fs::read_to_string(&calls).unwrap();
    let mut concurrent_calls: Vec<_> = calls_before_expiry
        .strip_prefix("alias\nverified\nverified\n")
        .unwrap()
        .lines()
        .collect();
    concurrent_calls.sort_unstable();
    assert_eq!(concurrent_calls, ["unavailable", "verified"]);

    tokio::time::pause();
    tokio::time::advance(refresh_lead).await;
    tokio::time::resume();
    assert_eq!(
        verifier.verify(unavailable).await.failure,
        VerificationFailure::EvidenceUnavailable
    );

    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(30)).await;
    assert_eq!(
        verifier.verify(alias.clone()).await.failure,
        VerificationFailure::BindingMismatch
    );
    assert_eq!(
        verifier.verify(healthy).await.result,
        VerificationResult::Verified
    );
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap(),
        format!("{calls_before_expiry}unavailable\n")
    );

    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    tokio::time::resume();
    assert_eq!(
        verifier.verify(alias).await.failure,
        VerificationFailure::BindingMismatch
    );
    assert!(std::fs::read_to_string(calls)
        .unwrap()
        .ends_with("unavailable\nalias\n"));
}

#[tokio::test]
async fn chutes_caches_unavailable_evidence_across_requests_and_refresh() {
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let calls = directory.path().join("calls");
    let release = directory.path().join("release");
    let recovered = directory.path().join("recovered");
    let verified = json!({
        "result": "verified",
        "attested_scope": "instance",
        "evidence": {
            "digest": crate::aci::digest::sha256_hex(b"evidence"),
            "data": "data:text/plain;base64,ZXZpZGVuY2U=",
        },
        "channel_bindings": [{
            "type": "e2ee_public_key_sha256",
            "provider": "chutes",
            "key_id": "instance-a",
            "algorithm": "chutes-ml-kem-768",
            "public_key_sha256": "aa".repeat(32),
        }],
    });
    let script = r#"cat >/dev/null
printf '1' >> "$1"
while [ ! -f "$2" ]; do sleep 0.01; done
if [ -f "$3" ]; then
    printf '%s' "$4"
else
    printf '%s' '{"result":"failed","failure":"evidence_unavailable"}'
fi"#;
    let verifier = ExternalProviderVerifier::with_command_and_cache(
        "chutes",
        AttestationScope::PerInstance,
        vec![
            "/bin/sh".into(),
            "-c".into(),
            script.into(),
            "chutes-negative-cache-test".into(),
            calls.display().to_string(),
            release.display().to_string(),
            recovered.display().to_string(),
            verified.to_string(),
        ],
        10,
        300,
    )
    .unwrap()
    .with_unavailable_ttl(ChutesProviderVerifier::EVIDENCE_UNAVAILABLE_TTL);
    let request = UpstreamVerificationRequest {
        upstream_name: "chutes-upstream".into(),
        url_origin: Some("https://router.example".into()),
        model_id: "chute-a".into(),
        forwarded_body_hash: crate::aci::digest::sha256_hex(b""),
        required: true,
    };

    let (failed, (queued, background)) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(verifier.verify(request.clone()), async {
            while !calls.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let mut queued = Box::pin(verifier.verify(request.clone()));
            let mut background = Box::pin(verifier.refresh(request.clone()));
            assert!(futures_util::poll!(&mut queued).is_pending());
            assert!(futures_util::poll!(&mut background).is_pending());
            std::fs::write(&release, "").unwrap();
            tokio::join!(queued, background)
        })
    })
    .await
    .expect("the request and queued callers must finish");
    for event in [failed, queued, background] {
        assert_eq!(event.result, VerificationResult::Failed);
        assert_eq!(event.failure, VerificationFailure::EvidenceUnavailable);
    }
    assert!(verifier.cached(&request).is_none());
    assert!(verifier.cache_remaining(&request).is_none());

    std::fs::write(&recovered, "").unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(59)).await;
    assert_eq!(
        verifier.verify(request.clone()).await.failure,
        VerificationFailure::EvidenceUnavailable
    );
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "1");
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::resume();

    assert_eq!(
        verifier.verify(request.clone()).await.result,
        VerificationResult::Verified
    );
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "11");

    std::fs::remove_file(recovered).unwrap();
    assert_eq!(
        verifier.refresh(request.clone()).await.failure,
        VerificationFailure::EvidenceUnavailable
    );
    assert_eq!(
        verifier.verify(request).await.result,
        VerificationResult::Verified
    );
    assert_eq!(std::fs::read_to_string(calls).unwrap(), "111");
}

#[tokio::test]
async fn scope_seam_rejects_mismatched_missing_and_unknown_scopes() {
    // The fail-closed seam: a Verified result must attest the scope its provider
    // is declared to use. A router that comes back model-scoped, undeclared, or
    // with a garbage token is rejected before the event is trusted or cached;
    // a non-router that omits the scope (the production path) is accepted.
    async fn verify_with_scope(
        provider: &'static str,
        scope: AttestationScope,
        declared: Option<&str>,
    ) -> UpstreamVerifiedEvent {
        let mut output = json!({
            "result": "verified",
            "verifier_id": "scope-seam-test/v1",
            "evidence": {
                "digest": "sha256:07bb47d210221ac3d4f98e79ee4e60aad10755302bb1a73f31b90eda0271b6e4",
                "data": "data:application/json;base64,eyJmaXh0dXJlIjoic2NvcGUifQ==",
            },
            "channel_bindings": [{
                "type": "tls_spki_sha256",
                "origin": "https://provider.example",
                "spki_sha256": "AA".repeat(32),
            }],
        });
        if let Some(token) = declared {
            output["attested_scope"] = json!(token);
        }
        let script = format!("cat >/dev/null; printf '%s' '{}'", output);
        let verifier = ExternalProviderVerifier::with_command(
            provider,
            scope,
            vec!["/bin/sh".to_string(), "-c".to_string(), script],
            5,
        )
        .unwrap();
        verifier
            .verify(UpstreamVerificationRequest {
                upstream_name: "scope-seam-upstream".to_string(),
                url_origin: Some("https://provider.example".to_string()),
                model_id: "model-a".to_string(),
                forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
                required: true,
            })
            .await
    }

    // Router declaring the wrong (model) scope → rejected.
    let mismatch = verify_with_scope("near-ai", AttestationScope::PerRouter, Some("model")).await;
    assert_eq!(mismatch.result, VerificationResult::Failed);
    assert!(mismatch.diagnostic.unwrap().contains("per-router"));

    // Router declaring no scope at all → rejected (it must declare).
    let missing = verify_with_scope("near-ai", AttestationScope::PerRouter, None).await;
    assert_eq!(missing.result, VerificationResult::Failed);
    assert!(missing.diagnostic.unwrap().contains("did not declare"));

    // Any verifier returning a garbage token → rejected.
    let unknown = verify_with_scope("near-ai", AttestationScope::PerRouter, Some("galaxy")).await;
    assert_eq!(unknown.result, VerificationResult::Failed);
    assert!(unknown.diagnostic.unwrap().contains("unrecognized"));

    // Per-instance provider declaring its matching scope → accepted.
    let instance =
        verify_with_scope("chutes", AttestationScope::PerInstance, Some("instance")).await;
    assert_eq!(instance.result, VerificationResult::Verified);

    // Per-instance provider declaring router scope → rejected (mismatch the other
    // direction, so the seam isn't router-only).
    let instance_mismatch =
        verify_with_scope("chutes", AttestationScope::PerInstance, Some("router")).await;
    assert_eq!(instance_mismatch.result, VerificationResult::Failed);
    assert!(instance_mismatch
        .diagnostic
        .unwrap()
        .contains("per-instance"));

    // Per-model provider that omits the scope → accepted (Phala-direct / Chutes
    // don't declare one).
    let omitted = verify_with_scope("phala-direct", AttestationScope::PerModel, None).await;
    assert_eq!(omitted.result, VerificationResult::Verified);
}

#[tokio::test]
async fn external_provider_refresh_distinguishes_near_ai_model_rejection() {
    let output = json!({
        "result": "verified",
        "verifier_id": "router/external-test/v1",
        "attested_scope": "router",
        "evidence": {
            "digest": "sha256:a70b9a3cf4004870baf0343cec2e20dfd21db6f23ad27a26da9a625f399e1b1f",
            "data": "data:application/json;base64,eyJmaXh0dXJlIjoicHJvdmlkZXItbW9kZWwifQ==",
        },
        "channel_bindings": [{
            "type": "tls_spki_sha256",
            "origin": "https://provider.example",
            "spki_sha256": "AA".repeat(32),
        }],
    })
    .to_string();
    let script = format!(
        r#"cat >/dev/null
count="$(cat "$1" 2>/dev/null || printf '0')"
count="$((count + 1))"
printf '%s' "$count" > "$1"
if [ "$count" -eq 1 ]; then
  printf '%s' '{output}'
else
  printf '%s' "$2"
fi"#
    );
    let request = UpstreamVerificationRequest {
        upstream_name: "provider-upstream".to_string(),
        url_origin: Some("https://provider.example".to_string()),
        model_id: "provider-model".to_string(),
        forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
        required: true,
    };

    for (provider, failure, keep_cache) in [
        ("tinfoil", VerificationFailure::EvidenceUnavailable, true),
        ("near-ai", VerificationFailure::EvidenceUnavailable, true),
        ("near-ai", VerificationFailure::BindingMismatch, false),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let counter_path = directory.path().join("counter");
        let verifier = ExternalProviderVerifier::with_command_and_cache(
            provider,
            AttestationScope::PerRouter,
            vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                script.clone(),
                "provider-refresh-cache-test".to_string(),
                counter_path.display().to_string(),
                json!({"result": "failed", "failure": failure.code()}).to_string(),
            ],
            5,
            300,
        )
        .unwrap();
        let original = verifier.verify(request.clone()).await;
        assert_eq!(original.result, VerificationResult::Verified);
        let remaining = verifier.cache_remaining(&request).unwrap();
        let refresh = verifier.refresh(request.clone()).await;
        assert_eq!(refresh.result, VerificationResult::Failed);
        assert_eq!(refresh.failure, failure);

        let from_cache = verifier.verify(request.clone()).await;
        if keep_cache {
            assert_eq!(from_cache.result, VerificationResult::Verified);
            assert_eq!(from_cache.channel_bindings, original.channel_bindings);
            assert_eq!(from_cache.evidence, original.evidence);
            assert!(verifier.cache_remaining(&request).unwrap() <= remaining);
        } else {
            assert_eq!(from_cache.result, VerificationResult::Failed);
            assert_eq!(from_cache.failure, failure);
            assert!(verifier.cached(&request).is_none());
        }
        assert_eq!(std::fs::read_to_string(counter_path).unwrap(), "2");
    }
}

#[test]
fn cached_aci_service_verification_preserves_channel_bindings() {
    let cached = CachedAciServiceVerification {
        identity: report_binding(u64::MAX),
        session_material: None,
        expires_at: tokio::time::Instant::now(),
        evidence: Some(json!({
            "digest": "sha256:91e6e5801d0dfe51430cd6de68e48925ea49d48aeaba4bf83e09d1acf49ed51d",
            "data": "data:application/json;base64,eyJwcm92aWRlciI6ImdwdS1hIiwiZml4dHVyZSI6ImF0dGVzdGF0aW9uLXJlcG9ydCJ9",
        })),
        channel_bindings: vec![ChannelBinding::TlsSpkiSha256 {
            origin: "https://gpu-a.example".to_string(),
            spki_sha256: "aa".repeat(32),
        }],
    };
    let event = cached.event_for(
        UpstreamVerificationRequest {
            upstream_name: "ignored".to_string(),
            url_origin: Some("https://gpu-a.example".to_string()),
            model_id: "model-a".to_string(),
            forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
            required: true,
        },
        "aci-service/v1",
    );

    assert_eq!(event.result, VerificationResult::Verified);
    assert_eq!(event.channel_bindings, cached.channel_bindings);
}

#[tokio::test(start_paused = true)]
async fn aci_service_refresh_failure_preserves_cache_until_expiry() {
    // Nothing listens on port 1, so any fresh verification fails fast.
    let verifier = AciServiceUpstreamVerifier::new_with_timeouts(
        "http://127.0.0.1:1",
        "http://127.0.0.1:1",
        AciServiceVerifierPolicy::new(
            vec!["test-subject".to_string()],
            Vec::new(),
            vec![public_key_uncompressed_hex(&signing_key(1))],
        )
        .unwrap(),
        300,
        1,
        1,
    )
    .unwrap()
    .with_cached(CachedAciServiceVerification {
        identity: report_binding(u64::MAX),
        session_material: None,
        expires_at: tokio::time::Instant::now() + std::time::Duration::from_secs(300),
        evidence: None,
        channel_bindings: vec![ChannelBinding::TlsSpkiSha256 {
            origin: "http://127.0.0.1:1".to_string(),
            spki_sha256: "aa".repeat(32),
        }],
    });
    let request = UpstreamVerificationRequest {
        upstream_name: "aci-upstream".to_string(),
        url_origin: Some("http://127.0.0.1:1".to_string()),
        model_id: "model-a".to_string(),
        forwarded_body_hash: format!("sha256:{}", "22".repeat(32)),
        required: true,
    };

    let cached = verifier.verify(request.clone()).await;
    tokio::time::advance(std::time::Duration::from_secs(240)).await;
    let refreshed = verifier.refresh(request.clone()).await;

    assert_eq!(cached.result, VerificationResult::Verified);
    assert_eq!(refreshed.result, VerificationResult::Failed);
    let retained = verifier
        .cached(&request)
        .expect("failed refresh keeps the old cache");
    assert_eq!(retained.channel_bindings, cached.channel_bindings);
    assert_eq!(
        verifier.verify(request.clone()).await.channel_bindings,
        cached.channel_bindings
    );
    let remaining = verifier.cache_remaining(&request).unwrap();
    tokio::time::advance(remaining - std::time::Duration::from_secs(1)).await;
    assert!(verifier.cached(&request).is_some());
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    assert!(verifier.cached(&request).is_none());
    assert!(verifier.cache_remaining(&request).is_none());
}

#[test]
fn declared_tls_channel_bindings_preserves_service_wide_pins() {
    let keyset = keyset_with_tls(vec![
        TlsSpki {
            domain: None,
            spki_sha256_hex: "AA".repeat(32),
        },
        TlsSpki {
            domain: None,
            spki_sha256_hex: "bb".repeat(32),
        },
    ]);

    let bindings =
        declared_tls_channel_bindings(&keyset, &json!({}), "https://gateway.example").unwrap();

    assert_eq!(
        bindings,
        vec![
            ChannelBinding::TlsSpkiSha256 {
                origin: "https://gateway.example".to_string(),
                spki_sha256: "aa".repeat(32),
            },
            ChannelBinding::TlsSpkiSha256 {
                origin: "https://gateway.example".to_string(),
                spki_sha256: "bb".repeat(32),
            },
        ]
    );
}

#[test]
fn declared_tls_channel_bindings_selects_domain_binding_for_origin_host() {
    let keyset = keyset_with_tls(vec![
        TlsSpki {
            domain: Some("api.example.com".to_string()),
            spki_sha256_hex: "AA".repeat(32),
        },
        TlsSpki {
            domain: Some("chat.example.com".to_string()),
            spki_sha256_hex: "bb".repeat(32),
        },
    ]);
    let evidence = json!({
        "downstream_tls_binding": {
            "domain": "API.EXAMPLE.COM.",
            "spki_sha256": "AA".repeat(32),
        }
    });

    let bindings =
        declared_tls_channel_bindings(&keyset, &evidence, "https://api.example.com").unwrap();

    assert_eq!(
        bindings,
        vec![ChannelBinding::TlsSpkiSha256 {
            origin: "https://api.example.com".to_string(),
            spki_sha256: "aa".repeat(32),
        }]
    );
}

#[test]
fn declared_tls_channel_bindings_rejects_domain_keyset_without_selected_binding() {
    let keyset = keyset_with_tls(vec![TlsSpki {
        domain: Some("api.example.com".to_string()),
        spki_sha256_hex: "aa".repeat(32),
    }]);

    let err =
        declared_tls_channel_bindings(&keyset, &json!({}), "https://api.example.com").unwrap_err();

    assert!(err
        .to_string()
        .contains("did not select a downstream TLS binding"));
}

#[test]
fn declared_tls_channel_bindings_rejects_selected_binding_for_other_host() {
    let keyset = keyset_with_tls(vec![
        TlsSpki {
            domain: Some("api.example.com".to_string()),
            spki_sha256_hex: "aa".repeat(32),
        },
        TlsSpki {
            domain: Some("chat.example.com".to_string()),
            spki_sha256_hex: "bb".repeat(32),
        },
    ]);
    let evidence = json!({
        "downstream_tls_binding": {
            "domain": "chat.example.com",
            "spki_sha256": "bb".repeat(32),
        }
    });

    let err =
        declared_tls_channel_bindings(&keyset, &evidence, "https://api.example.com").unwrap_err();

    assert!(err.to_string().contains("does not match upstream host"));
}

#[test]
fn declared_tls_channel_bindings_rejects_selected_binding_outside_keyset() {
    let keyset = keyset_with_tls(vec![TlsSpki {
        domain: Some("api.example.com".to_string()),
        spki_sha256_hex: "aa".repeat(32),
    }]);
    let evidence = json!({
        "downstream_tls_binding": {
            "domain": "api.example.com",
            "spki_sha256": "bb".repeat(32),
        }
    });

    let err =
        declared_tls_channel_bindings(&keyset, &evidence, "https://api.example.com").unwrap_err();

    assert!(err
        .to_string()
        .contains("not present in the attested keyset"));
}

#[test]
fn verifies_dstack_kms_receipt_key_custody_chain() {
    let root = signing_key(1);
    let app = signing_key(2);
    let receipt_scalar = [3u8; 32];
    let app_id = [0xab; 20];

    let kms_public = public_key_compressed_hex(&SigningKey::from_slice(&receipt_scalar).unwrap());
    let purpose_message = format!("aci.receipt.ed25519.v1:{kms_public}");
    let purpose_signature = sign_recoverable(&app, purpose_message.as_bytes());
    let root_message = [
        b"dstack-kms-issued".as_slice(),
        b":",
        app_id.as_slice(),
        &app.verifying_key().to_sec1_bytes(),
    ]
    .concat();
    let app_signature = sign_recoverable(&root, &root_message);
    let (keyset, evidence) =
        receipt_custody_fixture(receipt_scalar, vec![purpose_signature, app_signature]);
    let policy = AciServiceVerifierPolicy::new(
        vec!["test-subject".to_string()],
        Vec::new(),
        vec![public_key_uncompressed_hex(&root)],
    )
    .unwrap();

    verify_dstack_kms_receipt_custody(&evidence, &keyset, &app_id, &policy).unwrap();
}

#[test]
fn rejects_dstack_kms_receipt_key_custody_under_unaccepted_root() {
    let root = signing_key(1);
    let other_root = signing_key(4);
    let app = signing_key(2);
    let receipt_scalar = [3u8; 32];
    let app_id = [0xab; 20];

    let kms_public = public_key_compressed_hex(&SigningKey::from_slice(&receipt_scalar).unwrap());
    let purpose_message = format!("aci.receipt.ed25519.v1:{kms_public}");
    let purpose_signature = sign_recoverable(&app, purpose_message.as_bytes());
    let root_message = [
        b"dstack-kms-issued".as_slice(),
        b":",
        app_id.as_slice(),
        &app.verifying_key().to_sec1_bytes(),
    ]
    .concat();
    let app_signature = sign_recoverable(&root, &root_message);
    let (keyset, evidence) =
        receipt_custody_fixture(receipt_scalar, vec![purpose_signature, app_signature]);
    let policy = AciServiceVerifierPolicy::new(
        vec!["test-subject".to_string()],
        Vec::new(),
        vec![public_key_uncompressed_hex(&other_root)],
    )
    .unwrap();

    let err = verify_dstack_kms_receipt_custody(&evidence, &keyset, &app_id, &policy)
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "dstack KMS root public key is not accepted by verifier policy"
    );
}

#[test]
fn verifies_dstack_app_compose_preimage_against_measured_hash() {
    let app_compose = r#"{"manifest_version":"2","name":"gateway"}"#;
    let compose_hash: [u8; 32] = sha2::Sha256::digest(app_compose.as_bytes()).into();
    let evidence = json!({ "app_compose": app_compose });

    verify_dstack_app_compose(&evidence, &compose_hash).unwrap();
}

#[test]
fn rejects_dstack_app_compose_that_is_not_the_measured_preimage() {
    let measured_app_compose = r#"{"manifest_version":"2","name":"gateway"}"#;
    let compose_hash: [u8; 32] = sha2::Sha256::digest(measured_app_compose.as_bytes()).into();
    let evidence = json!({
        "app_compose": r#"{"manifest_version":"2","name":"other"}"#,
    });

    let err = verify_dstack_app_compose(&evidence, &compose_hash)
        .unwrap_err()
        .to_string();
    assert_eq!(
        err,
        "dstack app_compose preimage does not match the RTMR3-bound compose hash"
    );
}

#[test]
fn rejects_receipt_custody_whose_key_is_not_in_the_keyset() {
    let root = signing_key(1);
    let app = signing_key(2);
    let receipt_scalar = [3u8; 32];
    let app_id = [0xab; 20];

    let kms_public = public_key_compressed_hex(&SigningKey::from_slice(&receipt_scalar).unwrap());
    let purpose_message = format!("aci.receipt.ed25519.v1:{kms_public}");
    let purpose_signature = sign_recoverable(&app, purpose_message.as_bytes());
    let root_message = [
        b"dstack-kms-issued".as_slice(),
        b":",
        app_id.as_slice(),
        &app.verifying_key().to_sec1_bytes(),
    ]
    .concat();
    let app_signature = sign_recoverable(&root, &root_message);
    let (mut keyset, evidence) =
        receipt_custody_fixture(receipt_scalar, vec![purpose_signature, app_signature]);
    // The attested keyset lists a different receipt key than the custody entry.
    keyset.receipt_signing_keys[0].public_key_hex = "ff".repeat(32);
    let policy = AciServiceVerifierPolicy::new(
        vec!["test-subject".to_string()],
        Vec::new(),
        vec![public_key_uncompressed_hex(&root)],
    )
    .unwrap();

    let err = verify_dstack_kms_receipt_custody(&evidence, &keyset, &app_id, &policy)
        .unwrap_err()
        .to_string();
    assert!(err.contains("does not match the attested keyset"));
}

#[test]
fn subject_anchor_requires_the_measured_app_id() {
    use crate::aci::types::SourceProvenance;
    let measured = [0xab; 20];
    let measured_subject = format!("app-id:0x{}", hex::encode(measured));
    let policy = AciServiceVerifierPolicy::new(
        vec![measured_subject.clone(), "app-id:0xother".to_string()],
        Vec::new(),
        vec![public_key_uncompressed_hex(&signing_key(1))],
    )
    .unwrap();
    let provenance = SourceProvenance::default();

    let mut keyset = keyset_with_tls(Vec::new());
    keyset.subject = Some(measured_subject);
    assert!(policy.accepts_measured(&keyset, &provenance, &measured));

    // Accepted by the allowlist, but not what the event log measured: the
    // subject is the workload's own claim and must not anchor on its own.
    keyset.subject = Some("app-id:0xother".to_string());
    assert!(!policy.accepts_measured(&keyset, &provenance, &measured));

    // No declared subject: the measured app-id is the anchor, and it is
    // allowlisted. Requiring the workload to also name itself would rest the
    // decision on its own claim.
    keyset.subject = None;
    assert!(policy.accepts_measured(&keyset, &provenance, &measured));

    // A measurement the operator never allowlisted is rejected either way.
    let unlisted = [0xcd; 20];
    assert!(!policy.accepts_measured(&keyset, &provenance, &unlisted));
    keyset.subject = Some(format!("app-id:0x{}", hex::encode(unlisted)));
    assert!(!policy.accepts_measured(&keyset, &provenance, &unlisted));
}
