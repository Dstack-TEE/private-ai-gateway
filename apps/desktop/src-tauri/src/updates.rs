use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use desktop_core::{
    client::{CallError, Client},
    config::UpdateChannel,
    protocol::{rpc, Preference},
    updates::{self, DownloadEvent, UpdateInfo},
};
use tauri::{ipc::Channel, AppHandle, ExitRequestApi, Manager, State};
use tauri_plugin_updater::{Error as UpdaterError, Update, Updater, UpdaterExt};
use tokio::sync::MutexGuard;

use crate::{distribution, run_blocking};

#[cfg(target_os = "linux")]
mod linux;
mod stage;

/// How long a check or download may receive nothing before it fails.
const DOWNLOAD_STALL: Duration = Duration::from_secs(30);

/// A verified release whose package is staged on disk (`stage`).
pub(crate) struct DownloadedUpdate {
    channel: UpdateChannel,
    update: Update,
}

/// The update state the app keeps.
pub(crate) type PreparedUpdate = Updates<DownloadedUpdate>;

/// The downloaded release that Restart to Update installs, and the one check
/// or channel change that runs at a time. The release stays until an
/// installation succeeds, a newer release replaces it, the feed stops
/// offering it, or the update channel changes.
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
            .map_err(|_| "An update check is already in progress.")
    }
}

/// Set once quitting has started installing the prepared release, so the exit
/// that follows goes through.
#[derive(Default)]
pub(crate) struct QuitInstall(AtomicBool);

/// Drops the prepared release, its staged package and its tray item.
pub(crate) fn forget(app: &AppHandle, prepared: &mut Option<DownloadedUpdate>) {
    *prepared = None;
    if let Ok(dir) = stage::dir() {
        if let Err(error) = stage::clear(&dir) {
            tracing::warn!("Cannot remove the staged update: {error}");
        }
    }
    crate::tray::show_update(app, None);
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
        .ok_or_else(|| "Updates are not configured correctly for this build.".to_string())
}

#[tauri::command]
pub async fn set_update_channel(
    app: AppHandle,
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
    forget(&app, &mut *prepared.prepared.lock().await);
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
        release_url: None,
    };
    if !configured || system_managed {
        forget(&app, &mut *prepared.lock().await);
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
    let updater = updater(&app, updates::feed_url(&feed, channel)?, channel)?;
    let dir = stage::dir()?;
    {
        let mut prepared = prepared.lock().await;
        if prepared.is_none() {
            // The release staged before the app last quit.
            *prepared = restore(&updater, &dir, channel);
        }
    }
    // A failed check or download keeps the prepared release: it is still
    // verified and installable, so Restart to Update stays available.
    let checked = match updater.check().await {
        Ok(checked) => checked,
        Err(error) => {
            let error = check_error(&error);
            let version = prepared
                .lock()
                .await
                .as_ref()
                .map(|download| download.update.version.clone());
            let Some(version) = version else {
                return Err(error.into());
            };
            tracing::warn!("{error}; the prepared update stays ready");
            ready(&app, &dir, &feed, &mut info, &version);
            return Ok(info);
        }
    };
    let Some(mut update) = checked else {
        forget(&app, &mut *prepared.lock().await);
        return Ok(info);
    };
    if prepared.lock().await.as_ref().is_some_and(|download| {
        download.channel == channel && download.update.version == update.version
    }) {
        ready(&app, &dir, &feed, &mut info, &update.version);
        return Ok(info);
    }
    // The plugin applies the check's timeout to the whole download as well,
    // which a large archive on a slow connection exceeds; the read timeout
    // (`updater`) still ends a download that stalls.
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
    let release = stage::StagedRelease {
        channel,
        release: update.raw_json.clone(),
        notified: false,
    };
    if let Err(error) = stage::save(&dir, &release, &bytes) {
        tracing::warn!("Cannot stage the update: {error}");
        return Err("The update could not be saved. Retrying automatically.".into());
    }
    let version = update.version.clone();
    *prepared.lock().await = Some(DownloadedUpdate { channel, update });
    ready(&app, &dir, &feed, &mut info, &version);
    Ok(info)
}

/// Shows that `version` is ready: in `info`, in the tray, and once in a
/// notification.
fn ready(app: &AppHandle, dir: &Path, feed: &str, info: &mut UpdateInfo, version: &str) {
    info.version = Some(version.to_owned());
    info.release_url = updates::release_page(feed, version).ok().map(Into::into);
    crate::tray::show_update(app, Some(version));
    if stage::release(dir).is_some_and(|staged| !staged.notified)
        && crate::notifications::show_update_ready(app, version)
    {
        if let Err(error) = stage::mark_notified(dir) {
            tracing::warn!("Cannot record the update notification: {error}");
        }
    }
}

