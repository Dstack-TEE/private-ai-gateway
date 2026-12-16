use desktop_core::{
    agents::Agent,
    config::NotificationPreferences,
    contracts::{AppState, VerificationStatus},
};
use std::time::{Duration, Instant};
#[derive(Default)]
pub struct Observer {
    faults: [bool; 2],
    /// The session and its failed proof count last seen; `None` until a
    /// backend answers, since the count it starts with is history, not news.
    proof: Option<(Option<String>, u64)>,
    last_alert: [Option<Instant>; 3],
}

impl Observer {
    pub fn next(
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
}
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
