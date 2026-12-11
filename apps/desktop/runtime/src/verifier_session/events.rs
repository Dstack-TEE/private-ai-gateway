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

pub(super) fn merge_activity(state: &mut AppState, mut incoming: RequestActivity) {
    if incoming.path == "/v1/models" {
        return;
    }
    if let Some(existing) = state
        .activity
        .iter_mut()
        .find(|item| item.id == incoming.id)
    {
        incoming.at = existing.at.min(incoming.at);
        incoming.agent = incoming.agent.or_else(|| existing.agent.clone());
        incoming.model = incoming.model.or_else(|| existing.model.clone());
        incoming.receipt_id = incoming.receipt_id.or_else(|| existing.receipt_id.clone());
        incoming.verified = incoming.verified.or(existing.verified);
        incoming.response_interruption = incoming
            .response_interruption
            .max(existing.response_interruption);
        let failed = existing.status != 0 && !(200..300).contains(&existing.status);
        if failed {
            incoming.status = existing.status;
        }
        if incoming.detail.is_empty() || (failed && !existing.detail.is_empty()) {
            incoming.detail = existing.detail.clone();
        }
        incoming.local_policy_applied = incoming
            .local_policy_applied
            .or(existing.local_policy_applied);
        incoming.rewritten = incoming.rewritten.or(existing.rewritten);
        incoming.left_device |= existing.left_device;
        incoming.input_tokens = incoming.input_tokens.or(existing.input_tokens);
        incoming.output_tokens = incoming.output_tokens.or(existing.output_tokens);
        incoming.cache_read_tokens = incoming.cache_read_tokens.or(existing.cache_read_tokens);
        incoming.cache_write_tokens = incoming.cache_write_tokens.or(existing.cache_write_tokens);
        incoming.cost_usd = incoming.cost_usd.or(existing.cost_usd);
        incoming.image_count = incoming.image_count.or(existing.image_count);
        incoming.audio_seconds = incoming.audio_seconds.or(existing.audio_seconds);
        incoming.speech_characters = incoming.speech_characters.or(existing.speech_characters);
        *existing = incoming;
    } else {
        state.activity.insert(0, incoming);
    }
    state
        .activity
        .sort_by_key(|item| std::cmp::Reverse(item.at));
    state.activity.truncate(MAX_ACTIVITY);
}

pub(super) fn optional_string(object: &Map<String, Value>, key: &str) -> Option<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}
