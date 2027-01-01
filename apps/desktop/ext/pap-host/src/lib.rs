//! NSH operations run on the UI executor. PAP's client and timers run on Tokio.
#[cfg(all(target_os = "macos", feature = "mac-app-store"))]
use desktop_core::agent_access;
mod alerts;
mod autostart;
mod cli;
mod clipboard;
mod distribution;
#[cfg(target_os = "macos")]
mod dock;
mod permission;
mod supervision;
mod tray;
mod update;

use desktop_core::{
    agents::Agent,
    brand::AboutLink,
    client::{CallError, Client},
    config::NotificationPreferences,
    contracts::{AppStateWire, NotificationConfiguration},
    maintenance,
    protocol::{rpc, BUILD_VERSION},
    supervisor,
    ui_api::{self, blocking, Backend, Event, Host, Method, StateEventProjection},
};
use distribution::CAPABILITIES;
use nsh_core::{
    element::desktop,
    file_dialog::{FileFilter, OpenDialog, SaveDialog},
    prelude::*,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::{
    io::Write,
    sync::{Arc, Mutex, OnceLock},
};
use tokio::{runtime::Runtime, sync::oneshot};

#[native_module("pap-host")]
fn native(registry: &mut Registry) {
    // An in-app update or an external package manager can replace the running
    // executable before Restart App. Linux then reports its path as "(deleted)".
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    nsh_core::restart::remember_program();
    registry.module::<PapHost>();
}

/// Native services available to the PAP desktop application.
#[module]
pub struct PapHost;

#[module]
impl PapHost {
    /// Returns the capabilities of the installed distribution as JSON.
    pub fn distribution() -> String {
        json!(CAPABILITIES).to_string()
    }

    /// Switch between a menu bar accessory and a regular app at runtime.
    pub async fn set_dock_visible(visible: bool) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        run_on_main_thread(move || dock::set_dock_visible(visible))
            .await
            .map_err(|_| FAILED)??;
        #[cfg(not(target_os = "macos"))]
        let _ = visible;
        Ok(())
    }

    /// Authorizes and dispatches a management command with JSON parameters.
    pub async fn call(method: String, params_json: String) -> Result<String, String> {
        let params: Value = serde_json::from_str(&params_json).map_err(|_| INVALID)?;
        if !params.is_object() {
            return Err(INVALID.into());
        }
        authorize(&method)?;
        // Match the web RPC boundary. Only command errors carry user-facing
        // messages. Invalid calls and failures of the bridge itself reject.
        let reply = match dispatch(method, params).await {
            Ok(value) => json!({ "result": value }),
            Err(error) => json!({ "error": error }),
        };
        Ok(reply.to_string())
    }

    /// Returns queued events for the desktop session as a JSON array.
    pub async fn drain_events(background: bool) -> Result<String, String> {
        BACKGROUND.store(background, std::sync::atomic::Ordering::Relaxed);
        let alerts = std::mem::take(&mut *ALERTS.lock().map_err(|_| FAILED)?);
        if background {
            for (title, body) in alerts {
                let notification = nsh_core::notifications::Notification::new(title, title, body);
                if !show_notification(notification).await {
                    tracing::warn!(title, "Cannot submit desktop notification");
                }
            }
        }
        let mut events = EVENTS.lock().map_err(|_| FAILED)?;
        let data = serde_json::to_string(&*events).map_err(|_| FAILED)?;
        events.clear();
        Ok(data)
    }
}

const FAILED: &str = "The background operation could not complete.";
const INVALID: &str = "Invalid desktop request.";
static PREFERENCES: Mutex<Option<NotificationPreferences>> = Mutex::new(None);
static ALERTS: Mutex<Vec<(&'static str, String)>> = Mutex::new(Vec::new());
static BACKGROUND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());
static NOTICE: tokio::sync::Mutex<Option<oneshot::Receiver<Option<String>>>> =
    tokio::sync::Mutex::const_new(None);

fn runtime() -> Result<&'static Runtime, String> {
    static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .map_err(|_| FAILED.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)
}

