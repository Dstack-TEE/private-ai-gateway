use desktop_core::contracts::{DistributionCapabilities, DistributionChannel};

const APP_STORE: bool = cfg!(feature = "mac-app-store");

/// The App Store updates the app and sandboxes it: no updater, `pap` command,
/// account portal links or web UI.
pub(crate) const CAPABILITIES: DistributionCapabilities = DistributionCapabilities {
    channel: if APP_STORE {
        DistributionChannel::MacAppStore
    } else {
        DistributionChannel::Direct
    },
    native_updates: !APP_STORE,
    cli_registration: !APP_STORE,
    account_portal_links: !APP_STORE,
    sandbox_home_access: APP_STORE && cfg!(target_os = "macos"),
    launch_at_login: true,
    background_at_login: !APP_STORE && cfg!(any(target_os = "linux", target_os = "macos")),
    notifications: true,
    web_ui: !APP_STORE,
};
