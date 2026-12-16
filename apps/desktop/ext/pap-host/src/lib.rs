//! NSH operations run on the UI executor. PAP's client and timers run on Tokio.
#[cfg(all(target_os = "macos", feature = "mac-app-store"))]
use desktop_core::agent_access;
mod alerts;
mod autostart;
mod cli;
mod clipboard;
mod distribution;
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
    desktop::MenuRole,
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
    registry.module::<PapHost>();
}

#[module]
pub struct PapHost;

#[module]
impl PapHost {
    pub fn distribution() -> String {
        json!(CAPABILITIES).to_string()
    }
    pub async fn call(method: String, params_json: String) -> Result<String, String> {
        let params: Value = serde_json::from_str(&params_json).map_err(|_| INVALID)?;
        if !params.is_object() {
            return Err(INVALID.into());
        }
        authorize(&method)?;
        let value = dispatch(method, params).await?;
        Ok(value.to_string())
    }
    pub async fn drain_events() -> Result<String, String> {
        let background = desktop::main_window()
            .state()
            .is_some_and(|window| !window.focused);
        BACKGROUND.store(background, std::sync::atomic::Ordering::Relaxed);
        let alerts = std::mem::take(&mut *ALERTS.lock().map_err(|_| FAILED)?);
        if background {
            for (title, body) in alerts {
                let notification = nsh_core::notifications::Notification::new(title, title, body);
                drop(show_notification(notification));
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
        *pending = None;
        let state = ui_api::call(backend, rpc::ResetSettings).await?;
        blocking(|| autostart::set_enabled(false)).await?;
        Ok(state)
    }
}

async fn host() -> Native {
    static HOST: tokio::sync::OnceCell<Native> = tokio::sync::OnceCell::const_new();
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
    let mut connected = false;
    let mut observer = alerts::Observer::default();
    #[cfg(target_os = "macos")]
    let mut registered = false;
    loop {
        let state = states.borrow_and_update().clone();
        let changed = projection.settings_changed(&state);
        let online = state.backend_connected != Some(false);
        if online && (!connected || changed) {
            #[cfg(target_os = "macos")]
            if CAPABILITIES.cli_registration && !registered {
                cli::startup(&host.0).await;
                registered = true;
            }
            if ui_api::refresh_preferences(&host.0, &host).await.is_err() {
                tracing::warn!("Cannot refresh desktop preferences");
            }
        }
        connected = online;
        if let Some(config) = PREFERENCES.lock().ok().and_then(|prefs| *prefs) {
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
async fn dispatch(name: String, params: Value) -> Result<Value, String> {
    #[cfg(not(target_os = "macos"))]
    if name == "request_notification_permission" {
        open_notification_settings().await?;
    }
    #[cfg(all(target_os = "macos", feature = "mac-app-store"))]
    if name == "request_agent_access" {
        return request_access().await;
    }
    match name.as_str() {
        "get_app_version" => return Ok(json!(BUILD_VERSION)),
        "show_edit_menu" => {
            let mut items = vec![MenuRole::Copy];
            if field(&params, "editable")? {
                items = vec![
                    MenuRole::Undo,
                    MenuRole::Redo,
                    MenuRole::Cut,
                    MenuRole::Copy,
                    MenuRole::Paste,
                ];
            }
            items.push(MenuRole::SelectAll);
            desktop::popup_menu(items.into_iter().map(desktop::MenuItem::role).collect()).await;
        }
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
            let started = std::env::args_os().skip(1).any(|arg| arg == autostart::AUTOSTART_ARG);
            #[cfg(not(any(windows, target_os = "linux")))]
            let started = false;
            return Ok(json!(started));
        }
        "tray_available" | "close_window" => {
            let available = runtime()?
                .spawn(tray::host_registered())
                .await
                .unwrap_or(false);
            if name == "tray_available" {
                return Ok(json!(available));
            }
            if available {
                desktop::main_window().hide();
            } else {
                desktop::main_window().minimize();
            }
        }
        "quit_app" => {
            clipboard::release();
            desktop::quit();
        }
        "relaunch_app" => {
            clipboard::release();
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
                .map_err(|_| FAILED)?;
        }
        _ => {
            let action = name.clone();
            let value = runtime()?
                .spawn(async move { execute(&action, params).await })
                .await
                .map_err(|_| FAILED)?
                .map_err(|error| error.into_api().message)?;
            match name.as_str() {
                "open_top_up" | "open_organization" | "open_web_ui" => {
                    browse(value.as_str().ok_or(FAILED)?).await?
                }
                "begin_account_login" => {
                    if let Some(url) = value["url"].as_str() {
                        let _ = browse(url).await;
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
        "stop_all_and_quit" => blocking(move || client.shutdown()).await?,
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

    #[test]
    fn generated_host_contract() {
        let mut registry = Registry::new();
        registry.module::<PapHost>();
        let declarations = nsh_core::element::declarations(&registry, &[]);
        for signature in [
            "export declare const PapHost: PapHostModule;",
            "distribution(): string;",
            "call(method: string, paramsJson: string): Promise<string>;",
            "drainEvents(): Promise<string>;",
        ] {
            assert!(declarations.contains(signature), "{declarations}");
        }
    }

    #[test]
    fn desktop_grants_follow_distribution() {
        for method in [
            "get_organization_url",
            "get_top_up_url",
            "get_update_notice",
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
