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

/// How long a check or download may receive nothing before it fails.
const DOWNLOAD_STALL: Duration = Duration::from_secs(30);

pub(crate) struct DownloadedUpdate {
    channel: UpdateChannel,
    update: Update,
    bytes: Vec<u8>,
}

/// The update state the app keeps.
pub(crate) type PreparedUpdate = Updates<DownloadedUpdate>;

/// The downloaded release that Restart to Update installs, and the one check
/// or channel change that runs at a time. The release stays until an
/// installation succeeds, a newer release replaces it, or the feed stops
/// offering it.
///
/// A check holds `operation` while it checks and downloads, and locks
/// `prepared` only to compare or replace the release, so Restart to Update
/// installs the prepared release while a check runs, as VS Code's `Ready`
/// state and Squirrel's `quitAndInstall` do.
pub(crate) struct Updates<T> {
    operation: tokio::sync::Mutex<()>,
    pub(crate) prepared: tokio::sync::Mutex<Option<T>>,
}

impl<T> Default for Updates<T> {
    fn default() -> Self {
        Self {
            operation: tokio::sync::Mutex::new(()),
            prepared: tokio::sync::Mutex::new(None),
        }
    }
}

impl<T> Updates<T> {
    /// Starts a check or a channel change; one runs at a time.
    pub(crate) fn begin(&self) -> Result<MutexGuard<'_, ()>, &'static str> {
        self.operation
            .try_lock()
            .map_err(|_| "An update check is already in progress")
    }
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
    let _operation = prepared.begin()?;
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
    *prepared.prepared.lock().await = None;
    Ok(channel)
}

#[tauri::command]
pub async fn prepare_update(
    app: AppHandle,
    prepared: State<'_, PreparedUpdate>,
    on_event: Channel<DownloadEvent>,
) -> Result<UpdateInfo, CallError> {
    let configured = configured(&app);
    let _operation = prepared.begin()?;
    let prepared = &prepared.prepared;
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
        *prepared.lock().await = None;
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
        *prepared.lock().await = None;
        return Ok(info);
    };
    info.version = Some(update.version.clone());
    if prepared.lock().await.as_ref().is_some_and(|download| {
        download.channel == channel && download.update.version == update.version
    }) {
        return Ok(info);
    }
    // The plugin applies the check's timeout to the whole download as well,
    // which a large archive on a slow connection exceeds; the read timeout
    // (`feed_update`) still ends a download that stalls.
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
    *prepared.lock().await = Some(DownloadedUpdate {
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
        // The download has no total deadline (`prepare_update`), so a read
        // timeout ends one that stalls, as reqwest documents it for a body
        // of unknown length: it "applies to each read operation, and resets
        // after a successful read". The plugin documents pinning its minor
        // version for `configure_client`.
        .configure_client(|client| client.read_timeout(DOWNLOAD_STALL))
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
    version: String,
) -> Result<(), CallError> {
    require_native_updates()?;
    let default = updates::build_channel(&app.package_info().version.to_string());
    install_prepared(&prepared, client.inner().clone(), default, &version).await?;
    // The Windows updater exits and relaunches the process itself. macOS and
    // Linux return after installation and restart here.
    app.restart();
}

/// Installs the prepared release, which must be the `confirmed` version,
/// through the backend's update handoff. A failed installation keeps it, so
/// a retry installs the same verified download.
async fn install_prepared(
    prepared: &PreparedUpdate,
    client: Arc<Client>,
    default: UpdateChannel,
    confirmed: &str,
) -> Result<(), String> {
    // Only another installation holds `prepared` for long.
    let mut prepared = prepared.prepared.lock().await;
    // The channel can change outside the app, such as with `pap settings`.
    let reader = client.clone();
    let saved = run_blocking(move || {
        reader
            .call(rpc::Settings)
            .map(|settings| settings.update_channel.unwrap_or(default))
            .map_err(|_| "Could not read the update channel. Retry the update.".to_string())
    })
    .await?;
    let download = take_confirmed(&mut prepared, saved, confirmed, |download| {
        (download.channel, download.update.version.as_str())
    })?;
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

const NOT_READY: &str = "The update is not ready yet";
const CHANNEL_CHANGED: &str = "The update channel changed. Check for updates again.";
const NEWER_READY: &str = "A newer update is ready. Choose Restart to Update again to install it.";

/// Takes the prepared release to install when it is the `confirmed` version
/// from the `saved` channel. One from another channel is dropped, as a
/// channel change in the app drops it. A newer one that replaced the
/// confirmed version stays for the user to confirm.
fn take_confirmed<T>(
    prepared: &mut Option<T>,
    saved: UpdateChannel,
    confirmed: &str,
    release: impl Fn(&T) -> (UpdateChannel, &str),
) -> Result<T, &'static str> {
    let download = prepared.take().ok_or(NOT_READY)?;
    let (channel, version) = release(&download);
    if channel != saved {
        return Err(CHANNEL_CHANGED);
    }
    if version != confirmed {
        *prepared = Some(download);
        return Err(NEWER_READY);
    }
    Ok(download)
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

    /// A prepared release in tests: its channel and version.
    type Release = (UpdateChannel, &'static str);

    fn take(
        prepared: &mut Option<Release>,
        saved: UpdateChannel,
        confirmed: &str,
    ) -> Result<Release, &'static str> {
        take_confirmed(prepared, saved, confirmed, |release| (release.0, release.1))
    }

    #[test]
    fn an_installation_takes_the_prepared_update_while_a_check_runs() {
        let updates = Updates::default();
        *updates.prepared.try_lock().unwrap() = Some((UpdateChannel::Stable, "1.1.0"));
        let _check = updates.begin().unwrap();
        assert!(updates.begin().is_err(), "one check runs at a time");
        let mut prepared = updates
            .prepared
            .try_lock()
            .expect("a running check leaves the prepared update to installations");
        assert_eq!(
            take(&mut prepared, UpdateChannel::Stable, "1.1.0"),
            Ok((UpdateChannel::Stable, "1.1.0"))
        );
    }

    #[test]
    fn installs_only_the_confirmed_release_from_the_saved_channel() {
        let mut prepared = Some((UpdateChannel::Beta, "1.1.0-beta.1"));
        assert_eq!(
            take(&mut prepared, UpdateChannel::Stable, "1.1.0-beta.1"),
            Err(CHANNEL_CHANGED)
        );
        assert_eq!(prepared, None, "a release from another channel is dropped");

        // A newer release downloaded after the user confirmed 1.1.0.
        let mut prepared = Some((UpdateChannel::Stable, "1.2.0"));
        assert_eq!(
            take(&mut prepared, UpdateChannel::Stable, "1.1.0"),
            Err(NEWER_READY)
        );
        assert_eq!(
            prepared,
            Some((UpdateChannel::Stable, "1.2.0")),
            "the newer release stays for the user to confirm"
        );

        assert_eq!(
            take(&mut prepared, UpdateChannel::Stable, "1.2.0"),
            Ok((UpdateChannel::Stable, "1.2.0"))
        );
        assert_eq!(
            take(&mut prepared, UpdateChannel::Stable, "1.2.0"),
            Err(NOT_READY)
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
