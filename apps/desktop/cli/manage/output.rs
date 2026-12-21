//! Printing: compact JSON, or a human rendering chosen by the command.

use desktop_core::client::CallError;
use serde_json::Value;

use super::{
    account, Action, Agents, App, Models, Profiles, Service, Settings, Token, Usage, WebUi,
    WebUiPassword,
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
            Profiles::Add { .. } | Profiles::Verify { .. } | Profiles::Edit { .. } => {
                let mut result = format!("Profile verified and saved.\n{}", status(value));
                if value["sessionActive"] != true {
                    result.push_str("\nStart protection with pap start.");
                }
                result
            }
            Profiles::Show { .. } => profile_details(value),
            Profiles::Import { .. } => details(value),
        },
        Action::Agents { command } => match command {
            Agents::Connect { dry_run: true, .. } | Agents::Disconnect { dry_run: true, .. } => {
                details(value)
            }
            _ => agents(value),
        },
        Action::Models {
            command: Models::List { .. },
        } => models_list(&value["models"]),
        Action::Models {
            command: Models::Show { .. },
        } => model_details(value),
        Action::Usage { command } => match command {
            Usage::List { .. } => {
                let mut lines = usage_list(value);
                if let Some(cursor) = value["nextCursor"].as_str() {
                    lines.push_str(&format!("\nNext cursor: {}", safe(cursor)));
                }
                lines
            }
            Usage::Export { .. } => format!("Exported {} usage records.", text(&value["rows"])),
            Usage::Clear => format!("Deleted {} usage records.", text(&value["deleted"])),
            Usage::Show { .. } => usage_details(value),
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
        // Every check counts toward the total, informational notes too, as in the app.
        let notes = count("info");
        lines.push(format!(
            "Checks: {}/{} passed, {} failed, {} skipped, {notes} {}",
            count("pass"),
            checks.len(),
            count("fail"),
            count("skip"),
            if notes == 1 { "note" } else { "notes" }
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
        for check in checks
            .iter()
            .filter(|check| check["status"] == "pass" && check["warning"].is_string())
        {
            lines.push(format!(
                "  Warning: {} {} [{}]: {}",
                text(&check["id"]),
                text(&check["title"]),
                text(&check["section"]),
                text(&check["warning"])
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
            let media = media_usage(
                &usage["imageCount"],
                &usage["audioSeconds"],
                &usage["speechCharacters"],
            );
            if !media.is_empty() {
                lines.push(format!("Media: {}", media.join(" | ")));
            }
            if let Some(cost) = usage["costUsd"].as_f64() {
                lines.push(format!("Reported cost: {} USD", usd_amount(cost)));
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
    let Some(rows) = value["items"].as_array().filter(|rows| !rows.is_empty()) else {
        return "No usage records.".into();
    };
    let mut lines = usage_summary(&value["summary"]);
    lines.push("Id  |  Time  |  Agent  |  Model  |  Usage  |  Cost  |  Result".into());
    lines.extend(rows.iter().map(|row| {
        let model = if row["model"].is_string() {
            &row["model"]
        } else {
            &row["path"]
        };
        let cost = row["costUsd"]
            .as_f64()
            .map_or_else(|| "-".into(), usd_amount);
        format!(
            "{}  |  {}  |  {}  |  {}  |  {}  |  {cost}  |  {}",
            text(&row["id"]),
            local_time(&row["at"], DATE_TIME),
            agent_name(&row["agent"]),
            text(model),
            record_usage(row),
            outcome(row)
        )
    }));
    lines.join("\n")
}

/// The Usage page's summary cards, for the records the filters match.
fn usage_summary(summary: &Value) -> Vec<String> {
    if !summary.is_object() {
        return Vec::new();
    }
    let count = |key: &str| summary[key].as_u64().unwrap_or_default();
    let forwarded = count("requests").saturating_sub(count("blockedLocally"));
    let failed = count("blockedLocally") + count("failedProof");
    let mut requests = vec![
        count("requests").to_string(),
        format!("{failed} failed or rejected"),
    ];
    requests.extend(media_usage(
        &summary["imageCount"],
        &summary["audioSeconds"],
        &summary["speechCharacters"],
    ));
    let protected = if forwarded == 0 {
        "-".into()
    } else {
        format!(
            "{}%",
            (count("protected") * 200 + forwarded) / (forwarded * 2)
        )
    };
    vec![
        format!("Requests: {}", requests.join(" · ")),
        format!(
            "Tokens: {} · {} in · {} out",
            count("inputTokens") + count("outputTokens"),
            count("inputTokens"),
            count("outputTokens")
        ),
        format!(
            "Cost: {} (as reported by the service)",
            summary["costUsd"]
                .as_f64()
                .map_or_else(|| "-".into(), usd_amount)
        ),
        format!(
            "Protected: {protected} · {} of {forwarded} responses",
            count("protected")
        ),
    ]
}

/// The client a usage record names: an agent, or the Local API's own key (the renderer's `agentName`).
fn agent_name(id: &Value) -> String {
    match id.as_str() {
        Some("local-tools") => "Local API".into(),
        Some(id) => desktop_core::agents::Agent::from_id(id)
            .map_or_else(|_| safe(id), |agent| agent.name().into()),
        None => "Unknown client".into(),
    }
}

/// `Dec 9, 2026`, as the app writes a date.
const DATE: &str = "%b %-d, %Y";
/// `Dec 9, 2026 3:04 PM`.
const DATE_TIME: &str = "%b %-d, %Y %-I:%M %p";

/// A Unix timestamp in seconds in the local time zone.
fn local_time(seconds: &Value, format: &str) -> String {
    format_time(seconds, &chrono::Local, format)
}

fn format_time<Tz: chrono::TimeZone>(seconds: &Value, zone: &Tz, format: &str) -> String
where
    Tz::Offset: std::fmt::Display,
{
    seconds
        .as_i64()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map_or_else(
            || "-".into(),
            |time| time.with_timezone(zone).format(format).to_string(),
        )
}

/// The outcome the app shows for a usage record (the renderer's `outcomeOf`).
fn outcome(row: &Value) -> &'static str {
    let success = row["status"]
        .as_u64()
        .is_some_and(|status| (200..300).contains(&status));
    if row["leftDevice"] == false {
        "Blocked locally"
    } else if row["verified"].is_null() && row["responseInterruption"] == "clientCancelled" {
        "Cancelled"
    } else if row["verified"] == false {
        "Verification failed"
    } else if !success {
        "Upstream failed"
    } else if row["verified"] == true {
        "Protected"
    } else if row["receiptId"].is_string() {
        "Receipt not verified"
    } else {
        "Receipt unavailable"
    }
}

/// A record's reported usage in the app's order: billed images, audio or
/// speech characters, then tokens. A media record's zero token counts are left
/// out, as the app does.
fn record_usage(row: &Value) -> String {
    let tokens = (row["inputTokens"].is_u64() || row["outputTokens"].is_u64()).then(|| {
        row["inputTokens"].as_u64().unwrap_or(0) + row["outputTokens"].as_u64().unwrap_or(0)
    });
    let media = media_usage(
        &row["imageCount"],
        &row["audioSeconds"],
        &row["speechCharacters"],
    );
    let mut parts = media;
    if let Some(tokens) = tokens.filter(|tokens| *tokens > 0 || parts.is_empty()) {
        parts.push(format!("{tokens} tokens"));
    }
    if parts.is_empty() {
        "-".into()
    } else {
        parts.join(" · ")
    }
}

/// Non-zero billed images, audio, or speech characters.
fn media_usage(images: &Value, seconds: &Value, characters: &Value) -> Vec<String> {
    let mut parts = Vec::new();
    match images.as_u64() {
        Some(1) => parts.push("1 image".into()),
        Some(images) if images > 0 => parts.push(format!("{images} images")),
        _ => {}
    }
    if let Some(seconds) = seconds.as_u64().filter(|seconds| *seconds > 0) {
        parts.push(format!("{} audio", audio_duration(seconds)));
    }
    if let Some(characters) = characters.as_u64().filter(|characters| *characters > 0) {
        parts.push(format!("{characters} characters"));
    }
    parts
}

/// A billed audio duration such as `45s`, `2m 05s` or `1h 02m 05s`, as the
/// RedPill web usage table writes it.
fn audio_duration(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m {seconds:02}s"),
        _ => format!("{hours}h {minutes:02}m {seconds:02}s"),
    }
}

fn models_list(value: &Value) -> String {
    let Some(rows) = value.as_array().filter(|rows| !rows.is_empty()) else {
        return "No models.".into();
    };
    let mut lines = vec!["Id  |  Name  |  Kind  |  Price".into()];
    lines.extend(rows.iter().map(|row| {
        let lifecycle = match model_lifecycle(row) {
            Some((true, _)) => " (Deprecated)".into(),
            Some((false, date)) => format!(" (Deprecating {date})"),
            None => String::new(),
        };
        // The name carries `[TEE]`; Uncensored follows it the same way.
        let uncensored = if row["uncensored"] == true {
            " [Uncensored]"
        } else {
            ""
        };
        format!(
            "{}  |  {}{uncensored}{lifecycle}  |  {}  |  {}",
            text(&row["id"]),
            text(&row["name"]),
            kind_label(&row["kind"]),
            model_price(row)
        )
    }));
    lines.join("\n")
}

/// The Models page's details dialog.
fn model_details(model: &Value) -> String {
    let mut name = text(&model["name"]);
    // The service marks TEE models in the name; the kind line says it once.
    if model["isTee"] == true {
        name = name.trim_end_matches(" [TEE]").into();
    }
    let mut kind = kind_label(&model["kind"]);
    if model["isTee"] == true {
        kind.push_str(" · TEE");
    }
    if model["uncensored"] == true {
        kind.push_str(" · Uncensored");
    }
    let mut lines = vec![name, kind];
    if let Some(description) = model["description"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        lines.push(safe(description));
    }
    lines.push(format!("Id: {}", text(&model["id"])));
    if let Some((deprecated, date)) = model_lifecycle(model) {
        let status = if deprecated {
            "Deprecated"
        } else {
            "Will be deprecated"
        };
        lines.push(format!("Deprecation: {status} on {date}"));
    }
    let labels = |key: &str| {
        model[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(catalog_label)
            .collect::<Vec<_>>()
            .join(", ")
    };
    // Image and transcription models take a prompt or a file, so they have no context window.
    let context = !matches!(model["kind"].as_str(), Some("image" | "transcription"));
    let output = kind_rates(model).contains(&"out");
    let tokens = |key: &str, shown: bool| {
        model[key]
            .as_u64()
            .filter(|count| context && shown && *count > 0)
            .map(|count| format!("{count} tokens"))
            .unwrap_or_default()
    };
    for (label, value) in [
        ("Inputs", labels("inputModalities")),
        ("Outputs", labels("outputModalities")),
        ("Context", tokens("contextLength", true)),
        ("Max output", tokens("maxOutputLength", output)),
        ("Capabilities", labels("capabilities")),
    ] {
        if !value.is_empty() {
            lines.push(format!("{label}: {value}"));
        }
    }
    let prices = model_prices(model);
    if prices.is_empty() {
        lines.push("Price: Not listed".into());
    } else {
        lines.push("Price:".into());
        lines.extend(
            prices
                .into_iter()
                .map(|(label, price)| format!("  {label}: {price}")),
        );
    }
    lines.join("\n")
}

/// The app's label for a model kind; an unknown kind as the catalog names it.
fn kind_label(kind: &Value) -> String {
    match kind.as_str() {
        Some("chat") => "Text".into(),
        Some("embeddings") => "Embeddings".into(),
        Some("decisions") => "Decisions".into(),
        Some("image") => "Images".into(),
        Some("transcription") => "Transcription".into(),
        Some("speech") => "Speech".into(),
        Some("rerank") => "Rerank".into(),
        _ => text(kind),
    }
}

/// A catalog feature or modality as a label: `tools` is "Tool use", `image` is "Image".
fn catalog_label(value: &str) -> String {
    let label = match value {
        "tools" => "Tool use".into(),
        "structured_outputs" => "Structured outputs".into(),
        "json_mode" => "JSON mode".into(),
        "logprobs" => "Log probabilities".into(),
        _ => safe(value).replace('_', " "),
    };
    let mut chars = label.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Whether the service has retired the model (`true`) or will, with the date
/// (the renderer's `modelLifecycle`). The deprecation date is a calendar date
/// at UTC midnight, so it is written in UTC: local time would show the day
/// before west of Greenwich.
fn model_lifecycle(model: &Value) -> Option<(bool, String)> {
    let date = model["deprecationDate"].as_u64().filter(|date| *date > 0)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((
        date <= now,
        format_time(&model["deprecationDate"], &chrono::Utc, DATE),
    ))
}

/// A token-priced model's per-million rates, with its long and short labels.
/// Cache rates only when the service charges one, as on the RedPill web.
/// The token rates the Models page's table for the model's kind shows:
/// embeddings and rerank models return no output tokens.
fn kind_rates(model: &Value) -> &'static [&'static str] {
    match model["kind"].as_str() {
        Some("embeddings" | "rerank") => &["in"],
        Some("decisions") => &["in", "out"],
        _ => &["in", "out", "cache read", "cache write"],
    }
}

/// The model's token prices among its kind's rates.
fn token_prices(model: &Value) -> Vec<(&'static str, &'static str, f64)> {
    [
        ("Input", "in", "inputPricePerMillion", false),
        ("Output", "out", "outputPricePerMillion", false),
        ("Cache read", "cache read", "cacheReadPricePerMillion", true),
        (
            "Cache write",
            "cache write",
            "cacheWritePricePerMillion",
            true,
        ),
    ]
    .into_iter()
    .filter(|(_, short, _, _)| kind_rates(model).contains(short))
    .filter_map(|(label, short, key, cache)| {
        let price = model[key].as_f64().filter(|price| !cache || *price > 0.0)?;
        Some((label, short, price))
    })
    .collect()
}

/// A model billed per image, minute of audio or speech character: its label and price.
fn unit_price(model: &Value) -> Option<(&'static str, Option<String>)> {
    let price = |key: &str| model[key].as_f64();
    Some(match model["kind"].as_str()? {
        "image" => (
            "Image",
            price("imagePrice").map(|price| format!("{} / image", usd(price))),
        ),
        "transcription" => (
            "Audio",
            price("audioPricePerSecond").map(|price| format!("{} / min", usd(price * 60.0))),
        ),
        "speech" => (
            "Speech",
            price("speechPricePerCharacter")
                .map(|price| format!("{} / 1M characters", usd(price * 1_000_000.0))),
        ),
        _ => return None,
    })
}

/// Every price that applies to the model's kind, labelled (the renderer's `modelPrices`).
fn model_prices(model: &Value) -> Vec<(&'static str, String)> {
    if let Some((label, price)) = unit_price(model) {
        return price.map(|price| (label, price)).into_iter().collect();
    }
    token_prices(model)
        .into_iter()
        .map(|(label, _, price)| (label, format!("{} / 1M tokens", usd(price))))
        .collect()
}

/// A model's price in its kind's unit, with the rates the Models page's
/// table for its kind shows.
fn model_price(row: &Value) -> String {
    if let Some((_, price)) = unit_price(row) {
        return price.unwrap_or_else(|| "-".into());
    }
    let parts: Vec<String> = token_prices(row)
        .into_iter()
        .map(|(_, short, price)| format!("{} {short}", usd(price)))
        .collect();
    if parts.is_empty() {
        "-".into()
    } else {
        format!("{} / 1M tokens", parts.join(" · "))
    }
}

/// US dollars as the app's `currency` writes them in English: grouped, exact
/// to six decimals and at least two, `$1,234.50`, `$0.006`, `-$1.50`. Like
/// `Intl.NumberFormat`, it rounds the shortest decimal form of the value half
/// away from zero, so `5e-7` is `$0.000001`.
fn usd(value: f64) -> String {
    usd_rounded(value, 6)
}

/// A balance or a total as the app's `formatMoney` writes it: cents from $1
/// up, `$14,022.58`, and below $1 up to four significant digits but never
/// fewer than two decimals, `$0.2146`, `$0.000123`, `$0.50`.
fn usd_amount(value: f64) -> String {
    let text = value.abs().to_string();
    let places = match text.strip_prefix("0.") {
        Some(fraction) => fraction.len() - fraction.trim_start_matches('0').len() + 4,
        None => 2,
    };
    usd_rounded(value, places)
}

/// US dollars rounded to `places` decimals, grouped, with trailing zeros past
/// the second decimal dropped.
fn usd_rounded(value: f64, places: usize) -> String {
    let text = value.abs().to_string();
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let kept = &fraction[..fraction.len().min(places)];
    let mut digits = format!("{whole}{kept:0<places$}").into_bytes();
    if fraction
        .as_bytes()
        .get(places)
        .is_some_and(|digit| *digit >= b'5')
    {
        let carry = digits.iter_mut().rev().all(|digit| {
            let nine = *digit == b'9';
            *digit = if nine { b'0' } else { *digit + 1 };
            nine
        });
        if carry {
            digits.insert(0, b'1');
        }
    }
    let (whole, fraction) = digits.split_at(digits.len() - places);
    let mut grouped = String::new();
    for (index, digit) in whole.iter().enumerate() {
        if index > 0 && (whole.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(char::from(*digit));
    }
    let fraction = String::from_utf8_lossy(fraction);
    let sign = if value.is_sign_negative() { "-" } else { "" };
    format!("{sign}${grouped}.{:0<2}", fraction.trim_end_matches('0'))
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

fn profile_details(value: &Value) -> String {
    let mut profile = value.clone();
    let mut account = serde_json::Map::new();
    if let Some(fields) = profile.as_object_mut() {
        for key in [
            "balanceUsd",
            "grantedUsd",
            "subscriptionInactive",
            "planName",
            "usedPercent",
            "resetsAt",
        ] {
            if let Some(field) = fields.remove(key) {
                account.insert(key.into(), field);
            }
        }
    }
    if profile["verifiedAt"].is_u64() {
        profile["verifiedAt"] = Value::String(local_time(&profile["verifiedAt"], DATE_TIME));
    }
    let mut lines = vec![details(&profile)];
    lines.extend(account_lines(&Value::Object(account)));
    lines.join("\n")
}

/// The account balance and subscription usage the app shows beside a profile.
fn account_lines(account: &Value) -> Vec<String> {
    let amount = |key: &str| account[key].as_str()?.parse::<f64>().ok();
    let mut lines = Vec::new();
    if let Some(balance) = amount("balanceUsd") {
        let promo = amount("grantedUsd")
            .filter(|granted| *granted > 0.0)
            .map(|granted| format!(" ({} promo credits)", usd_amount(granted)))
            .unwrap_or_default();
        lines.push(format!("Balance: {}{promo}", usd_amount(balance)));
    }
    let used = account["usedPercent"]
        .as_u64()
        .and_then(|used| u8::try_from(used).ok());
    let subscription = if account["subscriptionInactive"] == true {
        "Subscription inactive".into()
    } else if let Some(used) = used {
        account::weekly_usage_line(account["planName"].as_str(), used)
    } else {
        return lines;
    };
    lines.push(subscription);
    if let Some(reset) = account["resetsAt"].as_str() {
        lines.push(format!("Resets at {}.", safe(reset)));
    }
    lines
}

/// The Usage page's request receipt dialog.
fn usage_details(row: &Value) -> String {
    let forwarded = row["leftDevice"] != false;
    let cancelled = outcome(row) == "Cancelled";
    let receipt_verified = forwarded && row["verified"] == true && row["receiptId"].is_string();
    let status = row["status"].as_u64().unwrap_or_default();
    let (verdict, explanation) = if cancelled {
        let title = if status == 0 {
            "Request cancelled"
        } else {
            "Response stream cancelled"
        };
        (title, text(&row["detail"]))
    } else if !forwarded {
        (
            "Request kept on this device",
            "Nothing was sent to the provider. No remote receipt is needed.".into(),
        )
    } else if receipt_verified {
        (
            "Signed receipt verified",
            "The signed receipt matches the request and response bytes recorded by the verifier."
                .into(),
        )
    } else if row["verified"] == false {
        ("Receipt verification failed", "Receipt audit failed. Content may already have reached the client and cannot be retracted. See the recorded reason below.".into())
    } else {
        (
            "No verified receipt",
            "No successful verification result is recorded for this request.".into(),
        )
    };
    let mut lines = vec![
        format!("Time: {}", local_time(&row["at"], DATE_TIME)),
        format!("Verdict: {verdict}"),
    ];
    if !explanation.is_empty() && explanation != "-" {
        lines.push(format!("  {explanation}"));
    }
    lines.push(format!(
        "Request: {} {} {}",
        agent_name(&row["agent"]),
        text(&row["method"]),
        text(&row["path"])
    ));
    if row["model"].is_string() {
        lines.push(format!("Model: {}", text(&row["model"])));
    }
    let failed = forwarded && status != 0 && !(200..300).contains(&status);
    lines.push(if failed {
        format!("Outcome: {} (HTTP {status})", outcome(row))
    } else {
        format!("Outcome: {}", outcome(row))
    });
    let delivery_unconfirmed = forwarded
        && row["verified"] != false
        && !row["receiptId"].is_string()
        && matches!(status, 0 | 502 | 504);
    lines.push(format!(
        "Network: {}",
        if !forwarded {
            "Blocked locally; request content did not leave this device."
        } else if delivery_unconfirmed {
            "The request entered upstream delivery; whether the service received it could not be confirmed."
        } else {
            "Forwarded to the attested service."
        }
    ));
    lines.push("Usage:".into());
    let count = |label: &str, key: &str| {
        row[key]
            .is_u64()
            .then(|| format!("  {label}: {}", row[key]))
    };
    lines.extend(count("Images", "imageCount"));
    if let Some(seconds) = row["audioSeconds"].as_u64() {
        lines.push(format!("  Audio: {}", audio_duration(seconds)));
    }
    lines.extend(count("Characters", "speechCharacters"));
    // A media request's zero token counts are left out, as on the RedPill web.
    let media = !media_usage(
        &row["imageCount"],
        &row["audioSeconds"],
        &row["speechCharacters"],
    )
    .is_empty();
    let tokens = row["inputTokens"].as_u64().unwrap_or_default()
        + row["outputTokens"].as_u64().unwrap_or_default();
    if !media || tokens > 0 {
        let missing = if !forwarded || row["path"] == "/v1/messages/count_tokens" {
            "Not applicable"
        } else {
            "Unavailable"
        };
        for (label, key) in [
            ("Input tokens", "inputTokens"),
            ("Output tokens", "outputTokens"),
        ] {
            let value = row[key]
                .as_u64()
                .map_or_else(|| missing.into(), |count| count.to_string());
            lines.push(format!("  {label}: {value}"));
        }
    }
    lines.extend(count("Cache read", "cacheReadTokens"));
    lines.extend(count("Cache write", "cacheWriteTokens"));
    if let Some(cost) = row["costUsd"].as_f64() {
        lines.push(format!("  Cost: {}", usd(cost)));
    }
    if row["receiptId"].is_string() {
        lines.push(format!("Receipt ID: {}", text(&row["receiptId"])));
    }
    let notes: Vec<&str> = [
        (row["streamed"] == true).then_some("Streamed response."),
        (row["localPolicyApplied"] == true).then_some(
            "The verifier applied its routing policy before sending; the receipt binds those bytes.",
        ),
        (row["rewritten"] == true)
            .then_some("The service rewrote the request before inference; the receipt records it."),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !notes.is_empty() {
        lines.push(format!("Notes: {}", notes.join(" ")));
    }
    if let Some(detail) = row["detail"]
        .as_str()
        .filter(|detail| !cancelled && !detail.is_empty())
    {
        // A billing or rate-limit refusal reads as the service's own message.
        if forwarded && matches!(status, 402 | 403 | 429) {
            lines.push(safe(detail));
        } else {
            lines.push(format!("Verification details: {}", safe(detail)));
        }
    }
    lines.join("\n")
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
    fn profile_details_renders_the_account_balance_and_omits_unavailable_usage() {
        let value = serde_json::json!({
            "id": "work",
            "name": "Work",
            "provider": "redpill",
            "balanceUsd": "12.5",
            "grantedUsd": "5.0000",
            "subscriptionInactive": false,
            "usedPercent": 20,
            "planName": "Pro",
            "resetsAt": "2026-12-07T08:00:00.000Z"
        });
        assert_eq!(
            profile_details(&value),
            "Id: work\nName: Work\nProvider: redpill\nBalance: $12.50 ($5.00 promo credits)\n\
             Pro · Weekly subscription usage · 20% used\nResets at 2026-12-07T08:00:00.000Z."
        );
        let inactive = serde_json::json!({
            "id": "work", "balanceUsd": null, "grantedUsd": null, "subscriptionInactive": true,
            "usedPercent": null, "planName": null, "resetsAt": null
        });
        assert_eq!(
            profile_details(&inactive),
            "Id: work\nSubscription inactive"
        );
        // A local time, in whatever zone the test runs in, not Unix seconds.
        let verified =
            profile_details(&serde_json::json!({"id": "work", "verifiedAt": 1_795_132_800}));
        let verified = verified.lines().nth(1).unwrap();
        assert!(
            verified.starts_with("Verified at: Nov 19, 2026 ")
                || verified.starts_with("Verified at: Nov 20, 2026 "),
            "{verified}"
        );
        assert_eq!(
            profile_details(&serde_json::json!({"id": "work", "provider": "redpill"})),
            "Id: work\nProvider: redpill"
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
            warning: None,
        });
        for (id, status, warning) in [
            ("id-1", "pass", Some("TCB status is OutOfDate")),
            ("id-9", "info", None),
        ] {
            state.checks.push(VerificationCheck {
                id: id.into(),
                section: "9.1".into(),
                title: "check".into(),
                status: status.into(),
                detail: String::new(),
                warning: warning.map(Into::into),
            });
        }
        let value = serde_json::json!({"gateway": AppStateWire::from(state)});
        let rendered = status(&value);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines[0], "Not protected (verification failed; retrying)");
        assert!(lines.contains(&"Retry: verifying again (attempt in progress)"));
        assert!(!rendered.contains("Progress:"));
        assert!(lines.contains(&"Checks: 1/3 passed, 1 failed, 0 skipped, 1 note"));
        assert!(lines.contains(&"  Warning: id-1 check [9.1]: TCB status is OutOfDate"));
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

    #[test]
    fn cancelled_before_headers_has_no_http_status_or_confirmed_delivery() {
        let details = usage_details(&serde_json::json!({
            "status": 0, "leftDevice": true, "verified": null, "responseInterruption": "clientCancelled"
        }));
        assert!(details.contains("Outcome: Cancelled\n"));
        assert!(details.contains("whether the service received it could not be confirmed"));
    }

    #[test]
    fn usage_list_shows_the_summary_and_the_app_columns() {
        let page = serde_json::json!({
            "summary": {"requests": 5, "inputTokens": 1200, "outputTokens": 34, "imageCount": 2,
                        "audioSeconds": 65, "speechCharacters": 0, "costUsd": 0.09251234,
                        "protected": 1, "blockedLocally": 1, "failedProof": 0},
            "items": [
                {"id": "a", "agent": "codex", "model": "chat", "status": 200, "leftDevice": true,
                 "verified": true, "receiptId": "r", "inputTokens": 1200, "outputTokens": 34, "costUsd": 1.2345678},
                {"id": "b", "agent": "local-tools", "model": "image", "status": 200, "leftDevice": true,
                 "verified": null, "receiptId": "r", "inputTokens": 10, "outputTokens": 0, "imageCount": 2, "costUsd": 0.08},
                {"id": "c", "agent": "future-agent", "path": "/v1/audio/transcriptions", "status": 200, "leftDevice": true,
                 "verified": null, "receiptId": "r", "responseInterruption": "clientCancelled", "audioSeconds": 65},
                {"id": "d", "model": "chat", "status": 502, "leftDevice": true, "verified": null},
                {"id": "e", "model": "chat", "status": 0, "leftDevice": false, "verified": null}
            ]
        });
        assert_eq!(
            usage_list(&page),
            "Requests: 5 · 1 failed or rejected · 2 images · 1m 05s audio\n\
             Tokens: 1234 · 1200 in · 34 out\n\
             Cost: $0.09251 (as reported by the service)\n\
             Protected: 25% · 1 of 4 responses\n\
             Id  |  Time  |  Agent  |  Model  |  Usage  |  Cost  |  Result\n\
             a  |  -  |  Codex  |  chat  |  1234 tokens  |  $1.23  |  Protected\n\
             b  |  -  |  Local API  |  image  |  2 images · 10 tokens  |  $0.08  |  Receipt not verified\n\
             c  |  -  |  future-agent  |  /v1/audio/transcriptions  |  1m 05s audio  |  -  |  Cancelled\n\
             d  |  -  |  Unknown client  |  chat  |  -  |  -  |  Upstream failed\n\
             e  |  -  |  Unknown client  |  chat  |  -  |  -  |  Blocked locally"
        );
        assert_eq!(audio_duration(3725), "1h 02m 05s");
        assert_eq!(audio_duration(45), "45s");
        let at = serde_json::json!(1_765_294_440);
        assert_eq!(
            format_time(&at, &chrono::Utc, DATE_TIME),
            "Dec 9, 2025 3:34 PM"
        );
        assert_eq!(format_time(&at, &chrono::Utc, DATE), "Dec 9, 2025");
    }

    #[test]
    fn usage_show_mirrors_the_receipt_dialog() {
        let record = serde_json::json!({
            "id": "a", "agent": "claude-code", "method": "POST", "path": "/v1/images/generations",
            "model": "image", "status": 502, "streamed": true, "leftDevice": true, "verified": null,
            "imageCount": 2, "inputTokens": 0, "outputTokens": 0, "detail": "upstream timed out"
        });
        assert_eq!(
            usage_details(&record),
            "Time: -\n\
             Verdict: No verified receipt\n  \
             No successful verification result is recorded for this request.\n\
             Request: Claude Code POST /v1/images/generations\n\
             Model: image\n\
             Outcome: Upstream failed (HTTP 502)\n\
             Network: The request entered upstream delivery; whether the service received it could not be confirmed.\n\
             Usage:\n  \
             Images: 2\n\
             Notes: Streamed response.\n\
             Verification details: upstream timed out"
        );
        let record = serde_json::json!({
            "id": "b", "agent": "codex", "method": "POST", "path": "/v1/chat/completions",
            "status": 200, "streamed": false, "leftDevice": true, "verified": true, "receiptId": "rcpt",
            "inputTokens": 1200, "cacheReadTokens": 1000, "costUsd": 0.0125, "detail": ""
        });
        assert_eq!(
            usage_details(&record),
            "Time: -\n\
             Verdict: Signed receipt verified\n  \
             The signed receipt matches the request and response bytes recorded by the verifier.\n\
             Request: Codex POST /v1/chat/completions\n\
             Outcome: Protected\n\
             Network: Forwarded to the attested service.\n\
             Usage:\n  \
             Input tokens: 1200\n  \
             Output tokens: Unavailable\n  \
             Cache read: 1000\n  \
             Cost: $0.0125\n\
             Receipt ID: rcpt"
        );
    }

    #[test]
    fn models_list_labels_each_kind_and_prices_it_as_the_app_does() {
        let models = serde_json::json!([
            {"id": "c", "name": "Chat", "kind": "chat", "inputPricePerMillion": 0.4, "outputPricePerMillion": 1.6, "cacheReadPricePerMillion": 0.1, "cacheWritePricePerMillion": 0.0, "deprecationDate": 1},
            {"id": "e", "name": "Embed", "kind": "embeddings", "inputPricePerMillion": 0.02, "outputPricePerMillion": 0.0},
            {"id": "i", "name": "Image", "kind": "image", "imagePrice": 0.04, "inputPricePerMillion": 5.0},
            {"id": "t", "name": "Audio", "kind": "transcription", "audioPricePerSecond": 0.0001},
            {"id": "d", "name": "Decide", "kind": "decisions", "uncensored": true}
        ]);
        assert_eq!(
            models_list(&models),
            "Id  |  Name  |  Kind  |  Price\n\
             c  |  Chat (Deprecated)  |  Text  |  $0.40 in · $1.60 out · $0.10 cache read / 1M tokens\n\
             e  |  Embed  |  Embeddings  |  $0.02 in / 1M tokens\n\
             i  |  Image  |  Images  |  $0.04 / image\n\
             t  |  Audio  |  Transcription  |  $0.006 / min\n\
             d  |  Decide [Uncensored]  |  Decisions  |  -"
        );
    }

    #[test]
    fn a_deprecation_date_is_the_calendar_date_in_utc() {
        let model = serde_json::json!({"deprecationDate": 1_795_132_800});
        let (deprecated, date) = model_lifecycle(&model).unwrap();
        assert!(deprecated);
        assert_eq!(date, "Nov 20, 2026");
    }

    #[test]
    fn usd_matches_the_app_currency_format() {
        for (value, expected) in [
            (0.0, "$0.00"),
            (0.4, "$0.40"),
            (0.0125, "$0.0125"),
            (0.000035, "$0.000035"),
            (5e-7, "$0.000001"),
            (4e-7, "$0.00"),
            (0.9999995, "$1.00"),
            (999.9999995, "$1,000.00"),
            (1234.5, "$1,234.50"),
            (1234567.0, "$1,234,567.00"),
            (-1.5, "-$1.50"),
        ] {
            assert_eq!(usd(value), expected, "{value}");
        }
    }

    #[test]
    fn usd_amount_matches_the_app_money_format() {
        for (value, expected) in [
            (14022.579542, "$14,022.58"),
            (1.23456, "$1.23"),
            (0.2146123, "$0.2146"),
            (0.000123, "$0.000123"),
            (0.0125, "$0.0125"),
            (0.999, "$0.999"),
            (0.99996, "$1.00"),
            (0.5, "$0.50"),
            (0.05, "$0.05"),
            (0.0, "$0.00"),
            (-0.2146123, "-$0.2146"),
            (-1234.5, "-$1,234.50"),
        ] {
            assert_eq!(usd_amount(value), expected, "{value}");
        }
    }

    #[test]
    fn models_show_mirrors_the_details_dialog() {
        let model = serde_json::json!({
            "id": "q", "name": "Qwen [TEE]", "kind": "chat", "isTee": true, "uncensored": true, "description": "A model.",
            "contextLength": 131072, "maxOutputLength": 8192, "inputModalities": ["text", "image"],
            "outputModalities": ["text"], "capabilities": ["tools", "structured_outputs"],
            "inputPricePerMillion": 0.4, "outputPricePerMillion": 1.6, "cacheReadPricePerMillion": 0.0
        });
        assert_eq!(
            model_details(&model),
            "Qwen\nText · TEE · Uncensored\nA model.\nId: q\nInputs: Text, Image\nOutputs: Text\n\
             Context: 131072 tokens\nMax output: 8192 tokens\nCapabilities: Tool use, Structured outputs\n\
             Price:\n  Input: $0.40 / 1M tokens\n  Output: $1.60 / 1M tokens"
        );
        let model = serde_json::json!({
            "id": "w", "name": "Whisper", "kind": "transcription", "contextLength": 448,
            "inputModalities": [], "outputModalities": [], "capabilities": []
        });
        assert_eq!(
            model_details(&model),
            "Whisper\nTranscription\nId: w\nPrice: Not listed"
        );
        // Embeddings return no output tokens, as the kind's table shows.
        let model = serde_json::json!({
            "id": "e", "name": "Embed", "kind": "embeddings", "contextLength": 32768,
            "maxOutputLength": 32768, "inputModalities": [], "outputModalities": [], "capabilities": [],
            "inputPricePerMillion": 0.01, "outputPricePerMillion": 0.0
        });
        assert_eq!(
            model_details(&model),
            "Embed\nEmbeddings\nId: e\nContext: 32768 tokens\nPrice:\n  Input: $0.01 / 1M tokens"
        );
    }
}
