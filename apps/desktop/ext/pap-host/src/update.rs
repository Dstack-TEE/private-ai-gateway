use super::*;
use desktop_core::{
    config::UpdateChannel,
    protocol::Preference,
    updates::{self, UpdateInfo},
};

pub(super) static PENDING: tokio::sync::Mutex<Option<(String, nsh_updater::install::Staged)>> =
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
    if name == "restart_to_update" {
        let version: String = field(&params, "version")?;
        let (_, release) = pending
            .take_if(|(saved, _)| *saved == version)
            .ok_or("Check for updates before restarting")?;
        blocking(move || {
            client.install_update(|| {
                release
                    .finish()
                    .map(|_| ())
                    .map_err(|_| "Cannot install the verified release".into())
            })
        })
        .await?;
        return Ok(Value::Null);
    }
    let channel = ui_api::call(&client, rpc::Settings)
        .await?
        .update_channel
        .unwrap_or_else(|| updates::build_channel(BUILD_VERSION));
    let installation = blocking(|| Ok(updates::installation())).await?;
    let managed = installation.desktop_package_managed();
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
    if managed {
        if let Some(feed) = updates::RELEASE_FEED {
            let notice = updates::check(feed, channel, BUILD_VERSION, installation).await?;
            info.channel = notice.channel;
            info.version = notice.version;
            info.upgrade_commands = notice.commands;
            info.download_url = notice.download_url;
        }
    } else if let Some((package, config)) = blocking(move || configuration(channel)).await? {
        info.enabled = true;
        let http = reqwest::Client::builder()
            .https_only(true)
            .timeout(std::time::Duration::from_secs(300))
            .build()
            .map_err(|_| DOWNLOAD)?;
        let manifest = fetch(&http, &config.manifest_url()).await?;
        let signature = fetch(&http, &config.signature_url().ok_or(VERIFY)?).await?;
        let available = config
            .check(&manifest, Some(&signature), &nsh_updater::platform())
            .map_err(|_| VERIFY)?;
        if let Some(release) = available {
            let version = semver::Version::parse(&release.version).map_err(|_| VERIFY)?;
            if !updates::belongs_to_feed(&version, channel) {
                return Err(VERIFY.into());
            }
            info.release_url = Some(updates::release_page(&release.version)?.into());
            info.version = Some(release.version.clone());
            if !pending
                .as_ref()
                .is_some_and(|(saved, _)| saved == &release.version)
            {
                let staged = download(&http, package, &release).await?;
                *pending = Some((release.version, staged));
            }
        } else {
            *pending = None;
        }
    }
    Ok(json!(info))
}

const DOWNLOAD: &str = "Cannot download the update. Check your connection and retry.";
const VERIFY: &str = "The update could not be verified.";
const CONFIG: &str = "The update configuration is invalid.";
use nsh_updater::{
    install::{Installation, Staged},
    Config,
};

// The same package layout checked by nsh_updater::install::Installation::of.
fn configuration(channel: UpdateChannel) -> Result<Option<(Installation, Config)>, String> {
    let exe = std::env::current_exe().map_err(|_| CONFIG)?;
    let parent = exe.parent().ok_or(CONFIG)?;
    let resources = if cfg!(target_os = "macos") {
        parent.join("../Resources/nsh")
    } else {
        parent.join("nsh")
    };
    let bytes = match std::fs::read(resources.join("assets").join(nsh_updater::CONFIG_ASSET)) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(CONFIG.into()),
    };
    let mut config = Config::parse(&bytes).map_err(|_| CONFIG)?;
    let package = Installation::current(&config.id, &bytes).ok_or(CONFIG)?;
    if !package.can_install() || !config.has_source() {
        return Ok(None);
    }
    if config.public_key.is_none() || config.version != BUILD_VERSION {
        return Err(CONFIG.into());
    }
    let name = updates::channel_name(channel);
    if config.channels.contains_key(name) || channel == UpdateChannel::Beta {
        config = config
            .channel(name)
            .map_err(|_| "This update channel is unavailable")?;
    }
    package.remove_leftovers();
    Ok(Some((package, config)))
}

async fn fetch(http: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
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
    Ok(bytes)
}

async fn download(
    http: &reqwest::Client,
    package: Installation,
    release: &nsh_updater::Available,
) -> Result<Staged, String> {
    use tokio::io::AsyncWriteExt;
    use updates::DownloadEvent;
    let mut verify =
        nsh_updater::Download::new(release.sha256.as_deref().ok_or(VERIFY)?, release.size);
    let mut response = http
        .get(&release.url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| DOWNLOAD)?;
    let path = tempfile::NamedTempFile::new()
        .map_err(|_| DOWNLOAD)?
        .into_temp_path();
    let mut output = tokio::fs::File::create(&path).await.map_err(|_| DOWNLOAD)?;
    progress(DownloadEvent::Started {
        content_length: release.size.or(response.content_length()),
    })?;
    let mut received = 0;
    while let Some(chunk) = response.chunk().await.map_err(|_| DOWNLOAD)? {
        verify.update(&chunk).map_err(|_| VERIFY)?;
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
    verify.finish().map_err(|_| VERIFY)?;
    let staged = blocking(move || package.stage(&path).map_err(|_| VERIFY.into())).await?;
    progress(DownloadEvent::Finished)?;
    Ok(staged)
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
