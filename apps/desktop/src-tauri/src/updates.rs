use std::{sync::Arc, time::Duration};

use desktop_core::{
    client::{CallError, Client},
    config::UpdateChannel,
    protocol::{rpc, Preference},
    updates::{self, DownloadEvent, UpdateInfo},
};
use tauri::{ipc::Channel, AppHandle, Manager, State};
use tauri_plugin_updater::{Error as UpdaterError, Update, UpdaterExt};
use tokio::sync::MutexGuard;

use crate::{distribution, run_blocking};

#[cfg(target_os = "linux")]
mod linux;

pub(crate) struct DownloadedUpdate {
    channel: UpdateChannel,
    update: Update,
    bytes: Vec<u8>,
}

/// The downloaded release that Restart to Update installs. It stays until an
/// installation succeeds, a newer release replaces it, or the feed stops
/// offering it.
pub(crate) type PreparedUpdate = tokio::sync::Mutex<Option<DownloadedUpdate>>;

fn begin(prepared: &PreparedUpdate) -> Result<MutexGuard<'_, Option<DownloadedUpdate>>, &str> {
    prepared
        .try_lock()
        .map_err(|_| "An update operation is already in progress")
}

/// Whether this build installs its own updates: the distribution does, and
/// its configuration has the updater's feed.
pub(crate) fn configured(app: &AppHandle) -> bool {
    distribution::CAPABILITIES.native_updates && app.config().plugins.0.contains_key("updater")
}

fn require_native_updates() -> Result<(), String> {
    distribution::require(
        distribution::CAPABILITIES.native_updates,
        "Updates are managed by the App Store",
    )
}

fn configured_endpoint(app: &AppHandle) -> Result<String, String> {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|plugin| plugin.get("endpoints"))
        .and_then(serde_json::Value::as_array)
        .and_then(|endpoints| endpoints.first())
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "Updates are not configured correctly for this build".to_string())
}

#[tauri::command]
pub async fn set_update_channel(
    channel: UpdateChannel,
    prepared: State<'_, PreparedUpdate>,
    client: State<'_, Arc<Client>>,
) -> Result<UpdateChannel, CallError> {
    require_native_updates()?;
    let mut prepared = begin(&prepared)?;
    let client = client.inner().clone();
    run_blocking(move || {
        client
            .call(rpc::SetPreference {
                change: Preference::UpdateChannel(channel),
            })
            .map(|_| ())
            .map_err(|_| "Could not save update channel".to_string())
    })
    .await?;
    *prepared = None;
    Ok(channel)
}

#[tauri::command]
pub async fn prepare_update(
    app: AppHandle,
    prepared: State<'_, PreparedUpdate>,
    on_event: Channel<DownloadEvent>,
) -> Result<UpdateInfo, CallError> {
    let configured = configured(&app);
    let mut prepared = begin(&prepared)?;
    let current_version = app.package_info().version.to_string();
    let default = updates::build_channel(&current_version);
    // The backend's settings, like every other preference the app reads, so
    // the app and the backend always agree on the file in effect.
    let client = app.state::<Arc<Client>>().inner().clone();
    let (channel, installation) = run_blocking(move || {
        let channel = match client.call(rpc::Settings) {
            Ok(saved) => saved.update_channel.unwrap_or(default),
            Err(error) => {
                tracing::warn!(
                    "Could not read the update channel; using the build channel: {error}"
                );
                default
            }
        };
        Ok((channel, updates::installation()))
    })
    .await?;
    let system_managed = installation.desktop_package_managed();
    let mut info = UpdateInfo {
        enabled: configured && !system_managed,
        system_managed,
        package_manager_channel: installation.linux_repo_managed(),
        package_url: installation.aur_package_url(),
        current_version,
        channel,
        version: None,
        upgrade_commands: Vec::new(),
        download_url: None,
    };
    if !configured || system_managed {
        *prepared = None;
    }
    if !configured {
        return Ok(info);
    }
    let feed = configured_endpoint(&app)?;
    if system_managed {
        // The package manager owns the files. Show the upgrade command.
        let notice = updates::check(&feed, channel, &info.current_version, installation).await?;
        info.channel = notice.channel;
        info.version = notice.version;
        info.upgrade_commands = notice.commands;
        return Ok(info);
    }
    let endpoint = updates::feed_url(&feed, channel)?;
    // A failed check or download keeps the prepared release: it is still
    // verified and installable, so Restart to Update stays available.
    let Some(mut update) = feed_update(&app, endpoint, channel).await? else {
        *prepared = None;
        return Ok(info);
    };
    info.version = Some(update.version.clone());
    if prepared.as_ref().is_some_and(|download| {
        download.channel == channel && download.update.version == update.version
    }) {
        return Ok(info);
    }
    // The plugin applies the check's timeout to the whole download as well,
    // which a large archive on a slow connection exceeds. reqwest's TCP
    // keepalive still ends a download from a peer that went away.
    update.timeout = None;
    // Tauri verifies the downloaded archive signature before returning the bytes.
    let mut started = false;
    let bytes = update
        .download(
            |chunk_length, content_length| {
                if !std::mem::replace(&mut started, true) {
                    let _ = on_event.send(DownloadEvent::Started { content_length });
                }
                let _ = on_event.send(DownloadEvent::Progress { chunk_length });
            },
            || {
                let _ = on_event.send(DownloadEvent::Finished);
            },
        )
        .await
        .map_err(|error| download_error(&error))?;
    // Only one release can be installed; the newer one replaces the older.
    *prepared = Some(DownloadedUpdate {
        channel,
        update,
        bytes,
    });
    Ok(info)
}