/// The release staged in `dir`, when it is still an update in `channel` and
/// its package still verifies. Anything else there is removed.
fn restore(updater: &Updater, dir: &Path, channel: UpdateChannel) -> Option<DownloadedUpdate> {
    let staged = stage::release(dir);
    let restored = staged
        .filter(|staged| staged.channel == channel)
        .and_then(|staged| updater.restore_update(staged.release).ok().flatten())
        .filter(|update| verified_package(dir, update).is_some());
    if restored.is_none() {
        if let Err(error) = stage::clear(dir) {
            tracing::warn!("Cannot remove the staged update: {error}");
        }
    }
    restored.map(|update| DownloadedUpdate { channel, update })
}

/// The staged package, verified again against `update`'s signature.
fn verified_package(dir: &Path, update: &Update) -> Option<Vec<u8>> {
    let bytes = stage::package(dir).ok()?;
    match update.verify(&bytes) {
        Ok(()) => Some(bytes),
        Err(error) => {
            tracing::warn!("The staged update failed verification: {error}");
            None
        }
    }
}

/// Why a download failed: the transfer, or the signature the plugin checks
/// after it.
fn download_error(error: &UpdaterError) -> &'static str {
    match error {
        UpdaterError::Minisign(_)
        | UpdaterError::Base64(_)
        | UpdaterError::SignatureUtf8(_)
        | UpdaterError::SignedVersionMismatch { .. }
        | UpdaterError::MissingSignedVersion => {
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

/// The updater for `feed`, whose newer releases `updates::offers_update`
/// decides in place of the plugin's default comparison.
fn updater(app: &AppHandle, endpoint: tauri::Url, feed: UpdateChannel) -> Result<Updater, String> {
    app.updater_builder()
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
        .map_err(|_| "Updates are not configured correctly for this build.".into())
}

fn check_error(error: &UpdaterError) -> &'static str {
    match error {
        // The plugin reports every unsuccessful feed response this way.
        UpdaterError::ReleaseNotFound => "The update channel is temporarily unavailable.",
        _ => "Could not check for updates. Try again later.",
    }
}

#[tauri::command]
pub async fn restart_to_update(app: AppHandle, version: String) -> Result<(), CallError> {
    require_native_updates()?;
    install_prepared(&app, InstallAt::Restart, Some(&version)).await?;
    // The Windows updater exits and relaunches the process itself. macOS and
    // Linux return after installation and restart here.
    app.restart();
}

/// The tray's Restart to Update, which reports a failure as other tray actions do.
pub(crate) fn restart_from_tray(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // The tray names no version: it installs the release prepared now.
        match install_prepared(&app, InstallAt::Restart, None).await {
            Ok(()) => app.restart(),
            Err(error) => {
                crate::window::report_failure(&app, "Could not install the update", &error)
            }
        }
    });
}

/// When the prepared release installs.
#[derive(Clone, Copy, PartialEq)]
enum InstallAt {
    /// Restart to Update: the app restarts into the new version.
    Restart,
    /// Quitting: the app stays closed, as Squirrel's and Sparkle's installs
    /// at quit leave it.
    Quit,
}

/// Installs the prepared release when an exit, other than a restart, finds
/// one and it can install unattended: the app quits once it has. Only Stop
/// All and Quit installs: it has already stopped the backend, so nothing is
/// interrupted. Plain Quit leaves the backend running, so it skips the
/// install and keeps the release for later.
pub(crate) fn install_at_exit(app: &AppHandle, code: Option<i32>, api: &ExitRequestApi) {
    if code == Some(tauri::RESTART_EXIT_CODE)
        || !configured(app)
        || !installs_unattended()
        || app.state::<QuitInstall>().0.load(Ordering::Acquire)
    {
        return;
    }
    let prepared = app
        .state::<PreparedUpdate>()
        .prepared
        .try_lock()
        .is_ok_and(|prepared| prepared.is_some());
    if !prepared {
        return;
    }
    app.state::<QuitInstall>().0.store(true, Ordering::Release);
    api.prevent_exit();
    if let Some(window) = app.get_webview_window(crate::window::MAIN) {
        let _ = window.hide();
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let client = app.state::<Arc<Client>>().inner().clone();
        let running = run_blocking(move || client.is_running()).await;
        if running == Ok(false) {
            if let Err(error) = install_prepared(&app, InstallAt::Quit, None).await {
                tracing::warn!("The update was not installed at quit: {error}");
            }
        }
        app.exit(code.unwrap_or(0));
    });
}

