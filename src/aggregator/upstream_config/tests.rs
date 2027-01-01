use super::builders::build_state;
use super::dynamic::{DynamicUpstreamVerifier, EmptyUpstreamBackend};
use super::*;
use crate::aci::receipt::{UpstreamVerifiedEvent, VerificationResult};
use async_trait::async_trait;
use std::sync::atomic::{AtomicUsize, Ordering};

struct CountingVerifier {
    verifications: Arc<AtomicUsize>,
    invalidations: Arc<AtomicUsize>,
    mismatches: Arc<AtomicUsize>,
}

fn test_upstream_config(
    name: &str,
    provider: UpstreamProvider,
    public_model: &str,
    upstream_model: &str,
) -> UpstreamConfig {
    UpstreamConfig {
        name: name.to_string(),
        provider,
        base_url: format!("https://{name}.example"),
        path: None,
        streaming_usage: None,
        models: BTreeMap::from([(public_model.to_string(), upstream_model.to_string())]),
        bearer_token: None,
        basic_auth: false,
        accepted_subjects: None,
        accepted_image_digests: None,
        accepted_dstack_kms_root_public_keys: None,
        pccs_url: None,
        verifier_cache_seconds: None,
        connect_timeout_seconds: None,
        read_timeout_seconds: None,
        verifier_request_timeout_seconds: None,
        verification_refresh_seconds: None,
        session_refresh_seconds: None,
        chutes_e2ee_api_base: None,
        chutes_chute_ids: None,
        chutes_e2ee_discovery_rounds: None,
        chutes_e2ee_discovery_interval_seconds: None,
        zg_chain_rpc_url: None,
        zg_serving_contract: None,
    }
}

