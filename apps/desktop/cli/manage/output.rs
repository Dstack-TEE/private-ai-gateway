//! Printing: compact JSON, or a human rendering chosen by the command.

use desktop_core::client::CallError;
use serde_json::Value;

use super::{
    Action, Agents, App, Models, Profiles, Service, Settings, Token, Usage, WebUi, WebUiPassword,
};
use crate::Global;
use private_ai_proxy::safe;
pub(super) use private_ai_proxy::write_stdout;

/// Prints a command's result as one line of compact JSON or its human rendering.
pub(super) fn print(action: &Action, global: &Global, value: &Value) -> Result<(), CallError> {
    print_raw(render_line(action, global, value)?.as_bytes())
}

pub(super) fn render_line(
    action: &Action,
    global: &Global,
    value: &Value,
) -> Result<String, CallError> {
    let text = if global.json {
        serde_json::to_string(value).map_err(|_| "Cannot encode output")?
    } else {
        render(action, value)
    };
    Ok(format!("{text}\n"))
}

/// Prints `bytes` as they are, in both modes.
pub(super) fn print_raw(bytes: &[u8]) -> Result<(), CallError> {
    write_stdout(bytes)?;
    Ok(())
}

/// The human rendering of `action`'s result `value`; details by default.
pub(super) fn render(action: &Action, value: &Value) -> String {
    match action {
        Action::Status { .. } | Action::Start { .. } | Action::Stop { offline: false, .. } => {
            status(value)
        }
        Action::Stop { offline: true, .. } => agents(value),
        Action::Service { command } => match command {
            Service::Start if value["alreadyRunning"] == true => "Background service is already running.".into(),
            Service::Start => "Background service started.".into(),
            Service::Stop if value["alreadyStopped"] == true => "Background service was not running.".into(),
            Service::Stop => "Background service stopped.".into(),
            Service::Restart => "Background service restarted.".into(),
            Service::Enable => "Background service is running. It also starts at login and after a crash, using the service manager's environment.".into(),
            Service::Disable { .. } if value["supported"] == false => {
                "Manage login startup through Open at login in the desktop app.".into()
            }
            Service::Disable { .. } => "The background service no longer starts at login.".into(),
            Service::Run | Service::InstallerRestart { .. } => String::new(),
            Service::Status => status(value),
        },
        Action::App {
            command: App::Open { .. },
        } => match value["url"].as_str() {
            Some(url) => format!(
                "Web UI (sign in with `pap web-ui password show`):\n{}{}",
                safe(url),
                if value["browserOpened"] == true {
                    "\nOpened in your browser."
                } else {
                    ""
                }
            ),
            None => "Desktop app opened.".into(),
        },
        Action::Profiles { command } => match command {
            Profiles::List => list(
                value,
                &["id", "name", "provider", "remoteUrl"],
                "No profiles.",
            ),
            Profiles::Export { .. } => exported(value),
            Profiles::Use { id } => format!("Selected profile: {}\n{}", safe(id), status(value)),
            Profiles::Login(_) => format!(
                "Account saved. Use pap start to enable protection.\n{}",
                status(value)
            ),
            Profiles::Remove { id } => format!("Deleted profile: {}", safe(id)),
            Profiles::ForgetIdentity { id } => format!(
                "Forgot the gateway identity pinned for profile {}.\n{}",
                safe(id),
                status(value)
            ),
            Profiles::TrustIdentity { .. } => format!(
                "Trusted the new gateway identity for every profile using its URL.\n{}",
                status(value)
            ),
            Profiles::Add { .. } | Profiles::Verify { .. } | Profiles::Edit { .. } => {
                let mut result = format!("Profile verified and saved.\n{}", status(value));
                if value["sessionActive"] != true {
                    result.push_str("\nStart protection with pap start.");
                }
                result
            }
            Profiles::Show { .. } | Profiles::Import { .. } => details(value),
        },
        Action::Agents { command } => match command {
            Agents::Connect { dry_run: true, .. } | Agents::Disconnect { dry_run: true, .. } => {
                details(value)
            }
            _ => agents(value),
        },
        Action::Models {
            command: Models::List { .. },
        } => list(&value["models"], &["id", "name"], "No models."),
        Action::Usage { command } => match command {
            Usage::List { .. } => {
                let mut lines = usage_list(&value["items"]);
                if let Some(cursor) = value["nextCursor"].as_str() {
                    lines.push_str(&format!("\nNext cursor: {}", safe(cursor)));
                }
                lines
            }
            Usage::Export { .. } => format!("Exported {} usage records.", text(&value["rows"])),
            Usage::Clear => format!("Deleted {} usage records.", text(&value["deleted"])),
            Usage::Show { .. } => details(value),
        },
        Action::Settings { command } => match command {
            Settings::Reset => {
                "Background service settings reset. Profiles, keys and usage kept; protection is off.".into()
            }
            Settings::Set { key, .. } => format!("Updated {}.", safe(&key.to_string())),
            Settings::Show | Settings::Schema => details(value),
        },
        Action::Token { command } => match command {
            Token::Show => text(&value["token"]),
            Token::Rotate => "Local API token rotated.".into(),
            Token::ClearCredential => "Profile credential removed.".into(),
        },
        Action::WebUi {
            command: WebUi::Password { command },
        } => match command {
            WebUiPassword::Show => text(&value["password"]),
            WebUiPassword::Rotate => "Web UI password rotated.".into(),
        },
        Action::Diagnostics { .. } => exported(value),
        Action::Update if matches!(value["installation"].as_str(), Some("winget" | "linuxRepo" | "desktopLinuxRepo" | "homebrew" | "npm" | "pnpm" | "bun" | "yarn")) && value["commands"][0].is_string() => {
            value["commands"].as_array().into_iter().flatten().map(text).collect::<Vec<_>>().join("\n")
        }
        Action::Update if value["packageUrl"].is_string() => {
            format!("Update with your AUR helper. {}", text(&value["packageUrl"]))
        }
        Action::Update if value["updateScheduled"] == true => format!(
            "Verified update to {}. Installation starts after this command exits.",
            text(&value["version"])
        ),
        Action::Update => match value["version"].as_str() {
            Some(version) => format!(
                "Updated {} → {}.{}",
                text(&value["currentVersion"]),
                safe(version),
                if value["protectionResumed"] == true {
                    " Protection is on again."
                } else {
                    ""
                }
            ),
            None => format!("Up to date ({}).", text(&value["currentVersion"])),
        },
        Action::Doctor => field_details(
            value.as_object().into_iter().flatten().filter_map(|(key, value)| match key.as_str() {
                "loginService" => Some(("startsAtLogin", &value["detail"])),
                "errors" | "warnings" if value.as_object().is_some_and(|fields| fields.is_empty()) => None,
                _ => Some((key.as_str(), value)),
            }),
        ),
        Action::Cli { .. } | Action::Completions { .. } => details(value),
    }
}

