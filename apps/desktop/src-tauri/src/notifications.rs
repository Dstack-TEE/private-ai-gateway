pub(crate) mod permission;
use desktop_core::{
    agents::Agent,
    client::{CallError, Client},
    config::NotificationPreferences,
    contracts::{
        AppState, NotificationPermission, NotificationPermissionStatus, VerificationStatus,
    },
    protocol::rpc,
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

/// Asks for the system permission once protection first runs, however it
/// started, since the alerts report its problems, rather than at launch (HIG
/// Notifications: request permission in context). It asks only while notifications are on
/// and the user has not decided yet; where the system has no prompt, it
/// never opens anything.
pub fn request_permission_in_context(app: &AppHandle) {
    if !crate::distribution::CAPABILITIES.notifications {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let client = app.state::<Arc<Client>>().inner().clone();
        let Ok(settings) = desktop_core::ui_api::call(&client, rpc::Settings).await else {
            return;
        };
        if settings.notifications.enabled
            && permission::query(&app).await.permission == NotificationPermission::NotDetermined
        {
            if let Err(error) = permission::request(&app).await {
                tracing::warn!("Cannot request notification permission: {error}");
            }
        }
    });
}

#[tauri::command]
pub async fn request_notification_permission(
    app: AppHandle,
) -> Result<NotificationPermissionStatus, CallError> {
    permission::request(&app).await?;
    Ok(permission::query(&app).await)
}

#[tauri::command]
pub fn open_notification_settings(app: AppHandle) -> Result<(), CallError> {
    use tauri_plugin_opener::OpenerExt;
    let url = if cfg!(target_os = "macos") {
        "x-apple.systempreferences:com.apple.Notifications-Settings.extension"
    } else if cfg!(target_os = "windows") {
        "ms-settings:notifications"
    } else {
        return Err("Open Notifications in your desktop environment's settings.".into());
    };
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|_| "Could not open system notification settings".into())
}

/// Announces that `version` is ready to install, as the other alerts are:
/// while the app is in the background and notifications are on. Returns
/// whether it was shown. A desktop notification cannot start the
/// installation, so it names the tray's Restart to Update.
pub fn show_update_ready(app: &AppHandle, version: &str) -> bool {
    let enabled = app
        .state::<Mutex<NotificationPreferences>>()
        .lock()
        .is_ok_and(|preferences| preferences.enabled);
    if !enabled || !in_background(app) {
        return false;
    }
    let menu = if cfg!(target_os = "macos") {
        "menu bar"
    } else {
        "tray"
    };
    let body = format!(
        "Version {version} is ready to install. Choose Restart to Update in the {menu} menu or in Settings."
    );
    match app
        .notification()
        .builder()
        .title("Update ready")
        .body(body)
        .show()
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!("Cannot submit the update notification: {error}");
            false
        }
    }
}

/// Whether no window of the app has focus.
fn in_background(app: &AppHandle) -> bool {
    !app.webview_windows()
        .values()
        .any(|window| window.is_focused().unwrap_or(true))
}

#[derive(Default)]
pub struct Observer {
    faults: [bool; 2],
    /// The session and its failed proof count last seen; `None` until a
    /// backend answers, since the count it starts with is history, not news.
    proof: Option<(Option<String>, u64)>,
    last_alert: [Option<Instant>; 3],
}

impl Observer {
    fn next(
        &mut self,
        state: &AppState,
        background: bool,
        config: NotificationPreferences,
        now: Instant,
    ) -> Vec<(&'static str, String)> {
        let faults = [
            !state.reconnecting
                && (state.status == VerificationStatus::Error || state.error.is_some()),
            state.endpoint_error.is_some(),
        ];
        let failed_proof = state.session_usage.failed_proof;
        let proof = match &self.proof {
            Some((session, seen)) if *session == state.session_id => failed_proof > *seen,
            Some(_) => failed_proof > 0,
            None => false,
        };
        let changed = [
            faults[0] && !self.faults[0],
            faults[1] && !self.faults[1],
            proof,
        ];
        self.faults = faults;
        let answered = state.backend_instance.is_some() && state.backend_connected != Some(false);
        if self.proof.is_some() || answered {
            self.proof = Some((state.session_id.clone(), failed_proof));
        }
        let allowed = [config.gateway, config.local_api, config.verification];
        // A stopped service is why its Local API is down: lead with it, as
        // the window does.
        let service_stopped = state.backend_connected == Some(false);
        let titles = [
            "Protection needs attention",
            if service_stopped {
                "Background service stopped"
            } else {
                "Local API unavailable"
            },
            "Response verification failed",
        ];
        let mut result = Vec::new();
        for index in 0..3 {
            if background
                && config.enabled
                && allowed[index]
                && changed[index]
                && self.last_alert[index]
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(60))
            {
                self.last_alert[index] = Some(now);
                result.push((titles[index], body(index, state)));
            }
        }
        result
    }
    pub fn update(&mut self, app: &AppHandle, state: &AppState) {
        let background = in_background(app);
        let preferences = app.state::<Mutex<NotificationPreferences>>();
        let Ok(config) = preferences.lock().map(|config| *config) else {
            return;
        };
        for (title, body) in self.next(state, background, config, Instant::now()) {
            // On Linux the plugin sends from a spawned task, so a delivery
            // failure there never reaches this result.
            if let Err(error) = app.notification().builder().title(title).body(body).show() {
                tracing::warn!("Cannot submit notification: {error}");
            }
        }
    }
}