#[test]
fn configured_backend_protocol_comes_from_provider_and_wire_operation() {
    use crate::aci::upstream::{SseProtocol, UpstreamRequest};
    use crate::middleware::request_transform::Endpoint;

    for (provider, messages_protocol) in [
        (UpstreamProvider::OpenAiCompatible, None),
        (UpstreamProvider::Chutes, None),
        (
            UpstreamProvider::Anthropic,
            Some(SseProtocol::AnthropicMessages),
        ),
    ] {
        for token in [None, Some("fixture-token".to_string())] {
            let mut config = test_upstream_config("protocol", provider, "public", "upstream");
            config.path = Some("/custom/infer".into());
            config.bearer_token = token;
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("upstreams.json");
            std::fs::write(&path, serde_json::to_vec(&vec![config]).unwrap()).unwrap();
            let manager =
                UpstreamConfigManager::load(&path, runtime_options(UpstreamVerifierMode::None))
                    .unwrap();
            let backend = manager.backend();
            assert_eq!(backend.route_provider("protocol:public"), Some(provider));
            for (operation, protocol) in [
                (Endpoint::ChatComplete, Some(SseProtocol::OpenaiChat)),
                (Endpoint::Messages, messages_protocol),
                (Endpoint::Complete, Some(SseProtocol::OpenaiChat)),
                (
                    Endpoint::CreateModelResponse,
                    Some(SseProtocol::OpenaiResponses),
                ),
                (Endpoint::Embed, None),
            ] {
                let prepared = backend
                    .prepare(UpstreamRequest {
                        body: bytes::Bytes::from_static(br#"{"model":"public"}"#),
                        path: Some(operation.path().into()),
                        ..Default::default()
                    })
                    .unwrap();
                assert_eq!(backend.response_protocol(&prepared, operation), protocol);
            }
        }
    }
}

#[test]
fn verification_targets_follow_provider_model_checks() {
    for (provider, expected_models) in [
        (UpstreamProvider::Tinfoil, vec!["up-a"]),
        (UpstreamProvider::NearAi, vec!["up-a", "up-b"]),
        (UpstreamProvider::PhalaDirect, vec!["up-a", "up-b"]),
    ] {
        let mut config = test_upstream_config("upstream", provider, "pub-a", "up-a");
        config
            .models
            .insert("pub-b".to_string(), "up-b".to_string());
        let targets = verification_targets(std::slice::from_ref(&config));
        let models: Vec<_> = targets
            .iter()
            .map(|target| target.model_id.as_str())
            .collect();
        assert_eq!(models, expected_models, "{provider:?}");
    }
}

#[test]
fn provider_attestation_scopes() {
    // NEAR AI, Tinfoil, and SecretAI front many models behind one verified
    // channel, so they are per-router. Phala-direct verifies a TEE per model;
    // Chutes a key per instance; the rest default to per-model. Only per-router
    // drops the model from the channel identity.
    use AttestationScope::*;
    assert_eq!(UpstreamProvider::NearAi.attestation_scope(), PerRouter);
    assert_eq!(UpstreamProvider::Tinfoil.attestation_scope(), PerRouter);
    assert_eq!(UpstreamProvider::SecretAi.attestation_scope(), PerRouter);
    assert_eq!(UpstreamProvider::Privatemode.attestation_scope(), PerRouter);
    assert_eq!(UpstreamProvider::PhalaDirect.attestation_scope(), PerModel);
    assert_eq!(UpstreamProvider::ArmetAi.attestation_scope(), PerModel);
    assert_eq!(UpstreamProvider::Chutes.attestation_scope(), PerInstance);
    assert_eq!(
        UpstreamProvider::ZeroGPrivateComputer.attestation_scope(),
        PerInstance
    );
    assert_eq!(
        UpstreamProvider::OpenAiCompatible.attestation_scope(),
        PerModel
    );
    assert_eq!(UpstreamProvider::AciService.attestation_scope(), PerModel);
    assert!(UpstreamProvider::NearAi.attestation_scope().is_per_router());
    assert!(!UpstreamProvider::Chutes.attestation_scope().is_per_router());
}

#[test]
fn parse_phala_direct_validates_only_compose_subjects() {
    let mut config = serde_json::json!({
        "name": "phala",
        "provider": "phala-direct",
        "base_url": "https://model.example",
        "models": {"public-model": "upstream-model"}
    });
    assert!(parse_config_text(&format!("[{config}]")).is_ok());

    config["accepted_subjects"] = serde_json::json!([]);
    assert!(parse_config_text(&format!("[{config}]")).is_ok());

    let foreign_subject = format!("app-id:0x{}", "ab".repeat(20));
    config["accepted_subjects"] = serde_json::json!([foreign_subject]);
    assert!(parse_config_text(&format!("[{config}]")).is_ok());

    let pin = format!("dstack-compose:sha256:{}", "ab".repeat(32));
    config["accepted_subjects"] = serde_json::json!([foreign_subject, pin]);
    assert!(parse_config_text(&format!("[{config}]")).is_ok());

    for malformed in ["dstack-compose:sha256:bad", "dstack-compose:"] {
        config["accepted_subjects"] = serde_json::json!([foreign_subject, pin, malformed]);
        let error = parse_config_text(&format!("[{config}]")).unwrap_err();
        assert!(error
            .to_string()
            .contains("dstack-compose:sha256:<64 lowercase hex>"));
    }
}

#[test]
fn parse_armet_ai_requires_a_well_formed_measurement_pin() {
    let pin = format!("tdx-measurement:sha256:{}", "ab".repeat(32));
    let config_with = |subjects: &str, base_url: &str| {
        format!(
            r#"[{{
              "name": "tdx-a",
              "provider": "armet-ai",
              "base_url": "{base_url}",
              "models": {{"public-model": "upstream-model"}}{subjects}
            }}]"#
        )
    };

    let ok = parse_config_text(&config_with(
        &format!(r#", "accepted_subjects": ["{pin}"]"#),
        "https://model.example",
    ))
    .expect("a pinned HTTPS armet-ai upstream is valid");
    assert_eq!(ok[0].provider, UpstreamProvider::ArmetAi);
    assert_eq!(ok[0].accepted_subjects, Some(vec![pin.clone()]));

    // An unpinned TD must never load: the bridge would otherwise have nothing
    // to compare the measured MRTD/RTMRs against.
    for subjects in ["", r#", "accepted_subjects": []"#] {
        let err = parse_config_text(&config_with(subjects, "https://model.example"))
            .expect_err("armet-ai without a pin must be rejected");
        assert!(
            err.to_string()
                .contains("requires at least one accepted_subjects"),
            "{subjects:?}: {err}"
        );
    }

    for bad in [
        "app-id:0xabc".to_string(),
        format!("tdx-measurement:sha256:{}", "AB".repeat(32)),
        format!("tdx-measurement:sha256:{}", "ab".repeat(31)),
        format!("tdx-measurement:sha384:{}", "ab".repeat(32)),
    ] {
        let err = parse_config_text(&config_with(
            &format!(r#", "accepted_subjects": ["{pin}", "{bad}"]"#),
            "https://model.example",
        ))
        .expect_err("malformed armet-ai pin must be rejected");
        assert!(
            err.to_string().contains("must be tdx-measurement:sha256:"),
            "{bad:?}: {err}"
        );
    }

    for base_url in [
        "http://model.example",
        "https://user@model.example",
        "https://model.example/v1",
    ] {
        let err = parse_config_text(&config_with(
            &format!(r#", "accepted_subjects": ["{pin}"]"#),
            base_url,
        ))
        .expect_err("armet-ai must reject an origin the verifier cannot bind");
        assert!(
            err.to_string().contains("requires a root HTTPS base_url"),
            "{base_url:?}: {err}"
        );
    }
}

#[test]
fn tinfoil_release_pins_are_opt_in_and_must_be_well_formed() {
    let config_with = |subjects: serde_json::Value| {
        serde_json::json!([{
            "name": "tinfoil",
            "provider": "tinfoil",
            "base_url": "https://inference.tinfoil.sh",
            "models": {"public-model": "upstream-model"},
            "accepted_subjects": subjects,
        }])
        .to_string()
    };
    let config_pin = format!("tinfoil-config:sha256:{}", "cd".repeat(32));
    let pin = format!("tinfoil-release:sha256:{}", "ab".repeat(32));
    for subjects in [
        serde_json::Value::Null,
        serde_json::json!([]),
        serde_json::json!(["app-id:0xabc"]),
        serde_json::json!(["app-id:0xabc", pin, config_pin]),
    ] {
        parse_config_text(&config_with(subjects)).expect("valid Tinfoil configuration");
    }
    for bad in [
        "tinfoil-config:sha256:ab".to_string(),
        format!("tinfoil-config:sha256:{}", "AB".repeat(32)),
        format!("tinfoil-config:sha384:{}", "ab".repeat(32)),
        "tinfoil-release:sha256:ab".to_string(),
        format!("tinfoil-release:sha256:{}", "AB".repeat(32)),
        format!("tinfoil-release:sha384:{}", "ab".repeat(32)),
    ] {
        let err = parse_config_text(&config_with(serde_json::json!([pin, bad])))
            .expect_err("a malformed Tinfoil pin must be rejected");
        assert!(err.to_string().contains("tinfoil-release:sha256:"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn tinfoil_release_pin_reaches_bridge_from_config() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    const TEST_DIR: &str = "ACI_TINFOIL_PIN_TEST_DIR";
    if let Some(directory) = std::env::var_os(TEST_DIR) {
        let manager = UpstreamConfigManager::load(
            PathBuf::from(directory).join("upstreams.json"),
            runtime_options(UpstreamVerifierMode::None),
        )
        .unwrap();
        let event = manager
            .verifier()
            .verify(UpstreamVerificationRequest {
                upstream_name: "tinfoil".into(),
                url_origin: Some("https://tinfoil.example".into()),
                model_id: "upstream".into(),
                forwarded_body_hash: crate::aci::digest::sha256_hex(b""),
                required: true,
            })
            .await;
        assert_eq!(
            event.failure,
            crate::aci::receipt::VerificationFailure::ProvenanceNotAccepted
        );
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let config_pin = format!("tinfoil-config:sha256:{}", "cd".repeat(32));
    let pin = format!("tinfoil-release:sha256:{}", "ab".repeat(32));
    let mut config =
        test_upstream_config("tinfoil", UpstreamProvider::Tinfoil, "public", "upstream");
    config.accepted_subjects = Some(vec!["app-id:0xabc".into(), pin.clone(), config_pin.clone()]);
    fs::write(
        directory.path().join("upstreams.json"),
        serde_json::to_vec(&[config]).unwrap(),
    )
    .unwrap();
    let uv = directory.path().join("uv");
    fs::write(
        &uv,
        r#"#!/bin/sh
set -e
/bin/cat > "$ACI_TINFOIL_PIN_TEST_DIR/bridge-request.json"
printf '%s' '{"result":"failed","failure":"provenance_not_accepted"}'
"#,
    )
    .unwrap();
    fs::set_permissions(&uv, fs::Permissions::from_mode(0o700)).unwrap();

    // Isolate PATH so parallel tests still use the real bridge command.
    let output = tokio::process::Command::new(std::env::current_exe().unwrap())
        .env(TEST_DIR, directory.path())
        .env("PATH", directory.path())
        .args([
            "--exact",
            "aggregator::upstream_config::tests::tinfoil_release_pin_reaches_bridge_from_config",
        ])
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );

    let request: serde_json::Value =
        serde_json::from_slice(&fs::read(directory.path().join("bridge-request.json")).unwrap())
            .unwrap();
    assert_eq!(request["provider"], "tinfoil");
    let option = format!("tinfoil_accepted_subject:{pin}");
    assert_eq!(
        request["provider_options"],
        serde_json::json!({(option): "true", (format!("tinfoil_accepted_subject:{config_pin}")): "true"})
    );
}

#[cfg(unix)]
#[tokio::test]
async fn static_phala_direct_policy_reaches_bridge() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    const TEST_DIR: &str = "ACI_STALE_TCB_TEST_DIR";
    const ALLOW: &str = "ACI_STALE_TCB_TEST_ALLOW";
    const KMS: &str = "ACI_KMS_ROOT_CA_TEST_KEYS";
    const APP_IDS: &str = "ACI_DSTACK_APP_IDS_TEST";
    const APP_ID: &str = "0123456789abcdef0123456789abcdef01234567";
    const PHALA_KMS_CA: &str = "3059301306072a8648ce3d020106082a8648ce3d03010703420004e8e325a477b0bf22800dc927a46c68638938d283fe73d1f9028eeac7028193f3470122193875f598b7addc503e534712ab437b4120776bbac32ddf8897f844ee";
    const BASE_KMS_CA: &str = "3059301306072a8648ce3d020106082a8648ce3d030107034200048bf84f52911056474c207cb50b4e8010d984f8975ea57b8f0c8b17502181c283e93a68a9864ad19f629508cc699f125be3871ec2e26ab0597e5bca4e29b7425f";
    if let Some(directory) = std::env::var_os(TEST_DIR) {
        let mut options = runtime_options(UpstreamVerifierMode::None);
        options.allow_stale_tcb = std::env::var(ALLOW).unwrap() == "true";
        options.accepted_dstack_kms_root_ca_public_keys = std::env::var(KMS)
            .unwrap()
            .split(',')
            .filter(|key| !key.is_empty())
            .map(str::to_owned)
            .collect();
        options.accepted_dstack_app_ids =
            serde_json::from_str(&std::env::var(APP_IDS).unwrap()).unwrap();
        let manager =
            UpstreamConfigManager::load(PathBuf::from(directory).join("upstreams.json"), options)
                .unwrap();
        manager
            .verifier()
            .verify(UpstreamVerificationRequest {
                upstream_name: "phala".into(),
                url_origin: Some("https://phala.example".into()),
                model_id: "upstream".into(),
                forwarded_body_hash: crate::aci::digest::sha256_hex(b""),
                required: true,
            })
            .await;
        return;
    }

    let pinned = BTreeMap::from([(PHALA_KMS_CA.to_string(), vec![APP_ID.to_string()])]);
    for (allow, kms_keys, app_ids) in [
        (false, vec![], None),
        (true, vec![PHALA_KMS_CA, BASE_KMS_CA], Some(pinned)),
        (false, vec![PHALA_KMS_CA], Some(BTreeMap::new())),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let config =
            test_upstream_config("phala", UpstreamProvider::PhalaDirect, "public", "upstream");
        fs::write(
            directory.path().join("upstreams.json"),
            serde_json::to_vec(&[config]).unwrap(),
        )
        .unwrap();
        let uv = directory.path().join("uv");
        fs::write(
            &uv,
            r#"#!/bin/sh
set -e
/bin/cat > "$ACI_STALE_TCB_TEST_DIR/bridge-request.json"
printf '%s' '{"result":"failed","failure":"policy_rejected"}'
"#,
        )
        .unwrap();
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o700)).unwrap();

        // Isolate PATH so parallel tests still use the real bridge command.
        let output = tokio::process::Command::new(std::env::current_exe().unwrap())
            .env(TEST_DIR, directory.path())
            .env(ALLOW, allow.to_string())
            .env(KMS, kms_keys.join(","))
            .env(APP_IDS, serde_json::to_string(&app_ids).unwrap())
            .env("PATH", directory.path())
            .args([
                "--exact",
                "aggregator::upstream_config::tests::static_phala_direct_policy_reaches_bridge",
            ])
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );

        let request: serde_json::Value = serde_json::from_slice(
            &fs::read(directory.path().join("bridge-request.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(request["provider"], "phala-direct");
        let expected = if allow {
            serde_json::json!("true")
        } else {
            serde_json::Value::Null
        };
        assert_eq!(
            request["provider_options"]["allow_stale_tcb"], expected,
            "allow={allow}"
        );
        let kms_options: std::collections::BTreeMap<_, _> = request["provider_options"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| key.starts_with("accepted_dstack_kms_root_ca_public_key:"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let expected_kms: std::collections::BTreeMap<_, _> = kms_keys
            .iter()
            .map(|key| {
                (
                    format!("accepted_dstack_kms_root_ca_public_key:{key}"),
                    serde_json::json!("true"),
                )
            })
            .collect();
        assert_eq!(kms_options, expected_kms, "kms={kms_keys:?}");
        let app_options: BTreeMap<_, _> = request["provider_options"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(key, _)| key.starts_with("accepted_dstack_app_id"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let mut expected_apps: BTreeMap<_, _> = app_ids
            .iter()
            .flatten()
            .flat_map(|(kms, ids)| {
                ids.iter()
                    .map(move |id| (format!("accepted_dstack_app_id:{kms}:{id}"), "true"))
            })
            .map(|(key, value)| (key, serde_json::json!(value)))
            .collect();
        if app_ids.is_some() {
            expected_apps.insert(
                "accepted_dstack_app_ids_enforced".to_string(),
                serde_json::json!("true"),
            );
        }
        assert_eq!(app_options, expected_apps, "app_ids={app_ids:?}");
    }
}

#[test]
fn parse_secret_ai_allows_an_unpinned_workload() {
    let config = parse_config_text(
        r#"
            [{
              "name": "secret-ai",
              "provider": "secret-ai",
              "base_url": "https://secret.example:21434",
              "models": {"public-model": "upstream-model"}
            }]
            "#,
    )
    .expect("SecretAI should measure an unpinned workload by default");

    assert_eq!(config[0].provider, UpstreamProvider::SecretAi);
    assert_eq!(config[0].accepted_subjects, None);
}

#[test]
fn parse_secret_ai_rejects_invalid_origins() {
    for base_url in [
        "http://secret.example",
        "https://user@secret.example",
        "https://secret.example/evidence",
        "https://secret.example?target=other",
        "https://secret.example#fragment",
    ] {
        let err = parse_config_text(&format!(
            r#"[{{
              "name": "secret-ai",
              "provider": "secret-ai",
              "base_url": "{base_url}",
              "models": {{"public-model": "upstream-model"}}
            }}]"#
        ))
        .expect_err("SecretAI must reject an origin that the verifier cannot use");
        assert!(
            err.to_string().contains("requires a root HTTPS base_url"),
            "{base_url:?}: {err}"
        );
    }
}

#[test]
fn parse_config_forbids_privatemode_credentials_and_keeps_deployment_fields_static() {
    let valid_text = r#"[{
          "name": "privatemode",
          "provider": "privatemode",
          "base_url": "http://privatemode-proxy:8080",
          "models": {"public-model": "provider-model"}
        }]"#;
    let valid = parse_config_text(valid_text).expect("Privatemode route should parse");
    assert_eq!(valid[0].provider, UpstreamProvider::Privatemode);

    for (field, expected) in [
        (
            r#""bearer_token": "must-not-cross-the-internal-hop""#,
            "forbids bearer_token",
        ),
        (r#""path": "/v1/models""#, "forbids path"),
        (
            r#""privatemode_manifest_path": "/run/privatemode/manifest.json""#,
            "unknown field",
        ),
    ] {
        let candidate = valid_text.replace(
            r#""models": {"public-model": "provider-model"}"#,
            &format!(r#""models": {{"public-model": "provider-model"}}, {field}"#),
        );
        let err = parse_config_text(&candidate).expect_err("field must be rejected");
        assert!(err.to_string().contains(expected), "{field}: {err}");
    }
}

#[test]
fn parse_zero_g_requires_router_key_chain_rpc_contract_and_boot_chain() {
    let valid_text = r#"[{
          "name": "zero-g",
          "provider": "0g-private-computer",
          "base_url": "https://router-api-cloud.0g.ai",
          "bearer_token": "zg-key",
          "zg_chain_rpc_url": "https://evmrpc.0g.ai",
          "zg_serving_contract": "0x47340d900bdFec2BD393c626E12ea0656F938d84",
          "accepted_subjects": ["tdx-boot-chain:sha256:536a92e7c6204087b2c2910e4c17083b7a9f8b3aa455b6bc14c6df3df2f1a7fc"],
          "models": {"glm-5.3": "glm-5.3"}
        }]"#;
    let valid = parse_config_text(valid_text).expect("0G route should parse");
    assert_eq!(valid[0].provider, UpstreamProvider::ZeroGPrivateComputer);
    // The RPC URL may embed a credential, so the admin view omits it.
    assert!(!serde_json::to_string(&valid[0].redacted())
        .unwrap()
        .contains("evmrpc"));
    let state = build_state(&valid, &runtime_options(UpstreamVerifierMode::None), None)
        .expect("0G route should build");
    assert!(state.verifier.is_some());

    for (from, to) in [
        (
            "https://router-api-cloud.0g.ai",
            "http://router-api-cloud.0g.ai",
        ),
        (r#""bearer_token": "zg-key","#, ""),
        ("https://evmrpc.0g.ai", "http://evmrpc.0g.ai"),
        ("0x47340d900bdFec2BD393c626E12ea0656F938d84", "0x47340d"),
        (r#""models""#, r#""path": "/v1/messages", "models""#),
        (r#""0g-private-computer""#, r#""openai-compatible""#),
        (
            r#"["tdx-boot-chain:sha256:536a92e7c6204087b2c2910e4c17083b7a9f8b3aa455b6bc14c6df3df2f1a7fc"]"#,
            "[]",
        ),
        ("tdx-boot-chain:", "tdx-measurement:"),
    ] {
        assert!(
            parse_config_text(&valid_text.replace(from, to)).is_err(),
            "{to}"
        );
    }
}

#[test]
fn privatemode_route_must_match_the_static_proxy_deployment() {
    let directory = tempfile::tempdir().unwrap();
    let manifest_log_path = directory.path().join("manifest-log.txt");
    let credential_path = manifest_log_path.with_extension("credential");
    std::fs::write(&credential_path, b"secret").unwrap();
    let deployment = Arc::new(
        crate::aci::upstream::PrivatemodeProxyDeployment::new(
            "http://privatemode-proxy:8080",
            &manifest_log_path,
            &credential_path,
            crate::aci::digest::sha256_hex(b"secret"),
            format!("sha256:{}", "22".repeat(32)),
        )
        .unwrap(),
    );

    let mut route = test_upstream_config(
        "privatemode",
        UpstreamProvider::Privatemode,
        "public-model",
        "provider-model",
    );
    route.base_url = deployment.base_url().to_string();
    let mut options = runtime_options(UpstreamVerifierMode::None);

    let err = match build_state(&[route.clone()], &options, None) {
        Ok(_) => panic!("Privatemode route without static deployment must fail"),
        Err(err) => err,
    };
    assert!(err
        .to_string()
        .contains("requires static privatemode_proxy"));

    options.privatemode_proxy = Some(deployment);
    build_state(&[route.clone()], &options, None)
        .expect("matching static Privatemode deployment should build");
    route.base_url = "http://different-proxy:8080".to_string();
    let err = match build_state(&[route], &options, None) {
        Ok(_) => panic!("mutable route must not redirect the static proxy"),
        Err(err) => err,
    };
    assert!(err
        .to_string()
        .contains("does not match static proxy endpoint"));
}

fn runtime_options(verifier_mode: UpstreamVerifierMode) -> UpstreamRuntimeOptions {
    UpstreamRuntimeOptions {
        max_buffered_response_bytes: crate::aci::upstream::MAX_BUFFERED_UPSTREAM_RESPONSE_BYTES,
        verifier_mode,
        accepted_subjects: Vec::new(),
        accepted_image_digests: Vec::new(),
        accepted_dstack_kms_root_public_keys: Vec::new(),
        pccs_url: None,
        verifier_cache_seconds: 300,
        connect_timeout_seconds: 10,
        read_timeout_seconds: 600,
        verifier_request_timeout_seconds: 60,
        privatemode_proxy: None,
        allow_stale_tcb: false,
        accepted_dstack_kms_root_ca_public_keys: Vec::new(),
        accepted_dstack_app_ids: None,
    }
}

#[async_trait]
impl UpstreamVerifier for CountingVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        self.verifications.fetch_add(1, Ordering::SeqCst);
        crate::aci::verifier::PreverifiedUpstreamVerifier::new("counting-verifier/v1")
            .verify(request)
            .await
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        crate::aci::verifier::PreverifiedUpstreamVerifier::new("counting-verifier/v1")
            .cached(request)
    }

    fn invalidate(&self, _request: &UpstreamVerificationRequest) {
        self.invalidations.fetch_add(1, Ordering::SeqCst);
    }

    fn invalidate_mismatch(&self, _: &UpstreamVerificationRequest, _: &UpstreamVerifiedEvent) {
        self.mismatches.fetch_add(1, Ordering::SeqCst);
    }

    async fn reverify_mismatch(
        &self,
        request: UpstreamVerificationRequest,
        _: &UpstreamVerifiedEvent,
    ) -> UpstreamVerifiedEvent {
        self.mismatches.fetch_add(1, Ordering::SeqCst);
        self.verify(request).await
    }
}

#[test]
fn parse_config_allows_same_public_model_on_distinct_route_ids() {
    let config = parse_config_text(
        r#"
            [
              {
                "name": "near-ai",
                "provider": "near-ai",
                "base_url": "https://near.example",
                "models": {"openai/gpt-oss-120b": "near-model"}
              },
              {
                "name": "secretai-107",
                "provider": "openai-compatible",
                "base_url": "https://secret.example",
                "models": {"openai/gpt-oss-120b": "secret-model"}
              }
            ]
            "#,
    )
    .expect("same public model can have multiple route ids");

    assert_eq!(config.len(), 2);
}

#[test]
fn parse_config_rejects_preverified_provider() {
    let err = parse_config_text(
        r#"
            [
              {
                "name": "fixture",
                "provider": "preverified",
                "base_url": "https://fixture.example",
                "models": {"public-model": "upstream-model"}
              }
            ]
            "#,
    )
    .expect_err("preverified must not be accepted as upstream config");

    assert!(err.to_string().contains("unknown variant"));
}

#[test]
fn parse_config_rejects_attestation_report_base_url() {
    let err = parse_config_text(
        r#"
            [
              {
                "name": "aci",
                "provider": "aci-service",
                "base_url": "https://aci.example",
                "attestation_report_base_url": "http://aci.internal:8086",
                "models": {"public-model": "upstream-model"}
              }
            ]
            "#,
    )
    .expect_err("attestation report URL must not be configured separately from base_url");

    assert!(err.to_string().contains("unknown field"));
}

#[test]
fn global_aci_service_does_not_require_policy_for_plain_openai_compatible_upstreams() {
    let config = vec![
        test_upstream_config(
            "near-ai",
            UpstreamProvider::NearAi,
            "openai/gpt-oss-120b",
            "near-model",
        ),
        test_upstream_config(
            "secretai-107",
            UpstreamProvider::OpenAiCompatible,
            "openai/gpt-oss-120b",
            "secret-model",
        ),
    ];
    let options = runtime_options(UpstreamVerifierMode::AciService);

    let state = build_state(&config, &options, None)
        .expect("plain OpenAI-compatible upstreams should not require ACI service policy");

    assert!(state.verifier.is_some());
}

#[test]
fn renamed_upstream_gets_a_new_verifier() {
    let options = runtime_options(UpstreamVerifierMode::None);
    let mut config = test_upstream_config("old", UpstreamProvider::PhalaDirect, "public", "model");
    let previous = build_state(std::slice::from_ref(&config), &options, None).unwrap();

    config.name = "renamed".into();
    let next = build_state(&[config], &options, Some(&previous)).unwrap();

    assert!(!next.verifiers.contains_key("old"));
    assert!(!Arc::ptr_eq(
        &previous.verifiers["old"],
        &next.verifiers["renamed"]
    ));
}

#[test]
fn only_upstreams_with_identical_config_reuse_verifiers() {
    let options = runtime_options(UpstreamVerifierMode::None);
    let edited = test_upstream_config(
        "edited",
        UpstreamProvider::PhalaDirect,
        "public-a",
        "model-a",
    );
    let unchanged = test_upstream_config(
        "unchanged",
        UpstreamProvider::PhalaDirect,
        "public-b",
        "model-b",
    );
    let config = [edited.clone(), unchanged.clone()];
    let previous = build_state(&config, &options, None).unwrap();
    let identical = build_state(&config, &options, Some(&previous)).unwrap();
    for name in ["edited", "unchanged"] {
        assert!(Arc::ptr_eq(
            &previous.verifiers[name],
            &identical.verifiers[name]
        ));
    }

    let mut models_changed = edited.clone();
    models_changed
        .models
        .insert("new-public".into(), "new-model".into());
    let mut path_changed = edited.clone();
    path_changed.path = Some("/v1/completions".into());
    let mut bearer_changed = edited.clone();
    bearer_changed.bearer_token = Some("rotated".into());
    let mut origin_changed = edited;
    origin_changed.base_url = "https://other.example".into();

    for (field, changed) in [
        ("models", models_changed),
        ("path", path_changed),
        ("bearer_token", bearer_changed),
        ("base_url", origin_changed),
    ] {
        let next = build_state(&[changed, unchanged.clone()], &options, Some(&previous)).unwrap();
        assert!(
            !Arc::ptr_eq(&previous.verifiers["edited"], &next.verifiers["edited"]),
            "changing {field} should rebuild the edited verifier"
        );
        assert!(
            Arc::ptr_eq(
                &previous.verifiers["unchanged"],
                &next.verifiers["unchanged"]
            ),
            "changing {field} should preserve the other verifier"
        );
    }
}

#[tokio::test]
async fn manager_replace_reuses_warm_verifier_and_rebuilds_changed_one() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("upstreams.json");
    let a = test_upstream_config("a", UpstreamProvider::PhalaDirect, "public-a", "model-a");
    let b = test_upstream_config("b", UpstreamProvider::PhalaDirect, "public-b", "model-b");
    std::fs::write(&path, serde_json::to_vec(&[a.clone(), b.clone()]).unwrap()).unwrap();
    let options = runtime_options(UpstreamVerifierMode::None);
    let manager = UpstreamConfigManager::load(&path, options).unwrap();

    let old_a = Arc::new(FakeVerifier::new(300, 0));
    old_a
        .cache
        .lock()
        .unwrap()
        .insert("model-a".into(), Instant::now() + Duration::from_secs(300));
    let old_b = Arc::new(FakeVerifier::new(300, 0));
    let old_a_route: Arc<dyn UpstreamVerifier> = old_a.clone();
    let old_b_route: Arc<dyn UpstreamVerifier> = old_b.clone();
    let routing = crate::aci::verifier::RoutingUpstreamVerifier::new()
        .add_route("a", "https://a.example", old_a_route.clone())
        .add_route("b", "https://b.example", old_b_route.clone());
    {
        let mut guard = manager.state.write().unwrap();
        let state = Arc::get_mut(&mut *guard).expect("manager owns its initial state");
        state.verifiers = HashMap::from([
            ("a".into(), old_a_route.clone()),
            ("b".into(), old_b_route.clone()),
        ]);
        state.verifier = Some(Arc::new(routing));
    }

    let mut changed_b = b.clone();
    changed_b.bearer_token = Some("rotated".into());
    let result = manager
        .replace_if_changed(vec![a, changed_b])
        .unwrap()
        .expect("changed config should install");
    assert_eq!(result.config_digest, manager.snapshot().config_digest);

    let state = manager.state.read().unwrap().clone();
    assert!(Arc::ptr_eq(&state.verifiers["a"], &old_a_route));
    assert!(!Arc::ptr_eq(&state.verifiers["b"], &old_b_route));
    let event = manager
        .verifier()
        .verify(UpstreamVerificationRequest {
            upstream_name: "a".into(),
            url_origin: Some("https://a.example".into()),
            model_id: "model-a".into(),
            forwarded_body_hash: crate::aci::digest::sha256_hex(b""),
            required: true,
        })
        .await;
    assert_eq!(event.result, VerificationResult::Verified);
    assert!(old_a.observations.lock().unwrap().starts.is_empty());
}

#[test]
fn unchanged_chutes_reuse_the_session_store() {
    let options = runtime_options(UpstreamVerifierMode::None);
    let config = test_upstream_config("chutes", UpstreamProvider::Chutes, "public", "model");
    let previous = build_state(std::slice::from_ref(&config), &options, None).unwrap();
    let next = build_state(&[config], &options, Some(&previous)).unwrap();
    assert!(Arc::ptr_eq(
        &previous.sessions.chutes("chutes").unwrap(),
        &next.sessions.chutes("chutes").unwrap()
    ));
    let mut changed = test_upstream_config("chutes", UpstreamProvider::Chutes, "public", "model");
    changed.chutes_chute_ids = Some(BTreeMap::from([(
        String::from("model"),
        String::from("00000000-0000-0000-0000-000000000001"),
    )]));
    let reset = build_state(std::slice::from_ref(&changed), &options, Some(&previous)).unwrap();
    assert!(!Arc::ptr_eq(
        &previous.sessions.chutes("chutes").unwrap(),
        &reset.sessions.chutes("chutes").unwrap()
    ));
}

#[tokio::test]
async fn dynamic_verifier_forwards_invalidation_to_current_verifier() {
    let verifications = Arc::new(AtomicUsize::new(0));
    let invalidations = Arc::new(AtomicUsize::new(0));
    let mismatches = Arc::new(AtomicUsize::new(0));
    let state = Arc::new(RwLock::new(Arc::new(ConfiguredUpstreams {
        config: Vec::new(),
        config_digest: "fixture".to_string(),
        backend: Arc::new(EmptyUpstreamBackend),
        verifier: Some(Arc::new(CountingVerifier {
            verifications,
            invalidations: invalidations.clone(),
            mismatches: mismatches.clone(),
        })),
        sessions: Arc::new(ProviderSessionRegistry::default()),
        verifiers: HashMap::new(),
    })));
    let verifier = DynamicUpstreamVerifier { state };
    let request = UpstreamVerificationRequest {
        upstream_name: "provider-a".to_string(),
        url_origin: Some("https://provider-a.example".to_string()),
        model_id: "model-a".to_string(),
        forwarded_body_hash: "00".repeat(32),
        required: true,
    };

    verifier.invalidate(&request);
    let previous = UpstreamVerifiedEvent::default();
    verifier.invalidate_mismatch(&request, &previous);
    verifier.reverify_mismatch(request, &previous).await;

    assert_eq!(invalidations.load(Ordering::SeqCst), 1);
    assert_eq!(mismatches.load(Ordering::SeqCst), 2);
}

#[derive(Default)]
struct RefreshObservations {
    starts: HashMap<(String, String), Vec<(Instant, bool)>>,
    replacements: Vec<(Instant, Instant)>,
    active: HashMap<String, usize>,
    peak: HashMap<String, usize>,
    global_peak: usize,
}

struct FakeVerifier {
    ttl: Duration,
    freshness_deadline: Option<Instant>,
    latency: Duration,
    service_cache: bool,
    failed_model: Option<(String, Duration)>,
    fail_model_from: Option<Instant>,
    fail: std::sync::atomic::AtomicBool,
    cache: Mutex<HashMap<String, Instant>>,
    observations: Arc<Mutex<RefreshObservations>>,
}

impl FakeVerifier {
    fn new(ttl: u64, latency: u64) -> Self {
        Self {
            ttl: Duration::from_secs(ttl),
            freshness_deadline: None,
            latency: Duration::from_secs(latency),
            service_cache: false,
            failed_model: None,
            fail_model_from: None,
            fail: std::sync::atomic::AtomicBool::new(false),
            cache: Mutex::new(HashMap::new()),
            observations: Arc::new(Mutex::new(RefreshObservations::default())),
        }
    }

    fn key(&self, request: &UpstreamVerificationRequest) -> String {
        if self.service_cache {
            String::new()
        } else {
            request.model_id.clone()
        }
    }

    fn event(
        request: &UpstreamVerificationRequest,
        result: VerificationResult,
    ) -> UpstreamVerifiedEvent {
        UpstreamVerifiedEvent {
            upstream_name: request.upstream_name.clone(),
            model_id: request.model_id.clone(),
            url_origin: request.url_origin.clone(),
            result,
            ..Default::default()
        }
    }
}

struct ActiveRefresh<'a>(&'a FakeVerifier, String);
impl Drop for ActiveRefresh<'_> {
    fn drop(&mut self) {
        *self
            .0
            .observations
            .lock()
            .unwrap()
            .active
            .get_mut(&self.1)
            .unwrap() -= 1;
    }
}

#[async_trait]
impl UpstreamVerifier for FakeVerifier {
    async fn verify(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        if let Some(event) = self.cached(&request) {
            return event;
        }
        self.refresh(request).await
    }

    fn cached(&self, request: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.cache_remaining(request)
            .map(|_| Self::event(request, VerificationResult::Verified))
    }

    fn cache_remaining(&self, request: &UpstreamVerificationRequest) -> Option<Duration> {
        self.cache
            .lock()
            .unwrap()
            .get(&self.key(request))?
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
    }

    async fn refresh(&self, request: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        let started = Instant::now();
        let cold = self.cache_remaining(&request).is_none();
        {
            let mut observations = self.observations.lock().unwrap();
            observations
                .starts
                .entry((request.upstream_name.clone(), request.model_id.clone()))
                .or_default()
                .push((started, cold));
            let active = observations
                .active
                .entry(request.upstream_name.clone())
                .or_default();
            *active += 1;
            let active = *active;
            let peak = observations
                .peak
                .entry(request.upstream_name.clone())
                .or_default();
            *peak = (*peak).max(active);
            observations.global_peak = observations
                .global_peak
                .max(observations.active.values().sum());
        }
        let _active = ActiveRefresh(self, request.upstream_name.clone());
        let failed_model = self.failed_model.as_ref().filter(|(model, _)| {
            *model == request.model_id && self.fail_model_from.is_none_or(|from| started >= from)
        });
        tokio::time::sleep(failed_model.map_or(self.latency, |(_, latency)| *latency)).await;
        let result = if self.fail.load(Ordering::SeqCst) || failed_model.is_some() {
            VerificationResult::Failed
        } else {
            let expiry = started + self.ttl;
            let expiry = self
                .freshness_deadline
                .map_or(expiry, |end| end.min(expiry));
            let previous_expiry = self
                .cache
                .lock()
                .unwrap()
                .insert(self.key(&request), expiry);
            if let Some(expiry) = previous_expiry {
                self.observations
                    .lock()
                    .unwrap()
                    .replacements
                    .push((Instant::now(), expiry));
            }
            VerificationResult::Verified
        };
        let mut event = Self::event(&request, result);
        if let Some(end) = self.freshness_deadline {
            let wall = std::time::SystemTime::now() + end.saturating_duration_since(Instant::now());
            event.freshness_expires_at = Some(
                wall.duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
            );
        }
        event
    }
}

fn refresh_test_manager(
    config: Vec<UpstreamConfig>,
    verifier: Arc<dyn UpstreamVerifier>,
) -> Arc<UpstreamConfigManager> {
    let options = runtime_options(UpstreamVerifierMode::None);
    let mut state = build_state(&config, &options, None).unwrap();
    state.verifier = Some(verifier);
    Arc::new(UpstreamConfigManager {
        path: PathBuf::from("/unused/upstreams.json"),
        options,
        state: Arc::new(RwLock::new(Arc::new(state))),
        update_lock: Arc::new(Mutex::new(())),
        reload: watch::channel(()).0,
    })
}

struct SessionRefreshVerifier(Option<UpstreamVerifiedEvent>);

#[async_trait]
impl UpstreamVerifier for SessionRefreshVerifier {
    async fn verify(&self, _: UpstreamVerificationRequest) -> UpstreamVerifiedEvent {
        panic!("session tick must use the cached verification");
    }

    fn cached(&self, _: &UpstreamVerificationRequest) -> Option<UpstreamVerifiedEvent> {
        self.0.clone()
    }
}

#[tokio::test]
async fn chutes_session_refresh_skips_cold_targets() {
    let cfg = test_upstream_config("chutes", UpstreamProvider::Chutes, "public", "model");
    let manager = refresh_test_manager(vec![cfg], Arc::new(SessionRefreshVerifier(None)));

    let results = manager.refresh_provider_sessions().await;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].model_id, "model");
    assert_eq!(results[0].result, "failed");
    assert_eq!(results[0].refreshed_nonces, 0);
    assert_eq!(
        results[0].reason.as_deref(),
        Some("no current verification")
    );
}

