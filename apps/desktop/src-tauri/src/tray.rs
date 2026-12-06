//! The tray icon and its menu, which show the backend state; their actions use
//! the same client as the window.

use std::sync::{Arc, Mutex};
#[cfg(target_os = "linux")]
use std::time::Duration;

use tauri::{
    image::Image,
    menu::{
        CheckMenuItem, CheckMenuItemBuilder, IsMenuItem, Menu, MenuBuilder, MenuItem,
        MenuItemBuilder, PredefinedMenuItem, Submenu, SubmenuBuilder,
    },
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, Wry,
};

use desktop_core::{
    agents::{Agent, AgentStatus},
    brand::PRODUCT_NAME,
    client::Client,
    contracts::{AppState, NavigationTarget, VerificationStatus},
    protection::{ProtectionOperation, ProtectionPhase},
    protocol::rpc,
    ui_api::{LaunchPreference, LAUNCH_PREFERENCES_EVENT},
};

use crate::{clipboard, window};

pub(crate) const TRAY_ID: &str = "gateway";

/// The menu items that show the backend state.
pub struct TrayMenu {
    menu: Menu<Wry>,
    /// Restart to Update and its separator, at the top while an update is
    /// ready, as in Ollama's and Docker Desktop's menus.
    update: (MenuItem<Wry>, PredefinedMenuItem<Wry>),
    status: MenuItem<Wry>,
    toggle: MenuItem<Wry>,
    endpoint: MenuItem<Wry>,
    profiles: Submenu<Wry>,
    /// The Agents submenu, its Manage Agents… item, and an item for every
    /// agent, of which it lists the detected ones.
    agents_menu: (Submenu<Wry>, MenuItem<Wry>),
    agents: Vec<(Agent, CheckMenuItem<Wry>)>,
    autostart: CheckMenuItem<Wry>,
    shown: Mutex<Shown>,
}

/// What the menu and the icon show, so only a change updates them.
#[derive(Default)]
struct Shown {
    /// Each listed profile's id and name, and its item.
    profiles: Option<Vec<(String, String, CheckMenuItem<Wry>)>>,
    /// The backend instance and agents revision the agent items show.
    agents: Option<(Option<String>, u64)>,
    /// Whether the icon shows protection, and whether it is the dark variant
    /// (Windows follows the taskbar theme).
    icon: (bool, bool),
    /// Whether the menu offers Restart to Update.
    update: bool,
}

pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    let protection = AppState::default().protection();
    let status = MenuItemBuilder::with_id("status", &protection.title)
        .enabled(false)
        .build(app)?;
    let toggle = MenuItemBuilder::with_id("toggle", &protection.action.label).build(app)?;
    let endpoint = MenuItemBuilder::with_id("copy-endpoint", "Copy Local API Endpoint")
        .enabled(false)
        .build(app)?;
    let profiles = SubmenuBuilder::new(app, "Profiles").build()?;
    let manage_agents = MenuItemBuilder::with_id("agents", "Manage Agents…").build(app)?;
    let agents_menu = SubmenuBuilder::new(app, "Agents")
        .item(&manage_agents)
        .build()?;
    let mut agents = Vec::new();
    for agent in Agent::ALL {
        let item = CheckMenuItemBuilder::with_id(format!("agent:{}", agent.id()), agent.name())
            .checked(false)
            .build(app)?;
        agents.push((agent, item));
    }
    let autostart = CheckMenuItemBuilder::with_id("autostart", "Open at Login")
        .checked(crate::autostart::is_enabled(app).unwrap_or(false))
        .build(app)?;
    let menu = MenuBuilder::new(app)
        .item(&status)
        .item(&toggle)
        .separator()
        .text("open", format!("Open {PRODUCT_NAME}"))
        .text("settings", "Settings…")
        .separator()
        .item(&endpoint)
        .text("copy-key", "Copy Local API Token")
        .separator()
        .item(&profiles)
        .item(&agents_menu)
        .separator()
        .item(&autostart)
        .separator()
        .text("quit", format!("Quit {PRODUCT_NAME}"))
        .text("stop-all-quit", "Stop Background Service and Quit…")
        .build()?;
    let update = (
        MenuItemBuilder::with_id("restart-update", "Restart to Update").build(app)?,
        PredefinedMenuItem::separator(app)?,
    );
    #[cfg(target_os = "macos")]
    crate::menu::share_tray_items(app, &toggle, &endpoint)?;
    app.manage(TrayMenu {
        menu: menu.clone(),
        update,
        status,
        toggle,
        endpoint,
        profiles,
        agents_menu: (agents_menu, manage_agents),
        agents,
        autostart,
        shown: Mutex::default(),
    });
    TrayIconBuilder::with_id(TRAY_ID)
        .icon_templated(icon_image((false, false))?)
        .tooltip(tooltip(&protection.title))
        .menu(&menu)
        // Windows opens a notification area app's window on a left click and
        // its menu on a right click; macOS and Linux show the menu.
        .show_menu_on_left_click(!cfg!(target_os = "windows"))
        .on_tray_icon_event(|tray, event| {
            if cfg!(target_os = "windows")
                && matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                )
            {
                window::show(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

/// Whether the tray can bring the app back: its icon was created and a host
/// shows it. Without one, a hidden window could not be opened again.
pub async fn usable(app: &AppHandle) -> bool {
    app.tray_by_id(TRAY_ID).is_some() && host_registered().await
}

#[cfg(target_os = "linux")]
const HOST_QUERY_TIMEOUT: Duration = Duration::from_secs(2);

/// Whether a panel shows StatusNotifier items (stock GNOME has none). The
/// host can start or stop at any time, so it is asked each time; a failed
/// query counts as none.
#[cfg(target_os = "linux")]
pub async fn host_registered() -> bool {
    match tokio::time::timeout(HOST_QUERY_TIMEOUT, status_notifier_host()).await {
        Ok(Ok(registered)) => registered,
        Ok(Err(error)) => {
            tracing::debug!("No StatusNotifier host: {error}");
            false
        }
        Err(_) => {
            tracing::debug!("The StatusNotifier watcher did not answer in time");
            false
        }
    }
}

/// The system always shows the tray (the menu bar on macOS).
#[cfg(not(target_os = "linux"))]
pub async fn host_registered() -> bool {
    true
}

#[cfg(target_os = "linux")]
#[zbus::proxy(
    interface = "org.kde.StatusNotifierWatcher",
    default_service = "org.kde.StatusNotifierWatcher",
    default_path = "/StatusNotifierWatcher"
)]
trait StatusNotifierWatcher {
    #[zbus(property(emits_changed_signal = "false"))]
    fn is_status_notifier_host_registered(&self) -> zbus::Result<bool>;
}

#[cfg(target_os = "linux")]
async fn status_notifier_host() -> zbus::Result<bool> {
    let connection = zbus::Connection::session().await?;
    StatusNotifierWatcherProxy::new(&connection)
        .await?
        .is_status_notifier_host_registered()
        .await
}

/// What a tray item, or the menu bar's Settings… item, which shares its id,
/// does.
#[derive(Debug, PartialEq)]
enum Action {
    Toggle,
    Open,
    Navigate(NavigationTarget),
    OpenAtLogin,
    RestartToUpdate,
    Quit,
    Background(Task),
}

/// An action that runs off the main thread and reports its failure in a
/// notification.
#[derive(Debug, PartialEq)]
enum Task {
    CopyEndpoint,
    CopyKey,
    ActivateProfile(String),
    ToggleAgent(String),
}

impl Action {
    fn of(id: &str) -> Option<Self> {
        Some(match id {
            "toggle" => Self::Toggle,
            "open" => Self::Open,
            "settings" => Self::Navigate(NavigationTarget::Settings),
            "agents" => Self::Navigate(NavigationTarget::Agents),
            "profiles" => Self::Navigate(NavigationTarget::Profiles),
            "stop-all-quit" => Self::Navigate(NavigationTarget::ConfirmStopAll),
            "autostart" => Self::OpenAtLogin,
            "restart-update" => Self::RestartToUpdate,
            "quit" => Self::Quit,
            "copy-endpoint" => Self::Background(Task::CopyEndpoint),
            "copy-key" => Self::Background(Task::CopyKey),
            _ => Self::Background(match id.strip_prefix("profile:") {
                Some(profile_id) => Task::ActivateProfile(profile_id.into()),
                None => Task::ToggleAgent(id.strip_prefix("agent:")?.into()),
            }),
        })
    }
}

impl Task {
    fn failure(&self) -> &'static str {
        match self {
            Self::CopyEndpoint => "Could not copy the Local API endpoint",
            Self::CopyKey => "Could not copy the Local API token",
            Self::ActivateProfile(_) => "Could not switch profiles",
            Self::ToggleAgent(_) => "Could not change the agent connection",
        }
    }

    fn run(self, app: &AppHandle, client: &Client) -> Result<(), String> {
        match self {
            Self::CopyEndpoint => {
                let endpoint = client.state()?.proxy_url;
                let endpoint = endpoint.ok_or("The Local API is unavailable.")?;
                clipboard::write_text(endpoint, false)
            }
            Self::CopyKey => clipboard::write_text(client.call(rpc::GetClientKey)?, true),
            Self::ActivateProfile(profile_id) => {
                client.call(rpc::ActivateProfile { profile_id })?;
                Ok(())
            }
            Self::ToggleAgent(agent_id) => {
                let result = set_agent_connection(app, client, &agent_id);
                // A check item flips when clicked; show what actually applies.
                refresh_agents(app);
                result
            }
        }
    }
}

