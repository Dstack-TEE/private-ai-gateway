//! The macOS menu bar, laid out like Tauri's default menu so every standard
//! item keeps its system role and shortcut, with Check for Updates… (in builds
//! that update themselves), Settings…, Stop Background Service and Quit…, the pages in View
//! with ⌘1–⌘5 in sidebar order, a Protection menu with the tray's commands,
//! and a Help menu (documentation, then the source link). Every command the
//! window or the tray offers is reachable from it (HIG: The menu bar). Other
//! platforms are tray-only; the window handles Ctrl+1–4 there.

use desktop_core::{
    brand::AboutLink, contracts::NavigationTarget, ui_api::CHECK_FOR_UPDATES_EVENT,
};
use tauri::{menu::MenuEvent, AppHandle, Emitter};

/// The menu bar's Protection menu, which the tray shares its items with.
#[cfg(target_os = "macos")]
const PROTECTION_MENU_ID: &str = "protection";

/// The menu bar, which `tauri::Builder::menu` sets on macOS.
#[cfg(target_os = "macos")]
pub fn menu_bar(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use desktop_core::brand::{ORGANIZATION_NAME, PRODUCT_NAME};
    use tauri::menu::{
        AboutMetadata, MenuBuilder, MenuItem, SubmenuBuilder, HELP_SUBMENU_ID, WINDOW_SUBMENU_ID,
    };

    let about = AboutMetadata {
        name: Some(PRODUCT_NAME.to_string()),
        version: Some(app.package_info().version.to_string()),
        authors: Some(vec![ORGANIZATION_NAME.to_string()]),
        ..AboutMetadata::default()
    };
    // The accelerator sends the same navigate request as the renderer's
    // shortcut elsewhere; the window shows the page once a modal dialog closes.
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, Some("CmdOrCtrl+,"))?;
    let mut application = SubmenuBuilder::new(app, PRODUCT_NAME)
        .about_with_text(format!("About {PRODUCT_NAME}"), Some(about));
    if crate::updates::configured(app) {
        application = application.text("check-updates", "Check for Updates…");
    }
    let application = application
        .separator()
        .item(&settings)
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .text("stop-all-quit", "Stop Background Service and Quit…")
        .quit()
        .build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let page = |id: &str, title: &str, key: u8| {
        MenuItem::with_id(app, id, title, true, Some(format!("CmdOrCtrl+{key}")))
    };
    let view = SubmenuBuilder::new(app, "View")
        .item(&page("overview", "Overview", 1)?)
        .item(&page("agents", "Agents", 2)?)
        .item(&page("usage", "Usage", 3)?)
        .item(&page("models", "Models", 4)?)
        .item(&page("settings-page", "Settings", 5)?)
        .separator()
        .fullscreen()
        .build()?;
    // The tray adds its protection switch and endpoint item (`share_tray_items`).
    let protection = SubmenuBuilder::with_id(app, PROTECTION_MENU_ID, "Protection")
        .separator()
        .text("profiles", "Profiles…")
        .separator()
        .text("copy-key", "Copy Local API Token")
        .build()?;
    let window = SubmenuBuilder::with_id(app, WINDOW_SUBMENU_ID, "Window")
        .minimize()
        .maximize()
        .separator()
        .close_window()
        .separator()
        .bring_all_to_front()
        .build()?;
    let help = SubmenuBuilder::with_id(app, HELP_SUBMENU_ID, "Help")
        .text("documentation", format!("{PRODUCT_NAME} Help"))
        .text("github", "GitHub")
        .build()?;
    MenuBuilder::new(app)
        .items(&[&application, &edit, &view, &protection, &window, &help])
        .build()
}

/// The one handler of every native menu item. Tauri calls each global menu
/// listener for every item, `TrayIconBuilder::on_menu_event` registering one
/// too, so the tray menu and the menu bar share this handler and each item
/// runs once; Settings… has the same id and action in both.
pub fn handle_event(app: &AppHandle, event: MenuEvent) {
    match event.id().as_ref() {
        "documentation" => open_link(app, AboutLink::Documentation.url()),
        "github" => open_link(app, AboutLink::Github.url()),
        "check-updates" => check_for_updates(app),
        "overview" => crate::window::navigate(app, NavigationTarget::Overview),
        "usage" => crate::window::navigate(app, NavigationTarget::Usage),
        "models" => crate::window::navigate(app, NavigationTarget::Models),
        "settings-page" => crate::window::navigate(app, NavigationTarget::Settings),
        id => crate::tray::handle_menu_event(app, id),
    }
}

/// Puts the tray's protection switch first in the Protection menu and its
/// endpoint item beside Copy Local API Token. A muda item in two menus shows
/// the same title and state in both, so the tray's updates apply here too.
#[cfg(target_os = "macos")]
pub fn share_tray_items(
    app: &AppHandle,
    toggle: &tauri::menu::MenuItem<tauri::Wry>,
    endpoint: &tauri::menu::MenuItem<tauri::Wry>,
) -> tauri::Result<()> {
    let Some(tauri::menu::MenuItemKind::Submenu(protection)) =
        app.menu().and_then(|menu| menu.get(PROTECTION_MENU_ID))
    else {
        return Ok(());
    };
    protection.insert(toggle, 0)?;
    protection.insert(endpoint, 4)
}

/// Shows Settings, where the update status is, and has the window check for
/// updates now. A window that is not listening yet checks as it loads.
fn check_for_updates(app: &AppHandle) {
    crate::window::navigate(app, NavigationTarget::Settings);
    let _ = app.emit(CHECK_FOR_UPDATES_EVENT, ());
}

/// Opens `url` in the default browser, reporting a failure in the window.
pub(crate) fn open_link(app: &AppHandle, url: &str) {
    use tauri_plugin_opener::OpenerExt;
    if app.opener().open_url(url, None::<&str>).is_err() {
        crate::window::report_failure(
            app,
            "Could not open the link",
            "Your default browser did not open it.",
        );
    }
}