#[tokio::test]
async fn chutes_session_refresh_replenishes_nonces_for_cached_binding() {
    use crate::aci::receipt::ChannelBinding;
    use axum::{routing::get, Json, Router};
    use sha2::{Digest, Sha256};

    const CHUTE_ID: &str = "00000000-0000-0000-0000-000000000001";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        &format!("/e2e/instances/{CHUTE_ID}"),
        get(|| async {
            Json(serde_json::json!({
                "instances": [{
                    "instance_id": "instance-a",
                    "e2e_pubkey": "cHVia2V5",
                    "nonces": ["nonce-a", "nonce-b"],
                }],
                "nonce_expires_in": 60,
            }))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut cfg = test_upstream_config("chutes", UpstreamProvider::Chutes, "public", CHUTE_ID);
    cfg.bearer_token = Some("fixture".into());
    cfg.chutes_e2ee_api_base = Some(base_url);
    let verifier = SessionRefreshVerifier(Some(UpstreamVerifiedEvent {
        result: VerificationResult::Verified,
        channel_bindings: vec![ChannelBinding::E2eePublicKeySha256 {
            provider: "chutes".into(),
            key_id: Some("instance-a".into()),
            algorithm: "chutes-ml-kem-768".into(),
            public_key_sha256: hex::encode(Sha256::digest(b"pubkey")),
        }],
        ..Default::default()
    }));
    let manager = refresh_test_manager(vec![cfg], Arc::new(verifier));

    // The first tick adds two verified nonces. A second tick deduplicates them.
    for expected in [2, 0] {
        let results = manager.refresh_provider_sessions().await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].result, "refreshed", "{:?}", results[0].reason);
        assert_eq!(results[0].refreshed_nonces, expected);
    }
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

async fn advance(seconds: u64) {
    for _ in 0..seconds {
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
}

fn start_refresh(
    manager: Arc<UpstreamConfigManager>,
    permits: usize,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(manager.run_verification_refresh(Arc::new(Semaphore::new(permits))))
}

async fn stop_refresh(task: tokio::task::JoinHandle<()>) {
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::task::yield_now().await;
}

async fn run_refresh(
    config: Vec<UpstreamConfig>,
    verifier: Arc<dyn UpstreamVerifier>,
    seconds: u64,
) {
    let task = start_refresh(refresh_test_manager(config, verifier), 4);
    tokio::task::yield_now().await;
    advance(seconds).await;
    stop_refresh(task).await;
}

fn starts<'a>(o: &'a RefreshObservations, upstream: &str, model: &str) -> &'a [(Instant, bool)] {
    &o.starts[&(upstream.to_string(), model.to_string())]
}

