//! A read-only projection of the local background service for the terminal
//! UI. It reads the same-version service through the core management client,
//! never starts or configures it, and returns only display fields: no
//! credentials, credential references, file paths or service error text.

use desktop_core::{
    agents::AgentStatus,
    client::Client,
    contracts::{AppState, ModelKind},
    protection::{ProtectionPhase, Tone},
    protocol::rpc,
};
use nsh_core::prelude::*;
use serde::Serialize;

#[native_module("pap-tui")]
fn native(registry: &mut Registry) {
    registry.module::<PapTui>();
}

/// Reads the Private AI Proxy background service for the terminal UI.
#[module]
pub struct PapTui;

#[module]
impl PapTui {
    /// The service's current status as JSON; never rejects.
    pub async fn snapshot() -> String {
        let snapshot = blocking(read).await.unwrap_or(Snapshot::Unavailable);
        serde_json::to_string(&snapshot)
            .unwrap_or_else(|_| r#"{"service":"unavailable"}"#.to_string())
    }
}

/// Management calls block, so this runs on a blocking thread.
fn read() -> Snapshot {
    let client = Client::new();
    let answer = client.version().ok().and_then(|version| {
        let state = client
            .call_in_instance(rpc::GetState, &version.instance_id)
            .ok()?
            .state;
        // The agent list is optional: a failure leaves the rest visible.
        let agents = client
            .call_in_instance(rpc::ListAgents, &version.instance_id)
            .ok();
        Some((state, agents))
    });
    match answer {
        Some((state, agents)) => Snapshot::Connected(Box::new(project(&state, agents.as_deref()))),
        None if matches!(client.is_running(), Ok(false)) => Snapshot::Offline,
        None => Snapshot::Unavailable,
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "service", rename_all = "camelCase")]
enum Snapshot {
    /// No background service is running for this user.
    Offline,
    /// A service answers but cannot be read: another version, or a failure.
    Unavailable,
    Connected(Box<Status>),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    protection: Protection,
    profile: Option<Profile>,
    endpoint: Endpoint,
    usage: Usage,
    /// `None` when the agent list could not be read.
    agents: Option<Vec<Agent>>,
    models: Vec<Model>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Protection {
    phase: ProtectionPhase,
    title: String,
    tone: Tone,
    protected_since: Option<u64>,
    verification_failed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    name: String,
    provider: &'static str,
    /// The service's host, without credentials, path or query.
    service_host: String,
    credential_saved: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Endpoint {
    /// The bound Local API base URL, a loopback or LAN address.
    local_url: Option<String>,
    available: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    requests: u64,
    input_tokens: u64,
    output_tokens: u64,
    cost_usd: f64,
    protected: u64,
    blocked_locally: u64,
    failed_proof: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Agent {
    id: String,
    name: String,
    installed: bool,
    connected: bool,
    needs_attention: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Model {
    id: String,
    name: String,
    kind: ModelKind,
    context_length: Option<u64>,
    tee: bool,
}

fn project(state: &AppState, agents: Option<&[AgentStatus]>) -> Status {
    let protection = state.protection();
    let profile = state
        .profiles
        .iter()
        .find(|profile| profile.id == state.active_profile_id)
        .map(|profile| Profile {
            name: profile.name.clone(),
            provider: profile.provider.label(),
            service_host: service_host(&profile.remote_url),
            credential_saved: profile.credential_saved,
        });
    let usage = &state.session_usage;
    Status {
        protection: Protection {
            phase: protection.phase,
            title: protection.title,
            tone: protection.tone,
            protected_since: state.protected_since,
            verification_failed: state.verification_failed,
        },
        profile,
        endpoint: Endpoint {
            local_url: state.proxy_url.clone(),
            available: state.proxy_url.is_some() && state.endpoint_error.is_none(),
        },
        usage: Usage {
            requests: usage.requests,
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cost_usd: usage.cost_usd,
            protected: usage.protected,
            blocked_locally: usage.blocked_locally,
            failed_proof: usage.failed_proof,
        },
        agents: agents.map(|agents| {
            agents
                .iter()
                .map(|agent| Agent {
                    id: agent.id.clone(),
                    name: agent.name.clone(),
                    installed: agent.installed,
                    connected: agent.connected,
                    needs_attention: agent.attention.is_some() || agent.error.is_some(),
                })
                .collect()
        }),
        models: state
            .catalog
            .iter()
            .flat_map(|catalog| &catalog.models)
            .map(|model| Model {
                id: model.id.clone(),
                name: model.name.clone(),
                kind: model.kind,
                context_length: model.context_length,
                tee: model.is_tee == Some(true),
            })
            .collect(),
    }
}

/// The host (and port) of a service URL. Drops the scheme, any user
/// information, the path, the query and the fragment, so a URL that carries
/// a token never reaches the screen.
fn service_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_core::contracts::{
        CatalogSummary, ConfidentialProfile, ProfileAuth, ServiceProvider,
    };
    use serde_json::json;

    #[test]
    fn service_host_drops_credentials_path_and_query() {
        assert_eq!(
            service_host("https://rapid.api.redpill.ai"),
            "rapid.api.redpill.ai"
        );
        assert_eq!(
            service_host("https://user:secret@example.com:8443/v1?key=secret#x"),
            "example.com:8443"
        );
        assert_eq!(service_host("example.com/path"), "example.com");
    }

    fn state() -> AppState {
        let mut state: AppState = serde_json::from_value(json!({
            "status": "stopped",
            "configurationVerification": false,
            "checks": [],
            "activity": [],
            "sessionUsage": {
                "requests": 3, "inputTokens": 10, "outputTokens": 20,
                "cacheReadTokens": 0, "cacheWriteTokens": 0, "imageCount": 0,
                "audioSeconds": 0, "speechCharacters": 0, "costUsd": 0.5,
                "protected": 2, "blockedLocally": 1, "failedProof": 0
            },
            "usageRevision": 0,
            "config": { "remoteUrl": "https://rapid.api.redpill.ai" },
            "profiles": [],
            "activeProfileId": "p1",
            "localApi": {},
            "apiKeySaved": true,
            "error": "raw backend failure"
        }))
        .expect("state");
        state.profiles.push(ConfidentialProfile {
            id: "p1".into(),
            credential_ref: Some("keyring-ref".into()),
            name: "Work".into(),
            provider: ServiceProvider::Custom,
            remote_url: "https://user:hunter2@gw.example/v1?token=hunter2".into(),
            auth: ProfileAuth::ApiKey,
            credential_saved: true,
            verified_at: None,
        });
        state.proxy_url = Some("http://127.0.0.1:4180".into());
        state.catalog = Some(CatalogSummary {
            revision: "r".into(),
            fetched_at: 0,
            models: vec![serde_json::from_value(json!({
                "id": "phala/model", "name": "Model", "kind": "chat", "contextLength": 8192,
                "isTee": true, "inputModalities": ["text"], "outputModalities": ["text"],
                "capabilities": [], "description": "long text"
            }))
            .expect("model")],
            removed: vec![],
        });
        state
    }

    #[test]
    fn projection_keeps_display_fields_and_drops_secrets() {
        let agents: Vec<AgentStatus> = vec![serde_json::from_value(json!({
            "id": "codex", "name": "Codex", "configPath": "/home/u/.codex/config.toml",
            "installed": true, "connected": true, "recorded": true, "authorized": false,
            "attention": "A model was removed"
        }))
        .expect("agent")];
        let value = serde_json::to_value(Snapshot::Connected(Box::new(project(
            &state(),
            Some(&agents),
        ))))
        .expect("json");
        let text = value.to_string();
        for leaked in [
            "hunter2",
            "keyring-ref",
            "raw backend failure",
            ".codex",
            "long text",
        ] {
            assert!(!text.contains(leaked), "{leaked} leaked: {text}");
        }
        assert_eq!(value["service"], "connected");
        assert_eq!(value["profile"]["serviceHost"], "gw.example");
        assert_eq!(value["profile"]["provider"], "Custom");
        assert_eq!(value["endpoint"]["localUrl"], "http://127.0.0.1:4180");
        assert_eq!(value["usage"]["requests"], 3);
        assert_eq!(value["agents"][0]["needsAttention"], true);
        assert_eq!(value["models"][0]["tee"], true);
        assert_eq!(value["protection"]["phase"], "notProtected");
    }

    #[test]
    fn offline_and_unavailable_carry_no_detail() {
        assert_eq!(
            serde_json::to_value(Snapshot::Offline).expect("json"),
            json!({ "service": "offline" })
        );
        assert_eq!(
            serde_json::to_value(Snapshot::Unavailable).expect("json"),
            json!({ "service": "unavailable" })
        );
    }
}
