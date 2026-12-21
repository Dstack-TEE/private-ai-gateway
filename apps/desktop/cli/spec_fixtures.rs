//! Published ACI wire fixtures consumed by Private AI Proxy tests.
//!
//! Producer-side construction is intentionally outside this crate. These
//! constants keep PAP tests on the relying-party boundary: parse and verify
//! artifacts exactly as a remote ACI service would send them.

use crate::aci::types::{
    AttestationEnvelope, AttestationReport, ServiceCapabilities, SourceProvenance,
};
use crate::client::{host_of, AciClient};
use crate::transcript::{Transcript, ID_1, ID_2, ID_3, ID_4, ID_5, ID_6};
use crate::verify::ServiceVerification;
use serde_json::{json, Value};

const WIRE_FIXTURES: &str = include_str!("tests/fixtures/aci_wire_fixtures.json");

pub const TEST_NONCE: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
/// The published keyset's `not_after` (2027-01-15 UTC). It is part of the
/// keyset whose digest, `report_data` and signed receipts the spec test
/// vectors pin, so it cannot move: tests compare it against `SERVED_AT`, the
/// fixtures' own clock, never the system clock.
pub const KEYSET_NOT_AFTER: u64 = 1_800_000_000;
pub const SERVED_AT: u64 = 1_750_000_000;

pub const REQUEST_BODY: &[u8] =
    br#"{"messages":[{"content":"hi","role":"user"}],"model":"demo-model"}"#;
pub const RESPONSE_BODY: &[u8] = br#"{"choices":[],"id":"chatcmpl-123"}"#;

pub fn vector_report() -> AttestationReport {
    AttestationReport {
        api_version: "aci/1".to_string(),
        workload_keyset_digest:
            "sha256:53a5cd44b30dcc51999754c719f2628a041f174ecbf9662a6f8e898a10cd9371".to_string(),
        attestation: AttestationEnvelope {
            tee_type: "tdx".to_string(),
            workload_keyset: json!({
                "subject": "dstack-app://example-app",
                "not_after": KEYSET_NOT_AFTER,
                "receipt_signing_keys": [{
                    "key_id": "receipt-1",
                    "algo": "ed25519",
                    "public_key": "8139770ea87d175f56a35466c34c7ecccb8d8a91b4ee37a25df60f5b8fc9b394",
                }],
                "e2ee_public_keys": [{
                    "key_id": "e2ee-1",
                    "algo": "x25519-aes-256-gcm-hkdf-sha256",
                    "public_key": "5dfedd3b6bd47f6fa28ee15d969d5bb0ea53774d488bdaf9df1c6e0124b3ef22",
                }],
                "tls_public_keys": [{
                    "domain": "api.example.com",
                    "spki_sha256": "c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0",
                }],
            }),
            report_data_hex: "df2174d28130852b413646a3786927b93e94c11d770268b65def8bdba45cb49e"
                .to_string(),
            source_provenance: SourceProvenance::default(),
            // Evidence is outside the keyset digest. Under the dstack policy a
            // keyset with domain-scoped TLS entries declares which one clients
            // pin (spec 4.2).
            evidence: json!({
                "app_compose": "{}",
                "downstream_tls_binding": {
                    "domain": "api.example.com",
                    "spki_sha256": "c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0",
                },
            }),
        },
        service_capabilities: ServiceCapabilities {
            supported_e2ee_versions: vec!["2".to_string()],
            serving: "aggregator".to_string(),
            ..Default::default()
        },
    }
}

pub fn renewed_report() -> AttestationReport {
    let mut report = vector_report();
    report.attestation.workload_keyset["not_after"] = json!(KEYSET_NOT_AFTER + 86_400);
    report.workload_keyset_digest = crate::checks::established_identity(&report)
        .expect("renewed fixture keyset parses")
        .keyset_digest;
    report
}

pub fn verified_transcript() -> Transcript {
    let mut transcript = Transcript::default();
    for check in [ID_1, ID_2, ID_3, ID_4, ID_5, ID_6] {
        transcript.pass(check, "verified service fixture");
    }
    transcript
}

pub fn verified_service(base_url: &str, report: AttestationReport) -> ServiceVerification {
    ServiceVerification {
        transcript: verified_transcript(),
        identity: Some(crate::checks::established_identity(&report).unwrap()),
        report,
        client: AciClient::new().unwrap(),
        base_url: base_url.to_owned(),
        host: host_of(base_url).unwrap(),
        observed_spki: None,
        tls_pins: vec!["c0".repeat(32)],
    }
}

pub fn vector_session_bytes() -> Vec<u8> {
    crate::aci::digest::jcs_bytes(&wire_fixture("session"))
        .expect("published session fixture canonicalizes")
}

pub fn vector_receipt_envelope() -> Value {
    wire_fixture("receipt")
}

pub fn vector_receipt_envelope_rewritten() -> Value {
    wire_fixture("rewritten_receipt")
}

fn wire_fixture(name: &str) -> Value {
    serde_json::from_str::<Value>(WIRE_FIXTURES).expect("published ACI wire fixtures parse")[name]
        .clone()
}