fn start_refresh_with_retry_delay(
    cfg: UpstreamConfig,
    verifier: Arc<FakeVerifier>,
    permits: Arc<Semaphore>,
    sample_retry_delay: fn(Duration, Duration) -> Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(refresh_upstream(
        verifier,
        verification_targets(&[cfg]),
        Duration::from_secs(60),
        Duration::from_secs(240),
        permits,
        sample_retry_delay,
    ))
}

#[tokio::test(start_paused = true)]
async fn eleven_sequential_targets_replace_caches_before_expiry() {
    let mut cfg = test_upstream_config(
        "provider",
        UpstreamProvider::PhalaDirect,
        "public-00",
        "model-00",
    );
    for i in 1..11 {
        cfg.models
            .insert(format!("public-{i:02}"), format!("model-{i:02}"));
    }
    cfg.models
        .insert("duplicate".to_string(), "model-00".to_string());
    let verifier = Arc::new(FakeVerifier::new(300, 24));
    run_refresh(vec![cfg], verifier.clone(), 1800).await;
    let observations = verifier.observations.lock().unwrap();
    assert_eq!(observations.starts.len(), 11);
    assert_eq!(observations.peak["provider"], 1);
    let mut total = 0;
    for starts in observations.starts.values() {
        assert!(starts.len() >= 6);
        assert!(starts[1..].iter().all(|(_, cold)| !cold));
        total += starts.len();
    }
    assert!(total <= 1800_u64.div_ceil(250) as usize * 11 + 11);
    assert!(!observations.replacements.is_empty());
    for (completed, previous_expiry) in &observations.replacements {
        assert!(
            completed < previous_expiry,
            "replacement completion relative to previous expiry: {:?}",
            completed.checked_duration_since(*previous_expiry)
        );
    }
    assert!(verifier
        .cache
        .lock()
        .unwrap()
        .values()
        .all(|expiry| Instant::now() < *expiry));
}