/// `menu::handle_event` is the one menu event handler.
pub fn handle_menu_event(app: &AppHandle, id: &str) {
    match Action::of(id) {
        Some(Action::Toggle) => toggle_or_set_up(app),
        Some(Action::Open) => window::show(app),
        Some(Action::Navigate(target)) => window::navigate(app, target),
        Some(Action::OpenAtLogin) => sync_autostart(app),
        Some(Action::RestartToUpdate) => crate::updates::restart_from_tray(app),
        Some(Action::Quit) => app.exit(0),
        Some(Action::Background(task)) => in_background(app, task),
        None => {}
    }
}

/// Runs `task`, reports its failure, and then shows the state that applies.
fn in_background(app: &AppHandle, task: Task) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let client = app.state::<Arc<Client>>().inner().clone();
        let failure = task.failure();
        if let Err(error) = task.run(&app, &client) {
            window::report_failure(&app, failure, &error);
        }
        sync(
            &app,
            &client.state().unwrap_or_else(|_| client.cached_state()),
        );
    });
}

/// Connects a disconnected agent, or disconnects a connected one. Codex's
/// background service keeps the previous settings, so while it runs the
/// window asks whether to stop it, as after a change there. The backend
/// never reports it running in the Mac App Store build.
fn set_agent_connection(app: &AppHandle, client: &Client, agent_id: &str) -> Result<(), String> {
    let agent = client
        .call(rpc::ListAgents)?
        .into_iter()
        .find(|agent| agent.id == agent_id)
        .ok_or("The agent is no longer available.")?;
    client.call(rpc::SetAgentConnection {
        agent_id: agent.id.clone(),
        connect: !agent.recorded,
    })?;
    if agent.id == Agent::Codex.id()
        && client
            .call(rpc::AgentServiceRunning { agent_id: agent.id })
            .unwrap_or(false)
    {
        window::navigate(app, NavigationTarget::ConfirmCodexServiceStop);
    }
    Ok(())
}

/// Starts or stops protection, or opens profile setup when there is no
/// profile to start with.
fn toggle_or_set_up(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let client = app.state::<Arc<Client>>();
        let Ok(state) = client.state() else {
            sync(&app, &client.cached_state());
            window::show(&app);
            return;
        };
        let action = state.protection().action;
        if !action.enabled {
            return sync(&app, &state);
        }
        let result = match action.operation {
            ProtectionOperation::SetUpProfile => {
                sync(&app, &state);
                return window::navigate(&app, NavigationTarget::ProfileSetup);
            }
            ProtectionOperation::Stop => client
                .call(rpc::Stop)
                .map_err(|error| ("Could not stop protection", error)),
            ProtectionOperation::Start => client
                .call(rpc::Start {
                    config: state.config,
                })
                .map_err(|error| ("Could not start protection", error)),
        };
        if let Err((title, error)) = result {
            window::report_failure(&app, title, &error.to_string());
        }
        sync(
            &app,
            &client.state().unwrap_or_else(|_| client.cached_state()),
        );
    });
}

