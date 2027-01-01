//! The verifier session state machine: verifier lifecycle and the
//! platform-neutral protection state (`AppState`) clients observe.
//!
//! The stable local endpoint and verifier both run in the service process. A
//! session is only opened for requests once the verifier's identity and the
//! catalog read through it are both in, and they are published together under
//! one generation; any loss of verification revokes the session and clears
//! the catalog at once. Platform clients subscribe to state changes and map
//! them to their own window and tray surfaces.

mod events;
use events::*;

use std::{
    collections::{BTreeSet, HashSet},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use crate::usage::UsageStore;
use crate::Error;
use aci_protocol::types::ServiceCapabilities;
use agent_bridge::catalog::{Catalog, CatalogModel, Surface};
use agent_bridge::proxy::{ProxyEvent, ProxyState, Session, VerifiedService};
use desktop_core::config as settings_config;
use desktop_core::contracts::{
    AppState, CatalogSummary, ConfidentialProfile, ListenConfig, ModelSummary, RequestActivity,
    ServiceIdentity, SourceProvenance, StartConfig, UsageSummary, VerificationCheck,
    VerificationStatus,
};
use desktop_core::listen::ResolvedListen;
use desktop_core::now_secs;
use serde_json::{Map, Value};
use tokio::{runtime::Handle, sync::watch};

const MAX_ACTIVITY: usize = 50;
/// How long a verified session's service gets to answer a probe.
#[cfg(not(test))]
const SERVICE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(test)]
const SERVICE_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

