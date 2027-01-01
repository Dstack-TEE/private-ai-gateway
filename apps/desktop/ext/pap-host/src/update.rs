mod stage;
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use desktop_core::{
    config::UpdateChannel,
    protocol::Preference,
    updates::{self, DownloadEvent, UpdateInfo},
};
use minisign_verify::{PublicKey, Signature};
use serde::Deserialize;
use std::time::Duration;

const DOWNLOAD: &str = "Cannot download the update. Check your connection and retry.";
const VERIFY: &str = "The update could not be verified.";
const CONFIG: &str = "The update configuration is invalid.";
const INSTALL: &str = "Cannot install the verified update.";
const KEY: Option<&str> = option_env!("TAURI_UPDATER_PUBLIC_KEY");

#[derive(Deserialize, serde::Serialize)]
struct Manifest {
    version: String,
    platforms: std::collections::HashMap<String, Artifact>,
}
#[derive(Deserialize, serde::Serialize)]
struct Artifact {
    url: String,
    signature: String,
}

#[derive(Clone)]
pub(super) struct Pending {
    version: String,
    channel: UpdateChannel,
    target: String,
    signature: String,
    notified: bool,
}
pub(super) static PENDING: tokio::sync::Mutex<Option<Pending>> =
    tokio::sync::Mutex::const_new(None);

pub(super) async fn forget(pending: &mut Option<Pending>) {
    *pending = None;
    if blocking(|| stage::clear(&stage::dir()?).map_err(|_| INSTALL.into()))
        .await
        .is_err()
    {
        tracing::warn!("Cannot clear saved update");
    }
}

fn restore(
    dir: &std::path::Path,
    channel: UpdateChannel,
    target: &str,
    key: &str,
) -> Option<Pending> {
    let saved = stage::release(dir)?;
    let manifest: Manifest = serde_json::from_value(saved.release).ok()?;
    let current = semver::Version::parse(BUILD_VERSION).ok()?;
    let version = semver::Version::parse(&manifest.version).ok()?;
    if saved.channel != channel || !updates::offers_update(&current, &version, channel) {
        return None;
    }
    let signature = manifest.platforms.get(target)?.signature.clone();
    verify(
        &stage::package(dir).ok()?,
        &signature,
        key,
        &manifest.version,
    )
    .ok()?;
    Some(Pending {
        version: manifest.version,
        channel,
        target: target.into(),
        signature,
        notified: saved.notified,
    })
}

impl Pending {
    fn install(&self, client: &Client, restart: bool) -> Result<(), String> {
        if target().as_ref() != Some(&self.target)
            || updates::installation().desktop_package_managed()
        {
            return Err("The installation changed. Check for updates again.".into());
        }
        let bytes = stage::package(&stage::dir()?).map_err(|_| VERIFY)?;
        verify(&bytes, &self.signature, KEY.ok_or(CONFIG)?, &self.version)?;
        client.install_update(|| install(&self.target, &bytes, restart))
    }
}

// Linux packages require interactive authorization. Only attempt an unattended
// install after Stop All and Quit has already stopped the service.
#[cfg(any(windows, target_os = "macos"))]
pub(super) async fn install_at_quit(client: Arc<Client>) {
    let Ok(mut pending) = PENDING.try_lock() else {
        return;
    };
    let Some(saved) = pending.clone() else { return };
    let result = blocking(move || {
        if client.is_running()? || updates::selected_channel(BUILD_VERSION) != saved.channel {
            return Ok(false);
        }
        #[cfg(target_os = "macos")]
        if !installation()?.can_install() {
            return Ok(false);
        }
        saved.install(&client, false)?;
        Ok(true)
    })
    .await;
    match result {
        Ok(true) => forget(&mut pending).await,
        Ok(false) => {}
        Err(error) => tracing::warn!("Cannot install update at quit: {error}"),
    }
}