fn sync_autostart(app: &AppHandle) {
    let menu = app.state::<TrayMenu>();
    let checked = menu.autostart.is_checked().unwrap_or(false);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let client = app.state::<Arc<Client>>().inner().clone();
        let host = crate::ui_api::TauriHost(app.clone());
        let result = desktop_core::ui_api::set_launch_preference(
            &client,
            &host,
            LaunchPreference::OpenAtLogin,
            checked,
        )
        .await;
        if let Err(error) = result {
            let menu = app.state::<TrayMenu>();
            let _ = menu.autostart.set_checked(!checked);
            window::report_failure(&app, "Could not change Open at Login", &error.to_string());
            // Keep open windows in sync with the preference that actually applies.
            if let Ok(preferences) = desktop_core::ui_api::launch_preferences(&client, &host).await
            {
                let _ = app.emit(LAUNCH_PREFERENCES_EVENT, preferences);
            }
        }
    });
}

/// Offers Restart to Update while `version` is ready, on the main thread.
pub fn show_update(app: &AppHandle, version: Option<&str>) {
    let handle = app.clone();
    let ready = version.is_some();
    let _ = app.run_on_main_thread(move || {
        let Some(menu) = handle.try_state::<TrayMenu>() else {
            return;
        };
        let Ok(mut shown) = menu.shown.lock() else {
            return;
        };
        if shown.update == ready {
            return;
        }
        let (item, separator) = &menu.update;
        let result = if ready {
            let items: [&dyn IsMenuItem<Wry>; 2] = [item, separator];
            menu.menu.prepend_items(&items)
        } else {
            menu.menu
                .remove(item)
                .and_then(|()| menu.menu.remove(separator))
        };
        match result {
            Ok(()) => shown.update = ready,
            Err(error) => tracing::warn!("Cannot update the tray's Restart to Update: {error}"),
        }
    });
}

pub fn set_open_at_login(app: &AppHandle, enabled: bool) -> Result<(), String> {
    crate::autostart::set_enabled(app, enabled)
        .map_err(|error| format!("Open at Login could not be changed: {error}"))?;
    if let Some(menu) = app.try_state::<TrayMenu>() {
        let _ = menu.autostart.set_checked(enabled);
    }
    Ok(())
}

/// Shows `state` in the tray, on the main thread; the status stays separate
/// from the action the user can take.
pub fn sync(app: &AppHandle, state: &AppState) {
    let handle = app.clone();
    let state = state.clone();
    let _ = app.run_on_main_thread(move || update(&handle, &state));
}

fn update(app: &AppHandle, state: &AppState) {
    let protection = state.protection();
    if let Some(menu) = app.try_state::<TrayMenu>() {
        let _ = menu.status.set_text(&protection.title);
        let _ = menu.toggle.set_text(&protection.action.label);
        let _ = menu.toggle.set_enabled(protection.action.enabled);
        let _ = menu.endpoint.set_enabled(state.proxy_url.is_some());
        // Profiles are unknown until the backend answers.
        let _ = menu
            .profiles
            .set_enabled(protection.phase != ProtectionPhase::Starting);
        if let Ok(mut shown) = menu.shown.lock() {
            if let Err(error) = show_profiles(app, &menu.profiles, &mut shown.profiles, state) {
                tracing::warn!("Cannot refresh tray profiles: {error}");
            }
            let agents = (state.backend_instance.clone(), state.agents_revision);
            if state.backend_instance.is_some() && shown.agents.as_ref() != Some(&agents) {
                shown.agents = Some(agents);
                refresh_agents(app);
            }
            let icon = (
                protection_icon_is_protected(protection.phase, shown.icon.0),
                shown.icon.1,
            );
            if let Err(error) = show_icon(app, &mut shown.icon, icon) {
                tracing::warn!("Cannot update tray protection state: {error}");
            }
        }
    }
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(tooltip(&protection.title)));
    }
}

fn protection_icon_is_protected(phase: ProtectionPhase, last_known: bool) -> bool {
    match phase {
        ProtectionPhase::Protected => true,
        // The newer backend continues protecting while this client waits for
        // a restart. Keep the last known icon, and leave an unknown state
        // unprotected rather than claiming a verified connection.
        ProtectionPhase::AppUpdated => last_known,
        _ => false,
    }
}

