//! The management API client. It speaks HTTP/1.1 to the service's local
//! endpoint with hyper's client connection API over the verified Unix socket
//! or named pipe (what `hyperlocal` does for Unix sockets), one connection per
//! call like `docker` over `docker.sock`: `GET /api/version` first, so a
//! client refuses another build, then the call.
//!
//! Calls block: each runs a current-thread Tokio runtime of its own, so they
//! are made from threads that run no async tasks (the CLI, blocking pools).

use std::{
    collections::VecDeque,
    fmt,
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    body::{Bytes, Incoming},
    client::conn::http1::SendRequest,
    header, Method, Request, StatusCode,
};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::{
    agents::{Agent, AgentPreview, ConnectOptions},
    contracts::AppState,
    paths::agent_environment::{self, ClientEnvironment},
    protocol::{self, rpc, Call, Command, ErrorCode, ShutdownMode, Version},
    sse::DataLines,
    transport,
};

#[cfg(any(
    target_os = "linux",
    all(target_os = "macos", not(feature = "mac-app-store"))
))]
mod shell_environment;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// Bounds the initial version handshake, including response headers and body.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Bounds the response headers when opening an event stream.
const EVENTS_HEADER_TIMEOUT: Duration = HELLO_TIMEOUT;
/// The service sends an SSE comment every 15 s; silence past this means it hung.
const EVENTS_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
/// How long a client waits to retry an event stream the backend has no room for.
const EVENTS_BUSY_RETRY: Duration = Duration::from_secs(1);
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Bounds a live but slow backend start, such as the first launch after an
/// update while the OS scans the new binaries on a busy machine.
const BACKEND_START_TIMEOUT: Duration = Duration::from_secs(60);
/// How long an installer or updater may hold the startup gate before a client
/// reports it instead of waiting.
const STARTUP_GATE_WAIT: Duration = Duration::from_secs(5);
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const RESTART_LIMIT: usize = 4;
const SUPERVISION_RECHECK: Duration = Duration::from_secs(10);
const STARTUP_IN_PROGRESS: &str = "Background service startup or an update is already in progress.";
const OTHER_BUILD: &str = "A background service of another Private AI Proxy version is running. Run pap service start to replace it.";
const OTHER_INSTALLATION: &str = "The running background service belongs to another installation. Update it through its owning package manager.";
/// A package manager updated this installation while an older client was
/// open: the newer backend stays, and only restarting the client catches up.
const APP_UPDATED: &str = concat!(
    crate::product_name!(),
    " was updated. Restart it to use the new version."
);
/// Set once this process, the desktop app, had a backend of its own build.
/// From then on a newer backend means the installation was updated under it.
/// A process that just launched is the installed build, even after a
/// downgrade, so until then it replaces any other build.
static APP_STARTED: AtomicBool = AtomicBool::new(false);

/// Why a management call failed.
#[derive(Clone, Debug)]
pub enum CallError {
    /// The backend's typed answer.
    Api(protocol::Error),
    /// Reported locally: the backend could not be reached, or the shell failed.
    Local(String),
}

impl CallError {
    /// The API error a web client receives; local messages are authored for users.
    pub fn into_api(self) -> protocol::Error {
        match self {
            Self::Api(error) => error,
            Self::Local(message) => protocol::Error::new(ErrorCode::OperationFailed, message),
        }
    }
}

/// Serialized as the API error `{"code", "message"}`, so every transport
/// (the HTTP API, native commands, `--json`) reports failures in one shape.
impl Serialize for CallError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.clone().into_api().serialize(serializer)
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Api(error) => error.fmt(formatter),
            Self::Local(message) => formatter.write_str(message),
        }
    }
}

impl From<String> for CallError {
    fn from(message: String) -> Self {
        Self::Local(message)
    }
}

impl From<&str> for CallError {
    fn from(message: &str) -> Self {
        Self::Local(message.into())
    }
}

impl From<CallError> for String {
    fn from(error: CallError) -> Self {
        error.to_string()
    }
}

pub struct Client {
    states: watch::Sender<AppState>,
    expected_shutdown: Mutex<Option<String>>,
    resolve_agent_environment: fn() -> ClientEnvironment,
    agent_environment: OnceLock<ClientEnvironment>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

/// What [`Client::watch_connection`] reports.
pub enum Watched {
    /// The backend's state, and after that each change.
    State(Box<AppState>),
    /// Every event stream of the backend is taken; the watch retries until
    /// another client closes one.
    Busy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartMode {
    Normal,
    AppStartup,
    Supervised,
    AfterDisablingLogin,
}

impl Client {
    pub fn new() -> Self {
        let (states, _) = watch::channel(AppState::default());
        Self {
            states,
            expected_shutdown: Mutex::new(None),
            resolve_agent_environment: || agent_environment::capture(std::env::var_os),
            agent_environment: OnceLock::new(),
        }
    }

    pub fn version(&self) -> Result<Version, String> {
        block_on(open_current())?.map(|connection| connection.version)
    }

    pub fn is_running(&self) -> Result<bool, String> {
        block_on(async {
            match open().await {
                Ok(_) => Ok(true),
                Err(error) if absent(&error) => Ok(false),
                Err(error) => Err(connection_error(error)),
            }
        })?
    }

    pub fn ensure_service() -> Result<(), String> {
        Self::start_service_if_needed().map(|_| ())
    }

    /// Ensures the backend is available. True when startup was needed.
    pub fn start_service_if_needed() -> Result<bool, String> {
        Self::ensure_service_in_mode(StartMode::Normal)
    }

    fn ensure_service_in_mode(mode: StartMode) -> Result<bool, String> {
        let current = |version: &Version| version.version == protocol::BUILD_VERSION;
        if block_on(open())?.is_ok_and(|connection| current(&connection.version)) {
            return Ok(false);
        }
        let data = crate::paths::app_data_dir()?;
        let _startup = acquire_startup(&data, STARTUP_GATE_WAIT, crate::lock::startup_shared)?;
        Self::ensure_service_locked(mode).map(|(_, started)| started)
    }