#[tokio::test(start_paused = true)]
async fn twenty_upstreams_share_four_background_permits_without_early_refreshes() {
    let observations = Arc::new(Mutex::new(RefreshObservations::default()));
    let mut routing = crate::aci::verifier::RoutingUpstreamVerifier::new();
    let mut config: Vec<_> = (0..20)
        .map(|i| {
            let cfg = test_upstream_config(
                &format!("provider-{i}"),
                UpstreamProvider::PhalaDirect,
                "public",
                "model",
            );
            let mut verifier = FakeVerifier::new(300, 25);
            verifier.observations = observations.clone();
            routing = std::mem::take(&mut routing).add_route(
                &cfg.name,
                &cfg.base_url,
                Arc::new(verifier),
            );
            cfg
        })
        .collect();
    let plain = test_upstream_config(
        "plain",
        UpstreamProvider::OpenAiCompatible,
        "public",
        "model",
    );
    let mut plain_verifier = FakeVerifier::new(300, 25);
    plain_verifier.observations = observations.clone();
    routing = routing.add_route(&plain.name, &plain.base_url, Arc::new(plain_verifier));
    config.push(plain);
    run_refresh(config, Arc::new(routing), 900).await;
    let observations = observations.lock().unwrap();
    assert_eq!(observations.starts.len(), 20);
    assert!(!observations
        .starts
        .keys()
        .any(|(upstream, _)| upstream == "plain"));
    assert_eq!(observations.global_peak, 4);
    assert!(observations.peak.values().all(|peak| *peak == 1));
    assert!(observations.active.values().all(|active| *active == 0));
    for starts in observations.starts.values() {
        assert!(starts.len() >= 3);
        assert!(starts
            .windows(2)
            .all(|pair| pair[1].0 - pair[0].0 >= Duration::from_secs(240)));
    }
}

