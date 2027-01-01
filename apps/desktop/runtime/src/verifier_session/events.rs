use super::*;

impl SessionManager {
    pub(super) fn handle_event(
        self: &Arc<Self>,
        generation: u64,
        event: VerifierEvent,
    ) -> Result<(), String> {
        let mut runtime = self.lock()?;
        if runtime.generation != generation {
            return Ok(());
        }

        let mut load_catalog = false;
        let mut retired_task = None;
        match event {
            VerifierEvent::Ready {
                identity,
                remote_url,
                service,
            } => {
                runtime.state.remote_url = Some(remote_url);
                runtime.service = Some(service);
                runtime.identify(&identity);
                load_catalog = true;
            }
            // A retired or ended verifier no longer speaks for the session.
            VerifierEvent::IdentityUpdated { .. } | VerifierEvent::IdentityRenewed { .. }
                if runtime.service.is_none() => {}
            VerifierEvent::IdentityUpdated { identity } => {
                runtime.identify(&identity);
                load_catalog = true;
            }
            VerifierEvent::IdentityRenewed { identity } => {
                // A renewal during the first catalog read needs a fresh catalog epoch.
                if runtime.state.status == VerificationStatus::Verified {
                    runtime.show_identity(&identity);
                } else {
                    runtime.identify(&identity);
                    load_catalog = true;
                }
            }
            // Verification lost: one atomic barrier (`lose_verification`).
            // The session goes on, also across a restart, until the user
            // stops it: agents stay pointed at the refusing Local API, and
            // the verifier is retired for the fresh verification recovery
            // retries. Agents cannot reach a blocked verifier to make it
            // verify again.
            VerifierEvent::Blocked { reason, .. } => {
                retired_task = runtime.task.take();
                runtime.service = None;
                runtime.lose_verification();
                runtime.state.error = Some(reason);
                runtime.failure = None;
            }
            VerifierEvent::Fatal {
                error,
                verification,
            } => {
                runtime.lose_verification();
                runtime.state.verification_failed = verification.is_some();
                runtime.state.checks = parse_checks(verification.as_ref());
                runtime.state.error = Some(error.to_string());
                runtime.failure = Some(error);
            }
            VerifierEvent::Terminated { error } => {
                drop(runtime);
                return self.terminated(generation, error);
            }
        }

        let epoch = runtime.epoch;
        if runtime.state.status != VerificationStatus::Verified {
            // Any state other than verified revokes the session at once.
            self.proxy.publish(Session {
                generation,
                epoch,
                session_id: runtime
                    .state
                    .session_active
                    .then(|| runtime.session_id.clone()),
                service: runtime.service.clone(),
                ..Session::default()
            });
        }
        drop(runtime);
        if let Some(mut task) = retired_task {
            task.stop()
                .map_err(|_| "Could not stop the previous verifier")?;
        }
        self.publish();
        if load_catalog {
            let manager = Arc::clone(self);
            self.task_runtime.spawn(async move {
                let _ = manager.load_catalog(generation, epoch).await;
            });
        }
        Ok(())
    }
}

pub(super) fn parse_identity(event: &IdentityEvent) -> ServiceIdentity {
    ServiceIdentity {
        tee_type: event.tee_type.clone(),
        trust_level: event.trust_level.clone(),
        keyset_digest: event.keyset_digest.clone(),
        keyset_not_after: event.keyset_not_after,
        tls_spki: event.tls_spki.clone(),
        source: SourceProvenance {
            repo_url: event.source_provenance.repo_url.clone(),
            repo_commit: event.source_provenance.repo_commit.clone(),
            image_digest: event.source_provenance.image_digest.clone(),
        },
        serving: if event.service_capabilities.serving.is_empty() {
            "aggregator".to_string()
        } else {
            event.service_capabilities.serving.clone()
        },
        supported_e2ee_versions: event.service_capabilities.supported_e2ee_versions.clone(),
    }
}

pub(super) fn parse_checks(value: Option<&Value>) -> Vec<VerificationCheck> {
    value
        .and_then(Value::as_object)
        .and_then(|verification| verification.get("checks"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let item = item.as_object()?;
            let status = optional_string(item, "status")?;
            if !matches!(status.as_str(), "pass" | "fail" | "skip" | "info") {
                return None;
            }
            Some(VerificationCheck {
                id: optional_string(item, "id")?,
                section: optional_string(item, "section")?,
                title: optional_string(item, "title")?,
                status,
                detail: optional_string(item, "detail").unwrap_or_default(),
                warning: optional_string(item, "warning"),
            })
        })
        .collect()
}

pub(super) fn activity_record(event: ProxyEvent) -> (RequestActivity, Option<String>) {
    // The only trace of a request an agent saw fail, next to the session
    // changes around it.
    if event.status >= 400 && !event.detail.is_empty() {
        tracing::warn!(
            "Local API {} {} -> {} for {}: {}",
            event.method,
            event.path,
            event.status,
            event.agent.as_deref().unwrap_or("an unknown client"),
            event.detail
        );
    }
    let activity = RequestActivity {
        id: event.request_id,
        session_id: event.session_id,
        method: event.method,
        path: event.path,
        model: event.model,
        status: event.status,
        streamed: event.streamed,
        receipt_id: event.receipt_id,
        verified: event.verified,
        response_interruption: event.response_interruption,
        detail: event.detail,
        at: event.at,
        agent: event.agent,
        local_policy_applied: event.local_policy_applied,
        rewritten: event.rewritten,
        left_device: event.left_device,
        input_tokens: event.input_tokens,
        output_tokens: event.output_tokens,
        cache_read_tokens: event.cache_read_tokens,
        cache_write_tokens: event.cache_write_tokens,
        cost_usd: event.cost_usd,
        image_count: event.image_count,
        audio_seconds: event.audio_seconds,
        speech_characters: event.speech_characters,
    };
    (activity, event.receipt)
}

pub(super) fn show_activity(state: &mut AppState, item: RequestActivity) {
    state.activity.retain(|entry| entry.id != item.id);
    state.activity.insert(0, item);
    state
        .activity
        .sort_by_key(|entry| std::cmp::Reverse(entry.at));
    state.activity.truncate(MAX_ACTIVITY);
}

pub(super) fn optional_string(object: &Map<String, Value>, key: &str) -> Option<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}