pub(super) async fn execute(
    client: Arc<Client>,
    name: &str,
    params: Value,
) -> Result<Value, CallError> {
    let mut pending = PENDING
        .try_lock()
        .map_err(|_| "An update operation is in progress")?;
    if name == "set_update_channel" {
        let channel = field(&params, "channel")?;
        ui_api::call(
            &client,
            rpc::SetPreference {
                change: Preference::UpdateChannel(channel),
            },
        )
        .await?;
        forget(&mut pending).await;
        return Ok(json!(channel));
    }
    let channel = ui_api::call(&client, rpc::Settings)
        .await?
        .update_channel
        .unwrap_or_else(|| updates::build_channel(BUILD_VERSION));
    let installation = blocking(|| Ok(updates::installation())).await?;
    let managed = installation.desktop_package_managed();
    if managed
        || pending
            .as_ref()
            .is_some_and(|saved| saved.channel != channel)
    {
        forget(&mut pending).await;
    }
    if name == "restart_to_update" {
        let version: String = field(&params, "version")?;
        let saved = pending
            .as_ref()
            .filter(|saved| saved.version == version)
            .ok_or("Check for updates before restarting")?
            .clone();
        let result = blocking(move || saved.install(&client, true)).await;
        if result.is_ok() || result.as_ref().err().map(String::as_str) == Some(VERIFY) {
            forget(&mut pending).await;
        }
        result?;
        return Ok(Value::Null);
    }
    let mut info = UpdateInfo {
        enabled: false,
        system_managed: managed,
        package_manager_channel: installation.linux_repo_managed(),
        package_url: installation.aur_package_url(),
        current_version: BUILD_VERSION.into(),
        channel,
        version: None,
        upgrade_commands: Vec::new(),
        download_url: None,
        release_url: None,
    };
    let Some(feed) = updates::RELEASE_FEED.filter(|s| !s.is_empty()) else {
        return Ok(json!(info));
    };
    if managed {
        // Arch packages use pap update (signed SHA256SUMS), or the configured repository.
        let notice = updates::check(feed, channel, BUILD_VERSION, installation).await?;
        info.channel = notice.channel;
        info.version = notice.version;
        info.upgrade_commands = notice.commands;
    } else if let Some(target) = blocking(|| Ok(target())).await? {
        let key = KEY.filter(|s| !s.is_empty()).ok_or(CONFIG)?;
        info.enabled = true;
        let http = reqwest::Client::builder()
            .https_only(true)
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| DOWNLOAD)?;
        let url = updates::feed_url(feed, channel)?;
        if pending.is_none() {
            let platform = target.clone();
            *pending =
                blocking(move || Ok(restore(&stage::dir()?, channel, &platform, key))).await?;
        }
        let manifest = match manifest(&http, url.as_str()).await {
            Ok(manifest) => manifest,
            Err(_) if pending.is_some() => {
                tracing::warn!("Cannot refresh the update feed. Keeping the verified update.");
                return ready(info, pending.as_ref().ok_or(VERIFY)?);
            }
            Err(error) => return Err(error.into()),
        };
        let version = semver::Version::parse(&manifest.version).map_err(|_| VERIFY)?;
        let current = semver::Version::parse(BUILD_VERSION).map_err(|_| CONFIG)?;
        if updates::offers_update(&current, &version, channel) {
            let artifact = manifest
                .platforms
                .get(&target)
                .ok_or("No signed update is available for this platform")?;
            if !pending.as_ref().is_some_and(|saved| {
                saved.version == manifest.version
                    && saved.target == target
                    && saved.signature == artifact.signature
            }) {
                let release = stage::StagedRelease {
                    channel,
                    release: json!(manifest),
                    notified: false,
                };
                download(&http, artifact, &manifest.version, key, release).await?;
                *pending = Some(Pending {
                    version: manifest.version.clone(),
                    channel,
                    target,
                    signature: artifact.signature.clone(),
                    notified: false,
                });
            }
            return ready(info, pending.as_ref().ok_or(VERIFY)?);
        } else {
            forget(&mut pending).await;
        }
    }
    Ok(json!(info))
}

fn ready(mut info: UpdateInfo, saved: &Pending) -> Result<Value, CallError> {
    info.release_url = Some(updates::release_page(&saved.version)?.into());
    info.version = Some(saved.version.clone());
    Ok(json!(info))
}

pub(super) async fn notify_ready() {
    if !BACKGROUND.load(std::sync::atomic::Ordering::Relaxed)
        || !PREFERENCES
            .lock()
            .is_ok_and(|prefs| prefs.is_some_and(|config| config.enabled))
    {
        return;
    }
    let Ok(mut pending) = PENDING.try_lock() else {
        return;
    };
    let Some(saved) = pending.as_mut().filter(|saved| !saved.notified) else {
        return;
    };
    let menu = if cfg!(target_os = "macos") {
        "menu bar"
    } else {
        "tray"
    };
    let body = format!("Version {} is ready to install. Choose Restart to Update in the {menu} menu or in Settings.", saved.version);
    let title = "Update ready";
    if show_notification(nsh_core::notifications::Notification::new(
        title, title, body,
    ))
    .await
    {
        saved.notified = true;
        if let Ok(runtime) = runtime() {
            if !matches!(
                runtime
                    .spawn_blocking(
                        || stage::dir().is_ok_and(|dir| stage::mark_notified(&dir).is_ok())
                    )
                    .await,
                Ok(true)
            ) {
                tracing::warn!("Cannot record update notification");
            }
        }
    }
}