fn exported(value: &Value) -> String {
    format!("Exported to {}", text(&value["exported"]))
}

/// One line per agent, with its attention note and error indented below.
fn agents(value: &Value) -> String {
    let agents = value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(value));
    if agents.is_empty() {
        return "No agents.".into();
    }
    agents
        .iter()
        .map(|agent| {
            let state = if agent["installed"] == false {
                "Not detected"
            } else if agent["authorized"] == true {
                "Connected (authorized)"
            } else if agent["connected"] == true {
                "Configured (not authorized)"
            } else if agent["recorded"] == true {
                "Saved connection (inactive)"
            } else {
                "Not connected"
            };
            let mut line = format!("{}  {}  {state}", text(&agent["id"]), text(&agent["name"]));
            if let Some(path) = agent["configPath"].as_str().filter(|path| !path.is_empty()) {
                line.push_str(&format!("\n  Config: {}", safe(path)));
            }
            if let Some(source) = agent["configPathSource"]
                .as_str()
                .filter(|source| !source.is_empty())
            {
                line.push_str(&format!(" (from {})", safe(source)));
            }
            if let Some(attention) = agent["attention"].as_str().filter(|s| !s.is_empty()) {
                line.push_str(&format!("\n  {}", safe(attention)));
            }
            if let Some(error) = agent["error"].as_str().filter(|s| !s.is_empty()) {
                line.push_str(&format!("\n  Error: {}", safe(error)));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn status(value: &Value) -> String {
    let login_service = value["loginService"]["detail"].as_str().map(safe);
    if value["status"] == "not_running" {
        let mut result =
            "Background service is not running. Agents connected through it cannot reach the Local API."
                .to_string();
        if let Some(status) = login_service {
            result.push_str(&format!("\nStarts at login: {status}"));
        }
        result.push_str("\nStart protection: pap start\nStart background service (resumes saved protection): pap service start\nRestore agents without it: pap stop --offline");
        return result;
    }
    let state = value.get("gateway").unwrap_or(value);
    let status = match state["status"].as_str() {
        _ if state["backendConnected"] == false => {
            "Background service disconnected (protection unknown)"
        }
        _ if state["configurationVerification"] == true => {
            "Verifying profile (not protecting traffic)"
        }
        _ if state["protection"]["phase"] == "verificationFailed" => {
            if state["reconnecting"] == true {
                "Not protected (verification failed; retrying)"
            } else {
                "Not protected (verification failed)"
            }
        }
        _ if state["endpointError"].is_string() => "Not protected (Local API unavailable)",
        _ if state["reconnecting"] == true => "Reconnecting (requests paused)",
        Some("verified") => "Protected",
        Some("verifying") => "Verifying",
        Some("error") => "Not protected (error)",
        _ => "Not protected",
    };
    let mut lines = vec![status.to_string()];
    let backend = &value["backend"];
    if backend.is_object() {
        lines.push(format!(
            "Background service: running (PID {}, version {})",
            text(&backend["processId"]),
            text(&backend["version"])
        ));
    }
    if let Some(status) = login_service {
        lines.push(format!("Starts at login: {status}"));
    }
    for warning in value["agentPathWarnings"].as_array().into_iter().flatten() {
        lines.push(format!("Warning: {}", text(warning)));
    }
    let profile = state["profiles"].as_array().and_then(|profiles| {
        profiles
            .iter()
            .find(|profile| profile["id"] == state["activeProfileId"])
    });
    if let Some(profile) = profile {
        lines.push(format!(
            "Profile: {} ({})",
            text(&profile["name"]),
            text(&profile["id"])
        ));
        lines.push(format!(
            "Provider: {} | {}",
            text(&profile["provider"]),
            text(&profile["remoteUrl"])
        ));
    } else if let Some(id) = state["activeProfileId"]
        .as_str()
        .filter(|id| !id.is_empty())
    {
        lines.push(format!("Profile: {}", safe(id)));
    } else if state["profiles"].is_array() {
        lines.push("Profile: None selected".into());
    }
    // A labelled line for a boolean field, when the state has it.
    let flag = |label: &str, value: &Value, yes: &str, no: &str| {
        value
            .as_bool()
            .map(|set| format!("{label}: {}", if set { yes } else { no }))
    };
    let network = "Loopback only";
    lines.extend(flag(
        "Provider credential",
        &state["apiKeySaved"],
        "Saved (credentials.toml)",
        "Not saved",
    ));
    if state.get("localApi").is_some() {
        lines.push(format!(
            "Local API: {}",
            state["proxyUrl"]
                .as_str()
                .map(safe)
                .unwrap_or_else(|| "Not listening".into())
        ));
        let allowed = &state["localApi"]["allowNetworkAccess"];
        lines.extend(flag("Network access", allowed, "Allowed", network));
    } else if let Some(endpoint) = state["proxyUrl"].as_str() {
        lines.push(format!("Local API: {}", safe(endpoint)));
    }
    let web_ui = &state["webUi"];
    if web_ui["enabled"] == true {
        lines.push(format!(
            "Web UI: {}",
            match (web_ui["url"].as_str(), web_ui["error"].as_str()) {
                (Some(url), _) => safe(url),
                (None, Some(error)) => format!("Not listening ({})", safe(error)),
                (None, None) => "Not listening".into(),
            }
        ));
        let allowed = &web_ui["allowNetworkAccess"];
        lines.extend(flag("Web UI network access", allowed, "Allowed", network));
    }
    if let Some(error) = state["configFiles"]["error"].as_str() {
        lines.push(format!(
            "Settings file not applied (previous settings in effect): {}",
            safe(error)
        ));
    }
    for warning in state["configFiles"]["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(format!("Settings warning: {}", safe(warning)));
    }
    let identity = &state["identity"];
    if identity.is_object() {
        lines.push(format!(
            "Identity: {} | {}",
            text(&identity["teeType"]),
            text(&identity["trustLevel"])
        ));
    }
    if let Some(change) = state
        .get("gatewayIdentityChanged")
        .filter(|change| change.is_object())
    {
        for (label, identity) in [
            ("Gateway identity changed; now", &change["presented"]),
            ("Pinned gateway identity", &change["pinned"]),
        ] {
            lines.push(format!(
                "{label}: {}, KMS root {}",
                text(&identity["subject"]),
                text(&identity["kmsRoot"])
            ));
        }
        lines.push(format!(
            "If you expected this change: pap profiles trust-identity {} (applies to every profile using {})",
            text(&state["activeProfileId"]),
            text(&change["remoteUrl"])
        ));
    } else if state["status"] == "verified"
        && state["configurationVerification"] != true
        && state["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|check| check["id"] == "id-5" && check["status"] == "skip")
    {
        lines.push("Gateway identity: Not pinned (the gateway reports no key custody chain to compare; another attested app at this URL would not be detected)".into());
    }
    if let Some(checks) = state["checks"]
        .as_array()
        .filter(|checks| !checks.is_empty())
    {
        let count = |status: &str| {
            checks
                .iter()
                .filter(|check| check["status"] == status)
                .count()
        };
        lines.push(format!(
            "Checks: {} passed, {} failed, {} skipped",
            count("pass"),
            count("fail"),
            count("skip")
        ));
        for check in checks
            .iter()
            .filter(|check| check["status"] == "fail")
            .take(3)
        {
            lines.push(format!(
                "  Failed: {} {} [{}]",
                text(&check["id"]),
                text(&check["title"]),
                text(&check["section"])
            ));
        }
    }
    if let Some(models) = state["catalog"]["models"].as_array() {
        let label = if state["status"] == "verified"
            && state["configurationVerification"] != true
            && state["backendConnected"] != false
        {
            "Models"
        } else {
            "Cached models"
        };
        lines.push(format!("{label}: {}", models.len()));
    } else if state.get("config").is_some() {
        lines.push("Models: No verified catalog".into());
    }
    if let Some(session) = state["sessionId"].as_str() {
        lines.push(format!("Session: {}", safe(session)));
        let usage = &state["sessionUsage"];
        if usage.is_object() {
            lines.push(format!(
                "Requests: {} total | {} protected | {} blocked locally | {} failed verification",
                text(&usage["requests"]),
                text(&usage["protected"]),
                text(&usage["blockedLocally"]),
                text(&usage["failedProof"])
            ));
            lines.push(format!(
                "Tokens: {} input | {} output | {} cache read | {} cache write",
                text(&usage["inputTokens"]),
                text(&usage["outputTokens"]),
                text(&usage["cacheReadTokens"]),
                text(&usage["cacheWriteTokens"])
            ));
            if let Some(cost) = usage["costUsd"].as_f64() {
                lines.push(format!("Reported cost: ${cost:.6} USD"));
            }
        }
    }
    let retrying_failed_verification = state["reconnecting"] == true
        && state["protection"]["phase"] == "verificationFailed"
        && state["status"] == "verifying";
    if retrying_failed_verification {
        lines.push("Retry: verifying again (attempt in progress)".into());
    } else if let Some(progress) = state["progress"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("Progress: {}", safe(progress)));
    }
    for (key, label) in [("error", "Error"), ("endpointError", "Warning")] {
        if let Some(value) = state[key].as_str().filter(|s| !s.is_empty()) {
            lines.push(format!("{label}: {}", safe(value)));
        }
    }
    if state["wakeMonitorAvailable"] == false {
        lines
            .push("Warning: Wake monitoring unavailable; reconnect protection after sleep.".into());
    }
    lines.join("\n")
}

fn usage_list(value: &Value) -> String {
    let Some(rows) = value.as_array().filter(|rows| !rows.is_empty()) else {
        return "No usage records.".into();
    };
    let mut lines =
        vec!["Id  |  Model  |  HTTP  |  Verification  |  Input tokens  |  Output tokens".into()];
    lines.extend(rows.iter().map(|row| {
        let verdict = if row["leftDevice"] == false {
            "Blocked locally"
        } else if row["verified"] == true {
            "Verified"
        } else if row["verified"] == false {
            "Failed"
        } else {
            "Unverified"
        };
        format!(
            "{}  |  {}  |  {}  |  {verdict}  |  {}  |  {}",
            text(&row["id"]),
            text(&row["model"]),
            text(&row["status"]),
            text(&row["inputTokens"]),
            text(&row["outputTokens"])
        )
    }));
    lines.join("\n")
}

fn list(value: &Value, columns: &[&str], empty: &str) -> String {
    let Some(rows) = value.as_array().filter(|rows| !rows.is_empty()) else {
        return empty.into();
    };
    let mut lines = vec![columns
        .iter()
        .map(|key| label(key))
        .collect::<Vec<_>>()
        .join("  |  ")];
    lines.extend(rows.iter().map(|row| {
        columns
            .iter()
            .map(|key| text(&row[*key]))
            .collect::<Vec<_>>()
            .join("  |  ")
    }));
    lines.join("\n")
}

// Keep uncommon diagnostic and nested settings fields readable without losing them.
pub(super) fn details(value: &Value) -> String {
    match value {
        Value::Object(fields) => {
            field_details(fields.iter().map(|(key, value)| (key.as_str(), value)))
        }
        Value::Array(items) if items.is_empty() => "None".into(),
        Value::Array(items) => items.iter().map(details).collect::<Vec<_>>().join("\n\n"),
        _ => text(value),
    }
}

fn field_details<'a>(fields: impl Iterator<Item = (&'a str, &'a Value)>) -> String {
    fields
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| {
            if value.is_object() || value.is_array() {
                format!(
                    "{}:\n{}",
                    label(key),
                    details(value)
                        .lines()
                        .map(|line| format!("  {line}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            } else {
                format!("{}: {}", label(key), text(value))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => "-".into(),
        Value::Bool(true) => "Yes".into(),
        Value::Bool(false) => "No".into(),
        Value::String(value) => safe(value),
        _ => value.to_string(),
    }
}

fn label(key: &str) -> String {
    let mut label = String::new();
    for (index, c) in safe(key).chars().enumerate() {
        if index == 0 {
            label.extend(c.to_uppercase());
        } else if c.is_uppercase() {
            label.push(' ');
            label.extend(c.to_lowercase());
        } else {
            label.push(c);
        }
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_core::contracts::{AppState, AppStateWire, VerificationCheck, VerificationStatus};

    #[test]
    fn delegated_update_prints_every_command_in_order() {
        let value = serde_json::json!({
            "installation": "npm",
            "commands": ["private-ai-proxy --yes service stop", "npm install --global private-ai-proxy"],
        });
        assert_eq!(
            render(&Action::Update, &value),
            "private-ai-proxy --yes service stop\nnpm install --global private-ai-proxy"
        );
    }

    #[test]
    fn doctor_omits_empty_errors_and_warnings() {
        let value = serde_json::json!({
            "loginService": {"enabled": true, "active": true, "reason": null, "detail": "Enabled (active)"},
            "errors": {},
            "warnings": {},
        });
        assert_eq!(
            render(&Action::Doctor, &value),
            "Starts at login: Enabled (active)"
        );
    }

    #[test]
    fn management_fields_cannot_inject_output_lines() {
        let field = "x\n[PASS] forged\tfield";
        let value = serde_json::json!({
            "gateway": {
                "status": "error",
                "error": field,
                "progress": field,
                "webUi": { "enabled": true, "error": field },
                "configFiles": { "warnings": [field] }
            }
        });
        let rendered = status(&value);
        let lines: Vec<_> = rendered.lines().collect();
        assert_eq!(lines.len(), 5);
        assert!(lines.contains(&"Error: x [PASS] forged field"));
        assert!(lines.contains(&"Progress: x [PASS] forged field"));
        assert!(lines.contains(&"Web UI: Not listening (x [PASS] forged field)"));
        assert!(lines.contains(&"Settings warning: x [PASS] forged field"));

        let rendered = agents(&serde_json::json!({ "attention": field, "error": field }));
        let lines: Vec<_> = rendered.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1], "  x [PASS] forged field");
        assert_eq!(lines[2], "  Error: x [PASS] forged field");
        assert_eq!(
            details(&serde_json::json!({ "field\nlabel": field })),
            "Field label: x [PASS] forged field"
        );
    }

    #[test]
    fn status_shows_an_unpinned_or_changed_gateway_identity() {
        let unpinned = serde_json::json!({"gateway": {
            "status": "verified", "checks": [{"id": "id-5", "status": "skip"}],
        }});
        assert!(status(&unpinned).contains("Gateway identity: Not pinned"));
        let identity = |id: &str| serde_json::json!({"subject": id, "kmsRoot": "02ab"});
        let changed = status(&serde_json::json!({"gateway": {
            "status": "error", "activeProfileId": "lab", "gatewayIdentityChanged": {
                "remoteUrl": "https://gw.example",
                "pinned": identity("app-id:0xaa"), "presented": identity("app-id:0xbb"),
            },
        }}));
        assert!(
            changed.contains("now: app-id:0xbb, KMS root 02ab"),
            "{changed}"
        );
        assert!(
            changed.contains("Pinned gateway identity: app-id:0xaa"),
            "{changed}"
        );
        assert!(
            changed.contains("every profile using https://gw.example"),
            "{changed}"
        );
    }

    #[test]
    fn status_shows_a_failed_check_and_its_reason_during_a_retry() {
        let mut state = AppState {
            status: VerificationStatus::Verifying,
            session_active: true,
            reconnecting: true,
            verification_failed: true,
            progress: Some("Starting the verifier".into()),
            error: Some("Service verification failed: id-6 … protection stays off.".into()),
            ..AppState::default()
        };
        state.checks.push(VerificationCheck {
            id: "id-6".into(),
            section: "9.1(6)".into(),
            title: "channel bound to the attested keyset".into(),
            status: "fail".into(),
            detail: "observed SPKI is not attested".into(),
        });
        let value = serde_json::json!({"gateway": AppStateWire::from(state)});
        let rendered = status(&value);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines[0], "Not protected (verification failed; retrying)");
        assert!(lines.contains(&"Retry: verifying again (attempt in progress)"));
        assert!(!rendered.contains("Progress:"));
        assert!(lines.contains(&"Checks: 0 passed, 1 failed, 0 skipped"));
        assert!(lines.contains(&"  Failed: id-6 channel bound to the attested keyset [9.1(6)]"));
        assert!(lines.contains(&"Error: Service verification failed: id-6 … protection stays off."));
        let json = render_line(
            &Action::Status { watch: false },
            &Global {
                json: true,
                non_interactive: false,
                yes: false,
            },
            &value,
        )
        .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), value);
        assert_eq!(value["gateway"]["progress"], "Starting the verifier");
        assert_eq!(value["gateway"]["checks"][0]["status"], "fail");
    }

    #[test]
    fn status_shows_a_failed_verification_without_a_retry_in_progress() {
        for (reconnecting, headline) in [
            (true, "Not protected (verification failed; retrying)"),
            (false, "Not protected (verification failed)"),
        ] {
            let state = AppState {
                status: VerificationStatus::Error,
                reconnecting,
                verification_failed: true,
                error: Some("Service verification failed; protection stays off.".into()),
                ..AppState::default()
            };
            let rendered = status(&serde_json::json!({"gateway": AppStateWire::from(state)}));
            let lines: Vec<&str> = rendered.lines().collect();
            assert_eq!(lines[0], headline);
            assert!(!rendered.contains("Retry:"));
            assert!(!rendered.contains("Progress:"));
            assert!(lines.contains(&"Error: Service verification failed; protection stays off."));
        }
    }

    #[test]
    fn status_keeps_progress_while_verifying_normally() {
        for (reconnecting, headline) in [
            (false, "Verifying"),
            (true, "Reconnecting (requests paused)"),
        ] {
            let state = AppState {
                status: VerificationStatus::Verifying,
                reconnecting,
                progress: Some("Starting the verifier".into()),
                ..AppState::default()
            };
            let rendered = status(&serde_json::json!({"gateway": AppStateWire::from(state)}));
            let lines: Vec<&str> = rendered.lines().collect();
            assert_eq!(lines[0], headline);
            assert!(lines.contains(&"Progress: Starting the verifier"));
            assert!(!rendered.contains("Retry:"));
        }
    }
}