#[tokio::test(start_paused = true)]
async fn hot_reload_aborts_old_tasks_and_refreshes_new_verifiers_immediately() {
    let mut cfg =
        test_upstream_config("provider", UpstreamProvider::PhalaDirect, "public", "model");
    let old = Arc::new(FakeVerifier::new(300, 25));
    let manager = refresh_test_manager(vec![cfg.clone()], old.clone());
    let task = start_refresh(manager.clone(), 4);
    tokio::task::yield_now().await;
    advance(245).await; // An old verification is in flight.
    let changed_at = Instant::now();
    cfg.verifier_cache_seconds = Some(60);
    cfg.verifier_request_timeout_seconds = Some(10);
    let new = Arc::new(FakeVerifier::new(60, 1));
    let mut state = build_state(&[cfg], &manager.options, None).unwrap();
    state.verifier = Some(new.clone());
    manager.install_state(Arc::new(state));
    tokio::task::yield_now().await;
    advance(201).await;
    stop_refresh(task).await;
    let old = old.observations.lock().unwrap();
    assert_eq!(starts(&old, "provider", "model").len(), 2);
    assert_eq!(old.active["provider"], 0);
    let new = new.observations.lock().unwrap();
    let starts = starts(&new, "provider", "model");
    assert_eq!(starts[0].0, changed_at);
    assert_eq!(starts.len(), 5);
    assert!(starts
        .windows(2)
        .all(|pair| pair[1].0 - pair[0].0 == Duration::from_secs(50)));
}

#[tokio::test(start_paused = true)]
async fn warm_target_is_scheduled_at_expiry_minus_lead_when_task_starts() {
    let cfg = test_upstream_config("provider", UpstreamProvider::PhalaDirect, "public", "model");
    let verifier = Arc::new(FakeVerifier::new(300, 0));
    verifier
        .cache
        .lock()
        .unwrap()
        .insert("model".into(), Instant::now() + Duration::from_secs(300));
    let task = start_refresh_with_retry_delay(
        cfg,
        verifier.clone(),
        Arc::new(Semaphore::new(1)),
        |min, _| min,
    );
    tokio::task::yield_now().await;
    advance(239).await;
    assert!(verifier.observations.lock().unwrap().starts.is_empty());
    advance(1).await;
    assert_eq!(verifier.observations.lock().unwrap().starts.len(), 1);
    stop_refresh(task).await;
}

#[tokio::test(start_paused = true)]
async fn reload_refreshes_changed_cold_target_without_early_refresh_of_warm_target() {
    let a = test_upstream_config("a", UpstreamProvider::PhalaDirect, "public-a", "model-a");
    let b = test_upstream_config("b", UpstreamProvider::PhalaDirect, "public-b", "model-b");
    let options = runtime_options(UpstreamVerifierMode::None);
    let mut initial = build_state(&[a.clone(), b.clone()], &options, None).unwrap();
    let warm = Arc::new(FakeVerifier::new(300, 0));
    warm.cache
        .lock()
        .unwrap()
        .insert("model-a".into(), Instant::now() + Duration::from_secs(300));
    let old_cold = Arc::new(FakeVerifier::new(300, 0));
    let warm_route: Arc<dyn UpstreamVerifier> = warm.clone();
    let old_cold_route: Arc<dyn UpstreamVerifier> = old_cold.clone();
    initial.verifiers = HashMap::from([
        ("a".into(), warm_route.clone()),
        ("b".into(), old_cold_route.clone()),
    ]);
    initial.verifier = Some(Arc::new(
        crate::aci::verifier::RoutingUpstreamVerifier::new()
            .add_route("a", "https://a.example", warm_route.clone())
            .add_route("b", "https://b.example", old_cold_route),
    ));
    let initial = Arc::new(initial);
    let manager = Arc::new(UpstreamConfigManager {
        path: PathBuf::from("/unused/upstreams.json"),
        options: options.clone(),
        state: Arc::new(RwLock::new(initial.clone())),
        update_lock: Arc::new(Mutex::new(())),
        reload: watch::channel(()).0,
    });

    let mut changed_b = b;
    changed_b.bearer_token = Some("rotated".into());
    let mut next = build_state(&[a, changed_b], &options, Some(&initial)).unwrap();
    let new_cold = Arc::new(FakeVerifier::new(300, 0));
    let new_cold_route: Arc<dyn UpstreamVerifier> = new_cold.clone();
    next.verifiers.insert("b".into(), new_cold_route.clone());
    next.verifier = Some(Arc::new(
        crate::aci::verifier::RoutingUpstreamVerifier::new()
            .add_route("a", "https://a.example", warm_route)
            .add_route("b", "https://b.example", new_cold_route),
    ));

    let task = start_refresh(manager.clone(), 1);
    tokio::task::yield_now().await;
    manager.install_state(Arc::new(next));
    tokio::task::yield_now().await;
    assert_eq!(
        starts(&new_cold.observations.lock().unwrap(), "b", "model-b").len(),
        1
    );
    advance(239).await;
    assert!(warm.observations.lock().unwrap().starts.is_empty());
    advance(1).await;
    assert_eq!(
        starts(&warm.observations.lock().unwrap(), "a", "model-a").len(),
        1
    );
    stop_refresh(task).await;
}