    /// Returns the backend instance ID and whether it needed to start.
    fn ensure_service_locked(mode: StartMode) -> Result<(String, bool), String> {
        let current = |version: &Version| version.version == protocol::BUILD_VERSION;
        match block_on(open())? {
            Ok(connection) if current(&connection.version) => {
                return Ok((connection.version.instance_id, false));
            }
            Ok(connection) => {
                // An app left open across an update never replaces the newer backend.
                if let Some(error) = newer_backend(&connection.version) {
                    return Err(error.into());
                }
                let expected = installed_backend()?;
                if !executable_matches(&connection.version.executable, &expected)? {
                    return Err(OTHER_INSTALLATION.into());
                }
                drop(connection);
                Client::new().shutdown_owned(Some(&expected), ShutdownMode::UpdateRestart)?;
            }
            Err(error) if absent(&error) => {}
            Err(error) => return Err(connection_error(error)),
        }
        // Under the service manager a crashed backend is started again.
        let child = match mode {
            StartMode::AfterDisablingLogin => Some(crate::launch::spawn_background_with_args(&[
                "--skip-protect-on-launch",
            ])?),
            _ => match crate::supervisor::start() {
                Ok(true) => None,
                Ok(false) if mode == StartMode::Supervised => return Err(
                    "Login startup for the background service became unavailable during handoff"
                        .into(),
                ),
                Ok(false) => Some(crate::launch::spawn_background()?),
                Err(error) if mode == StartMode::AppStartup => {
                    tracing::warn!("Cannot start the PAP login service: {error}");
                    Some(crate::launch::spawn_background()?)
                }
                Err(error) => return Err(error),
            },
        };
        Self::wait_for_service(child).map(|instance| (instance, true))
    }