async fn manifest(http: &reqwest::Client, url: &str) -> Result<Manifest, String> {
    let mut response = http
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| DOWNLOAD)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| DOWNLOAD)? {
        if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(VERIFY.into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| VERIFY.into())
}

// Tauri wraps both minisign text documents in base64. The signed comment
// binds the package to the version displayed by the unsigned feed.
fn verify(bytes: &[u8], signature: &str, key: &str, version: &str) -> Result<(), String> {
    let decode = |text: &str| {
        STANDARD
            .decode(text.trim())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or(VERIFY)
    };
    let public = PublicKey::decode(&decode(key)?).map_err(|_| VERIFY)?;
    let signature = Signature::decode(&decode(signature)?).map_err(|_| VERIFY)?;
    public.verify(bytes, &signature, true).map_err(|_| VERIFY)?;
    let mut versions = signature
        .trusted_comment()
        .split('\t')
        .filter_map(|field| field.strip_prefix("version:"));
    if versions.next() != Some(version) || versions.next().is_some() {
        return Err(VERIFY.into());
    }
    Ok(())
}

async fn download(
    http: &reqwest::Client,
    artifact: &Artifact,
    version: &str,
    key: &'static str,
    release: stage::StagedRelease,
) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let mut response = http
        .get(&artifact.url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| DOWNLOAD)?;
    let (file, path) = tempfile::NamedTempFile::new()
        .map_err(|_| DOWNLOAD)?
        .into_parts();
    let mut output = tokio::fs::File::from_std(file);
    progress(DownloadEvent::Started {
        content_length: response.content_length(),
    })?;
    let mut received = 0;
    let mut total = 0u64;
    while let Some(chunk) = response.chunk().await.map_err(|_| DOWNLOAD)? {
        total += chunk.len() as u64;
        if total > 1024 * 1024 * 1024 {
            return Err(DOWNLOAD.into());
        }
        output.write_all(&chunk).await.map_err(|_| DOWNLOAD)?;
        received += chunk.len();
        if received >= 1024 * 1024 {
            progress(DownloadEvent::Progress {
                chunk_length: received,
            })?;
            received = 0;
        }
    }
    if received > 0 {
        progress(DownloadEvent::Progress {
            chunk_length: received,
        })?;
    }
    output.flush().await.map_err(|_| DOWNLOAD)?;
    drop(output);
    let signature = artifact.signature.clone();
    let version = version.to_owned();
    blocking(move || {
        let bytes = std::fs::read(&path).map_err(|_| DOWNLOAD)?;
        verify(&bytes, &signature, key, &version)?;
        stage::save(&stage::dir()?, &release, &bytes).map_err(|_| DOWNLOAD.into())
    })
    .await?;
    progress(DownloadEvent::Finished)
}
fn progress(payload: updates::DownloadEvent) -> Result<(), String> {
    const DOWNLOAD_EVENT: &str = "pap://download";
    let mut events = EVENTS.lock().map_err(|_| FAILED)?;
    if matches!(payload, updates::DownloadEvent::Started { .. }) {
        events.retain(|old| old.event != DOWNLOAD_EVENT);
    }
    events.push(Event::serialized(DOWNLOAD_EVENT, &payload)?);
    Ok(())
}

#[cfg(target_os = "linux")]
fn target() -> Option<String> {
    // Core groups standalone desktop DEBs and RPMs as DesktopApp. Resolve
    // their distinct feed targets from the owner of this exact executable.
    let path = std::env::current_exe().ok()?.canonicalize().ok()?;
    let executable = path.to_str()?;
    for (format, program, args) in [
        ("deb", "dpkg-query", &["-S", "--", executable][..]),
        (
            "rpm",
            "rpm",
            &["-qf", "--queryformat", "%{NAME}\n", "--", executable][..],
        ),
    ] {
        let Ok(output) = std::process::Command::new(program)
            .args(args)
            .env("LC_ALL", "C")
            .output()
        else {
            continue;
        };
        if output.status.success()
            && String::from_utf8_lossy(&output.stdout).lines().any(|line| {
                if format == "rpm" {
                    return line == "private-ai-proxy";
                }
                line.rsplit_once(": ").is_some_and(|(name, file)| {
                    file == executable && name.split(':').next() == Some("private-ai-proxy")
                })
            })
        {
            return Some(format!("linux-{}-{format}", std::env::consts::ARCH));
        }
    }
    None
}
#[cfg(not(target_os = "linux"))]
fn target() -> Option<String> {
    let platform = if cfg!(windows) { "windows" } else { "darwin" };
    Some(format!("{platform}-{}", std::env::consts::ARCH))
}