#[tokio::test(start_paused = true)]
async fn failed_refresh_retries_once_while_warm_then_at_expiry() {
    let cfg = test_upstream_config("provider", UpstreamProvider::PhalaDirect, "public", "model");
    let verifier = Arc::new(FakeVerifier::new(300, 4));
    let request = verification_targets(std::slice::from_ref(&cfg))[0].request();
    let epoch = Instant::now();
    let task = start_refresh_with_retry_delay(
        cfg,
        verifier.clone(),
        Arc::new(Semaphore::new(4)),
        |min, _| min,
    );
    tokio::task::yield_now().await;
    advance(5).await;
    verifier.fail.store(true, Ordering::SeqCst);
    advance(294).await;
    assert!(verifier.cached(&request).is_some());
    advance(1).await;
    assert!(verifier.cached(&request).is_none());
    advance(481).await;
    stop_refresh(task).await;
    let observations = verifier.observations.lock().unwrap();
    assert_eq!(
        starts(&observations, "provider", "model")
            .iter()
            .map(|(time, _)| (*time - epoch).as_secs())
            .collect::<Vec<_>>(),
        [0, 240, 258, 300, 540, 780]
    );
}

#[tokio::test(start_paused = true)]
async fn simultaneous_failures_retry_separately_and_stay_apart_after_recovery() {
    let epoch = Instant::now();
    let verifier = Arc::new(FakeVerifier::new(300, 4));
    let permits = Arc::new(Semaphore::new(4));
    let tasks = ["a", "b"].map(|name| {
        start_refresh_with_retry_delay(
            test_upstream_config(name, UpstreamProvider::PhalaDirect, name, name),
            verifier.clone(),
            permits.clone(),
            if name == "a" {
                |min, _| min
            } else {
                |_, max| max
            },
        )
    });
    tokio::task::yield_now().await;
    advance(5).await;
    verifier.fail.store(true, Ordering::SeqCst);
    advance(240).await;
    verifier.fail.store(false, Ordering::SeqCst);
    advance(510).await;
    for task in tasks {
        stop_refresh(task).await;
    }
    let observations = verifier.observations.lock().unwrap();
    for (name, retry_second) in [("a", 258), ("b", 272)] {
        let starts = starts(&observations, name, name);
        assert_eq!(starts[0], (epoch, true));
        assert_eq!(
            starts[1..],
            [240, retry_second, retry_second + 240, retry_second + 480]
                .map(|seconds| (epoch + Duration::from_secs(seconds), false))
        );
    }
}

#[tokio::test(start_paused = true)]
async fn subsecond_warm_retry_waits_until_expiry() {
    let cfg = test_upstream_config("provider", UpstreamProvider::PhalaDirect, "public", "model");
    let epoch = Instant::now();
    let verifier = Arc::new(FakeVerifier::new(300, 0));
    let expiry = epoch + Duration::from_secs(2);
    verifier
        .cache
        .lock()
        .unwrap()
        .insert("model".into(), expiry);
    verifier.fail.store(true, Ordering::SeqCst);
    run_refresh(vec![cfg], verifier.clone(), 4).await;
    let observations = verifier.observations.lock().unwrap();
    assert_eq!(
        starts(&observations, "provider", "model"),
        [(epoch, false), (expiry, true)]
    );
}

#[tokio::test(start_paused = true)]
async fn slow_failed_target_does_not_starve_a_healthy_sibling() {
    let mut cfg = test_upstream_config("provider", UpstreamProvider::PhalaDirect, "a", "a");
    cfg.models.insert("b".to_string(), "b".to_string());
    let mut verifier = FakeVerifier::new(300, 1);
    verifier.failed_model = Some(("a".to_string(), Duration::from_secs(240)));
    let verifier = Arc::new(verifier);
    let epoch = Instant::now();
    run_refresh(vec![cfg], verifier.clone(), 1800).await;
    let observations = verifier.observations.lock().unwrap();
    let healthy = starts(&observations, "provider", "b");
    assert!(healthy.len() >= 2);
    assert!(healthy
        .windows(2)
        .all(|pair| pair[1].0 - pair[0].0 < Duration::from_secs(300)));
    assert!(starts(&observations, "provider", "a").len() >= 3);
    assert!(
        healthy[1..].iter().all(|(_, cold)| !cold),
        "healthy starts (seconds, cold): {:?}",
        healthy
            .iter()
            .map(|(time, cold)| ((*time - epoch).as_secs(), *cold))
            .collect::<Vec<_>>()
    );
}

#[tokio::test(start_paused = true)]
async fn early_retry_yields_to_due_healthy_siblings() {
    let mut cfg = test_upstream_config("provider", UpstreamProvider::PhalaDirect, "a", "a");
    let healthy_models = ["b", "c", "d", "e", "f"];
    cfg.models
        .extend(healthy_models.map(|model| (model.to_string(), model.to_string())));
    let epoch = Instant::now();
    let mut verifier = FakeVerifier::new(300, 4);
    verifier.failed_model = Some(("a".to_string(), Duration::from_secs(32)));
    verifier.fail_model_from = Some(epoch + Duration::from_secs(240));
    let verifier = Arc::new(verifier);
    let task = start_refresh_with_retry_delay(
        cfg,
        verifier.clone(),
        Arc::new(Semaphore::new(4)),
        |min, _| min,
    );
    tokio::task::yield_now().await;
    advance(850).await;
    stop_refresh(task).await;

    let observations = verifier.observations.lock().unwrap();
    for model in healthy_models {
        let starts = starts(&observations, "provider", model);
        assert!(starts.len() >= 3);
        assert!(
            starts[1..].iter().all(|(_, cold)| !cold),
            "{model} went cold"
        );
    }
    let a = starts(&observations, "provider", "a");
    assert_eq!(a[2], (epoch + Duration::from_secs(292), false));
}

#[tokio::test(start_paused = true)]
async fn aci_service_models_share_one_verification_per_period() {
    let mut cfg = test_upstream_config("provider", UpstreamProvider::AciService, "a", "x");
    cfg.accepted_subjects = Some(vec!["test-subject".to_string()]);
    let root = k256::ecdsa::SigningKey::from_slice(&[1; 32]).unwrap();
    cfg.accepted_dstack_kms_root_public_keys = Some(vec![hex::encode(
        root.verifying_key().to_sec1_point(false).as_bytes(),
    )]);
    cfg.models.extend([
        ("b".to_string(), "y".to_string()),
        ("c".to_string(), "z".to_string()),
    ]);
    let mut verifier = FakeVerifier::new(300, 1);
    verifier.service_cache = true;
    let verifier = Arc::new(verifier);
    run_refresh(vec![cfg], verifier.clone(), 721).await;
    let observations = verifier.observations.lock().unwrap();
    let starts: Vec<_> = observations.starts.values().flatten().collect();
    assert_eq!(starts.len(), 4);
    assert_eq!(observations.peak["provider"], 1);
}