    fn wait_for_service(
        mut child: Option<crate::launch::BackgroundService>,
    ) -> Result<String, String> {
        // A backend that exits is reported immediately below; this only bounds a
        // live but slow start.
        let deadline = Instant::now() + BACKEND_START_TIMEOUT;
        loop {
            match block_on(open())? {
                Ok(connection) if connection.version.version == protocol::BUILD_VERSION => {
                    reap(child);
                    return Ok(connection.version.instance_id);
                }
                // The installation was updated after this client started: the
                // newer backend is the one to keep.
                Ok(connection) => {
                    if let Some(error) = newer_backend(&connection.version) {
                        reap(child);
                        return Err(error.into());
                    }
                    if let Some(mut child) = child {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    return Err("The bundled background service started with a different build. Reinstall the app and try again.".into());
                }
                Err(error) if absent(&error) => {}
                // A live backend can accept the socket and then stall before
                // answering /api/version. Keep the startup deadline as the
                // outer bound instead of returning early on one HELLO timeout.
                Err(error) if error.kind() == io::ErrorKind::TimedOut => {}
                Err(error) => {
                    reap(child);
                    return Err(connection_error(error));
                }
            }
            if let Some(running) = child.as_mut() {
                if let Some(status) = running.try_wait().map_err(|error| {
                    format!("Cannot inspect background service startup: {error}")
                })? {
                    // Another client started a backend at the same time and it
                    // holds the instance lock: wait for that one instead.
                    if status.code() == Some(crate::launch::EXIT_ALREADY_RUNNING) {
                        child = None;
                    } else {
                        let diagnostic = running.startup_diagnostic();
                        return Err(match diagnostic {
                            Some(diagnostic) => {
                                format!("Background service exited during startup ({status}): {diagnostic}")
                            }
                            None => format!("Background service exited during startup ({status})"),
                        });
                    }
                }
            }
            if Instant::now() >= deadline {
                // Never kill an unrelated winner or retry a mutation after an ambiguous timeout.
                let diagnostic = child.as_ref().and_then(|child| child.diagnostic_snapshot());
                if let Some(mut child) = child {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                return Err(match diagnostic {
                    Some(diagnostic) => {
                        format!(
                            "Background service readiness timed out: {diagnostic}. Run pap doctor."
                        )
                    }
                    None => "Background service readiness timed out. Run pap doctor.".into(),
                });
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A client that starts the backend when needed and then follows its
    /// state, both on `handle`'s blocking pool, so it returns at once. Until
    /// the backend answers, the state reports it disconnected without an
    /// error: starting.
    pub fn attach(handle: tokio::runtime::Handle) -> Arc<Self> {
        Self::attach_with_startup(handle, |_| {})
    }

    pub fn attach_with_startup(
        handle: tokio::runtime::Handle,
        before_start: impl FnOnce(&Self) + Send + 'static,
    ) -> Arc<Self> {
        let client = Self::new();
        #[cfg(any(
            target_os = "linux",
            all(target_os = "macos", not(feature = "mac-app-store"))
        ))]
        let client = Self {
            resolve_agent_environment: shell_environment::resolve,
            ..client
        };
        let client = Arc::new(client);
        client
            .states
            .send_modify(|state| state.backend_connected = Some(false));
        let weak = Arc::downgrade(&client);
        handle.spawn_blocking(move || {
            let Some(client) = weak.upgrade() else {
                return;
            };
            before_start(&client);
            match Self::ensure_service_in_mode(StartMode::AppStartup)
                .inspect(|_| APP_STARTED.store(true, Ordering::Release))
                .and_then(|_| client.state().map_err(String::from))
            {
                Ok(state) => {
                    client.states.send_replace(state);
                }
                Err(error) => {
                    tracing::error!("Cannot start the PAP backend: {error}");
                    client.report_disconnect(error);
                }
            }
            drop(client);
            Self::follow(weak);
        });
        client
    }

    /// Mirrors the backend's state until the client is dropped, reconnecting
    /// after each disconnection. A detached backend that crashed gets a
    /// limited number of restart attempts while the app is open.
    fn follow(weak: std::sync::Weak<Self>) {
        let mut attempts = VecDeque::new();
        let mut recovering = None;
        let mut supervised_until = None;
        loop {
            if weak.strong_count() == 0 {
                break;
            }
            let result = Self::watch_connection(|watched| {
                let Some(client) = weak.upgrade() else {
                    return false;
                };
                match watched {
                    Watched::State(state) => {
                        // The event stream is opened only after the version
                        // handshake accepts this backend's build. A follower
                        // that did not start it still establishes ownership
                        // once its first state arrives.
                        APP_STARTED.store(true, Ordering::Release);
                        client.states.send_replace(*state);
                        recovering = None;
                        supervised_until = None;
                    }
                    Watched::Busy => {}
                }
                true
            });
            let Some(client) = weak.upgrade() else {
                break;
            };
            if let Err(error) = result {
                // A newer backend of this installation is not this client's to restart.
                let updated = error == APP_UPDATED;
                recovering = recovering
                    .take()
                    .or_else(|| {
                        let state = client.states.borrow();
                        state
                            .backend_instance
                            .as_ref()
                            .filter(|_| state.backend_connected != Some(false))
                            .cloned()
                    })
                    .filter(|instance| !updated && !client.expected_shutdown_of(Some(instance)));
                client.report_disconnect(error);
                if let Err(error) =
                    Self::restart_detached(&mut recovering, &mut attempts, &mut supervised_until)
                {
                    tracing::warn!("Cannot recover the PAP backend: {error}");
                }
            }
            drop(client);
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Carries the verified replacement ID even if it exits before the next
    /// event stream opens. An intentional or superseded exit ends recovery.
    fn restart_detached(
        recovering: &mut Option<String>,
        attempts: &mut VecDeque<Instant>,
        supervised_until: &mut Option<Instant>,
    ) -> Result<(), String> {
        let Some(disconnected) = recovering.as_deref() else {
            return Ok(());
        };
        let now = Instant::now();
        if supervised_until.is_some_and(|until| now < until) {
            return Ok(());
        }
        while attempts
            .front()
            .is_some_and(|last| now.duration_since(*last) >= RESTART_WINDOW)
        {
            attempts.pop_front();
        }
        if attempts.len() >= RESTART_LIMIT {
            return Ok(());
        }
        let data = crate::paths::app_data_dir()?;
        let Some(_startup) = crate::lock::startup(&data)
            .map_err(|error| format!("Cannot acquire background service startup lock: {error}"))?
        else {
            return Ok(());
        };
        // Wait until the old backend has released ownership so it cannot
        // begin an orderly shutdown between the receipt check and startup.
        let Some(instance) = crate::lock::instance(&data)
            .map_err(|error| format!("Cannot inspect background service ownership: {error}"))?
        else {
            return Ok(());
        };
        let may_restart = crate::lock::backend_may_restart(&data, disconnected)
            .map_err(|error| format!("Cannot read background service lifecycle: {error}"))?;
        drop(instance);
        if !may_restart {
            *recovering = None;
            return Ok(());
        }
        if crate::supervisor::enabled() {
            *supervised_until = Some(now + SUPERVISION_RECHECK);
            return Ok(());
        }
        attempts.push_back(now);
        let (instance, _) = Self::ensure_service_locked(StartMode::Normal)?;
        *recovering = Some(instance);
        Ok(())
    }

    fn expected_shutdown_of(&self, instance: Option<&str>) -> bool {
        self.expected_shutdown
            .lock()
            .is_ok_and(|expected| instance.is_some() && expected.as_deref() == instance)
    }

    fn report_disconnect(&self, error: String) {
        let mut state = self.states.borrow().clone();
        // Only a shutdown initiated by this client for this exact instance is expected.
        if self.expected_shutdown_of(state.backend_instance.as_deref()) {
            return;
        }
        let updated = error == APP_UPDATED;
        // An update outranks the disconnection it followed.
        if state.backend_connected == Some(false)
            && state.error.is_some()
            && (!updated || state.app_outdated == Some(true))
        {
            return;
        }
        state.disconnect(error);
        if updated {
            state.app_outdated = Some(true);
        }
        self.states.send_replace(state);
    }

    /// Streams the backend's state from `GET /api/events` until `receive`
    /// returns `false`; each state names the backend instance it came from.
    pub fn watch_connection(mut receive: impl FnMut(Watched) -> bool) -> Result<(), String> {
        #[derive(Deserialize)]
        struct Event {
            event: String,
            payload: Value,
        }
        block_on(async {
            // The connection stays open while its event stream is read.
            let (connection, response) = loop {
                let mut connection = open_current().await?;
                let response = connection
                    .events(EVENTS_HEADER_TIMEOUT)
                    .await
                    .map_err(connection_error)?;
                if response.status() == StatusCode::SERVICE_UNAVAILABLE {
                    if !receive(Watched::Busy) {
                        return Ok(());
                    }
                    tokio::time::sleep(EVENTS_BUSY_RETRY).await;
                    continue;
                }
                break (connection, response);
            };
            let instance = connection.version.instance_id.clone();
            if response.status() != StatusCode::OK {
                return Err(connection_error(io::ErrorKind::InvalidData.into()));
            }
            let mut body = response.into_body();
            let mut lines = DataLines::new();
            loop {
                let frame = match tokio::time::timeout(EVENTS_IDLE_TIMEOUT, body.frame()).await {
                    Err(_) => return Err(connection_error(io::ErrorKind::TimedOut.into())),
                    Ok(None) => return Err(connection_error(io::ErrorKind::UnexpectedEof.into())),
                    Ok(Some(frame)) => {
                        frame.map_err(|error| connection_error(http_error(error)))?
                    }
                };
                let Ok(data) = frame.into_data() else {
                    continue;
                };
                let mut events = Vec::new();
                lines.push(&data, |value| {
                    if let Ok(event) = serde_json::from_str::<Event>(value) {
                        if event.event == crate::ui_api::STATE_EVENT {
                            if let Ok(mut state) = serde_json::from_value::<AppState>(event.payload)
                            {
                                state.backend_instance = Some(instance.clone());
                                events.push(Watched::State(Box::new(state)));
                            }
                        }
                    }
                });
                for event in events {
                    if !receive(event) {
                        return Ok(());
                    }
                }
            }
        })?
    }

    /// Sends one typed request and decodes exactly its declared response.
    pub fn call<C: Call>(&self, request: C) -> Result<C::Response, CallError> {
        self.call_to(request, None)
    }

    /// Rejects a replacement backend before sending a request checked against
    /// the original backend's version handshake.
    pub fn call_in_instance<C: Call>(
        &self,
        request: C,
        instance_id: &str,
    ) -> Result<C::Response, CallError> {
        self.call_to(request, Some(instance_id))
    }

    /// Keep preview and apply pinned to the backend checked by the CLI when available.
    pub fn call_to<C: Call>(
        &self,
        request: C,
        instance_id: Option<&str>,
    ) -> Result<C::Response, CallError> {
        let value = self.execute_on(request.into(), instance_id)?;
        serde_json::from_value(value)
            .map_err(|_| CallError::Local("Unexpected management response shape".into()))
    }

    /// Runs one command and returns its result as sent.
    pub fn execute(&self, command: Command) -> Result<Value, CallError> {
        self.execute_on(command, None)
    }

    fn execute_on(
        &self,
        mut command: Command,
        instance_id: Option<&str>,
    ) -> Result<Value, CallError> {
        let connecting = match &command {
            Command::PreviewAgent {
                agent_id,
                connect: true,
                ..
            }
            | Command::ApplyAgent {
                agent_id,
                connect: true,
                ..
            }
            | Command::SetAgentConnection {
                agent_id,
                connect: true,
            } => Some(Agent::from_id(agent_id)?),
            _ => None,
        };
        let inspect = matches!(command, Command::ListAgents {});
        // Only agent requests need the shell snapshot. Backend startup and
        // state updates can proceed independently of the login shell.
        let environment = (connecting.is_some() || inspect).then(|| self.agent_environment());
        block_on(async {
            let mut connection = open_current().await?;
            if instance_id.is_some_and(|expected| expected != connection.version.instance_id) {
                return Err(
                    "The background service restarted. Retry the command to check the new background service.".into(),
                );
            }
            if connection.version.accepts_agent_environment == Some(true) && inspect {
                if let Some(environment) = environment {
                    let environments = Agent::ALL
                        .into_iter()
                        .filter_map(|agent| {
                            agent_environment::forwarded(agent, environment)
                                .ok()
                                .map(|values| (agent.id().to_string(), values))
                        })
                        .collect();
                    return connection
                        .call(&rpc::InspectAgents { environments }.into())
                        .await;
                }
            }
            if let Some((agent, environment)) = connecting.zip(environment) {
                if let Some(message) = self.agent_secret_mismatch(agent, &connection.version) {
                    return Err(message.into());
                }
                if connection.version.accepts_agent_environment == Some(true) {
                    let environment = Some(agent_environment::forwarded(agent, environment)?);
                    match &mut command {
                        Command::PreviewAgent { options, .. }
                        | Command::ApplyAgent { options, .. } => {
                            options.environment = environment;
                        }
                        Command::SetAgentConnection { agent_id, connect } => {
                            // These RPCs are available only on the owner transport.
                            let options = ConnectOptions {
                                environment,
                                ..ConnectOptions::default()
                            };
                            let preview = connection
                                .call(
                                    &rpc::PreviewAgent {
                                        agent_id: agent_id.clone(),
                                        connect: *connect,
                                        options: options.clone(),
                                    }
                                    .into(),
                                )
                                .await?;
                            let preview: AgentPreview =
                                serde_json::from_value(preview).map_err(|_| {
                                    CallError::Local("Unexpected management response shape".into())
                                })?;
                            return connection
                                .call(
                                    &rpc::ApplyAgent {
                                        agent_id: agent_id.clone(),
                                        connect: *connect,
                                        revision: preview.revision,
                                        options,
                                    }
                                    .into(),
                                )
                                .await;
                        }
                        _ => {}
                    }
                }
            }
            connection.call(&command).await
        })?
    }

    fn agent_environment(&self) -> &ClientEnvironment {
        self.agent_environment
            .get_or_init(self.resolve_agent_environment)
    }

    pub fn agent_secret_mismatch(&self, agent: Agent, version: &Version) -> Option<String> {
        let backend = version.agent_validation_overrides.as_ref()?;
        let local = self.agent_environment();
        let name = agent_environment::validation_sources(agent)
            .iter()
            .copied()
            .find(|name| {
                agent_environment::sensitive(name)
                    && backend.contains(*name) != local.contains_key(*name)
            })?;
        let hint = agent_environment_hint(name, version.supervised == Some(true));
        Some(format!(
            "{name} is set in one environment only. PAP cannot verify that {} uses the same configuration in this session. {hint}",
            agent.name()
        ))
    }

    pub fn cached_state(&self) -> AppState {
        self.states.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<AppState> {
        self.states.subscribe()
    }

    pub fn state(&self) -> Result<AppState, CallError> {
        self.call(rpc::GetState).map(|answer| answer.state)
    }

    pub fn state_or_cached(&self) -> Result<AppState, CallError> {
        match self.state() {
            Ok(state) => Ok(state),
            Err(error) => {
                let cached = self.cached_state();
                if cached.backend_connected == Some(false) {
                    Ok(cached)
                } else {
                    Err(error)
                }
            }
        }
    }

    pub fn shutdown(&self) -> Result<(), String> {
        self.shutdown_owned(None, ShutdownMode::Quit)
    }

    /// Stops this installation's backend and ends its protection session.
    pub fn shutdown_installed(&self) -> Result<(), String> {
        self.shutdown_owned(Some(&installed_backend()?), ShutdownMode::Quit)
    }

    /// Stops this installation for an uninstall, removing PAP-created agent
    /// provider entries while restoring the rest of each configuration.
    pub fn shutdown_installed_for_uninstall(&self) -> Result<(), String> {
        self.shutdown_owned(Some(&installed_backend()?), ShutdownMode::Uninstall)
    }

    /// Turns off backend login startup and gives the open app a detached
    /// backend without starting a new protection session in this operation.
    pub fn disable_login_service(&self) -> Result<(), String> {
        let data = crate::paths::app_data_dir()?;
        let _startup = acquire_startup(&data, STARTUP_GATE_WAIT, crate::lock::startup)?;
        self.refuse_if_outdated()?;
        self.shutdown_installed()?;
        crate::supervisor::disable()?;
        Self::ensure_service_locked(StartMode::AfterDisablingLogin).map(|_| ())
    }

    /// Stops this installation's backend as a restart does: the protection
    /// session stays for the next backend to resume, and connected agents
    /// stay pointed at the Local API.
    pub fn stop_for_restart(&self) -> Result<(), String> {
        self.shutdown_owned(Some(&installed_backend()?), ShutdownMode::UpdateRestart)
    }

    pub fn restart_service(&self) -> Result<(), String> {
        self.refuse_if_outdated()?;
        let expected = installed_backend()?;
        if self.is_running()? {
            self.shutdown_owned(Some(&expected), ShutdownMode::UpdateRestart)?;
        }
        Self::ensure_service()
    }

    /// Stops the owned NSIS backend for an upgrade and records that the
    /// installer should resume it after replacing its files.
    pub fn stop_for_installer(&self, resume_marker: &Path) -> Result<bool, String> {
        let data = crate::paths::app_data_dir()?;
        // NSIS already holds the gate when it calls the installed CLI.
        let _startup = crate::lock::startup(&data)
            .map_err(|error| format!("Cannot secure installer startup gate: {error}"))?;
        let running = match block_on(open())? {
            Ok(connection) => connection.version,
            Err(error) if absent(&error) => return Ok(false),
            Err(error) => return Err(connection_error(error)),
        };
        self.shutdown_matching(
            Some(&installed_backend()?),
            ShutdownMode::UpdateRestart,
            Some(&running.instance_id),
        )?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(resume_marker)
            .map_err(|error| format!("Cannot create installer resume marker: {error}"))?;
        Ok(true)
    }

    /// Restarts an already-running script installation. Windows leaves the
    /// backend stopped until the installer has replaced the locked directory.
    pub fn restart_for_installer(&self, install_dir: Option<&Path>) -> Result<bool, String> {
        let data = crate::paths::app_data_dir()?;
        let _startup = acquire_startup(&data, STARTUP_GATE_WAIT, crate::lock::startup)?;
        let running = match block_on(open())? {
            Ok(connection) => connection.version,
            Err(error) if absent(&error) => return Ok(false),
            Err(error) => return Err(connection_error(error)),
        };
        let expected =
            crate::updates::installer_backend(&installed_backend()?, &running.version, install_dir)
                .ok_or(OTHER_INSTALLATION)?;
        self.shutdown_matching(
            Some(&expected),
            ShutdownMode::UpdateRestart,
            Some(&running.instance_id),
        )?;
        #[cfg(not(windows))]
        Self::ensure_service_locked(StartMode::Normal)?;
        Ok(true)
    }

    /// Moves a detached backend to its enabled login service. Checking the
    /// manager and replacing the process share the startup gate so another
    /// PAP command cannot make the same handoff a second time.
    pub fn handoff_to_supervisor(&self) -> Result<bool, String> {
        let data = crate::paths::app_data_dir()?;
        let _startup = acquire_startup(&data, STARTUP_GATE_WAIT, crate::lock::startup)?;
        let instance = match block_on(open())? {
            Ok(connection) => connection.version,
            Err(error) if absent(&error) => return Ok(false),
            Err(error) => return Err(connection_error(error)),
        };
        if let Some(error) = newer_backend(&instance) {
            return Err(error.into());
        }
        let Some(supervisor_pid) = crate::supervisor::running_pid()? else {
            return Ok(false);
        };
        if instance.process_id == supervisor_pid {
            return Ok(false);
        }
        self.shutdown_matching(
            Some(&installed_backend()?),
            ShutdownMode::UpdateRestart,
            Some(&instance.instance_id),
        )?;
        match Self::ensure_service_locked(StartMode::Supervised) {
            Ok(_) => Ok(true),
            Err(manager_error) => match Self::recover_detached(&data) {
                Ok(()) => Err(manager_error),
                Err(recovery_error) => Err(format!(
                    "{manager_error} Cannot restart the detached background service: {recovery_error}"
                )),
            },
        }
    }

    /// Runs under the exclusive startup gate. The supervisor can still start a
    /// backend itself, so also check IPC and the backend's own instance lock.
    fn recover_detached(data: &Path) -> Result<(), String> {
        match block_on(open())? {
            Ok(_) => return Ok(()),
            Err(error) if absent(&error) || error.kind() == io::ErrorKind::TimedOut => {}
            Err(error) => return Err(connection_error(error)),
        }
        // A replacement may still be starting with no management socket.
        let Some(instance) = crate::lock::instance(data)
            .map_err(|error| format!("Cannot inspect background service ownership: {error}"))?
        else {
            return Ok(());
        };
        drop(instance);
        // Bypass the supervisor that just failed. If a backend starts in this
        // gap, the instance lock lets only one process initialize the service.
        Self::wait_for_service(Some(crate::launch::spawn_background()?)).map(|_| ())
    }

    /// Stops the running backend, of this build or another, and waits for it
    /// to exit. With `expected`, only a backend of that installation.
    fn shutdown_owned(&self, expected: Option<&Path>, mode: ShutdownMode) -> Result<(), String> {
        self.shutdown_matching(expected, mode, None)
    }

    fn shutdown_matching(
        &self,
        expected: Option<&Path>,
        mode: ShutdownMode,
        instance: Option<&str>,
    ) -> Result<(), String> {
        let process = block_on(async {
            let mut connection = match open().await {
                Ok(connection) => connection,
                Err(error) => return Err(connection_error(error)),
            };
            let before = connection.version.clone();
            if instance.is_some_and(|instance| instance != before.instance_id) {
                return Err("The background service instance changed before handoff".into());
            }
            if let Some(expected) = expected {
                if !executable_matches(&before.executable, expected)? {
                    return Err(OTHER_INSTALLATION.into());
                }
            }
            let process = crate::launch::observe_exit(before.process_id)?;
            self.expect_shutdown(Some(before.instance_id.clone()))?;
            let shutdown = Command::Shutdown {
                instance_id: before.instance_id,
                mode,
            };
            match connection.call(&shutdown).await {
                // Busy: another client's shutdown of this instance is under way.
                Ok(_) => Ok(process),
                Err(CallError::Api(error)) if error.code == ErrorCode::Busy => Ok(process),
                Err(error) => {
                    self.expect_shutdown(None)?;
                    Err(error.to_string())
                }
            }
        })??;
        let stopped = process
            .wait(crate::launch::BACKEND_SHUTDOWN_TIMEOUT)
            .and_then(|()| match block_on(open())? {
                Err(error) if absent(&error) => Ok(()),
                Err(error) => Err(connection_error(error)),
                Ok(_) => Err("Another background service started during shutdown".into()),
            });
        if stopped.is_err() {
            self.expect_shutdown(None)?;
        }
        stopped
    }

    /// Keeps an app left open across an update from restarting or updating the
    /// newer backend, also after the user stopped that backend.
    fn refuse_if_outdated(&self) -> Result<(), String> {
        if self.states.borrow().app_outdated == Some(true) {
            return Err(APP_UPDATED.into());
        }
        // A backend that cannot be reached is reported by the operation itself.
        match block_on(open())?
            .ok()
            .and_then(|connection| newer_backend(&connection.version))
        {
            Some(error) => Err(error.into()),
            None => Ok(()),
        }
    }

    fn expect_shutdown(&self, instance: Option<String>) -> Result<(), String> {
        *self
            .expected_shutdown
            .lock()
            .map_err(|_| "Shutdown state unavailable")? = instance;
        Ok(())
    }

    pub fn install_update(
        &self,
        install: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let data = crate::paths::app_data_dir()?;
        let startup = crate::lock::startup(&data)
            .map_err(|_| "Cannot secure update startup gate")?
            .ok_or("Another startup or update is in progress.")?;
        self.refuse_if_outdated()?;
        let expected = installed_backend()?;
        let was_running = self.is_running()?;
        if was_running {
            self.shutdown_owned(Some(&expected), ShutdownMode::UpdateRestart)?;
        }
        let ownership = crate::lock::instance_within(&data, crate::lock::INSTANCE_RELEASE_WAIT)
            .map_err(|_| "Cannot secure update ownership")?
            .ok_or(
                "Another background service started before the update. Stop it before retrying.",
            )?;
        let result = install();
        drop(ownership);
        drop(startup);

        match result {
            Ok(()) => Ok(()),
            Err(error) if !was_running => Err(format!("{error} Retry the update.")),
            Err(error) => match Self::ensure_service() {
                Ok(()) => Err(format!(
                    "{error} The background service restarted; retry the update."
                )),
                Err(restart_error) => {
                    let _ = self.expect_shutdown(None);
                    self.report_disconnect(restart_error.clone());
                    Err(format!(
                        "{error} The background service could not restart: {restart_error}"
                    ))
                }
            },
        }
    }
}

/// Wait for the shared startup gate or take it exclusively to replace a backend.
fn acquire_startup(
    data: &Path,
    gate_wait: Duration,
    try_lock: fn(&Path) -> io::Result<Option<crate::lock::StartupLock>>,
) -> Result<crate::lock::StartupLock, String> {
    let deadline = Instant::now() + gate_wait;
    loop {
        if let Some(startup) = try_lock(data)
            .map_err(|error| format!("Cannot acquire background service startup lock: {error}"))?
        {
            return Ok(startup);
        }
        if Instant::now() >= deadline {
            return Err(STARTUP_IN_PROGRESS.into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One HTTP connection to the backend, which answered `GET /api/version`.
struct Connection {
    sender: SendRequest<Full<Bytes>>,
    version: Version,
}

impl Connection {
    async fn events(&mut self, timeout: Duration) -> io::Result<hyper::Response<Incoming>> {
        bounded(
            timeout,
            send(&mut self.sender, Method::GET, protocol::EVENTS_PATH, None),
        )
        .await
    }

    async fn call(&mut self, command: &Command) -> Result<Value, CallError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        enum Answer {
            Result(Value),
            Error(protocol::Error),
        }
        let (name, params) = command.encode().map_err(CallError::Api)?;
        let body = serde_json::to_vec(&params)
            .map_err(|_| CallError::Local("Cannot encode the management request".into()))?;
        let path = format!("{}{name}", protocol::RPC_PATH);
        let exchange = async {
            let response = send(&mut self.sender, Method::POST, &path, Some(body)).await?;
            read(response).await
        };
        let (status, bytes) = tokio::time::timeout(REQUEST_TIMEOUT, exchange)
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))
            .and_then(|result| result)
            .map_err(connection_error)?;
        match serde_json::from_slice(&bytes) {
            Ok(Answer::Result(value)) if status.is_success() => Ok(value),
            Ok(Answer::Error(error)) if !status.is_success() => Err(CallError::Api(error)),
            _ => Err(CallError::Local(
                "Unexpected management response shape".into(),
            )),
        }
    }
}

async fn bounded<T>(
    timeout: Duration,
    future: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    tokio::time::timeout(timeout, future)
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

async fn open() -> io::Result<Connection> {
    let endpoint = transport::endpoint_path()?;
    open_at(&endpoint, HELLO_TIMEOUT).await
}

async fn open_at(endpoint: &Path, timeout: Duration) -> io::Result<Connection> {
    bounded(timeout, async {
        let stream = transport::connect(endpoint).await?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(http_error)?;
        tokio::spawn(connection);
        let response = send(&mut sender, Method::GET, protocol::VERSION_PATH, None).await?;
        let (status, body) = read(response).await?;
        let version = serde_json::from_slice::<Version>(&body)
            .ok()
            .filter(|version| {
                status == StatusCode::OK
                    && version.api_version == protocol::API_VERSION
                    && version.product == crate::brand::APP_IDENTIFIER
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Incompatible Private AI Proxy background service; update the client and background service together",
                )
            })?;
        Ok(Connection { sender, version })
    })
    .await
}

/// A connection to a backend of this build. A backend of another build is
/// reported with the command that replaces it.
async fn open_current() -> Result<Connection, String> {
    match open().await {
        Ok(connection) if connection.version.version == protocol::BUILD_VERSION => Ok(connection),
        Ok(connection) => Err(newer_backend(&connection.version)
            .unwrap_or(OTHER_BUILD)
            .into()),
        Err(error) => Err(connection_error(error)),
    }
}

async fn send(
    sender: &mut SendRequest<Full<Bytes>>,
    method: Method,
    path: &str,
    body: Option<Vec<u8>>,
) -> io::Result<hyper::Response<Incoming>> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        // The endpoint has no host name; HTTP/1.1 requires the header.
        .header(header::HOST, "localhost");
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let request = request
        .body(Full::new(Bytes::from(body.unwrap_or_default())))
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    sender.ready().await.map_err(http_error)?;
    sender.send_request(request).await.map_err(http_error)
}

async fn read(response: hyper::Response<Incoming>) -> io::Result<(StatusCode, Bytes)> {
    let status = response.status();
    let body = Limited::new(response.into_body(), MAX_RESPONSE_BYTES)
        .collect()
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    Ok((status, body.to_bytes()))
}

/// The I/O error behind a hyper error, or what it says about the protocol.
fn http_error(error: hyper::Error) -> io::Error {
    if error.is_parse() || error.is_parse_status() {
        return io::ErrorKind::InvalidData.into();
    }
    if error.is_timeout() {
        return io::ErrorKind::TimedOut.into();
    }
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<io::Error>() {
            return io.kind().into();
        }
        source = cause.source();
    }
    io::ErrorKind::ConnectionAborted.into()
}

pub fn agent_environment_hint(name: &str, supervised: bool) -> String {
    if supervised && cfg!(target_os = "linux") {
        format!("Match {name} in the systemd user environment (environment.d), then run pap service restart.")
    } else if supervised && cfg!(target_os = "macos") {
        format!("Match {name} in the launchd environment, then run pap service restart. launchctl setenv lasts only for the current login.")
    } else {
        format!("Run pap service restart from a shell with the desired {name} setting, then retry.")
    }
}

/// Why an app left open across an update leaves a newer backend running, or
/// `None` when this process may replace the backend. A package manager that
/// replaced this installation also replaced the app's executable, which then
/// no longer resolves (Linux reports it as "… (deleted)"), so only a backend
/// positively identified as another installation's is reported as one.
fn newer_backend(running: &Version) -> Option<&'static str> {
    if !APP_STARTED.load(Ordering::Acquire) {
        return None;
    }
    newer_backend_of(running, protocol::BUILD_VERSION, installed_backend())
}

fn newer_backend_of(
    running: &Version,
    current: &str,
    installed: Result<PathBuf, String>,
) -> Option<&'static str> {
    if !is_newer(&running.version, current) {
        return None;
    }
    let other = installed
        .and_then(|expected| executable_matches(&running.executable, &expected))
        .is_ok_and(|matches| !matches);
    Some(if other {
        OTHER_INSTALLATION
    } else {
        APP_UPDATED
    })
}

/// Whether a backend reporting `running` is a newer release than `current`.
/// An unparsable version is not known to be newer.
fn is_newer(running: &str, current: &str) -> bool {
    match (
        semver::Version::parse(running),
        semver::Version::parse(current),
    ) {
        (Ok(running), Ok(current)) => running > current,
        _ => false,
    }
}

fn block_on<F: Future>(future: F) -> Result<F::Output, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "Cannot start the management client".to_string())?;
    Ok(runtime.block_on(future))
}

/// The backend executable this installation bundles.
fn installed_backend() -> Result<PathBuf, String> {
    crate::launch::service_executable()?
        .canonicalize()
        .map_err(|_| "Cannot identify the installed background service".to_string())
}

/// Waits for a started backend in the background, so it leaves no zombie.
fn reap(child: Option<crate::launch::BackgroundService>) {
    if let Some(mut child) = child {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

fn executable_matches(actual: &str, expected: &Path) -> Result<bool, String> {
    let actual = PathBuf::from(actual);
    if actual == expected {
        return Ok(true);
    }
    actual
        .canonicalize()
        .map(|path| path == expected)
        .map_err(|_| "Cannot identify the running background service".to_string())
}

fn absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

fn connection_error(error: io::Error) -> String {
    #[cfg(unix)]
    if error
        .get_ref()
        .is_some_and(|inner| inner.is::<transport::RuntimeDirectoryOwnerError>())
    {
        return error.to_string();
    }
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            "Background service is not running. Run pap service start.".into()
        }
        io::ErrorKind::PermissionDenied => {
            "Management endpoint access denied. Use the same OS user as the background service.".into()
        }
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
            "Management request timed out; its outcome may be unknown. Check state before retrying."
                .into()
        }
        io::ErrorKind::InvalidData => {
            "Incompatible or invalid management protocol. Update the client and background service together."
                .into()
        }
        _ => "Management connection failed. Run pap doctor; do not automatically retry mutations."
            .into(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::{acquire_startup, open_at, STARTUP_IN_PROGRESS};

    fn local_endpoint() -> (tempfile::TempDir, PathBuf, tokio::net::UnixListener) {
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().join("runtime");
        crate::private_fs::create_private_dir(&runtime).unwrap();
        let endpoint = runtime.join("api.sock");
        let listener = tokio::net::UnixListener::bind(&endpoint).unwrap();
        (temp, endpoint, listener)
    }

    async fn request_headers(stream: &mut tokio::net::UnixStream) {
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 256];
        while !bytes.ends_with(b"\r\n\r\n") {
            let read = stream.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0, "client closed before sending request headers");
            bytes.extend_from_slice(&chunk[..read]);
        }
    }

