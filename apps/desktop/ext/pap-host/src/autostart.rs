//! Open at Login: `SMAppService` on macOS, the `auto-launch` crate elsewhere.
//! `auto-launch` writes the Windows `Run` value and the Linux desktop entry
//! `Exec` with the platform's required quoting. This module validates paths
//! before passing them to the library and keeps the Windows command line
//! representation stable for existing login items.

#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(crate) const AUTOSTART_ARG: &str = "--autostart";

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
    #[cfg(target_os = "windows")]
    pub fn enable_default() -> Result<(), String> {
        // The NSIS installer writes InstallLocation under the current
        // user's uninstall entry and removes that entry on uninstall.
        let install_dir = windows_registry::CURRENT_USER
            .open(format!(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{}",
                desktop_core::brand::PRODUCT_NAME
            ))
            .and_then(|key| key.get_string("InstallLocation"))
            .ok();
        let install_dir = install_dir
            .as_deref()
            .map(|path| Path::new(path.trim_matches('"')));
        let executable = std::env::current_exe()
            .map_err(|error| format!("Cannot locate the application executable: {error}"))?;
        let flag =
            desktop_core::paths::app_data_dir()?.join("windows-open-at-login-default-applied");
        apply_default(&executable, install_dir, &flag, || {
            if !is_enabled()? {
                set_enabled(true)?;
            }
            Ok(())
        })
    }

    #[cfg(any(target_os = "windows", test))]
    fn apply_default(
        executable: &Path,
        install_dir: Option<&Path>,
        flag: &Path,
        enable: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let installed = install_dir
            .filter(|path| path.is_absolute())
            .and_then(|path| path.canonicalize().ok())
            .is_some_and(|directory| {
                executable
                    .canonicalize()
                    .is_ok_and(|path| path.parent() == Some(directory.as_path()))
            });
        if !installed {
            return Ok(());
        }
        if flag.try_exists().map_err(|error| error.to_string())? {
            return Ok(());
        }
        enable()?;
        desktop_core::private_fs::write_private_atomic(flag, "", None)
            .map_err(|error| format!("Cannot record the Open at Login default: {error}"))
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
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn default_open_at_login_requires_nsis_installation_and_respects_opt_out() {
            let directory = tempfile::tempdir().unwrap();
            let flag = directory.path().join("default-applied");
            let installed = directory.path().join("installed");
            let dev = directory.path().join("target/debug");
            for path in [&installed, &dev] {
                std::fs::create_dir_all(path).unwrap();
                std::fs::write(path.join("private-ai-proxy-desktop.exe"), "").unwrap();
            }
            let app = installed.join("private-ai-proxy-desktop.exe");
            apply_default(
                &dev.join("private-ai-proxy-desktop.exe"),
                Some(&installed),
                &flag,
                || {
                    panic!("development build called the registration callback");
                },
            )
            .unwrap();
            apply_default(&app, None, &flag, || {
                panic!("unregistered app called the registration callback");
            })
            .unwrap();
            assert!(!flag.exists());
            assert!(apply_default(&app, Some(&installed), &flag, || {
                Err("registration unavailable".into())
            })
            .is_err());
            assert!(!flag.exists());
            let mut enabled = false;
            apply_default(&app, Some(&installed), &flag, || {
                enabled = true;
                Ok(())
            })
            .unwrap();
            assert!(enabled && flag.exists());
            enabled = false;
            apply_default(&app, Some(&installed), &flag, || {
                enabled = true;
                Ok(())
            })
            .unwrap();
            assert!(!enabled);
        }
    }
}
#[cfg(target_os = "macos")]
mod platform {
    use objc2_core_services::{kAEOpenApplication, keyAELaunchedAsLogInItem, keyAEPropData};
    use objc2_foundation::NSAppleEventManager;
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
    pub fn launched_at_login() -> bool {
        let manager = NSAppleEventManager::sharedAppleEventManager();
        let Some(event) = manager.currentAppleEvent() else {
            return false;
        };
        event.eventID() == kAEOpenApplication
            && event
                .paramDescriptorForKeyword(keyAEPropData)
                .is_some_and(|descriptor| descriptor.enumCodeValue() == keyAELaunchedAsLogInItem)
    }
}