#[cfg(target_os = "linux")]
fn install(target: &str, bytes: &[u8], _restart: bool) -> Result<(), String> {
    fn elevated(program: &str, argument: &str, path: &std::path::Path) -> Result<(), String> {
        let status = std::process::Command::new("pkexec")
            .args([program, argument])
            .arg(path)
            .status()
            .map_err(|_| "Cannot start the system authorization dialog")?;
        status.success().then_some(()).ok_or_else(|| INSTALL.into())
    }
    let dir = tempfile::tempdir().map_err(|_| INSTALL)?;
    let (file, program, argument) = if target.ends_with("-rpm") {
        if let Some(key) = updates::prepare_rpm_signing_key(dir.path())? {
            elevated("rpm", "--import", &key)?;
        }
        ("update.rpm", "rpm", "-U")
    } else if target.ends_with("-deb") {
        ("update.deb", "dpkg", "-i")
    } else {
        return Err(VERIFY.into());
    };
    let path = dir.path().join(file);
    std::fs::write(&path, bytes).map_err(|_| INSTALL)?;
    elevated(program, argument, &path)
}

#[cfg(windows)]
fn install(_target: &str, bytes: &[u8], restart: bool) -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|_| INSTALL)?;
    let path = dir.path().join("update.exe");
    std::fs::write(&path, bytes).map_err(|_| INSTALL)?;
    let mut installer = std::process::Command::new(path);
    installer.args(["/P", "/UPDATE"]);
    if restart {
        installer.arg("/R");
    }
    installer.spawn().map_err(|_| INSTALL)?;
    // NSIS waits for this process to exit before replacing the app.
    let _ = dir.keep();
    Ok(())
}

#[cfg(target_os = "macos")]
fn installation() -> Result<nsh_updater::install::Installation, String> {
    let exe = std::env::current_exe().map_err(|_| INSTALL)?;
    let root = exe
        .ancestors()
        .nth(3)
        .filter(|root| root.extension().is_some_and(|ext| ext == "app"))
        .ok_or(INSTALL)?;
    nsh_updater::install::Installation::directory(root, &exe).ok_or_else(|| INSTALL.into())
}

#[cfg(target_os = "macos")]
fn install(_target: &str, bytes: &[u8], _restart: bool) -> Result<(), String> {
    let installation = installation()?;
    let mut archive = tempfile::NamedTempFile::new().map_err(|_| INSTALL)?;
    archive.write_all(bytes).map_err(|_| INSTALL)?;
    installation
        .install(archive.path())
        .map(|_| ())
        .map_err(|_| INSTALL.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use minisign::{KeyAlgorithm, KeyPair};

    #[test]
    fn restored_update_requires_matching_platform_channel_and_verified_package() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("updates");
        let keys = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
        let key = STANDARD.encode(keys.pk.to_box().unwrap().to_string());
        let package = b"verified installer";
        let signature = minisign::sign(
            Some(&keys.pk),
            &keys.sk,
            &package[..],
            Some("timestamp:123\tfile:update.deb\tversion:999.0.0"),
            None,
        )
        .unwrap();
        let release = stage::StagedRelease {
            channel: UpdateChannel::Stable,
            notified: true,
            release: json!({
                "version": "999.0.0",
                "platforms": { "linux-x86_64-deb": {
                    "signature": STANDARD.encode(signature.to_string()),
                    "url": "https://example.org/update.deb"
                }}
            }),
        };
        stage::save(&dir, &release, package).unwrap();
        let candidate = |channel, target| restore(&dir, channel, target, &key);
        let target = "linux-x86_64-deb";
        assert!(candidate(UpdateChannel::Stable, target).unwrap().notified);
        assert!(candidate(UpdateChannel::Beta, target).is_none());
        assert!(candidate(UpdateChannel::Stable, "windows-x86_64").is_none());
        stage::save(&dir, &release, b"modified").unwrap();
        assert!(candidate(UpdateChannel::Stable, target).is_none());
    }

    #[test]
    fn only_verified_bytes_for_the_announced_release_are_accepted() {
        let keys = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
        let key = STANDARD.encode(keys.pk.to_box().unwrap().to_string());
        let package = b"test installer";
        let sign = |comment: &str| {
            STANDARD.encode(
                minisign::sign(Some(&keys.pk), &keys.sk, &package[..], Some(comment), None)
                    .unwrap()
                    .to_string(),
            )
        };
        let signature = sign("timestamp:123\tfile:update.deb\tversion:1.2.3");
        verify(package, &signature, &key, "1.2.3").unwrap();
        assert!(verify(b"modified", &signature, &key, "1.2.3").is_err());
        assert!(verify(package, &signature, &key, "1.2.4").is_err());
        assert!(verify(package, &sign("timestamp:123"), &key, "1.2.3").is_err());
        assert!(verify(package, "", &key, "1.2.3").is_err());
    }
}