pub struct SessionManager {
    inner: Mutex<RuntimeState>,
    // Serialize clear with a whole write + publication, without blocking unrelated
    // state reads on SQLite. Always acquire before the runtime lock.
    usage_writer: Mutex<()>,
    proxy: Arc<ProxyState>,
    usage: Arc<UsageStore>,
    launcher: Arc<dyn VerifierLauncher>,
    task_runtime: Handle,
    state_tx: watch::Sender<AppState>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct IdentityEvent {
    pub trust_level: String,
    pub tee_type: String,
    pub keyset_digest: String,
    pub keyset_not_after: u64,
    pub tls_spki: Option<String>,
    pub source_provenance: IdentitySourceProvenance,
    pub service_capabilities: ServiceCapabilities,
    pub verification: Value,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct IdentitySourceProvenance {
    pub repo_url: Option<String>,
    pub repo_commit: Option<String>,
    pub image_digest: Option<String>,
}

#[derive(Clone)]
pub enum VerifierEvent {
    Ready {
        identity: IdentityEvent,
        remote_url: String,
        service: Arc<dyn VerifiedService>,
    },
    IdentityUpdated {
        identity: IdentityEvent,
    },
    /// A same-family renewal updates the displayed identity without resetting
    /// the verified session or its delivery gate.
    IdentityRenewed {
        identity: IdentityEvent,
    },
    Blocked {
        code: Option<String>,
        reason: String,
    },
    /// Verification cannot run or did not pass. An `Error::Api` is authored
    /// for the user and answers a waiting caller as it is. A failed
    /// verification carries its transcript, whose checks say what failed.
    Fatal {
        error: Error,
        verification: Option<Value>,
    },
    Terminated {
        error: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct VerifierConfig {
    pub remote_url: String,
}

/// What attesting a protecting session's service again found.
pub enum Reverified {
    /// No session is protecting; there is nothing to verify in place.
    NotProtecting,
    /// The same service: the session went on undisturbed.
    Kept,
    /// Another service that verifies: the session restarts on it.
    Changed,
    /// It did not verify: the session is closed and retried.
    Failed(String),
}

pub type VerifierEventSink = Arc<dyn Fn(VerifierEvent) + Send + Sync>;

/// The status and error a state change introduced, for the service log.
#[must_use]
struct StateLog {
    status: Option<VerificationStatus>,
    error: Option<String>,
}

impl StateLog {
    fn write(self) {
        if let Some(status) = self.status {
            tracing::info!("Protection {status}");
        }
        if let Some(error) = self.error {
            tracing::warn!("{error}");
        }
    }
}

pub trait VerifierTask: Send {
    fn stop(&mut self) -> Result<(), String>;
}

pub trait VerifierLauncher: Send + Sync {
    fn spawn(
        &self,
        config: VerifierConfig,
        events: VerifierEventSink,
        requests: tokio::sync::mpsc::Sender<ProxyEvent>,
    ) -> Result<Box<dyn VerifierTask>, String>;
}

struct RuntimeState {
    task: Option<Box<dyn VerifierTask>>,
    /// Bumped on every start and stop; doubles as the proxy session generation.
    generation: u64,
    /// Bumped on identity changes, independently of catalog refreshes.
    epoch: u64,
    catalog_read: u64,
    catalog: Option<Catalog>,
    service: Option<Arc<dyn VerifiedService>>,
    /// The verifier reported a verified identity for this generation.
    identity_ready: bool,
    /// A settings verification may attest and discover models, but it never
    /// opens the local forwarding session to agents.
    verification_only: bool,
    /// Stable id for one protection run. Overview shows only this run while
    /// the Usage page reads every run from SQLite.
    session_id: String,
    /// Last published catalog, kept across sessions to report removed models.
    last_catalog: Option<CatalogSummary>,
    /// The last embedding model list read, shown with the catalog. It is
    /// read after verification, which never waits for it, and kept as long
    /// as `last_catalog`.
    embedding_models: Vec<CatalogModel>,
    /// Bumped by each embedding list read a published catalog starts, and
    /// when the service changes; only the latest read may publish. A failed
    /// catalog refresh leaves the pending read in place.
    embedding_read: u64,
    /// The verifier's failure behind `state.error`, as the verifier typed it.
    failure: Option<Error>,
    state: AppState,
}

impl RuntimeState {
    /// Verification is lost: the epoch moves so a catalog read still in
    /// flight can neither publish nor clear this state, and the identity must
    /// be reported again before anything opens. The session goes on while
    /// the user still intends it.
    fn lose_verification(&mut self) {
        self.epoch += 1;
        self.identity_ready = false;
        self.state.status = VerificationStatus::Error;
        self.state.reconnecting = crate::recovery::connection_intended(&self.state);
        self.state.progress = None;
        self.state.catalog = None;
    }

    /// Update the displayed identity without resetting the verified catalog.
    fn show_identity(&mut self, identity: &IdentityEvent) {
        self.state.identity = Some(parse_identity(identity));
        self.state.checks = parse_checks(Some(&identity.verification));
        self.state.verification_failed = false;
        self.state.error = None;
        self.identity_ready = true;
    }

    /// Begin a new identity epoch and wait for its verified catalog.
    fn identify(&mut self, identity: &IdentityEvent) {
        self.show_identity(identity);
        self.epoch += 1;
        self.state.status = VerificationStatus::Verifying;
        self.state.progress = Some("Reading the verified model list".to_string());
        self.state.catalog = None;
    }

    /// A failure that is not a verification result ends a failed
    /// verification a retry carried: its checks no longer explain the error.
    fn end_failed_verification(&mut self) {
        if self.state.verification_failed {
            self.state.verification_failed = false;
            self.state.checks.clear();
        }
    }
}

impl SessionManager {
    pub fn new(
        proxy: Arc<ProxyState>,
        usage: Arc<UsageStore>,
        launcher: Arc<dyn VerifierLauncher>,
        task_runtime: Handle,
        mut state: AppState,
    ) -> Self {
        match usage.active_session() {
            Ok(Some((id, started_at))) => {
                match usage.session_summary(&id) {
                    Ok(summary) => state.session_usage = summary,
                    Err(error) => state.error = Some(error),
                }
                state.session_id = Some(id);
                state.protected_since = Some(started_at);
                state.session_active = true;
                state.reconnecting = true;
                if state.error.is_none() {
                    state.error = Some("The previous protection session was interrupted. Protection will resume after verification.".into());
                }
            }
            Err(error) => state.error = Some(error),
            Ok(None) => {}
        }
        let session_id = state
            .session_id
            .clone()
            .unwrap_or_else(|| "unscoped".into());
        // Every read, event and command result names this process, so a
        // client compares the sequences of one backend instance only.
        state.backend_instance = Some(crate::api::version().instance_id.clone());
        let (state_tx, _) = watch::channel(state.clone());
        Self {
            usage_writer: Mutex::new(()),
            inner: Mutex::new(RuntimeState {
                task: None,
                generation: 0,
                epoch: 0,
                catalog_read: 0,
                catalog: None,
                service: None,
                identity_ready: false,
                verification_only: false,
                session_id,
                last_catalog: None,
                embedding_models: Vec::new(),
                embedding_read: 0,
                failure: None,
                state,
            }),
            proxy,
            usage,
            launcher,
            task_runtime,
            state_tx,
        }
    }

    /// The state as last published, with its sequence.
    pub fn snapshot(&self) -> AppState {
        self.state_tx.borrow().clone()
    }

    /// Read just the fields needed for a decision. Release the watch lock
    /// before doing any I/O, waiting or publishing a new state.
    pub(crate) fn read_state<T>(&self, read: impl FnOnce(&AppState) -> T) -> T {
        read(&self.state_tx.borrow())
    }

    pub fn subscribe(&self) -> watch::Receiver<AppState> {
        self.state_tx.subscribe()
    }

    pub fn start(self: &Arc<Self>, config: StartConfig) -> Result<AppState, Error> {
        self.start_inner(config, false, false)
    }

    pub fn begin_verification(
        self: &Arc<Self>,
        config: StartConfig,
        reset_catalog_history: bool,
    ) -> Result<AppState, Error> {
        self.start_inner(config, true, reset_catalog_history)
    }

    fn start_inner(
        self: &Arc<Self>,
        config: StartConfig,
        verification_only: bool,
        reset_catalog_history: bool,
    ) -> Result<AppState, Error> {
        let config = settings_config::resolve_runtime_config(config)?;
        let remote_url = config.remote_url.clone();

        let mut runtime = self.lock()?;
        if let Some(error) = &runtime.state.endpoint_error {
            return Err(Error::invalid_state(format!(
                "The Local API is unavailable: {error}. Free the port or choose another with `pap settings set local-api.port <port>`."
            )));
        }
        if runtime.task.is_some() {
            return Err(Error::already_running(&runtime.state));
        }

        runtime.generation = runtime.generation.wrapping_add(1);
        let generation = runtime.generation;
        let continuing = runtime.state.session_active && runtime.state.session_id.is_some();
        if !continuing {
            runtime.session_id = uuid::Uuid::new_v4().to_string();
        }
        let session_id = runtime.session_id.clone();
        let started_at = if continuing {
            runtime.state.protected_since
        } else {
            None
        }
        .or_else(|| (!verification_only).then(now_secs));
        runtime.service = None;
        runtime.identity_ready = false;
        runtime.verification_only = verification_only;
        runtime.failure = None;
        if reset_catalog_history {
            runtime.last_catalog = None;
            runtime.embedding_models.clear();
        }
        // A retry keeps showing the failed verification it retries until its
        // own result replaces it.
        let retried_failure =
            (continuing && !verification_only && runtime.state.verification_failed)
                .then(|| (runtime.state.checks.clone(), runtime.state.error.clone()));
        runtime.state = AppState {
            status: VerificationStatus::Verifying,
            configuration_verification: verification_only,
            progress: Some("Starting the verifier".to_string()),
            remote_url: Some(remote_url.clone()),
            session_id: Some(session_id.clone()),
            reconnecting: continuing && !verification_only,
            session_active: continuing || !verification_only,
            protected_since: started_at,
            session_usage: if continuing {
                runtime.state.session_usage.clone()
            } else {
                UsageSummary::default()
            },
            config: StartConfig { remote_url },
            catalog: None,
            activity: if continuing {
                runtime.state.activity.clone()
            } else {
                Vec::new()
            },
            ..Self::carried(&runtime.state)
        };
        if let Some((checks, error)) = retried_failure {
            runtime.state.verification_failed = true;
            runtime.state.checks = checks;
            runtime.state.error = error;
        }
        drop(runtime);

        // Agents wait for a session the user intends, not for the
        // verification of a profile being saved.
        let intended = continuing || !verification_only;
        self.publish_unverified(generation, 0, intended.then(|| session_id.clone()));
        self.publish();
        let state = self.snapshot();
        let weak = Arc::downgrade(self);
        let events: VerifierEventSink = Arc::new(move |event| {
            if let Some(manager) = weak.upgrade() {
                if let Err(error) = manager.handle_event(generation, event) {
                    let _ = manager.fail(generation, error);
                }
            }
        });
        let task = self.launcher.spawn(
            VerifierConfig {
                remote_url: config.remote_url.clone(),
            },
            events,
            self.proxy.event_sender(),
        );
        let mut task = match task {
            Ok(task) => task,
            Err(error) => {
                let _ = self.fail(generation, error.clone());
                return Err(error.into());
            }
        };
        if !verification_only {
            if let Err(error) = self
                .usage
                .save_active_session(&session_id, started_at.unwrap_or_else(now_secs))
            {
                let _ = task.stop();
                let _ = self.fail(generation, error.clone());
                return Err(error.into());
            }
        }
        {
            let mut runtime = self.lock()?;
            if runtime.generation != generation {
                let _ = task.stop();
                return Err("Protection start was superseded".into());
            }
            if runtime.state.status == VerificationStatus::Error {
                let _ = task.stop();
            } else {
                runtime.task = Some(task);
            }
        }
        let manager = Arc::clone(self);
        self.task_runtime.spawn(async move {
            let budget = Duration::from_secs(if verification_only { 45 } else { 120 });
            if let Err(error) = manager.wait_for_verification(&session_id, budget).await {
                let _ = manager.fail_if(
                    generation,
                    Some(VerificationStatus::Verifying),
                    error.to_string(),
                );
            }
        });
        Ok(state)
    }

    pub async fn wait_for_verification(
        &self,
        session_id: &str,
        budget: Duration,
    ) -> Result<AppState, Error> {
        let mut states = self.state_tx.subscribe();
        tokio::time::timeout(budget, async {
            loop {
                let state = states.borrow().clone();
                if state.session_id.as_deref() != Some(session_id) {
                    return Err("Configuration verification was superseded".into());
                }
                match state.status {
                    VerificationStatus::Verified => return Ok(state),
                    VerificationStatus::Error => {
                        let failure = self.lock()?.failure.clone();
                        return Err(failure.unwrap_or_else(|| {
                            state
                                .error
                                .unwrap_or_else(|| "Configuration verification failed".into())
                                .into()
                        }));
                    }
                    VerificationStatus::Stopped => {
                        return Err("Configuration verification was cancelled".into())
                    }
                    VerificationStatus::Verifying => {}
                }
                states
                    .changed()
                    .await
                    .map_err(|_| "Configuration verification stopped unexpectedly")?;
            }
        })
        .await
        .map_err(|_| "Service verification timed out")?
    }

    pub fn restore_snapshot(&self, mut state: AppState) {
        let Ok(_writer) = self.usage_writer.lock() else {
            return;
        };
        let Ok(mut runtime) = self.lock() else {
            return;
        };
        runtime.session_id = state
            .session_id
            .clone()
            .unwrap_or_else(|| "unscoped".to_string());
        runtime.last_catalog = state.catalog.clone();
        state.wake_monitor_available = runtime.state.wake_monitor_available;
        // A restored state is newer than every state published before it.
        state
            .backend_instance
            .clone_from(&runtime.state.backend_instance);
        // A configuration rollback must not resurrect cleared history.
        if state.usage_revision != runtime.state.usage_revision {
            state.usage_revision = runtime.state.usage_revision;
            if state.session_id == runtime.state.session_id {
                state.activity.clone_from(&runtime.state.activity);
                state.session_usage.clone_from(&runtime.state.session_usage);
            } else {
                state.activity.clear();
                state.session_usage = UsageSummary::default();
                if let Some(session) = &state.session_id {
                    match self.usage.session_summary(session) {
                        Ok(summary) => state.session_usage = summary,
                        Err(error) => state.error = Some(error),
                    }
                }
            }
        }
        state.sequence = runtime.state.sequence;
        runtime.state = state;
        drop(runtime);
        self.publish();
    }

    /// Stop the verifier task in any state, including while verifying. Requests
    /// already forwarded are revoked; no new request is accepted.
    pub fn stop(&self) -> Result<AppState, String> {
        self.stop_with_reconnect(false)
    }

    pub fn stop_with_reconnect(&self, reconnecting: bool) -> Result<AppState, String> {
        let mut runtime = self.lock()?;
        let task = runtime.task.take();
        runtime.generation = runtime.generation.wrapping_add(1);
        let generation = runtime.generation;
        runtime.service = None;
        runtime.identity_ready = false;
        runtime.verification_only = false;
        let protected_since = runtime.state.protected_since;
        runtime.state = Self::carried(&runtime.state);
        runtime.state.reconnecting = reconnecting;
        runtime.state.session_active = reconnecting && runtime.state.session_active;
        if reconnecting {
            runtime.state.protected_since = protected_since;
        }
        let epoch = runtime.epoch;
        let session_id = runtime.session_id.clone();
        drop(runtime);

        self.publish_unverified(generation, epoch, reconnecting.then_some(session_id));
        let session_result = if reconnecting {
            Ok(())
        } else {
            self.usage.end_session()
        };
        if let Some(mut task) = task {
            task.stop()
                .map_err(|error| format!("Cannot stop verifier task: {error}"))?;
        }
        self.publish();
        session_result?;
        Ok(self.snapshot())
    }

    /// What survives a stop or restart of the verifier: the settings and
    /// their files, key status, the local endpoint, the session and its
    /// activity, and the last verified catalog for agent projection. Anything
    /// else, a new field included, starts from its default.
    fn carried(previous: &AppState) -> AppState {
        AppState {
            backend_instance: previous.backend_instance.clone(),
            sequence: previous.sequence,
            wake_monitor_available: previous.wake_monitor_available,
            config: previous.config.clone(),
            client_key_revision: previous.client_key_revision,
            client_key_available: previous.client_key_available,
            profiles: previous.profiles.clone(),
            active_profile_id: previous.active_profile_id.clone(),
            local_api: previous.local_api.clone(),
            api_key_saved: previous.api_key_saved,
            proxy_url: previous.proxy_url.clone(),
            endpoint_error: previous.endpoint_error.clone(),
            activity: previous.activity.clone(),
            session_id: previous.session_id.clone(),
            session_active: previous.session_active,
            session_usage: previous.session_usage.clone(),
            usage_revision: previous.usage_revision,
            catalog: previous.catalog.clone(),
            web_ui: previous.web_ui.clone(),
            config_files: previous.config_files.clone(),
            agents_revision: previous.agents_revision,
            ..AppState::default()
        }
    }

    pub fn set_api_key_saved(&self, saved: bool) {
        self.update(|state| state.api_key_saved = saved);
    }

    /// The agents the backend reports changed.
    pub fn agents_changed(&self) {
        self.update(|state| state.agents_revision = state.agents_revision.saturating_add(1));
    }

    pub fn client_key_changed(&self, available: bool) {
        self.update(|state| {
            state.client_key_revision = state.client_key_revision.saturating_add(1);
            state.client_key_available = Some(available);
        });
    }

    pub fn set_wake_monitor_available(&self, available: bool) -> bool {
        let Ok(mut runtime) = self.lock() else {
            return false;
        };
        if runtime.state.wake_monitor_available == Some(available) {
            return false;
        }
        runtime.state.wake_monitor_available = Some(available);
        drop(runtime);
        self.publish();
        true
    }

    pub fn set_service_configuration(
        &self,
        config: StartConfig,
        profiles: Vec<ConfidentialProfile>,
        active_profile_id: String,
        retain_catalog: bool,
    ) {
        let Ok(mut runtime) = self.lock() else {
            return;
        };
        set_profiles(&mut runtime.state, profiles, active_profile_id, config);
        runtime.state.remote_url = None;
        runtime.state.identity = None;
        runtime.state.checks.clear();
        runtime.state.error = None;
        // The previous service's embedding models are not the new one's.
        runtime.embedding_models.clear();
        runtime.embedding_read += 1;
        if retain_catalog {
            runtime.last_catalog = runtime.state.catalog.clone();
        } else {
            runtime.last_catalog = None;
            runtime.state.catalog = None;
        }
        drop(runtime);
        self.publish();
    }

    /// Replaces the saved profiles without touching the session.
    pub fn update_profile_list(
        &self,
        profiles: Vec<ConfidentialProfile>,
        active_profile_id: String,
        config: StartConfig,
    ) {
        self.update(|state| set_profiles(state, profiles, active_profile_id, config));
    }

    pub fn set_config_files(&self, files: desktop_core::contracts::ConfigFiles) {
        self.update(|state| state.config_files = files);
    }

    /// Record whether the stable local endpoint is bound. A failure blocks
    /// starting and connecting until the listener is successfully rebound.
    pub fn set_endpoint(&self, config: ListenConfig, bound: Result<String, String>) {
        self.update(|state| {
            state.local_api = config;
            (state.proxy_url, state.endpoint_error) = match bound {
                Ok(endpoint) => (Some(endpoint), None),
                Err(error) => (None, Some(error)),
            };
        });
    }

    pub fn set_web_ui(&self, status: desktop_core::contracts::WebUiStatus) {
        self.update(|state| state.web_ui = status);
    }

    pub fn local_api(&self) -> Result<ResolvedListen, String> {
        settings_config::resolve_local_api(self.lock()?.state.local_api.clone())
    }

    pub fn is_running(&self) -> Result<bool, String> {
        Ok(self.lock()?.task.is_some())
    }

    pub fn report_error(&self, message: String) {
        self.update(|state| state.error = Some(message));
    }

    pub fn cancel_reconnection(&self) {
        self.update(|state| state.reconnecting = false);
    }

    pub fn clear_usage(&self) -> Result<u64, String> {
        let _writer = self
            .usage_writer
            .lock()
            .map_err(|_| "Usage writer unavailable")?;
        let deleted = self.usage.clear()?;
        self.proxy.advance_usage_epoch();
        self.update(|state| {
            state.activity.clear();
            state.session_usage = UsageSummary::default();
            state.usage_revision = state.usage_revision.wrapping_add(1);
        });
        Ok(deleted)
    }

    pub(crate) fn record_proxy_events(&self, events: Vec<ProxyEvent>) -> Result<(), String> {
        let _writer = self
            .usage_writer
            .lock()
            .map_err(|_| "Usage writer unavailable")?;
        // Stop or a profile switch can retire the verifier before its last
        // response finishes. Only a successful clear retires the stored history.
        let epoch = self.proxy.usage_epoch();
        let mut events = events
            .into_iter()
            .filter(|event| event.usage_epoch == epoch && event.path != "/v1/models")
            .peekable();
        while let Some(first) = events.next() {
            let generation = first.generation;
            let mut items = vec![activity_record(first)];
            while let Some(event) = events.next_if(|event| event.generation == generation) {
                items.push(activity_record(event));
            }
            self.record_generation(generation, &items)?;
        }
        Ok(())
    }

    fn record_generation(
        &self,
        generation: u64,
        items: &[(RequestActivity, Option<String>)],
    ) -> Result<(), String> {
        let changes = match self.usage.record(items) {
            Ok(changes) => changes,
            // Isolate malformed records and report a batch failure only once.
            Err(error) if items.len() > 1 => {
                let mut saved = Vec::new();
                for item in items {
                    if let Ok(changes) = self.usage.record(std::slice::from_ref(item)) {
                        saved.extend(changes);
                    }
                }
                if saved.len() < items.len() {
                    self.report_error(error);
                }
                saved
            }
            Err(error) => {
                self.report_error(error);
                return Ok(());
            }
        };
        if changes.is_empty() {
            return Ok(());
        }
        let mut runtime = self.lock()?;
        let current = generation == runtime.generation;
        let state = &mut runtime.state;
        for change in changes {
            if let Some(session) = &state.session_id {
                change.apply(session, &mut state.session_usage);
            }
            if current {
                show_activity(state, change.current);
            }
        }
        state.usage_revision = state.usage_revision.wrapping_add(1);
        let changes = self.send(&mut runtime);
        drop(runtime);
        changes.write();
        Ok(())
    }

    /// Attests the protecting session's service again where it runs.
    pub async fn verify_running(&self) -> Reverified {
        let running = self.lock().ok().and_then(|runtime| {
            let service = runtime
                .state
                .is_protected()
                .then(|| runtime.service.clone());
            Some((runtime.generation, service.flatten()?))
        });
        let Some((generation, service)) = running else {
            return Reverified::NotProtecting;
        };
        if let Err(reason) = service.verify_again().await {
            return Reverified::Failed(reason);
        }
        // The same verifier, still open: a service that turned out to be
        // another one retired it.
        let kept = self.lock().is_ok_and(|runtime| {
            runtime.generation == generation
                && runtime.service.is_some()
                && runtime.state.is_protected()
        });
        if kept {
            Reverified::Kept
        } else {
            Reverified::Changed
        }
    }

    /// The running verifier for this exact saved profile and credential.
    pub(crate) fn protected_service(
        &self,
        profile: &ConfidentialProfile,
    ) -> Option<Arc<dyn VerifiedService>> {
        let runtime = self.lock().ok()?;
        let state = &runtime.state;
        // Settings can be read while a profile change is being applied. Use
        // the verifier's own base URL and the published credential identity.
        if runtime.task.is_none()
            || !state.is_protected()
            || state.active_profile_id != profile.id
            || state.remote_url.as_deref() != Some(profile.remote_url.as_str())
            || !state.profiles.iter().any(|active| {
                active.id == profile.id
                    && active.auth == profile.auth
                    && active.credential_ref == profile.credential_ref
            })
        {
            return None;
        }
        runtime.service.clone()
    }

    /// Whether the verified session's service can still be reached. Blocks the
    /// calling thread, which must not be a runtime worker.
    pub fn service_answers(self: &Arc<Self>) -> bool {
        let Some(service) = self.lock().ok().and_then(|runtime| runtime.service.clone()) else {
            return false;
        };
        let Ok(request) = axum::http::Request::get("/v1/models").body(axum::body::Body::empty())
        else {
            return false;
        };
        // An error the service answered or a local refusal leaves the
        // session to the verifier, which closes it when it must. No answer
        // in time is a connection the address change left dead: nothing
        // else would notice it before a request waited out its timeout.
        self.task_runtime.block_on(async move {
            tokio::time::timeout(SERVICE_PROBE_TIMEOUT, service.call(request, None))
                .await
                .is_ok_and(|response| {
                    response.extensions().get()
                        != Some(&agent_bridge::proxy::VerifierRefusal::Unreachable)
                })
        })
    }

    /// Refresh discovery without revoking the current verified session.
    pub async fn refresh_catalog(self: &Arc<Self>) -> Result<AppState, Error> {
        let (generation, epoch) = {
            let runtime = self.lock()?;
            if !runtime.identity_ready {
                return Err(Error::invalid_state(
                    "Start protection and wait for verification first",
                ));
            }
            (runtime.generation, runtime.epoch)
        };
        self.load_catalog(generation, epoch).await?;
        Ok(self.snapshot())
    }

    async fn load_catalog(self: &Arc<Self>, generation: u64, epoch: u64) -> Result<(), String> {
        let read = {
            let mut runtime = self.lock()?;
            if runtime.generation != generation || runtime.epoch != epoch || !runtime.identity_ready
            {
                return Ok(());
            }
            runtime.catalog_read += 1;
            runtime.catalog_read
        };
        let result = self.proxy.fetch_catalog(generation, epoch).await;
        let mut runtime = self.lock()?;
        if runtime.generation != generation
            || runtime.epoch != epoch
            || !runtime.identity_ready
            || runtime.catalog_read != read
        {
            return Ok(());
        }
        if runtime.service.is_none() {
            return Ok(());
        }
        let mut embedding_read = None;
        let outcome = match result {
            Ok(catalog) => {
                // A refresh leaves an error other work reported in place.
                if runtime.state.status != VerificationStatus::Verified {
                    runtime.state.error = None;
                }
                runtime.state.status = VerificationStatus::Verified;
                runtime.state.reconnecting = false;
                runtime.state.progress = None;
                let combined = if runtime.embedding_models.is_empty() {
                    None
                } else {
                    catalog.with_models(&runtime.embedding_models).ok()
                };
                let summary = catalog_summary(
                    combined.as_ref().unwrap_or(&catalog),
                    runtime.last_catalog.as_ref(),
                );
                runtime.last_catalog = Some(summary.clone());
                runtime.state.catalog = Some(summary);
                runtime.catalog = Some(catalog.clone());
                runtime.embedding_read += 1;
                embedding_read = Some(runtime.embedding_read);
                if !runtime.verification_only {
                    runtime.state.protected_since.get_or_insert_with(now_secs);
                    self.proxy.publish(Session {
                        generation: runtime.generation,
                        epoch: runtime.epoch,
                        session_id: Some(runtime.session_id.clone()),
                        service: runtime.service.clone(),
                        verified: true,
                        catalog: Some(catalog),
                    });
                }
                Ok(())
            }
            Err(error) => {
                let message = format!("Cannot read the verified model list: {error}");
                if runtime.state.status == VerificationStatus::Verified {
                    // A failed refresh keeps the session and catalog it had;
                    // only its caller hears of it.
                    Err(message)
                } else {
                    // The first catalog read failed: never leave a running
                    // verifier behind a stopped-looking UI. Terminate it and
                    // land in a plain, retryable error state.
                    drop(runtime);
                    let _ = self.fail(generation, message.clone());
                    return Err(message);
                }
            }
        };
        drop(runtime);
        self.publish();
        if let Some(read) = embedding_read {
            let manager = Arc::clone(self);
            self.task_runtime.spawn(async move {
                manager.load_embedding_models(generation, epoch, read).await;
            });
        }
        outcome
    }

    /// Add the embedding model list of read `read` to the shown catalog,
    /// unless a later read started or the service changed. Agents
    /// call no embedding models, so it stays out of the proxy's catalog and
    /// their revision; the proxy admits embedding requests from its own read.
    async fn load_embedding_models(&self, generation: u64, epoch: u64, read: u64) {
        let result = self.proxy.fetch_embedding_models(generation, epoch).await;
        let Ok(mut runtime) = self.lock() else {
            return;
        };
        if runtime.generation != generation
            || runtime.epoch != epoch
            || runtime.embedding_read != read
        {
            return;
        }
        let models = match result {
            Ok(models) => models,
            Err(error) => {
                tracing::warn!("Cannot read the verified embedding model list: {error}");
                return;
            }
        };
        let Some(Ok(catalog)) = runtime
            .catalog
            .as_ref()
            .map(|catalog| catalog.with_models(&models))
        else {
            return;
        };
        runtime.embedding_models = models;
        let summary = catalog_summary(&catalog, runtime.last_catalog.as_ref());
        if runtime.state.catalog.as_ref().is_some_and(|shown| {
            shown.revision == summary.revision && shown.removed == summary.removed
        }) {
            return;
        }
        runtime.last_catalog = Some(summary.clone());
        runtime.state.catalog = Some(summary);
        drop(runtime);
        self.publish();
    }

    fn update(&self, change: impl FnOnce(&mut AppState)) {
        let Ok(mut runtime) = self.lock() else {
            return;
        };
        change(&mut runtime.state);
        let changes = self.send(&mut runtime);
        drop(runtime);
        changes.write();
    }

    fn publish(&self) {
        // Sent under the lock so publications keep their order; logged after it.
        let changes = match self.lock() {
            Ok(mut runtime) => self.send(&mut runtime),
            Err(_) => return,
        };
        changes.write();
    }

    /// Every state change goes through here, under the lock, and takes the
    /// next sequence. A new status or error is also logged, so the service log
    /// keeps what clients were shown; the caller writes it once it holds no
    /// lock.
    fn send(&self, runtime: &mut RuntimeState) -> StateLog {
        runtime.state.sequence += 1;
        let state = runtime.state.clone();
        let (status, error) = (state.status, state.error.clone());
        let previous = self.state_tx.send_replace(state);
        StateLog {
            status: (status != previous.status).then_some(status),
            error: error.filter(|error| previous.error.as_ref() != Some(error)),
        }
    }

    fn terminated(&self, generation: u64, error: Option<String>) -> Result<(), String> {
        let mut runtime = self.lock()?;
        if runtime.generation != generation {
            return Ok(());
        }
        runtime.task = None;
        if runtime.state.status != VerificationStatus::Error {
            runtime.state.error = Some(match error {
                Some(error) => format!("Verifier task stopped unexpectedly: {error}"),
                None => "Verifier stopped unexpectedly".to_string(),
            });
            runtime.end_failed_verification();
        }
        self.end_verifier(runtime, generation, None);
        Ok(())
    }

    fn fail(&self, generation: u64, message: String) -> Result<(), String> {
        self.fail_if(generation, None, message)
    }

    fn fail_if(
        &self,
        generation: u64,
        status: Option<VerificationStatus>,
        message: String,
    ) -> Result<(), String> {
        let mut runtime = self.lock()?;
        if runtime.generation != generation
            || status.is_some_and(|status| runtime.state.status != status)
        {
            return Ok(());
        }
        let task = runtime.task.take();
        runtime.state.error = Some(message);
        runtime.end_failed_verification();
        runtime.failure = None;
        self.end_verifier(runtime, generation, task);
        Ok(())
    }

    /// The verifier of `generation` ended or failed: forwarding is revoked
    /// under a new epoch, then `task`, if it still runs, is stopped.
    fn end_verifier(
        &self,
        mut runtime: MutexGuard<'_, RuntimeState>,
        generation: u64,
        task: Option<Box<dyn VerifierTask>>,
    ) {
        runtime.service = None;
        runtime.verification_only = false;
        runtime.lose_verification();
        let session_id = runtime
            .state
            .session_active
            .then(|| runtime.session_id.clone());
        let epoch = runtime.epoch;
        drop(runtime);
        self.publish_unverified(generation, epoch, session_id);
        if let Some(mut task) = task {
            let _ = task.stop();
        }
        self.publish();
    }

    /// Publishes the proxy session of `generation` unverified: it forwards
    /// nothing until a verified catalog opens it.
    fn publish_unverified(&self, generation: u64, epoch: u64, session_id: Option<String>) {
        self.proxy.publish(Session {
            generation,
            epoch,
            session_id,
            ..Session::default()
        });
    }

    fn lock(&self) -> Result<MutexGuard<'_, RuntimeState>, String> {
        self.inner
            .lock()
            .map_err(|_| "Protection state is unavailable".to_string())
    }
}

/// The saved profiles, the active one and its service configuration.
fn set_profiles(
    state: &mut AppState,
    profiles: Vec<ConfidentialProfile>,
    active_profile_id: String,
    config: StartConfig,
) {
    state.api_key_saved = active_key_saved(&profiles, &active_profile_id);
    state.profiles = profiles;
    state.active_profile_id = active_profile_id;
    state.config = config;
}

/// Whether the active profile has a saved credential.
pub(crate) fn active_key_saved(profiles: &[ConfidentialProfile], active_profile_id: &str) -> bool {
    profiles
        .iter()
        .any(|profile| profile.id == active_profile_id && profile.credential_saved)
}

/// Summarizes a verified catalog for clients, carrying forward removed ids.
fn catalog_summary(catalog: &Catalog, previous: Option<&CatalogSummary>) -> CatalogSummary {
    let models: Vec<ModelSummary> = catalog
        .models
        .iter()
        .map(|model| {
            let supported_endpoints = Some(
                Surface::ALL
                    .into_iter()
                    .filter(|surface| model.supports(*surface))
                    .map(|surface| surface.path().to_string())
                    .collect(),
            );
            let kind = model.kind();
            ModelSummary {
                id: model.id().to_string(),
                name: model.display_name().to_string(),
                supported_endpoints,
                context_length: model.remote.context_length,
                max_output_length: model.remote.max_output_length,
                is_tee: model.bool_field("is_tee"),
                uncensored: model.bool_field("uncensored"),
                input_price_per_million: model.price_per_million("prompt"),
                output_price_per_million: model.price_per_million("completion"),
                cache_read_price_per_million: model.price_per_million("input_cache_read"),
                cache_write_price_per_million: model.price_per_million("input_cache_write"),
                image_price: model.price("image_generation", 0),
                audio_price_per_second: model.price("audio_transcription", 0),
                speech_price_per_character: model.price("speech", 0),
                kind,
                input_modalities: model.string_array("input_modalities"),
                output_modalities: model.string_array("output_modalities"),
                capabilities: model.string_array("supported_features"),
                description: model.string_field("description"),
                deprecation_date: model.deprecation_date(),
            }
        })
        .collect();
    // Carry forward ids that disappeared until the service lists them
    // again, so a removed model is never quietly forgotten.
    let current: HashSet<_> = models.iter().map(|model| model.id.as_str()).collect();
    let removed: BTreeSet<_> = previous
        .into_iter()
        .flat_map(|previous| {
            previous
                .models
                .iter()
                .map(|model| &model.id)
                .chain(&previous.removed)
        })
        .filter(|id| !current.contains(id.as_str()))
        .cloned()
        .collect();
    CatalogSummary {
        revision: catalog.revision.clone(),
        fetched_at: catalog.fetched_at,
        models,
        removed: removed.into_iter().collect(),
    }
}

#[cfg(test)]
mod tests;