/// Lists the profiles, rebuilding the submenu when they changed, and marks
/// the active one.
fn show_profiles(
    app: &AppHandle,
    submenu: &Submenu<Wry>,
    listed: &mut Option<Vec<(String, String, CheckMenuItem<Wry>)>>,
    state: &AppState,
) -> tauri::Result<()> {
    let unchanged = listed.as_ref().is_some_and(|items| {
        let listed = items.iter().map(|(id, name, _)| (id, name));
        listed.eq(state
            .profiles
            .iter()
            .map(|profile| (&profile.id, &profile.name)))
    });
    if !unchanged {
        while submenu.remove_at(0)?.is_some() {}
        let mut items = Vec::new();
        for profile in &state.profiles {
            let item =
                CheckMenuItemBuilder::with_id(format!("profile:{}", profile.id), &profile.name)
                    .build(app)?;
            submenu.append(&item)?;
            items.push((profile.id.clone(), profile.name.clone(), item));
        }
        let manage = if items.is_empty() {
            "Add Profile…"
        } else {
            submenu.append(&PredefinedMenuItem::separator(app)?)?;
            "Manage Profiles…"
        };
        submenu.append(&MenuItemBuilder::with_id("profiles", manage).build(app)?)?;
        *listed = Some(items);
    }
    for ((_, _, item), profile) in listed.iter().flatten().zip(&state.profiles) {
        let _ = item.set_checked(profile.id == state.active_profile_id);
        let _ = item
            .set_enabled(state.status != VerificationStatus::Verifying && profile.credential_saved);
    }
    Ok(())
}

/// Follows the agents the backend reports; they change with its
/// `agents_revision` and when another backend answers.
fn refresh_agents(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let client = app.state::<Arc<Client>>().inner().clone();
        match client.call(rpc::ListAgents) {
            Ok(agents) => {
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || show_agents(&handle, &agents));
            }
            Err(error) => tracing::warn!("Cannot refresh tray agents: {error}"),
        }
    });
}

fn show_agents(app: &AppHandle, agents: &[AgentStatus]) {
    let Some(menu) = app.try_state::<TrayMenu>() else {
        return;
    };
    // Only detected agents, and connected ones whose folder is gone, are
    // listed: the menu offers what can be switched (Docker Desktop's and
    // Tailscale's menus list only available items). Manage Agents… shows all.
    let (submenu, manage) = &menu.agents_menu;
    while let Ok(Some(_)) = submenu.remove_at(0) {}
    let mut listed = false;
    for (kind, item) in &menu.agents {
        let Some(agent) = agents
            .iter()
            .find(|agent| agent.id == kind.id() && (agent.installed || agent.recorded))
        else {
            continue;
        };
        let _ = item.set_checked(agent.recorded);
        let _ = item.set_enabled(agent.recorded || agent.error.is_none());
        let suffix = if agent.attention.is_some() || agent.error.is_some() {
            " – Needs Attention"
        } else {
            ""
        };
        let _ = item.set_text(format!("{}{suffix}", kind.name()));
        listed |= submenu.append(item).is_ok();
    }
    if listed {
        let _ = PredefinedMenuItem::separator(app).and_then(|separator| submenu.append(&separator));
    }
    let _ = submenu.append(manage);
}

fn tooltip(status: &str) -> String {
    format!("{PRODUCT_NAME} – {status}")
}

/// The taskbar theme observer calls this independently of the application's
/// theme.
#[cfg(target_os = "windows")]
pub(crate) fn set_dark(app: &AppHandle, dark: bool) -> tauri::Result<()> {
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let Some(menu) = handle.try_state::<TrayMenu>() else {
            return;
        };
        let Ok(mut shown) = menu.shown.lock() else {
            return;
        };
        let icon = (shown.icon.0, dark);
        if let Err(error) = show_icon(&handle, &mut shown.icon, icon) {
            tracing::warn!("Cannot update tray system theme: {error}");
        }
    })
}

/// Shows the `(protected, dark)` icon unless the tray already does.
fn show_icon(app: &AppHandle, shown: &mut (bool, bool), icon: (bool, bool)) -> tauri::Result<()> {
    if *shown == icon {
        return Ok(());
    }
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        tray.set_icon_templated(Some(icon_image(icon)?))?;
        *shown = icon;
    }
    Ok(())
}