/// Whether the prepared release installs without asking for a password.
/// Sparkle installs at quit only an update that needs no authorization, and
/// asks for one only after the user chooses to install.
fn installs_unattended() -> bool {
    #[cfg(target_os = "linux")]
    {
        // DEB and RPM updates install through pkexec.
        use tauri::utils::{config::BundleType, platform::bundle_type};
        !matches!(bundle_type(), Some(BundleType::Deb | BundleType::Rpm))
    }
    #[cfg(target_os = "macos")]
    {
        // The plugin swaps the bundle in its folder, and asks for an
        // administrator's password when it cannot write to either.
        let writable = |path: &Path| {
            std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()))
                .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
        };
        std::env::current_exe().is_ok_and(|exe| {
            let mut ancestors = exe.ancestors().skip(3);
            ancestors.next().is_some_and(writable) && ancestors.next().is_some_and(writable)
        })
    }
    #[cfg(target_os = "windows")]
    {
        // The per-user NSIS installer (`installMode: currentUser`) needs no
        // elevation.
        true
    }
}

/// Installs the prepared release through the backend's update handoff, after
/// verifying its staged package again. A failed installation keeps it, so a
/// retry installs the same verified download.
/// Settings' Restart to Update passes the version the user `confirmed`.
async fn install_prepared(
    app: &AppHandle,
    at: InstallAt,
    confirmed: Option<&str>,
) -> Result<(), String> {
    let state = app.state::<PreparedUpdate>();
    // Only another installation holds `prepared` for long.
    let mut prepared = state.prepared.lock().await;
    let client = app.state::<Arc<Client>>().inner().clone();
    let current_version = app.package_info().version.to_string();
    // The channel can change outside the app, such as with `pap settings`.
    let reader = client.clone();
    let saved = run_blocking(move || {
        saved_channel(
            at,
            || {
                let default = updates::build_channel(&current_version);
                reader
                    .call(rpc::Settings)
                    .map(|settings| settings.update_channel.unwrap_or(default))
                    .map_err(|_| "Could not read the update channel. Retry the update.".into())
            },
            || updates::selected_channel(&current_version),
        )
    })
    .await?;
    let prepared_version = prepared
        .as_ref()
        .map(|download| download.update.version.clone());
    let confirmed = confirmed.map(str::to_owned).or(prepared_version);
    let download = match take_confirmed(
        &mut prepared,
        saved,
        confirmed.as_deref().unwrap_or_default(),
        |download| (download.channel, download.update.version.as_str()),
    ) {
        Ok(download) => download,
        Err(error) => {
            if error == CHANNEL_CHANGED {
                forget(app, &mut prepared);
            }
            return Err(error.into());
        }
    };
    let dir = stage::dir()?;
    let Some(bytes) = verified_package(&dir, &download.update) else {
        forget(app, &mut prepared);
        return Err(
            "The saved update could not be verified and was removed. It downloads again at the next check."
                .into(),
        );
    };
    // Quitting leaves the app closed; the Windows installer otherwise
    // relaunches it (`/R`).
    let update = download
        .update
        .clone()
        .restart_after_install(at == InstallAt::Restart);
    let (download, result) = tauri::async_runtime::spawn_blocking(move || {
        if updates::installation().desktop_package_managed() {
            return (
                download,
                Err("Updates are managed by the package manager".into()),
            );
        }
        // `Update::install` verifies the bytes once more.
        let install = || {
            update
                .install(&bytes)
                .map_err(|error| install_error(&error))
        };
        #[cfg(target_os = "linux")]
        let install = || linux::install(install);
        let result = client.install_update(install);
        (download, result)
    })
    .await
    .map_err(|_| "The update task could not complete")?;
    match result {
        Ok(()) => {
            if let Err(error) = stage::clear(&dir) {
                tracing::warn!("Cannot remove the installed update's package: {error}");
            }
            Ok(())
        }
        Err(error) => {
            *prepared = Some(download);
            Err(error)
        }
    }
}

/// The saved update channel. A restart asks the running backend, as the app
/// does for every preference. An install at quit runs only after Stop All and
/// Quit stopped the backend, and `Client::call` does not start one, so it
/// reads `config.toml` itself, as the CLI does (`updates::selected_channel`).
fn saved_channel(
    at: InstallAt,
    backend: impl FnOnce() -> Result<UpdateChannel, String>,
    file: impl FnOnce() -> UpdateChannel,
) -> Result<UpdateChannel, String> {
    match at {
        InstallAt::Restart => backend(),
        InstallAt::Quit => Ok(file()),
    }
}

const NOT_READY: &str = "The update is not ready yet.";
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
    fn an_install_at_quit_reads_the_channel_without_the_stopped_backend() {
        let stopped = || Err("The background service is not running".to_string());
        let saved = saved_channel(InstallAt::Quit, stopped, || UpdateChannel::Beta);
        assert_eq!(saved, Ok(UpdateChannel::Beta));
        let mut prepared = Some((UpdateChannel::Beta, "1.1.0-beta.2"));
        assert_eq!(
            take(&mut prepared, saved.unwrap(), "1.1.0-beta.2"),
            Ok((UpdateChannel::Beta, "1.1.0-beta.2"))
        );
        assert!(saved_channel(InstallAt::Restart, stopped, || UpdateChannel::Beta).is_err());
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
