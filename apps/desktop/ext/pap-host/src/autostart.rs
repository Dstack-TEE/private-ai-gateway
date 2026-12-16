//! Open at Login: `SMAppService` on macOS, the `auto-launch` crate elsewhere.
//! `auto-launch` writes the Windows `Run` value and the Linux desktop entry
//! `Exec` with the platform's required quoting. This module validates paths
//! before passing them to the library and keeps the Windows command line
//! representation stable for existing login items.

#[cfg(any(target_os = "linux", target_os = "windows"))]
const AUTOSTART_ARG: &str = "--autostart";

pub use platform::*;

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod platform {
    use std::path::Path;

    use auto_launch::{AutoLaunch, AutoLaunchBuilder};

    fn manager() -> Result<AutoLaunch, String> {
        #[cfg(target_os = "linux")]
        if !std::env::home_dir().is_some_and(|home| home.is_absolute()) {
            return Err("Cannot locate the user home directory".into());
        }
        let path = std::env::current_exe().map_err(|_| "Cannot locate the application")?;
        build(desktop_core::brand::PRODUCT_NAME, &path)
            .map_err(|_| "Open at Login is unavailable".into())
    }
    pub fn is_enabled() -> Result<bool, String> {
        manager()?
            .is_enabled()
            .map_err(|_| "Cannot read Open at Login".into())
    }
    pub fn set_enabled(enabled: bool) -> Result<(), String> {
        let manager = manager()?;
        if enabled {
            manager.enable()
        } else {
            manager.disable()
        }
        .map_err(|_| "Cannot change Open at Login".into())
    }
    fn build(app_name: &str, executable: &Path) -> Result<AutoLaunch, auto_launch::Error> {
        let mut builder = AutoLaunchBuilder::new();
        builder
            .set_app_name(app_name)
            .set_app_path(&launch_path(executable)?)
            .set_args(&[super::AUTOSTART_ARG]);
        #[cfg(target_os = "linux")]
        builder.set_linux_launch_mode(auto_launch::LinuxLaunchMode::XdgAutostart);
        // HKCU `Run`: a per-user install needs no administrator rights.
        #[cfg(target_os = "windows")]
        builder.set_windows_enable_mode(auto_launch::WindowsEnableMode::CurrentUser);
        builder.build()
    }

    #[cfg(target_os = "windows")]
    fn launch_path(path: &Path) -> Result<String, auto_launch::Error> {
        Ok(windows_launch_path(path))
    }

    // Windows paths cannot contain `"`, so quoting the whole path is complete.
    #[cfg(target_os = "windows")]
    fn windows_launch_path(path: &Path) -> String {
        format!("\"{}\"", path.display())
    }

    /// Validate the executable before `auto-launch` writes it as the first
    /// argument of a desktop entry's `Exec` key. `auto-launch` 0.6.1 owns the
    /// Desktop Entry Specification quoting, including the difference between
    /// paths that need quotes and paths that do not.
    #[cfg(target_os = "linux")]
    fn launch_path(path: &Path) -> Result<String, auto_launch::Error> {
        let path = path.to_str().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Application path is not valid UTF-8",
            )
        })?;
        if path.contains('=')
            || path
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Application path cannot contain '=' or control characters in a desktop entry",
            )
            .into());
        }
        Ok(path.to_string())
    }
}
#[cfg(target_os = "macos")]
mod platform {
    use objc2_service_management::{SMAppService, SMAppServiceStatus};
    pub fn is_enabled() -> Result<bool, String> {
        match unsafe { SMAppService::mainAppService().status() } {
            SMAppServiceStatus::Enabled => Ok(true),
            SMAppServiceStatus::NotRegistered | SMAppServiceStatus::RequiresApproval => Ok(false),
            SMAppServiceStatus::NotFound => {
                Err("Open at Login is unavailable for this installation".to_string())
            }
            _ => Err("Open at Login returned an unknown system status".to_string()),
        }
    }

    fn approval_required() -> String {
        unsafe { SMAppService::openSystemSettingsLoginItems() };
        "Approve Private AI Proxy in System Settings > General > Login Items".to_string()
    }

    pub fn set_enabled(enabled: bool) -> Result<(), String> {
        let service = unsafe { SMAppService::mainAppService() };
        let current = unsafe { service.status() };
        if enabled {
            if current == SMAppServiceStatus::Enabled {
                return Ok(());
            }
            if current == SMAppServiceStatus::RequiresApproval {
                return Err(approval_required());
            }
            unsafe { service.registerAndReturnError() }.map_err(|error| {
                tracing::warn!(
                    "Cannot register Open at Login: {}",
                    error.localizedDescription()
                );
                "Open at Login could not be enabled".to_string()
            })?;
            if unsafe { service.status() } == SMAppServiceStatus::RequiresApproval {
                return Err(approval_required());
            }
            if unsafe { service.status() } != SMAppServiceStatus::Enabled {
                return Err("Open at Login could not be enabled".to_string());
            }
        } else if current != SMAppServiceStatus::NotRegistered {
            unsafe { service.unregisterAndReturnError() }.map_err(|error| {
                tracing::warn!(
                    "Cannot unregister Open at Login: {}",
                    error.localizedDescription()
                );
                "Open at Login could not be disabled".to_string()
            })?;
        }
        Ok(())
    }
}