/// Black icons are the macOS template and the light-theme icons on Windows.
/// StatusNotifier hosts neither report the panel's color nor recolor an icon
/// given as an image, so the Linux icons are the white mark on a black disc,
/// legible on any panel.
fn icon_image((protected, dark): (bool, bool)) -> tauri::Result<Image<'static>> {
    #[cfg(target_os = "linux")]
    let bytes: &'static [u8] = {
        let _ = dark;
        if protected {
            include_bytes!("../../assets/tray/protected-linux.png")
        } else {
            include_bytes!("../../assets/tray/unprotected-linux.png")
        }
    };
    #[cfg(not(target_os = "linux"))]
    let bytes: &'static [u8] = match (protected, dark) {
        (true, false) => include_bytes!("../../assets/tray/protected.png"),
        (false, false) => include_bytes!("../../assets/tray/unprotected.png"),
        (true, true) => include_bytes!("../../assets/tray/protected-dark.png"),
        (false, true) => include_bytes!("../../assets/tray/unprotected-dark.png"),
    };
    let image = Image::from_bytes(bytes)?;
    #[cfg(target_os = "macos")]
    let image = padded_vertically(&image, MACOS_ICON_PADDING);
    Ok(image)
}

/// tray-icon 0.27 sizes a macOS icon by its pixels (Tauri gives it no scale)
/// and caps its height at 22pt, where 0.25 drew every icon 18pt tall. With 4
/// transparent rows above and below, the 36 px artwork is 44 px tall and draws
/// 18pt × 22pt: the artwork keeps its 18pt size, and the menu bar item keeps
/// its width.
#[cfg(any(target_os = "macos", test))]
const MACOS_ICON_PADDING: u32 = 4;

/// `image` with `rows` transparent rows above and below it.
#[cfg(any(target_os = "macos", test))]
fn padded_vertically(image: &Image<'_>, rows: u32) -> Image<'static> {
    let padding = vec![0; image.width() as usize * 4 * rows as usize];
    let rgba = [padding.as_slice(), image.rgba(), &padding].concat();
    Image::new_owned(rgba, image.width(), image.height() + 2 * rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_items_route_to_their_actions() {
        let background = |task: Task| Some(Action::Background(task));
        for (id, action) in [
            ("toggle", Some(Action::Toggle)),
            ("open", Some(Action::Open)),
            (
                "settings",
                Some(Action::Navigate(NavigationTarget::Settings)),
            ),
            ("agents", Some(Action::Navigate(NavigationTarget::Agents))),
            (
                "profiles",
                Some(Action::Navigate(NavigationTarget::Profiles)),
            ),
            (
                "stop-all-quit",
                Some(Action::Navigate(NavigationTarget::ConfirmStopAll)),
            ),
            ("autostart", Some(Action::OpenAtLogin)),
            ("restart-update", Some(Action::RestartToUpdate)),
            ("quit", Some(Action::Quit)),
            ("copy-endpoint", background(Task::CopyEndpoint)),
            ("copy-key", background(Task::CopyKey)),
            (
                "profile:work",
                background(Task::ActivateProfile("work".into())),
            ),
            ("agent:codex", background(Task::ToggleAgent("codex".into()))),
            ("status", None),
            ("documentation", None),
        ] {
            assert_eq!(Action::of(id), action, "{id}");
        }
        for (task, failure) in [
            (Task::CopyEndpoint, "Could not copy the Local API endpoint"),
            (Task::CopyKey, "Could not copy the Local API token"),
            (
                Task::ActivateProfile("work".into()),
                "Could not switch profiles",
            ),
            (
                Task::ToggleAgent("codex".into()),
                "Could not change the agent connection",
            ),
        ] {
            assert_eq!(task.failure(), failure);
        }
    }

    #[test]
    fn macos_icon_pads_the_artwork_with_transparent_rows() {
        let artwork = Image::from_bytes(include_bytes!("../../assets/tray/protected.png")).unwrap();
        let icon = padded_vertically(&artwork, MACOS_ICON_PADDING);
        assert_eq!((icon.width(), icon.height()), (36, 44));
        let padding = 36 * 4 * 4;
        let (top, rest) = icon.rgba().split_at(padding);
        let (art, bottom) = rest.split_at(artwork.rgba().len());
        assert!(top.iter().chain(bottom).all(|&byte| byte == 0));
        assert_eq!(art, artwork.rgba());
    }

    #[test]
    fn restart_required_keeps_only_the_last_known_protection_icon() {
        assert!(protection_icon_is_protected(
            ProtectionPhase::Protected,
            false
        ));
        assert!(protection_icon_is_protected(
            ProtectionPhase::AppUpdated,
            true
        ));
        assert!(!protection_icon_is_protected(
            ProtectionPhase::AppUpdated,
            false
        ));
    }
}
