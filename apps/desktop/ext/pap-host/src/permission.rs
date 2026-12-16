use desktop_core::contracts::{
    NotificationPermission as Permission, NotificationPermissionStatus as PermissionStatus,
};

#[cfg(target_os = "macos")]
pub use macos::{query, request};

#[cfg(target_os = "windows")]
pub async fn query() -> PermissionStatus {
    let id = desktop_core::brand::APP_IDENTIFIER;
    desktop_core::ui_api::blocking(move || {
        use windows::{
            core::HSTRING,
            UI::Notifications::{NotificationSetting, ToastNotificationManager},
        };
        let setting = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(id))
            .and_then(|notifier| notifier.Setting());
        Ok(match setting {
            Ok(NotificationSetting::Enabled) => Permission::Granted,
            Ok(_) => Permission::Denied,
            Err(_) => Permission::Unknown,
        })
    })
    .await
    .map(PermissionStatus::from)
    .unwrap_or_else(|_| Permission::Unknown.into())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub async fn query() -> PermissionStatus {
    Permission::Unsupported.into()
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_foundation::NSError;
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNAuthorizationStatus, UNNotificationSetting,
        UNNotificationSettings, UNUserNotificationCenter,
    };
    use std::{ptr::NonNull, time::Duration};
    use tokio::sync::mpsc::unbounded_channel;

    pub async fn query() -> PermissionStatus {
        // The completion handler is a `Fn` block; an unbounded sender sends from it.
        let (sender, mut receiver) = unbounded_channel();
        {
            let callback = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
                // Apple guarantees the settings object is valid during this callback.
                let settings = unsafe { settings.as_ref() };
                let permission = match settings.authorizationStatus() {
                    UNAuthorizationStatus::NotDetermined => Permission::NotDetermined,
                    UNAuthorizationStatus::Denied => Permission::Denied,
                    UNAuthorizationStatus::Authorized
                    | UNAuthorizationStatus::Provisional
                    | UNAuthorizationStatus::Ephemeral => Permission::Granted,
                    _ => Permission::Unknown,
                };
                let alerts_enabled = match settings.alertSetting() {
                    UNNotificationSetting::Enabled => Some(true),
                    UNNotificationSetting::Disabled => Some(false),
                    _ => None,
                };
                let _ = sender.send(PermissionStatus {
                    permission,
                    alerts_enabled,
                });
            });
            UNUserNotificationCenter::currentNotificationCenter()
                .getNotificationSettingsWithCompletionHandler(&callback);
        }
        match tokio::time::timeout(Duration::from_secs(10), receiver.recv()).await {
            Ok(Some(permission)) => permission,
            _ => Permission::Unknown.into(),
        }
    }

    pub async fn request() -> Result<(), String> {
        let (sender, mut receiver) = unbounded_channel();
        {
            let callback = RcBlock::new(move |_granted: Bool, error: *mut NSError| {
                let _ = sender.send(error.is_null());
            });
            UNUserNotificationCenter::currentNotificationCenter()
                .requestAuthorizationWithOptions_completionHandler(
                    UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                    &callback,
                );
        }
        // Bounded like `query`, but long enough to answer the system prompt.
        match tokio::time::timeout(Duration::from_secs(120), receiver.recv()).await {
            Ok(Some(true)) => Ok(()),
            _ => Err("Could not request notification permission".into()),
        }
    }
}
