//! How protection presents itself. The window, the web UI and the tray all
//! show the one presentation [`AppState::protection`] carries.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::contracts::AppState;

/// The verifier's state. `Verifying` lasts until the service identity and
/// the catalog are both in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum VerificationStatus {
    #[default]
    Stopped,
    Verifying,
    Verified,
    Error,
}

/// The serialized name, as logs show it.
impl std::fmt::Display for VerificationStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.serialize(formatter)
    }
}

/// What protection is doing, as the user sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ProtectionPhase {
    /// The desktop shell is still starting the backend; profiles and
    /// protection are unknown until it answers.
    Starting,
    Reconnecting,
    /// A newer backend of this installation is running; the app must restart.
    AppUpdated,
    LocalApiUnavailable,
    VerifyingConfiguration,
    Verifying,
    /// The service answered but did not pass verification; the state's
    /// `checks` and `error` say why. Protection stays off, also while a retry
    /// runs.
    VerificationFailed,
    Interrupted,
    ProfileRequired,
    NotProtected,
    ConfigurationVerified,
    ApiKeyRequired,
    Protected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
    Success,
    Warning,
    Danger,
    Neutral,
}

/// What the protection switch and the tray's protection item do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub enum ProtectionOperation {
    Start,
    /// Stops protection, or cancels its verification or reconnection; the
    /// switch is on.
    Stop,
    /// Starting needs a saved credential for the active profile first.
    SetUpProfile,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionAction {
    pub operation: ProtectionOperation,
    pub label: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct Protection {
    pub phase: ProtectionPhase,
    pub title: String,
    pub tone: Tone,
    pub action: ProtectionAction,
}

impl Protection {
    pub fn of(state: &AppState) -> Self {
        let phase = phase(state);
        let (title, tone) = match phase {
            ProtectionPhase::Starting => ("Starting…", Tone::Neutral),
            ProtectionPhase::Reconnecting => ("Reconnecting…", Tone::Neutral),
            ProtectionPhase::AppUpdated => ("Restart required", Tone::Warning),
            // The Local API is down because its service is: lead with the cause.
            ProtectionPhase::LocalApiUnavailable if state.backend_connected == Some(false) => {
                ("Background service stopped", Tone::Danger)
            }
            ProtectionPhase::LocalApiUnavailable => ("Local API unavailable", Tone::Danger),
            ProtectionPhase::VerifyingConfiguration => ("Verifying configuration…", Tone::Neutral),
            ProtectionPhase::Verifying => ("Verifying…", Tone::Neutral),
            ProtectionPhase::VerificationFailed => ("Verification failed", Tone::Danger),
            ProtectionPhase::Interrupted => ("Protection interrupted", Tone::Danger),
            ProtectionPhase::ProfileRequired | ProtectionPhase::NotProtected => {
                ("Not protected", Tone::Neutral)
            }
            ProtectionPhase::ConfigurationVerified => ("Configuration verified", Tone::Neutral),
            ProtectionPhase::ApiKeyRequired => ("API key needed", Tone::Warning),
            ProtectionPhase::Protected => ("Protected", Tone::Success),
        };
        let verifying =
            state.status == VerificationStatus::Verifying && !state.configuration_verification;
        let (operation, label) = if state.should_stop_protection() {
            let label = if state.reconnecting {
                "Cancel Reconnection"
            } else if verifying {
                "Cancel Verification"
            } else {
                "Stop Protection"
            };
            (ProtectionOperation::Stop, label)
        } else if active_profile_ready(state) {
            (ProtectionOperation::Start, "Start Protection")
        } else if state.profiles.is_empty() {
            (ProtectionOperation::SetUpProfile, "Add Profile…")
        } else {
            (ProtectionOperation::SetUpProfile, "Edit Profile…")
        };
        let enabled = phase != ProtectionPhase::Starting
            && !(state.status == VerificationStatus::Verifying && state.configuration_verification)
            && (operation == ProtectionOperation::Stop || state.endpoint_error.is_none());
        Self {
            phase,
            title: title.into(),
            tone,
            action: ProtectionAction {
                operation,
                label: label.into(),
                enabled,
            },
        }
    }
}

fn phase(state: &AppState) -> ProtectionPhase {
    if state.backend_connected == Some(false) && state.error.is_none() {
        return ProtectionPhase::Starting;
    }
    if state.app_outdated == Some(true) {
        return ProtectionPhase::AppUpdated;
    }
    if state.reconnecting {
        return if state.verification_failed {
            ProtectionPhase::VerificationFailed
        } else {
            ProtectionPhase::Reconnecting
        };
    }
    if state.endpoint_error.is_some() {
        return ProtectionPhase::LocalApiUnavailable;
    }
    match state.status {
        VerificationStatus::Verifying if state.configuration_verification => {
            ProtectionPhase::VerifyingConfiguration
        }
        VerificationStatus::Verifying => ProtectionPhase::Verifying,
        VerificationStatus::Error if state.verification_failed => {
            ProtectionPhase::VerificationFailed
        }
        VerificationStatus::Error => ProtectionPhase::Interrupted,
        VerificationStatus::Verified if state.configuration_verification => {
            ProtectionPhase::ConfigurationVerified
        }
        VerificationStatus::Verified if !state.api_key_saved => ProtectionPhase::ApiKeyRequired,
        VerificationStatus::Verified => ProtectionPhase::Protected,
        VerificationStatus::Stopped if active_profile_ready(state) => ProtectionPhase::NotProtected,
        VerificationStatus::Stopped => ProtectionPhase::ProfileRequired,
    }
}

/// The active profile has a saved credential, so protection can start.
fn active_profile_ready(state: &AppState) -> bool {
    state.api_key_saved
        && state
            .profiles
            .iter()
            .any(|profile| profile.id == state.active_profile_id && profile.credential_saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{ConfidentialProfile, ProfileAuth, ServiceProvider};

    fn state(status: VerificationStatus, api_key_saved: bool) -> AppState {
        AppState {
            status,
            api_key_saved,
            ..AppState::default()
        }
    }

    fn action(state: &AppState) -> ProtectionAction {
        Protection::of(state).action
    }

    #[test]
    fn the_action_matches_the_runtime_operation() {
        assert_eq!(
            Protection::of(&AppState::default()).phase,
            ProtectionPhase::ProfileRequired
        );
        assert_eq!(action(&AppState::default()).label, "Add Profile…");
        let protected = Protection::of(&state(VerificationStatus::Verified, true));
        assert_eq!(protected.title, "Protected");
        assert_eq!(protected.action.label, "Stop Protection");
        assert_eq!(
            Protection::of(&state(VerificationStatus::Verified, false)).phase,
            ProtectionPhase::ApiKeyRequired
        );
        assert_eq!(
            action(&state(VerificationStatus::Verifying, false)).label,
            "Cancel Verification"
        );
        for status in [VerificationStatus::Stopped, VerificationStatus::Error] {
            let mut reconnecting = state(status, true);
            reconnecting.reconnecting = true;
            assert_eq!(action(&reconnecting).operation, ProtectionOperation::Stop);
            assert_eq!(action(&reconnecting).label, "Cancel Reconnection");
            reconnecting.configuration_verification = true;
            assert_ne!(action(&reconnecting).operation, ProtectionOperation::Stop);
        }
        // A session the user has not ended, with nothing running, can still
        // be stopped to restore its agents.
        let mut active = state(VerificationStatus::Stopped, true);
        active.session_active = true;
        assert_eq!(action(&active).operation, ProtectionOperation::Stop);
        assert_eq!(action(&active).label, "Stop Protection");
    }

    #[test]
    fn a_starting_backend_offers_no_protection_action() {
        let starting = AppState {
            backend_connected: Some(false),
            ..AppState::default()
        };
        assert_eq!(Protection::of(&starting).phase, ProtectionPhase::Starting);
        assert!(!action(&starting).enabled);
        let failed = AppState {
            error: Some("Background service exited during startup".into()),
            ..starting
        };
        assert_ne!(Protection::of(&failed).phase, ProtectionPhase::Starting);
    }

    #[test]
    fn a_stopped_state_requires_a_saved_active_credential() {
        let mut ready = state(VerificationStatus::Stopped, true);
        ready.active_profile_id = "profile-1".to_string();
        ready.profiles.push(ConfidentialProfile {
            credential_ref: None,
            id: "profile-1".to_string(),
            name: "Private AI".to_string(),
            provider: ServiceProvider::Custom,
            remote_url: "https://private.example.com".to_string(),
            auth: ProfileAuth::ApiKey,
            credential_saved: true,
            verified_at: None,
        });
        assert_eq!(Protection::of(&ready).phase, ProtectionPhase::NotProtected);
        assert_eq!(action(&ready).label, "Start Protection");

        ready.status = VerificationStatus::Verified;
        ready.configuration_verification = true;
        assert_eq!(
            Protection::of(&ready).phase,
            ProtectionPhase::ConfigurationVerified
        );
        assert_eq!(action(&ready).label, "Start Protection");
        assert!(action(&ready).enabled);

        ready.status = VerificationStatus::Verifying;
        assert_eq!(action(&ready).operation, ProtectionOperation::Start);
        assert!(!action(&ready).enabled);

        ready.status = VerificationStatus::Stopped;
        ready.configuration_verification = false;
        ready.profiles[0].credential_saved = false;
        assert_eq!(
            Protection::of(&ready).phase,
            ProtectionPhase::ProfileRequired
        );
        assert_eq!(action(&ready).label, "Edit Profile…");

        // Starting after a failure needs the credential too.
        ready.status = VerificationStatus::Error;
        assert_eq!(Protection::of(&ready).phase, ProtectionPhase::Interrupted);
        assert_eq!(action(&ready).operation, ProtectionOperation::SetUpProfile);
    }

    #[test]
    fn a_failed_verification_is_shown_instead_of_reconnecting() {
        let mut state = state(VerificationStatus::Error, true);
        state.session_active = true;
        state.reconnecting = true;
        assert_eq!(Protection::of(&state).phase, ProtectionPhase::Reconnecting);
        state.verification_failed = true;
        let protection = Protection::of(&state);
        assert_eq!(protection.phase, ProtectionPhase::VerificationFailed);
        assert_eq!(protection.title, "Verification failed");
        assert_eq!(protection.tone, Tone::Danger);
        assert_eq!(protection.action.label, "Cancel Reconnection");
        // A retry in progress still shows the failure it retries.
        state.status = VerificationStatus::Verifying;
        assert_eq!(
            Protection::of(&state).phase,
            ProtectionPhase::VerificationFailed
        );
        // Without a session to resume, the failure is final.
        state.status = VerificationStatus::Error;
        state.reconnecting = false;
        assert_eq!(Protection::of(&state).title, "Verification failed");
    }

    #[test]
    fn a_stopped_background_service_is_named_as_the_cause() {
        let mut state = AppState::default();
        state.disconnect("connection refused".into());
        let protection = Protection::of(&state);
        assert_eq!(protection.phase, ProtectionPhase::LocalApiUnavailable);
        assert_eq!(protection.title, "Background service stopped");
    }

    #[test]
    fn verification_can_be_cancelled_while_the_local_api_is_down() {
        let mut state = state(VerificationStatus::Verifying, true);
        state.endpoint_error = Some("Port in use".into());
        let protection = Protection::of(&state);
        assert_eq!(protection.phase, ProtectionPhase::LocalApiUnavailable);
        assert_eq!(protection.action.label, "Cancel Verification");
        assert!(protection.action.enabled);
    }
}