/// What happened (HIG Notifications): for protection, the cause the window
/// shows, cut to one short line; otherwise where to look, without a
/// response's error text, which may hold private details. A desktop
/// notification cannot open the page itself: the notification plugin ignores
/// actions on desktop.
fn body(category: usize, state: &AppState) -> String {
    const MAX_CHARS: usize = 160;
    match category {
        0 => match state.error.as_deref().and_then(|error| error.lines().next()) {
            Some(cause) if cause.chars().count() > MAX_CHARS => {
                format!("{}…", cause.chars().take(MAX_CHARS - 1).collect::<String>())
            }
            Some(cause) => cause.to_owned(),
            None => state.protection().title,
        },
        1 if state.backend_connected == Some(false) => format!(
            "Agents cannot reach the Local API on port {} until it starts again. Open {} to start it.",
            state.local_api.port,
            desktop_core::brand::PRODUCT_NAME
        ),
        1 => format!(
            "Agents cannot reach the Local API on port {}. Open Settings > Local API to review the listener.",
            state.local_api.port
        ),
        _ => {
            let agent = state
                .activity
                .iter()
                .find(|activity| activity.verified == Some(false))
                .and_then(|activity| Agent::from_id(activity.agent.as_deref()?).ok());
            match agent {
                Some(agent) => format!(
                    "A response to {} failed receipt verification. Open Usage to see its receipt.",
                    agent.name()
                ),
                None => "A response failed receipt verification. Open Usage to see its receipt.".into(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn categories_deduplicate_and_respect_foreground_and_master_switch() {
        let mut state = AppState {
            backend_instance: Some("first".into()),
            ..AppState::default()
        };
        let mut observer = Observer::default();
        let now = Instant::now();
        let config = NotificationPreferences {
            gateway: false,
            ..Default::default()
        };
        state.status = VerificationStatus::Error;
        assert!(observer.next(&state, true, config, now).is_empty());
        state.endpoint_error = Some("private detail".into());
        assert_eq!(observer.next(&state, true, config, now).len(), 1);
        assert!(observer
            .next(&state, true, config, now + Duration::from_secs(120))
            .is_empty());
        state.session_usage.failed_proof = 1;
        assert!(observer.next(&state, false, config, now).is_empty());
        assert!(observer.next(&state, true, config, now).is_empty());
        state.session_usage.failed_proof = 2;
        assert!(observer
            .next(
                &state,
                true,
                NotificationPreferences {
                    enabled: false,
                    ..config
                },
                now
            )
            .is_empty());
        state.session_usage.failed_proof = 3;
        assert_eq!(observer.next(&state, true, config, now).len(), 1);
        state.session_usage.failed_proof = 4;
        assert!(observer.next(&state, true, config, now).is_empty());
    }

    #[test]
    fn a_verification_alert_names_the_agent_without_error_text() {
        let failed = serde_json::from_value(serde_json::json!({
            "id": "r1", "sessionId": "s1", "method": "POST", "path": "/v1/chat/completions",
            "status": 200, "streamed": false, "verified": false, "detail": "private detail",
            "at": 0, "agent": "codex", "leftDevice": true,
        }))
        .unwrap();
        let state = AppState {
            activity: vec![failed],
            ..AppState::default()
        };
        let text = body(2, &state);
        assert!(
            text.contains("Codex") && !text.contains("private detail"),
            "{text}"
        );
    }

    #[test]
    fn a_protection_alert_says_the_cause_in_one_short_line() {
        let state = AppState {
            error: Some(format!("{}\nsecond line", "x".repeat(200))),
            ..AppState::default()
        };
        let text = body(0, &state);
        assert_eq!(text.chars().count(), 160, "{text}");
        assert!(text.ends_with('…') && !text.contains("second line"));
    }

    #[test]
    fn a_stopped_service_alert_names_the_service_not_the_listener() {
        let mut observer = Observer::default();
        let mut state = AppState::default();
        state.disconnect("connection refused".into());
        let alerts = observer.next(
            &state,
            true,
            NotificationPreferences::default(),
            Instant::now(),
        );
        let (title, body) = alerts
            .iter()
            .find(|(title, _)| *title != "Protection needs attention")
            .unwrap();
        assert_eq!(*title, "Background service stopped");
        assert!(!body.contains("Settings > Local API"), "{body}");
    }

    #[test]
    fn failed_proofs_before_the_backend_answers_are_history() {
        let mut observer = Observer::default();
        let config = NotificationPreferences::default();
        let now = Instant::now();
        let mut state = AppState {
            backend_instance: Some("first".into()),
            backend_connected: Some(false),
            session_id: Some("session".into()),
            ..AppState::default()
        };
        state.session_usage.failed_proof = 3;
        assert!(observer.next(&state, true, config, now).is_empty());
        // The first state of a backend that answered sets the baseline.
        state.backend_connected = None;
        assert!(observer.next(&state, true, config, now).is_empty());
        state.session_usage.failed_proof = 4;
        assert_eq!(observer.next(&state, true, config, now).len(), 1);
    }
}