#[derive(Clone)]
struct Native(Arc<Client>);
impl Host for Native {
    fn emit(&self, event: Event) -> Result<(), String> {
        let mut events = EVENTS.lock().map_err(|_| FAILED)?;
        // Each projection supersedes the previous value, even if the UI was suspended.
        events.retain(|old| old.event != event.event);
        events.push(event);
        Ok(())
    }
    fn open_at_login(&self) -> Result<bool, String> {
        autostart::is_enabled()
    }
    fn set_open_at_login(&self, enabled: bool) -> Result<(), String> {
        autostart::set_enabled(enabled)
    }
    fn background_at_login(&self) -> bool {
        CAPABILITIES.background_at_login && supervisor::enabled()
    }
    fn set_background_at_login(&self, enabled: bool) -> Result<(), String> {
        if !CAPABILITIES.background_at_login {
            return Err("Background startup is unavailable in this distribution".into());
        }
        if enabled {
            supervisor::enable()?;
            self.0.handoff_to_supervisor()?;
            Client::ensure_service()
        } else {
            self.0.disable_login_service()
        }
    }
    fn notification_preferences_saved(
        &self,
        preferences: NotificationPreferences,
    ) -> Result<(), String> {
        *PREFERENCES.lock().map_err(|_| FAILED)? = Some(preferences);
        Ok(())
    }
    async fn notification_configuration(
        &self,
        preferences: NotificationPreferences,
    ) -> NotificationConfiguration {
        NotificationConfiguration {
            preferences,
            system: permission::query().await,
        }
    }
    async fn reset_settings(&self, backend: &impl Backend) -> Result<AppStateWire, CallError> {
        let mut pending = update::PENDING.lock().await;
        update::forget(&mut pending).await;
        let state = ui_api::call(backend, rpc::ResetSettings).await?;
        blocking(|| autostart::set_enabled(false)).await?;
        Ok(state)
    }
}

static HOST: tokio::sync::OnceCell<Native> = tokio::sync::OnceCell::const_new();

async fn prepare_exit() {
    clipboard::release();
    #[cfg(feature = "mac-app-store")]
    if let Some(host) = HOST.get() {
        let client = host.0.clone();
        let Ok(runtime) = runtime() else { return };
        let stopped = runtime.spawn(async move {
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                blocking(move || {
                    if client.is_running()? {
                        client.shutdown()?;
                    }
                    Ok(())
                }),
            )
            .await
        });
        if !matches!(stopped.await, Ok(Ok(Ok(())))) {
            tracing::warn!("Could not confirm App Store service shutdown");
        }
    }
}

async fn host() -> Native {
    HOST.get_or_init(|| async {
        #[cfg(windows)]
        if let Err(error) = blocking(autostart::enable_default).await {
            tracing::warn!("Cannot enable the default Open at Login setting: {error}");
        }
        let (send, receive) = oneshot::channel();
        *NOTICE.lock().await = Some(receive);
        let client =
            Client::attach_with_startup(tokio::runtime::Handle::current(), move |client| {
                #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
                if agent_access::prepare_for_service().is_err() {
                    tracing::warn!("Could not prepare agent access");
                }
                let notice = CAPABILITIES
                    .background_at_login
                    .then(|| supervision::at_startup(client))
                    .flatten();
                let _ = send.send(notice);
            });
        let host = Native(client);
        tokio::spawn(watch(host.clone()));
        host
    })
    .await
    .clone()
}

async fn watch(host: Native) {
    let mut states = host.0.subscribe();
    let mut projection = StateEventProjection::new(&states.borrow());
    let mut instance = None;
    let mut observer = alerts::Observer::default();
    #[cfg(target_os = "macos")]
    let mut asked_permission = false;
    loop {
        let state = states.borrow_and_update().clone();
        let changed = projection.settings_changed(&state);
        let connected = state.backend_instance.is_some() && state.backend_instance != instance;
        instance.clone_from(&state.backend_instance);
        if connected || changed {
            #[cfg(target_os = "macos")]
            if CAPABILITIES.cli_registration && connected {
                cli::startup(&host.0).await;
            }
            if ui_api::refresh_preferences(&host.0, &host).await.is_err() {
                tracing::warn!("Cannot refresh desktop preferences");
            }
        }
        if let Some(config) = PREFERENCES.lock().ok().and_then(|prefs| *prefs) {
            #[cfg(target_os = "macos")]
            if !asked_permission && state.session_active && config.enabled {
                asked_permission = true;
                tokio::spawn(async {
                    if permission::query().await.permission
                        == desktop_core::contracts::NotificationPermission::NotDetermined
                    {
                        if let Err(error) = permission::request().await {
                            tracing::warn!("Cannot request notification permission: {error}");
                        }
                    }
                });
            }
            let background = BACKGROUND.load(std::sync::atomic::Ordering::Relaxed);
            if let Ok(mut alerts) = ALERTS.lock() {
                for (title, body) in
                    observer.next(&state, background, config, std::time::Instant::now())
                {
                    alerts.retain(|(previous, _)| *previous != title);
                    alerts.push((title, body));
                }
            }
        }
        for event in projection.project(&state) {
            if host.emit(event).is_err() {
                return;
            }
        }
        if states.changed().await.is_err() {
            return;
        }
    }
}