    #[tokio::test]
    async fn version_handshake_timeout_covers_a_connected_silent_endpoint() {
        let (_temp, endpoint, listener) = local_endpoint();
        let (requested, mut received) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            request_headers(&mut stream).await;
            requested.send(()).unwrap();
            std::future::pending::<()>().await;
        });

        let result = tokio::time::timeout(
            Duration::from_secs(1),
            open_at(&endpoint, Duration::from_millis(50)),
        )
        .await
        .expect("version exchange exceeded its handshake deadline");
        let error = match result {
            Ok(_) => panic!("silent endpoint unexpectedly completed the handshake"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        received
            .try_recv()
            .expect("backend did not receive the request");
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn events_headers_timeout_after_a_successful_version_exchange() {
        let (_temp, endpoint, listener) = local_endpoint();
        let (requested, mut received) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            request_headers(&mut stream).await;
            let version = serde_json::json!({
                "apiVersion": crate::protocol::API_VERSION,
                "product": crate::brand::APP_IDENTIFIER,
                "version": crate::protocol::BUILD_VERSION,
                "instanceId": "test-instance",
                "processId": 1,
                "executable": "test-backend"
            });
            let body = serde_json::to_vec(&version).unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: keep-alive\r\n\r\n",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
            stream.flush().await.unwrap();
            request_headers(&mut stream).await;
            requested.send(()).unwrap();
            std::future::pending::<()>().await;
        });

        let mut connection = open_at(&endpoint, Duration::from_secs(1)).await.unwrap();
        let error = tokio::time::timeout(
            Duration::from_secs(1),
            connection.events(Duration::from_millis(50)),
        )
        .await
        .expect("events request exceeded its header deadline")
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
        received
            .try_recv()
            .expect("backend did not receive the request");
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
    }