#[tokio::test(start_paused = true)]
async fn minimum_start_interval_survives_slow_or_short_lived_verification() {
    for (cache, ttl, latency, period) in [
        (300, 300, 25, 10),
        (300, 30, 0, 240),
        (30, 30, 40, 30),
        (300, 0, 0, 240),
    ] {
        let mut cfg =
            test_upstream_config("provider", UpstreamProvider::PhalaDirect, "public", "model");
        cfg.verifier_cache_seconds = Some(cache);
        cfg.verification_refresh_seconds = Some(period);
        let verifier = Arc::new(FakeVerifier::new(ttl, latency));
        run_refresh(vec![cfg], verifier.clone(), 1800).await;
        let observations = verifier.observations.lock().unwrap();
        let starts = starts(&observations, "provider", "model");
        assert!(starts.len() >= 3, "expired successes must remain scheduled");
        assert!(starts.len() <= 1800 / period as usize + 1);
        assert!(starts
            .windows(2)
            .all(|pair| pair[1].0 - pair[0].0 >= Duration::from_secs(period)));
        if ttl == 0 {
            assert_eq!(starts.len(), 1800 / period as usize + 1);
            assert!(starts.iter().all(|(_, cold)| *cold));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn tinfoil_freshness_advances_refresh_without_looping_on_the_same_deadline() {
    let cfg = test_upstream_config("provider", UpstreamProvider::Tinfoil, "public", "model");
    let mut verifier = FakeVerifier::new(300, 5);
    let start = Instant::now();
    verifier.freshness_deadline = Some(start + Duration::from_secs(120));
    let verifier = Arc::new(verifier);
    run_refresh(vec![cfg], verifier.clone(), 119).await;
    let observations = verifier.observations.lock().unwrap();
    // The 60s lead wins over the normal 240s interval, including fetch latency.
    assert_eq!(
        starts(&observations, "provider", "model"),
        &[(start, true), (start + Duration::from_secs(60), false)]
    );
}

#[tokio::test(start_paused = true)]
async fn refresh_configuration_controls_actual_start_times() {
    for (timeout, refresh, period) in [
        (None, None, 240),
        (Some(90), None, 210),
        (Some(600), None, 150),
        (None, Some(0), 0),
    ] {
        let mut cfg =
            test_upstream_config("provider", UpstreamProvider::PhalaDirect, "public", "model");
        cfg.verifier_request_timeout_seconds = timeout;
        cfg.verification_refresh_seconds = refresh;
        let verifier = Arc::new(FakeVerifier::new(300, 0));
        run_refresh(vec![cfg], verifier.clone(), 600).await;
        let observations = verifier.observations.lock().unwrap();
        if period == 0 {
            assert!(observations.starts.is_empty());
        } else {
            let starts = starts(&observations, "provider", "model");
            assert_eq!(starts.len(), 600 / period as usize + 1);
            assert!(starts
                .windows(2)
                .all(|pair| pair[1].0 - pair[0].0 == Duration::from_secs(period)));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn permit_wait_reselects_the_most_urgent_sibling() {
    let mut cfg = test_upstream_config("provider", UpstreamProvider::PhalaDirect, "a", "a");
    cfg.models.insert("b".to_string(), "b".to_string());
    let verifier = Arc::new(FakeVerifier::new(300, 25));
    let permits = Arc::new(Semaphore::new(1));
    let manager = refresh_test_manager(vec![cfg], verifier.clone());
    let task = tokio::spawn(manager.run_verification_refresh(permits.clone()));
    tokio::task::yield_now().await;
    advance(50).await; // Both targets have completed their initial attempt.
    let held = permits.acquire_owned().await.unwrap();
    advance(215).await; // A is queued; B now also meets its minimum start interval.
    verifier
        .cache
        .lock()
        .unwrap()
        .insert("b".to_string(), Instant::now() + Duration::from_secs(10));
    drop(held);
    advance(1).await;
    stop_refresh(task).await;
    let observations = verifier.observations.lock().unwrap();
    assert_eq!(starts(&observations, "provider", "a").len(), 1);
    assert_eq!(starts(&observations, "provider", "b").len(), 2);
}

#[tokio::test(start_paused = true)]
async fn cache_ttl_at_or_below_timeout_has_bounded_failed_retries() {
    for ttl in [30, 60] {
        let mut cfg =
            test_upstream_config("provider", UpstreamProvider::PhalaDirect, "public", "model");
        cfg.verifier_cache_seconds = Some(ttl);
        let verifier = Arc::new(FakeVerifier::new(ttl, 0));
        verifier.fail.store(true, Ordering::SeqCst);
        run_refresh(vec![cfg], verifier.clone(), 10).await;
        let observations = verifier.observations.lock().unwrap();
        let starts = starts(&observations, "provider", "model");
        assert!(starts.len() <= 11);
        assert!(starts
            .windows(2)
            .all(|pair| pair[1].0 - pair[0].0 >= Duration::from_secs(1)));
    }
}

#[test]
fn current_requests_exclude_plain_routes_even_with_a_global_verifier() {
    let plain = test_upstream_config("plain", UpstreamProvider::OpenAiCompatible, "shared", "m");
    let tee = test_upstream_config("tee", UpstreamProvider::PhalaDirect, "shared", "m");
    let verifier = Arc::new(crate::aci::verifier::StaticUpstreamVerifier::new(
        UpstreamVerifiedEvent {
            result: VerificationResult::Verified,
            ..Default::default()
        },
    ));
    assert!(verifier
        .cached(&verification_targets(std::slice::from_ref(&plain))[0].request())
        .is_some());
    let manager = refresh_test_manager(vec![plain, tee], verifier);
    for all_routes in [false, true] {
        let requests = manager.current_verification_requests(None, None, all_routes);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].upstream_name, "tee");
    }
    assert!(manager
        .current_verification_requests(Some("shared"), None, false)
        .is_empty());
    assert_eq!(
        manager
            .current_verification_requests(Some("shared"), None, true)
            .len(),
        1
    );
}

#[test]
fn streaming_usage_config_is_validated_and_visible_without_secrets() {
    let mut config = test_upstream_config("endpoint", UpstreamProvider::OpenAiCompatible, "a", "b");
    assert!(serde_json::to_value(config.redacted())
        .unwrap()
        .get("streaming_usage")
        .is_none());
    config.streaming_usage = Some(StreamingUsage::Continuous);
    let serialized = serde_json::to_string(&vec![config.clone()]).unwrap();
    let parsed = parse_config_text(&serialized).unwrap();
    assert_eq!(parsed[0].streaming_usage, Some(StreamingUsage::Continuous));
    assert_eq!(
        serde_json::to_value(config.redacted()).unwrap()["streaming_usage"],
        "continuous"
    );
    assert!(parse_config_text(&serialized.replace("continuous", "automatic")).is_err());
    config.path = Some("/v1/messages".into());
    assert!(super::validation::validate_config(&[config]).is_err());
}

#[test]
fn audio_transcription_config_rejects_unsupported_adapters() {
    for provider in [
        UpstreamProvider::Chutes,
        UpstreamProvider::ZeroGPrivateComputer,
        UpstreamProvider::Anthropic,
    ] {
        let mut config = test_upstream_config("audio", provider, "whisper", "whisper");
        config.path = Some("/v1/audio/transcriptions".into());
        assert!(validate_config(&[config]).is_err());
    }
}

#[test]
fn near_audio_always_requests_verbose_duration_without_affecting_json_requests() {
    use crate::aci::upstream::UpstreamRequest;
    use crate::middleware::media::{ImageFile, ImageFormat, MediaForm};
    use bytes::Bytes;
    let transcription = MediaForm::Transcription {
        file: Bytes::from_static(b"audio"),
        extension: "wav".into(),
    };
    for (provider, form, expected_format) in [
        (
            UpstreamProvider::NearAi,
            Some(transcription.clone()),
            "verbose_json",
        ),
        (UpstreamProvider::NearAi, None, "json"),
        (
            UpstreamProvider::OpenAiCompatible,
            Some(transcription),
            "json",
        ),
        (
            UpstreamProvider::NearAi,
            Some(MediaForm::ImageEdit {
                images: vec![ImageFile {
                    data: Bytes::from_static(b"\xff\xd8\xffimage"),
                    format: ImageFormat::Jpeg,
                }],
                overlay: None,
            }),
            "json",
        ),
    ] {
        let config = test_upstream_config("audio", provider, "whisper", "upstream-whisper");
        let state = build_state(
            &[config],
            &runtime_options(UpstreamVerifierMode::None),
            None,
        )
        .unwrap();
        let prepared = state
            .backend
            .prepare(UpstreamRequest {
                body: Bytes::from_static(br#"{"model":"whisper","response_format":"json"}"#),
                path: Some(
                    if matches!(form, Some(MediaForm::ImageEdit { .. })) {
                        "/v1/images/edits"
                    } else {
                        "/v1/audio/transcriptions"
                    }
                    .into(),
                ),
                form: form.map(Arc::new),
                ..Default::default()
            })
            .unwrap();
        let fields: serde_json::Value = serde_json::from_slice(&prepared.request.body).unwrap();
        assert_eq!(fields["response_format"], expected_format);
    }
}

#[test]
fn cache_salt_provider_mapping_uses_stable_serde_tags() {
    use crate::aci::upstream::CacheSaltField;
    for provider in [
        UpstreamProvider::Chutes,
        UpstreamProvider::Privatemode,
        UpstreamProvider::Tinfoil,
        UpstreamProvider::PhalaDirect,
        UpstreamProvider::NearAi,
        UpstreamProvider::ArmetAi,
        UpstreamProvider::ZeroGPrivateComputer,
    ] {
        let tag = match builders::provider_cache_salt_field(provider).unwrap() {
            CacheSaltField::CacheSalt(tag) | CacheSaltField::UserCacheSecret(tag) => tag,
        };
        assert_eq!(serde_json::to_value(provider).unwrap(), tag);
    }
    for provider in [
        UpstreamProvider::OpenAiCompatible,
        UpstreamProvider::Anthropic,
        UpstreamProvider::AciService,
        UpstreamProvider::SecretAi,
    ] {
        assert!(builders::provider_cache_salt_field(provider).is_none());
    }
}
