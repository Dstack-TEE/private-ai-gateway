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

#[derive(Deserialize)]
struct Manifest {
    version: String,
    platforms: std::collections::HashMap<String, Artifact>,
}
#[derive(Deserialize)]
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
    file: Arc<tempfile::TempPath>,
}
pub(super) static PENDING: tokio::sync::Mutex<Option<Pending>> =
    tokio::sync::Mutex::const_new(None);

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
        *pending = None;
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
        *pending = None;
    }
    if name == "restart_to_update" {
        let version: String = field(&params, "version")?;
        let saved = pending
            .as_ref()
            .filter(|saved| saved.version == version)
            .ok_or("Check for updates before restarting")?
            .clone();
        blocking(move || {
            if target().as_deref() != Some(&saved.target) {
                return Err("The installation changed. Check for updates again.".into());
            }
            let bytes = std::fs::read(&*saved.file).map_err(|_| VERIFY)?;
            verify(&bytes, &saved.signature, KEY.ok_or(CONFIG)?, &saved.version)?;
            client.install_update(|| install(&saved.target, &bytes))
        })
        .await?;
        *pending = None;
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
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|_| DOWNLOAD)?;
        let url = updates::feed_url(feed, channel)?;
        let manifest = manifest(&http, url.as_str()).await?;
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
                let file = download(&http, artifact, &manifest.version, key).await?;
                *pending = Some(Pending {
                    version: manifest.version.clone(),
                    channel,
                    target,
                    signature: artifact.signature.clone(),
                    file: Arc::new(file),
                });
            }
            info.release_url = Some(updates::release_page(&manifest.version)?.into());
            info.version = Some(manifest.version);
        } else {
            *pending = None;
        }
    }
    Ok(json!(info))
}

async fn manifest(http: &reqwest::Client, url: &str) -> Result<Manifest, String> {
    let mut response = http
        .get(url)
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
) -> Result<tempfile::TempPath, String> {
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
    let path = blocking(move || {
        let bytes = std::fs::read(&path).map_err(|_| DOWNLOAD)?;
        verify(&bytes, &signature, key, &version)?;
        Ok(path)
    })
    .await?;
    progress(DownloadEvent::Finished)?;
    Ok(path)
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
fn install(target: &str, bytes: &[u8]) -> Result<(), String> {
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
fn install(_target: &str, bytes: &[u8]) -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|_| INSTALL)?;
    let path = dir.path().join("update.exe");
    std::fs::write(&path, bytes).map_err(|_| INSTALL)?;
    std::process::Command::new(path)
        .args(["/P", "/UPDATE", "/R"])
        .spawn()
        .map_err(|_| INSTALL)?;
    // NSIS waits for this process to exit before replacing the app.
    let _ = dir.keep();
    Ok(())
}

#[cfg(target_os = "macos")]
fn install(_target: &str, bytes: &[u8]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|_| INSTALL)?;
    let root = exe
        .ancestors()
        .nth(3)
        .filter(|root| root.extension().is_some_and(|ext| ext == "app"))
        .ok_or(INSTALL)?;
    let installation = nsh_updater::install::Installation::directory(root, &exe).ok_or(INSTALL)?;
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
    #[test]
    fn only_verified_bytes_for_the_announced_release_are_accepted() {
        let keys = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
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