    #[test]
    fn startup_reports_an_installer_gate() {
        let dir = tempfile::tempdir().unwrap();
        let gate = crate::lock::startup(dir.path()).unwrap().unwrap();
        let started = Instant::now();
        let result = acquire_startup(
            dir.path(),
            Duration::from_millis(200),
            crate::lock::startup_shared,
        );
        assert_eq!(result.err().as_deref(), Some(STARTUP_IN_PROGRESS));
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(gate);
    }

    #[test]
    fn clients_start_the_backend_without_waiting_for_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let first =
            acquire_startup(dir.path(), Duration::ZERO, crate::lock::startup_shared).unwrap();
        let second =
            acquire_startup(dir.path(), Duration::ZERO, crate::lock::startup_shared).unwrap();
        drop((first, second));
    }

    #[test]
    fn replacing_a_backend_excludes_other_starts_and_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let _handoff = acquire_startup(dir.path(), Duration::ZERO, crate::lock::startup).unwrap();
        for try_lock in [crate::lock::startup_shared, crate::lock::startup] {
            assert_eq!(
                acquire_startup(dir.path(), Duration::ZERO, try_lock)
                    .err()
                    .as_deref(),
                Some(STARTUP_IN_PROGRESS)
            );
        }
    }

    #[test]
    fn attach_keeps_a_disconnected_client_when_backend_startup_fails() {
        const CHILD: &str = "PAP_TEST_ATTACH_FAILURE";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "client::tests::attach_keeps_a_disconnected_client_when_backend_startup_fails",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env(crate::paths::HOME_OVERRIDE_ENV, home.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        assert!(crate::launch::service_executable().is_err());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let client = super::Client::attach(runtime.handle().clone());
        let mut states = client.subscribe();
        // Starting: disconnected without an error, until startup fails.
        assert_eq!(states.borrow().backend_connected, Some(false));
        runtime
            .block_on(states.wait_for(|state| state.error.is_some()))
            .unwrap();
        assert_eq!(client.cached_state().backend_connected, Some(false));
        assert!(client.state_or_cached().unwrap().error.is_some());
        drop(client);
        runtime.shutdown_timeout(std::time::Duration::from_secs(3));
    }

    #[test]
    fn only_a_newer_backend_release_is_kept_for_a_restart() {
        assert!(super::is_newer("0.14.0", "0.13.0"));
        assert!(super::is_newer("0.13.0", "0.13.0-beta.1"));
        assert!(!super::is_newer("0.13.0", "0.13.0"));
        assert!(!super::is_newer("0.12.9", "0.13.0"));
        // Unknown versions keep the replacement of another build.
        assert!(!super::is_newer("dev", "0.13.0"));
        assert!(!super::is_newer("0.14.0", "dev"));
    }

    fn backend(version: &str, executable: &std::path::Path) -> crate::protocol::Version {
        crate::protocol::Version {
            api_version: crate::protocol::API_VERSION,
            product: crate::brand::APP_IDENTIFIER.into(),
            version: version.into(),
            instance_id: "instance".into(),
            process_id: 1,
            executable: executable.display().to_string(),
            agent_path_overrides: None,
            agent_validation_overrides: None,
            accepts_agent_environment: None,
            supervised: None,
        }
    }

    #[test]
    fn a_newer_backend_is_kept_and_named_by_its_installation() {
        use super::{newer_backend_of, APP_UPDATED, OTHER_INSTALLATION};
        let root = tempfile::tempdir().unwrap();
        let ours = root.path().join("pap-service");
        let theirs = root.path().join("other").join("pap-service");
        std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
        std::fs::write(&ours, "").unwrap();
        std::fs::write(&theirs, "").unwrap();
        let installed = || Ok(ours.canonicalize().unwrap());
        // Older or equal backends keep the existing replacement path.
        assert_eq!(
            newer_backend_of(&backend("0.13.0", &ours), "0.13.0", installed()),
            None
        );
        assert_eq!(
            newer_backend_of(&backend("0.12.0", &theirs), "0.13.0", installed()),
            None
        );
        // A newer backend of this installation: restart the client.
        assert_eq!(
            newer_backend_of(&backend("0.14.0", &ours), "0.13.0", installed()),
            Some(APP_UPDATED)
        );
        // A newer backend positively identified as another installation's.
        assert_eq!(
            newer_backend_of(&backend("0.14.0", &theirs), "0.13.0", installed()),
            Some(OTHER_INSTALLATION)
        );
        // The package manager replaced this client's executable, so Linux
        // reports it "(deleted)" and the installed backend cannot be resolved.
        let replaced = root.path().join("pap-desktop (deleted)");
        let unresolved = replaced
            .canonicalize()
            .map_err(|_| "Cannot identify the installed background service".to_string());
        assert_eq!(
            newer_backend_of(&backend("0.14.0", &ours), "0.13.0", unresolved),
            Some(APP_UPDATED)
        );
    }

    #[test]
    fn another_installation_is_not_reported_as_an_update() {
        let client = super::Client::new();
        client.report_disconnect(super::OTHER_INSTALLATION.into());
        client.report_disconnect(super::OTHER_INSTALLATION.into());
        let state = client.cached_state();
        assert_eq!(state.app_outdated, None);
        assert_eq!(state.error.as_deref(), Some(super::OTHER_INSTALLATION));
        assert_ne!(
            state.protection().phase,
            crate::protection::ProtectionPhase::AppUpdated
        );
    }

    #[test]
    fn a_newer_backend_replaces_any_disconnection_with_a_restart_request() {
        let client = super::Client::new();
        client.report_disconnect("Background service is not running.".into());
        client.report_disconnect(super::APP_UPDATED.into());
        let state = client.cached_state();
        assert_eq!(state.app_outdated, Some(true));
        assert_eq!(state.error.as_deref(), Some(super::APP_UPDATED));
        assert_eq!(
            state.protection().phase,
            crate::protection::ProtectionPhase::AppUpdated
        );
        // Later failures do not hide it.
        client.report_disconnect("Management connection failed.".into());
        assert_eq!(
            client.cached_state().error.as_deref(),
            Some(super::APP_UPDATED)
        );
    }

    #[test]
    fn only_the_intentionally_stopped_instance_disconnects_without_a_fault() {
        let client = super::Client::new();
        let mut state = crate::contracts::AppState {
            backend_instance: Some("old-instance".into()),
            ..Default::default()
        };
        client.states.send_replace(state.clone());
        *client.expected_shutdown.lock().unwrap() = Some("old-instance".into());
        client.report_disconnect("connection closed".into());
        assert!(client.states.borrow().error.is_none());

        state.backend_instance = Some("replacement-instance".into());
        client.states.send_replace(state);
        client.report_disconnect("unexpected disconnection".into());
        assert_eq!(
            client.states.borrow().status,
            crate::contracts::VerificationStatus::Error
        );
        assert_eq!(client.states.borrow().backend_connected, Some(false));
        assert_eq!(
            client.states.borrow().error.as_deref(),
            Some("unexpected disconnection")
        );
    }
}