fn authorize(name: &str) -> Result<(), String> {
    let allowed = match name {
        "get_update_notice"
        | "install_update"
        | "get_top_up_url"
        | "get_organization_url"
        | "export_profiles_content"
        | "export_diagnostics_content" => false,
        "save_web_ui"
        | "get_web_ui_password"
        | "rotate_web_ui_password"
        | "set_web_ui_password"
        | "open_web_ui" => CAPABILITIES.web_ui,
        "get_cli_registration" | "set_cli_registration" => CAPABILITIES.cli_registration,
        "open_organization" | "open_api_key_page" | "open_top_up" => {
            CAPABILITIES.account_portal_links
        }
        "set_update_channel" | "prepare_update" | "restart_to_update" => {
            CAPABILITIES.native_updates
        }
        _ => true,
    };
    allowed
        .then_some(())
        .ok_or_else(|| "This operation is unavailable in this distribution".into())
}
fn field<T: DeserializeOwned>(params: &Value, name: &str) -> Result<T, String> {
    serde_json::from_value(params[name].clone()).map_err(|_| INVALID.into())
}
async fn browse(url: &str) -> Result<(), String> {
    if open_url(url.to_owned()).await {
        Ok(())
    } else {
        Err("Cannot open the page in your browser".into())
    }
}
async fn open_notification_settings() -> Result<(), String> {
    if cfg!(target_os = "macos") {
        browse("x-apple.systempreferences:com.apple.Notifications-Settings.extension").await
    } else if cfg!(windows) {
        browse("ms-settings:notifications").await
    } else {
        Err("Open Notifications in your desktop environment's settings.".into())
    }
}
async fn dispatch(name: String, params: Value) -> Result<Value, CallError> {
    #[cfg(not(target_os = "macos"))]
    if name == "request_notification_permission" {
        open_notification_settings().await?;
    }
    #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
    if name == "request_agent_access" {
        return request_access().await.map_err(CallError::from);
    }
    match name.as_str() {
        "get_app_version" => return Ok(json!(BUILD_VERSION)),
        "open_about_link" => browse(field::<AboutLink>(&params, "target")?.url()).await?,
        "open_agent_website" => {
            browse(Agent::from_id(&field::<String>(&params, "agentId")?)?.website()).await?
        }
        "open_api_key_page" => {
            browse(
                desktop_core::account::api_key_page(field(&params, "provider")?)
                    .ok_or("Custom providers do not have a built-in API key page")?,
            )
            .await?
        }
        "open_notification_settings" => open_notification_settings().await?,
        "started_at_login" => {
            #[cfg(any(windows, target_os = "linux"))]
            let started = std::env::args_os()
                .skip(1)
                .any(|arg| arg == autostart::AUTOSTART_ARG);
            #[cfg(target_os = "macos")]
            let started = autostart::launched_at_login();
            return Ok(json!(started));
        }
        "tray_available" => {
            let available = runtime()?
                .spawn(tray::host_registered())
                .await
                .unwrap_or(false);
            return Ok(json!(available));
        }
        "prepare_exit" => prepare_exit().await,
        "quit_app" => {
            prepare_exit().await;
            desktop::quit();
        }
        "relaunch_app" => {
            prepare_exit().await;
            desktop::restart();
        }
        "select_profile_backup" => {
            let dialog = OpenDialog::files()
                .title("Import Profile Configurations")
                .filter(FileFilter::new("JSON", ["json"]));
            let Some(path) = pick_paths(dialog)
                .await
                .map_err(|_| "Cannot open file picker")?
                .and_then(|paths| paths.into_iter().next())
            else {
                return Ok(Value::Null);
            };
            return runtime()?
                .spawn_blocking(move || {
                    maintenance::ProfileBackup::read(&path).map(|backup| json!(backup))
                })
                .await
                .map_err(|_| FAILED)?
                .map_err(CallError::from);
        }
        _ => {
            let action = name.clone();
            let value = runtime()?
                .spawn(async move { execute(&action, params).await })
                .await
                .map_err(|_| FAILED)??;
            match name.as_str() {
                "open_top_up" | "open_organization" | "open_web_ui" => {
                    browse(value.as_str().ok_or(FAILED)?).await?
                }
                "begin_account_login" => {
                    if let Some(url) = value["url"].as_str() {
                        if browse(url).await.is_err() {
                            tracing::warn!("Cannot open the sign-in page. Use Copy Sign-In Link.");
                        }
                    }
                    return Ok(value);
                }
                "reveal_settings_file" => reveal_path(value.as_str().ok_or(FAILED)?)
                    .await
                    .map_err(|_| "Cannot show the settings file")?,
                "export_profiles" | "export_diagnostics" => save(&name, value).await?,
                "stop_all_and_quit" => {
                    clipboard::release();
                    desktop::quit();
                }
                "prepare_update" => {
                    update::notify_ready().await;
                    return Ok(value);
                }
                "restart_to_update" => {
                    #[cfg(windows)]
                    desktop::quit(); // NSIS /R relaunches the app.
                    #[cfg(not(windows))]
                    desktop::restart();
                }
                _ => return Ok(value),
            }
        }
    }
    Ok(Value::Null)
}
async fn save(name: &str, value: Value) -> Result<(), String> {
    let (title, file) = if name == "export_profiles" {
        (
            "Export Profiles (No Keys)",
            "private-ai-proxy-profiles.json",
        )
    } else {
        (
            "Export Redacted Diagnostics",
            "private-ai-proxy-diagnostics.json",
        )
    };
    let dialog = SaveDialog::new()
        .title(title)
        .file_name(file)
        .filter(FileFilter::new("JSON", ["json"]));
    if let Some(path) = pick_save_path(dialog)
        .await
        .map_err(|_| "Cannot open save panel")?
    {
        runtime()?
            .spawn_blocking(move || {
                let mut output = std::fs::File::create(path)?;
                output.write_all(
                    value
                        .as_str()
                        .ok_or(std::io::ErrorKind::InvalidData)?
                        .as_bytes(),
                )?;
                output.sync_all()
            })
            .await
            .map_err(|_| FAILED)?
            .map_err(|_| "Could not save the file. Check that the folder is writable.")?;
    }
    Ok(())
}
async fn execute(name: &str, params: Value) -> Result<Value, CallError> {
    let host = host().await;
    let client = host.0.clone();
    match name {
        "copy_text" => {
            let text = field(&params, "text")?;
            let secret = field::<Option<bool>>(&params, "secret")?.unwrap_or(false);
            blocking(move || clipboard::write_text(text, secret)).await?;
        }
        "get_cli_registration" | "set_cli_registration" => {
            let installed = if name == "set_cli_registration" {
                Some(field(&params, "installed")?)
            } else {
                None
            };
            return Ok(json!(cli::registration(client, installed).await?));
        }
        "take_supervision_notice" => {
            if let Some(notice) = NOTICE.lock().await.take() {
                return Ok(json!(notice.await.ok().flatten()));
            }
        }
        "stop_all_and_quit" => {
            blocking(move || client.shutdown()).await?;
            #[cfg(any(windows, target_os = "macos"))]
            update::install_at_quit(host.0).await;
        }
        "export_profiles" => {
            return Ok(json!(
                ui_api::call(&client, rpc::ExportProfilesContent).await?
            ))
        }
        "export_diagnostics" => {
            return Ok(json!(
                blocking(move || maintenance::json_content(&maintenance::diagnostics(
                    &client.state()?,
                    BUILD_VERSION
                )))
                .await?
            ))
        }
        "reveal_settings_file" => {
            return Ok(json!(
                blocking(move || Ok(client.state()?.config_files.config_path)).await?
            ))
        }
        "open_web_ui" => {
            return Ok(json!(
                blocking(move || client
                    .state()?
                    .web_ui
                    .url
                    .ok_or_else(|| "The web UI is not listening".into()))
                .await?
            ))
        }
        "request_notification_permission" => {
            #[cfg(target_os = "macos")]
            permission::request().await?;
            return Ok(json!(permission::query().await));
        }
        "set_update_channel" | "prepare_update" | "restart_to_update" => {
            return update::execute(client, name, params).await
        }
        _ => {
            let method = match name {
                "open_top_up" => Method::GetTopUpUrl,
                "open_organization" => Method::GetOrganizationUrl,
                _ => Method::from_name(name).ok_or(INVALID)?,
            };
            return ui_api::invoke(&client, &host, method, params).await;
        }
    }
    Ok(Value::Null)
}
#[cfg(all(target_os = "macos", feature = "mac-app-store"))]
async fn request_access() -> Result<Value, String> {
    static REQUEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = REQUEST
        .try_lock()
        .map_err(|_| "A folder request is already open")?;
    let selected = if agent_access::status() != agent_access::AgentAccessStatus::Authorized {
        let dialog = OpenDialog::folders()
            .title("Choose Home Folder")
            .directory(agent_access::expected_home()?);
        let Some(folder) = pick_paths(dialog)
            .await
            .map_err(|_| "Cannot open folder picker")?
            .and_then(|paths| paths.into_iter().next())
        else {
            return Ok(json!(agent_access::status()));
        };
        Some(folder)
    } else {
        None
    };
    runtime()?
        .spawn(async move {
            let host = host().await;
            blocking(move || {
                if let Some(folder) = selected {
                    agent_access::authorize(&folder)?;
                }
                agent_access::prepare_for_service()?;
                host.0.restart_service()?;
                host.emit(Event::new(ui_api::AGENTS_CHANGED_EVENT, Value::Null))?;
                Ok(json!(agent_access::status()))
            })
            .await
        })
        .await
        .map_err(|_| FAILED)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn restart_targets_the_replacement_after_an_upgrade() {
        use std::{env, fs, process::Command};

        // Replace only a private copy of this test process, as dpkg and rpm do.
        let exe = env::current_exe().unwrap();
        if env::var_os("PAP_RELAUNCH_TEST_CHILD").is_some() {
            assert_eq!(exe, env::current_dir().unwrap().join("pap"));
            native(&mut Registry::new());
            fs::rename("replacement", &exe).unwrap();
            assert_ne!(env::current_exe().unwrap(), exe);
            assert_eq!(nsh_core::restart::program_path().unwrap(), exe);
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("pap");
        fs::copy(exe, &app).unwrap();
        fs::write(dir.path().join("replacement"), b"updated").unwrap();
        let status = Command::new(&app)
            .current_dir(dir.path())
            .env("PAP_RELAUNCH_TEST_CHILD", "1")
            .args([
                "--exact",
                "tests::restart_targets_the_replacement_after_an_upgrade",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read(app).unwrap(), b"updated");
    }

    #[test]
    fn generated_host_contract() {
        let mut registry = Registry::new();
        registry.module::<PapHost>();
        let declarations = nsh_core::element::declarations(&registry, &[]);
        for signature in [
            "export declare const PapHost: PapHostModule;",
            "distribution(): string;",
            "setDockVisible(visible: boolean): Promise<void>;",
            "call(method: string, paramsJson: string): Promise<string>;",
            "drainEvents(background: boolean): Promise<string>;",
        ] {
            assert!(declarations.contains(signature), "{declarations}");
        }
    }

    #[test]
    fn command_errors_are_distinct_from_bridge_failures() {
        let runtime = runtime().unwrap();
        let call =
            |params: &str| runtime.block_on(PapHost::call("open_about_link".into(), params.into()));
        assert!(call("[]").is_err());
        let reply: Value = serde_json::from_str(&call("{}").unwrap()).unwrap();
        assert_eq!(reply["error"]["message"], INVALID);
        assert!(reply.get("result").is_none());
    }

    #[test]
    fn desktop_grants_follow_distribution() {
        for method in [
            "get_organization_url",
            "get_top_up_url",
            "get_update_notice",
            "install_update",
            "export_profiles_content",
            "export_diagnostics_content",
        ] {
            assert!(authorize(method).is_err(), "{method}");
        }
        for method in [
            "open_organization",
            "open_api_key_page",
            "save_web_ui",
            "open_web_ui",
            "get_web_ui_password",
            "set_web_ui_password",
            "rotate_web_ui_password",
            "set_update_channel",
            "prepare_update",
            "restart_to_update",
            "set_cli_registration",
            "get_cli_registration",
        ] {
            assert_eq!(
                authorize(method).is_ok(),
                !cfg!(feature = "mac-app-store"),
                "{method}"
            );
        }
    }
}