/// Why a download failed: the transfer, or the signature the plugin checks
/// after it.
fn download_error(error: &UpdaterError) -> &'static str {
    match error {
        UpdaterError::Minisign(_)
        | UpdaterError::Base64(_)
        | UpdaterError::SignatureUtf8(_)
        | UpdaterError::SignedVersionMismatch { .. } => {
            "The update's signature could not be verified. Retrying automatically."
        }
        _ => "The update could not be downloaded. Retrying automatically.",
    }
}

/// Why an installation failed. On Linux the plugin installs a package with
/// pkexec, then a password dialog, then sudo, and reports a dismissed
/// authentication like a refused package.
fn install_error(error: &UpdaterError) -> String {
    match error {
        UpdaterError::AuthenticationFailed | UpdaterError::PackageInstallFailed => {
            "The update was not installed: administrator authentication was cancelled or the package manager refused the package."
        }
        _ => "Installation failed.",
    }
    .to_string()
}

/// The newer release `feed` announces, as `updates::offers_update` decides in
/// place of the plugin's default comparison.
async fn feed_update(
    app: &AppHandle,
    endpoint: tauri::Url,
    feed: UpdateChannel,
) -> Result<Option<Update>, String> {
    let updater = app
        .updater_builder()
        .endpoints(vec![endpoint])
        .map_err(|_| "Invalid update endpoint")?
        .version_comparator(move |current, release| {
            updates::offers_update(&current, &release.version, feed)
        })
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| "Updates are not configured correctly for this build")?;
    updater.check().await.map_err(|error| match error {
        // The plugin reports every unsuccessful feed response this way.
        tauri_plugin_updater::Error::ReleaseNotFound => {
            "The update channel is temporarily unavailable".to_string()
        }
        _ => "Could not check for updates. Try again later.".to_string(),
    })
}

#[tauri::command]
pub async fn restart_to_update(
    app: AppHandle,
    prepared: State<'_, PreparedUpdate>,
    client: State<'_, Arc<Client>>,
) -> Result<(), CallError> {
    require_native_updates()?;
    install_prepared(&prepared, client.inner().clone()).await?;
    // The Windows updater exits and relaunches the process itself. macOS and
    // Linux return after installation and restart here.
    app.restart();
}

/// Installs the prepared release through the backend's update handoff. A
/// failed installation keeps it, so a retry installs the same verified
/// download.
async fn install_prepared(prepared: &PreparedUpdate, client: Arc<Client>) -> Result<(), String> {
    let mut prepared = begin(prepared)?;
    let download = prepared.take().ok_or("The update is not ready yet")?;
    let (download, result) = tauri::async_runtime::spawn_blocking(move || {
        if updates::installation().desktop_package_managed() {
            return (
                download,
                Err("Updates are managed by the package manager".into()),
            );
        }
        let install = || {
            download
                .update
                .install(&download.bytes)
                .map_err(|error| install_error(&error))
        };
        #[cfg(target_os = "linux")]
        let install = || linux::install(install);
        let result = client.install_update(install);
        (download, result)
    })
    .await
    .map_err(|_| "The update task could not complete")?;
    if result.is_err() {
        *prepared = Some(download);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_errors_separate_the_transfer_from_the_signature() {
        let mismatch = UpdaterError::SignedVersionMismatch {
            signed: "1.0.0".into(),
            announced: "2.0.0".into(),
        };
        assert_eq!(
            download_error(&mismatch),
            "The update's signature could not be verified. Retrying automatically."
        );
        assert_eq!(
            download_error(&UpdaterError::Network("status 503".into())),
            "The update could not be downloaded. Retrying automatically."
        );
    }

    #[test]
    fn a_refused_package_installation_names_authentication() {
        for error in [
            UpdaterError::AuthenticationFailed,
            UpdaterError::PackageInstallFailed,
        ] {
            assert!(install_error(&error).contains("authentication was cancelled"));
        }
        assert_eq!(
            install_error(&UpdaterError::InvalidUpdaterFormat),
            "Installation failed."
        );
    }
}
