//! Release channel policy shared by the in-app updater and notify-only installs.
//!
//! The desktop DMG, NSIS, DEB, and RPM installs download and verify signed
//! packages through the Tauri updater. Every other installation belongs to a
//! package manager or was installed by hand, so it only learns that a newer
//! release exists and shows the exact steps that install it.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    config::{self, UpdateChannel},
    distribution,
};

mod node;
use node::NodeInstallation;

const PACKAGE_NAME: &str = "private-ai-proxy";
const HOMEBREW_FORMULA: &str = "dstack-tee/private-ai/private-ai-proxy";

/// The channel feed configured for release builds; development builds have none.
pub const RELEASE_FEED: Option<&str> = option_env!("TAURI_UPDATER_ENDPOINT");

const INVALID_FEED: &str = "Updates are not configured correctly for this build";

const ARCH_KEYRING: &str = "/usr/share/keyrings/private-ai-proxy-archive-keyring.gpg";
const RPM_SIGNING_KEY_URL: &str = "https://github.com/Dstack-TEE/private-ai-gateway/raw/main/apps/desktop/packaging/linux-signing-key.asc";
const RELEASE_SIGNING_FINGERPRINT: &str = "18579A1441C5278FB2B1A943060C5C651FC46140";
const RPM_SIGNING_KEY_FILE: &str = "/usr/share/keyrings/private-ai-proxy-archive-keyring.asc";
const RPM_KEY_SCRIPT: &str = include_str!("updates/rpm-key.sh");
const VERIFY_RELEASE_SH: &str = include_str!("updates/verified-release.sh");
const VERIFY_RELEASE_PS1: &str = include_str!("updates/verified-release.ps1");
const POSIX_INSTALLER: &str = "install-private-ai-proxy.sh";
const WINDOWS_INSTALLER: &str = "install-private-ai-proxy.ps1";

fn rpm_key_command<'a>(mode: &'a str, argument: &'a str) -> [&'a str; 9] {
    [
        "sh",
        "-c",
        RPM_KEY_SCRIPT,
        "pap-rpm-key",
        RELEASE_SIGNING_FINGERPRINT,
        RPM_SIGNING_KEY_FILE,
        RPM_SIGNING_KEY_URL,
        mode,
        argument,
    ]
}

/// Resolve a local RPM certificate, downloading and checking it if needed.
/// A missing result means the certificate is already in the RPM keyring.
#[cfg(target_os = "linux")]
pub fn prepare_rpm_signing_key(scratch: &Path) -> Result<Option<std::path::PathBuf>, String> {
    let scratch = scratch
        .to_str()
        .ok_or("The update directory is not UTF-8")?;
    let [program, arguments @ ..] = rpm_key_command("prepare", scratch);
    let output = std::process::Command::new(program)
        .args(arguments)
        .output()
        .map_err(|_| "Could not check the Private AI Proxy RPM signing key.")?;
    if !output.status.success() {
        return Err("Could not download or verify the Private AI Proxy RPM signing key.".into());
    }
    let path = String::from_utf8(output.stdout)
        .map_err(|_| "Could not read the Private AI Proxy RPM signing key path.")?;
    Ok((!path.is_empty()).then(|| path.into()))
}

pub fn channel_name(channel: UpdateChannel) -> &'static str {
    match channel {
        UpdateChannel::Beta => "beta",
        UpdateChannel::Stable => "stable",
    }
}

/// Whether a release version may be published in `feed`. Stable releases are
/// also published to the beta feed, so beta users receive them too.
pub fn belongs_to_feed(version: &semver::Version, feed: UpdateChannel) -> bool {
    version.pre.is_empty()
        || feed == UpdateChannel::Beta && version.pre.as_str().starts_with("beta.")
}

/// Whether `release`, announced by `feed`, updates `current`: a newer release
/// of the feed, never a reinstall or a downgrade (after switching from beta to
/// stable, the stable feed may still announce an older release).
pub fn offers_update(
    current: &semver::Version,
    release: &semver::Version,
    feed: UpdateChannel,
) -> bool {
    release > current && belongs_to_feed(release, feed)
}

/// The channel of the running build, used until one is saved.
pub fn build_channel(current_version: &str) -> UpdateChannel {
    if semver::Version::parse(current_version).is_ok_and(|version| !version.pre.is_empty()) {
        UpdateChannel::Beta
    } else {
        UpdateChannel::Stable
    }
}

/// The saved channel as `config.toml` holds it, for processes that may run
/// without the backend (the CLI). The desktop app asks the backend instead.
pub fn selected_channel(current_version: &str) -> UpdateChannel {
    let default = build_channel(current_version);
    match config::load() {
        Ok(saved) => saved.update_channel.unwrap_or(default),
        Err(error) => {
            tracing::warn!("Could not read the update channel; using the build channel: {error}");
            default
        }
    }
}

/// Splits `https://github.com/<repo>/releases/download/desktop-updates-<channel>/latest.json`
/// into the release download root and validates the configured channel feed.
fn release_root(configured: &str) -> Result<url::Url, String> {
    let mut root = url::Url::parse(configured).map_err(|_| INVALID_FEED)?;
    let path = root.path().to_owned();
    let marker = path.rfind("/desktop-updates-").ok_or(INVALID_FEED)?;
    let feed = &path[marker + 1..];
    if feed != "desktop-updates-beta/latest.json" && feed != "desktop-updates-stable/latest.json" {
        return Err(INVALID_FEED.into());
    }
    root.set_path(&path[..=marker]);
    Ok(root)
}

/// The static update manifest of `feed` derived from the configured feed.
pub fn feed_url(configured: &str, feed: UpdateChannel) -> Result<url::Url, String> {
    release_root(configured)?
        .join(&format!(
            "desktop-updates-{}/latest.json",
            channel_name(feed)
        ))
        .map_err(|_| INVALID_FEED.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub enum Installation {
    /// Desktop app that installs signed updates in-app.
    DesktopApp,
    /// Desktop app owned by pacman.
    DesktopPacman,
    /// Desktop app configured to update through its Linux repository.
    DesktopLinuxRepo,
    /// Desktop app managed by the Arch User Repository.
    DesktopAur,
    /// CLI-only native packages.
    Deb,
    Rpm,
    Pacman,
    /// CLI-only package configured to update through its Linux repository.
    LinuxRepo,
    Aur,
    /// CLI installed by the official install script.
    InstallScript,
    WindowsInstallScript,
    /// A native package from a release that did not record its package manager.
    SystemPackage,
    Homebrew,
    Npm,
    Pnpm,
    Bun,
    Yarn,
    Winget,
    Portable,
}

impl Installation {
    pub fn winget_update(self) -> Option<UpdateNotice> {
        if self != Self::Winget {
            return None;
        }
        Some(UpdateNotice {
            installation: self,
            channel: UpdateChannel::Stable,
            current_version: crate::protocol::BUILD_VERSION.into(),
            version: None,
            commands: vec![winget_upgrade()],
            package_url: None,
            download_url: None,
        })
    }
    pub fn delegates_updates(self) -> bool {
        matches!(
            self,
            Self::Homebrew
                | Self::Npm
                | Self::Pnpm
                | Self::Bun
                | Self::Yarn
                | Self::WindowsInstallScript
        )
    }
    pub fn aur_package_url(self) -> Option<String> {
        self.aur_package()
            .map(|name| format!("https://aur.archlinux.org/packages/{name}"))
    }

    pub fn aur_package(self) -> Option<&'static str> {
        match self {
            Self::DesktopAur => Some("private-ai-proxy-bin"),
            Self::Aur => Some("private-ai-proxy-cli-bin"),
            _ => None,
        }
    }

    pub fn desktop_package_managed(self) -> bool {
        matches!(
            self,
            Self::DesktopPacman | Self::DesktopLinuxRepo | Self::DesktopAur
        )
    }

    pub fn linux_repo_managed(self) -> bool {
        matches!(self, Self::LinuxRepo | Self::DesktopLinuxRepo)
    }
}

async fn tool_output(program: &str, arguments: &[&str]) -> Option<String> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    let path = std::env::var_os("PATH")?;
    // Ignore relative entries and resolve an absolute launcher before
    // spawning it. In particular, cmd must never search the project directory.
    let search: Vec<_> = std::env::split_paths(&path)
        .filter(|entry| entry.is_absolute())
        .collect();
    let executable = tool_on_path(&search, program, cfg!(windows))?;
    let directory = tempfile::tempdir().ok()?;
    let mut child = tokio::process::Command::new(executable)
        .args(arguments)
        .current_dir(directory.path())
        .env("PATH", std::env::join_paths(search).ok()?)
        .env("NoDefaultCurrentDirectoryInExePath", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?.take(1024 * 1024);
    let mut output = Vec::new();
    tokio::time::timeout(Duration::from_secs(2), async {
        stdout.read_to_end(&mut output).await.ok()?;
        drop(stdout);
        child.wait().await.ok()?.success().then_some(())?;
        String::from_utf8(output)
            .ok()
            .map(|output| output.trim().to_owned())
    })
    .await
    .ok()?
}

fn tool_on_path(path: &[PathBuf], program: &str, windows: bool) -> Option<PathBuf> {
    let extensions: &[&str] = if windows {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    path.iter()
        .filter(|directory| directory.is_absolute())
        .find_map(|directory| {
            extensions
                .iter()
                .map(|ext| directory.join(format!("{program}{ext}")))
                .find(|executable| executable.is_file())
        })
}

fn homebrew_owns(executable: &Path, files: &str) -> bool {
    files.lines().any(|file| {
        Path::new(file).is_absolute() && fs::canonicalize(file).is_ok_and(|path| path == executable)
    })
}

struct InstallReceipt {
    installation: Installation,
    install_dir: PathBuf,
}

impl InstallReceipt {
    fn read(directory: &Path) -> Option<Self> {
        let receipt = fs::read_to_string(directory.join(".private-ai-proxy-receipt")).ok()?;
        let mut fields = receipt.splitn(3, '\n');
        let method = fields.next()?;
        let version = fields.next()?;
        semver::Version::parse(version).ok()?;
        let root = Path::new(fields.next()?);
        if !root.is_absolute() {
            return None;
        }
        let install_dir = fs::canonicalize(root).ok()?;
        let installation = match method {
            "unix-script"
                if fs::canonicalize(install_dir.join("versions").join(version))
                    .is_ok_and(|path| path == directory) =>
            {
                Installation::InstallScript
            }
            "windows-script" if install_dir == directory => Installation::WindowsInstallScript,
            _ => return None,
        };
        Some(Self {
            installation,
            install_dir,
        })
    }
}

fn recorded_installation(directory: &Path) -> Option<Installation> {
    let receipt = InstallReceipt::read(directory).map(|receipt| receipt.installation);
    if cfg!(windows) {
        // The original Windows installer already recorded ownership, including
        // for a custom installation directory.
        receipt
            .filter(|method| *method == Installation::WindowsInstallScript)
            .or_else(|| {
                fs::read_to_string(directory.join(".private-ai-proxy-install"))
                    .is_ok_and(|marker| marker.trim() == "windows-script")
                    .then_some(Installation::WindowsInstallScript)
            })
    } else {
        receipt.filter(|method| *method == Installation::InstallScript)
    }
}

fn ownership_query(program: &str, args: &[&str]) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    let path: Vec<_> = std::env::split_paths(&path).collect();
    let executable = tool_on_path(&path, program, false)?;
    let output = std::process::Command::new(executable)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(())?;
    String::from_utf8(output.stdout).ok()
}

#[derive(Clone, Copy)]
struct NativeOwner {
    manager: Installation,
    desktop: bool,
}

impl NativeOwner {
    fn current() -> Option<Self> {
        static OWNER: std::sync::OnceLock<Option<NativeOwner>> = std::sync::OnceLock::new();
        *OWNER.get_or_init(|| {
            if !cfg!(target_os = "linux") {
                return None;
            }
            let executable = std::env::current_exe().and_then(fs::canonicalize).ok()?;
            Self::query(executable.to_str()?)
        })
    }

    fn query(executable: &str) -> Option<Self> {
        for (manager, program, args) in [
            (
                Installation::Deb,
                "dpkg-query",
                &["-S", "--", executable][..],
            ),
            (
                Installation::Rpm,
                "rpm",
                &["-qf", "--queryformat", "%{NAME}\n", "--", executable][..],
            ),
            (
                Installation::Pacman,
                "pacman",
                &["-Qoq", "--", executable][..],
            ),
        ] {
            let Some(output) = ownership_query(program, args) else {
                continue;
            };
            for line in output.lines() {
                let package = if manager == Installation::Deb {
                    let Some((owner, path)) = line.rsplit_once(": ") else {
                        continue;
                    };
                    if path != executable {
                        continue;
                    }
                    owner.split(':').next().unwrap_or(owner)
                } else {
                    line.trim()
                };
                let (manager, desktop) = match package {
                    PACKAGE_NAME => (manager, true),
                    "private-ai-proxy-cli" => (manager, false),
                    "private-ai-proxy-bin" if manager == Installation::Pacman => {
                        (Installation::Aur, true)
                    }
                    "private-ai-proxy-cli-bin" if manager == Installation::Pacman => {
                        (Installation::Aur, false)
                    }
                    _ => continue,
                };
                return Some(Self { manager, desktop });
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinuxRepository {
    Apt,
    Dnf,
    Zypper,
}

impl LinuxRepository {
    fn apt_channel(targets: &str) -> Option<UpdateChannel> {
        let has_target = |suite| {
            let prefix = format!("https://pkg.redpill.ai/apt/dists/{suite}/main/binary-");
            targets.lines().any(|line| line.starts_with(&prefix))
        };
        if has_target("beta") {
            Some(UpdateChannel::Beta)
        } else {
            has_target("stable").then_some(UpdateChannel::Stable)
        }
    }

    fn rpm_channel<'a>(repo_ids: impl Iterator<Item = &'a str>) -> Option<UpdateChannel> {
        let mut channel = None;
        for id in repo_ids {
            match id {
                "private-ai-proxy-beta" => return Some(UpdateChannel::Beta),
                PACKAGE_NAME => channel = Some(UpdateChannel::Stable),
                _ => {}
            }
        }
        channel
    }

    fn rpm_repository() -> Option<(Self, UpdateChannel)> {
        let dnf = ownership_query("dnf", &["-q", "--cacheonly", "repolist", "--enabled"]).and_then(
            |repos| {
                Self::rpm_channel(
                    repos
                        .lines()
                        .filter_map(|line| line.split_whitespace().next()),
                )
            },
        );
        if let Some(channel) = dnf {
            return Some((Self::Dnf, channel));
        }
        let repos = ownership_query(
            "zypper",
            &[
                "--non-interactive",
                "--no-refresh",
                "--terse",
                "repos",
                "--show-enabled-only",
            ],
        )?;
        let aliases = repos
            .lines()
            .filter_map(|line| line.split('|').nth(1).map(str::trim));
        Some((Self::Zypper, Self::rpm_channel(aliases)?))
    }

    fn upgrade(self, installation: Installation) -> String {
        let package = if installation == Installation::DesktopLinuxRepo {
            PACKAGE_NAME.to_owned()
        } else {
            format!("{PACKAGE_NAME}-cli")
        };
        match self {
            Self::Apt => format!("sudo apt update && sudo apt install --only-upgrade {package}"),
            Self::Dnf => format!("sudo dnf upgrade --refresh {package}"),
            Self::Zypper => format!("sudo zypper refresh && sudo zypper update {package}"),
        }
    }
}

/// The active repository and suite are controlled by the package manager.
fn linux_repository() -> Option<(LinuxRepository, UpdateChannel)> {
    match NativeOwner::current()?.manager {
        Installation::Deb => {
            let targets = ownership_query(
                "apt-get",
                &[
                    "indextargets",
                    "--no-release-info",
                    "--format",
                    "$(URI)",
                    "Created-By: Packages",
                ],
            )?;
            Some((
                LinuxRepository::Apt,
                LinuxRepository::apt_channel(&targets)?,
            ))
        }
        Installation::Rpm => LinuxRepository::rpm_repository(),
        _ => None,
    }
}

/// The command to show to a user whose configured repository owns upgrades.
pub fn linux_repo_update(installation: Installation) -> Option<UpdateNotice> {
    if !installation.linux_repo_managed() {
        return None;
    }
    let (manager, channel) = linux_repository()?;
    Some(UpdateNotice {
        installation,
        channel,
        current_version: crate::protocol::BUILD_VERSION.into(),
        version: None,
        commands: vec![manager.upgrade(installation)],
        package_url: None,
        download_url: None,
    })
}

// Uses the same publisher and product name as the manifests in package-winget.mjs.
fn winget_cli_identifier() -> String {
    let compact = |name: &str| {
        name.chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
    };
    format!(
        "{}.{}.CLI",
        compact(crate::brand::ORGANIZATION_NAME),
        compact(crate::brand::PRODUCT_NAME)
    )
}

fn winget_upgrade() -> String {
    format!("winget upgrade --id {} --exact", winget_cli_identifier())
}

fn winget_package_directory(directory: &Path) -> bool {
    // WinGet's portable ZIP installer extracts the archive to a directory
    // named <PackageIdentifier>_<SourceIdentifier>. The ZIP adds one level.
    let Some(product_code) = directory
        .parent()
        .and_then(Path::file_name)
        .and_then(OsStr::to_str)
    else {
        return false;
    };
    let Some((identifier, source)) = product_code.split_once('_') else {
        return false;
    };
    !source.is_empty() && identifier.eq_ignore_ascii_case(&winget_cli_identifier())
}

/// Classifies the installation that owns the running executable.
pub fn installation() -> Installation {
    let Some(executable) = std::env::current_exe().and_then(std::fs::canonicalize).ok() else {
        return Installation::Portable;
    };
    let directory = executable.parent().unwrap_or(Path::new(""));
    if let Some(installation) = recorded_installation(directory) {
        return installation;
    }
    if let Some(owner) = NativeOwner::current() {
        return match (owner.manager, owner.desktop) {
            (Installation::Pacman, true) => Installation::DesktopPacman,
            (Installation::Aur, true) => Installation::DesktopAur,
            (_, true) if linux_repository().is_some() => Installation::DesktopLinuxRepo,
            (_, true) => Installation::DesktopApp,
            (Installation::Deb | Installation::Rpm, false) if linux_repository().is_some() => {
                Installation::LinuxRepo
            }
            (manager, false) => manager,
        };
    }
    if directory
        .join(format!(
            "private-ai-proxy-desktop{}",
            std::env::consts::EXE_SUFFIX
        ))
        .is_file()
    {
        return Installation::DesktopApp;
    }
    if cfg!(windows) && winget_package_directory(directory) {
        return Installation::Winget;
    }
    if node::wrapper_directory(
        &executable,
        std::env::var_os("PAP_NODE_PACKAGE_ROOT").as_deref(),
    )
    .is_some()
    {
        return Installation::Npm;
    }
    Installation::Portable
}

async fn update_owner(
    installation: Installation,
) -> (Installation, Option<&'static NodeInstallation>) {
    if installation == Installation::Npm {
        let node = NodeInstallation::current().await;
        return (node.map_or(installation, |node| node.manager), node);
    }
    if installation == Installation::Portable && cfg!(any(target_os = "macos", target_os = "linux"))
    {
        static HOMEBREW: tokio::sync::OnceCell<bool> = tokio::sync::OnceCell::const_new();
        let owned = HOMEBREW
            .get_or_init(|| async {
                let Ok(executable) = std::env::current_exe().and_then(fs::canonicalize) else {
                    return false;
                };
                tool_output(
                    "brew",
                    &["list", "--verbose", "--formula", HOMEBREW_FORMULA],
                )
                .await
                .is_some_and(|files| homebrew_owns(&executable, &files))
            })
            .await;
        if *owned {
            return (Installation::Homebrew, None);
        }
    }
    (installation, None)
}

struct ScriptInstallation {
    install_dir: PathBuf,
    command: Option<PathBuf>,
}

impl ScriptInstallation {
    fn current() -> Option<Self> {
        let executable = fs::canonicalize(std::env::current_exe().ok()?).ok()?;
        Self::discover(&executable, std::env::var_os("PATH").as_deref())
    }

    fn discover(executable: &Path, path: Option<&OsStr>) -> Option<Self> {
        let version_dir = executable.parent()?;
        let receipt = InstallReceipt::read(version_dir)?;
        if receipt.installation != Installation::InstallScript {
            return None;
        }
        let install_dir = receipt.install_dir;
        let command = path.and_then(|path| {
            std::env::split_paths(path)
                .filter(|directory| directory.is_absolute())
                .flat_map(|directory| {
                    distribution::commands().map(move |name| directory.join(name))
                })
                .find(|command| {
                    fs::read_link(command).is_ok_and(|target| {
                        target.is_absolute()
                            && target.file_name() == Some(OsStr::new("private-ai-proxy"))
                            && target.parent().and_then(Path::file_name) == version_dir.file_name()
                            && target.parent().is_some_and(|parent| {
                                fs::canonicalize(parent).is_ok_and(|path| path == version_dir)
                            })
                    })
                })
        });
        Some(Self {
            install_dir,
            command,
        })
    }
}

#[derive(Clone, Debug, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct UpdateNotice {
    pub installation: Installation,
    pub channel: UpdateChannel,
    pub current_version: String,
    /// A newer release in the selected channel.
    pub version: Option<String>,
    /// Shell steps that install `version`, when the installation has them.
    pub commands: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub package_url: Option<String>,
    /// Portable archive to extract into a fresh directory.
    pub download_url: Option<String>,
}

/// The desktop app's update check result for the renderer.
#[derive(Clone, Debug, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub enabled: bool,
    pub system_managed: bool,
    pub package_manager_channel: bool,
    /// A package page for update instructions from its owning repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub package_url: Option<String>,
    pub current_version: String,
    pub channel: UpdateChannel,
    pub version: Option<String>,
    /// Steps that install `version` when a package manager or the user owns
    /// the installation.
    pub upgrade_commands: Vec<String>,
    /// Portable archive to extract into a fresh directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub download_url: Option<String>,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
}

/// Checks the release feed of `channel` without downloading a package.
pub async fn check(
    configured: &str,
    channel: UpdateChannel,
    current_version: &str,
    installation: Installation,
) -> Result<UpdateNotice, String> {
    let channel = if installation.aur_package().is_some() || installation == Installation::Winget {
        UpdateChannel::Stable
    } else {
        channel
    };
    let repository = installation
        .linux_repo_managed()
        .then(linux_repository)
        .flatten();
    let channel = repository.map_or(channel, |(_, channel)| channel);
    let current = semver::Version::parse(current_version)
        .map_err(|_| "The installed version is invalid".to_string())?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "Could not check for updates")?;
    let published = published_version(&client, feed_url(configured, channel)?, channel).await?;
    let latest = offers_update(&current, &published, channel).then_some(published);
    let (installation, node) = if latest.is_some() {
        update_owner(installation).await
    } else {
        (installation, None)
    };
    let script = (installation == Installation::InstallScript && latest.is_some())
        .then(ScriptInstallation::current)
        .flatten();
    let (commands, download_url) = match (&latest, repository) {
        (Some(_), Some((manager, _))) => (vec![manager.upgrade(installation)], None),
        (Some(version), None) => upgrade_steps(
            installation,
            release_root(configured)?.as_str(),
            &version.to_string(),
            std::env::consts::ARCH,
            script.as_ref(),
            node,
        )?,
        (None, _) => (Vec::new(), None),
    };
    Ok(UpdateNotice {
        installation,
        channel,
        current_version: current_version.into(),
        version: latest.map(|version| version.to_string()),
        commands,
        package_url: installation.aur_package_url(),
        download_url,
    })
}

/// The version a feed announces.
async fn published_version(
    client: &reqwest::Client,
    url: url::Url,
    feed: UpdateChannel,
) -> Result<semver::Version, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|_| "Could not check for updates. Try again later.")?;
    if !response.status().is_success() {
        return Err("Could not check for updates. Try again later.".into());
    }
    let manifest: Manifest = response
        .json()
        .await
        .map_err(|_| "The update feed is invalid")?;
    let version =
        semver::Version::parse(&manifest.version).map_err(|_| "The update feed is invalid")?;
    if !belongs_to_feed(&version, feed) {
        return Err("The update does not match the selected channel".into());
    }
    Ok(version)
}

/// Checks the release feeds for the running executable's installation.
pub async fn check_installation() -> Result<UpdateNotice, String> {
    let configured = RELEASE_FEED.ok_or("Update checks are unavailable in this build")?;
    let version = crate::protocol::BUILD_VERSION;
    let (channel, installation) =
        tokio::task::spawn_blocking(move || (selected_channel(version), installation()))
            .await
            .map_err(|_| "Could not check for updates")?;
    check(configured, channel, version, installation).await
}

/// One step from its words, quoted as a POSIX shell would read them.
pub fn step(words: &[&str]) -> Result<String, String> {
    shlex::try_join(words.iter().copied()).map_err(|_| "Cannot write the upgrade command".into())
}

/// The first of the steps shown for a manual upgrade. It ends protection and
/// restores connected agents, as stopping by hand should.
pub const STOP_STEP: &str = "private-ai-proxy --yes service stop";

/// The command to restart through and the installer steps to run while the
/// caller holds the update locks and the backend is stopped.
pub fn install_script_update(version: &str) -> Result<(PathBuf, Vec<String>), String> {
    let configured = RELEASE_FEED.ok_or("Update checks are unavailable in this build")?;
    let release = ReleaseAssets::new(release_root(configured)?.as_str(), version)?;
    script_update(&release, ScriptInstallation::current().as_ref())
}

struct ReleaseAssets {
    url: url::Url,
    key_url: url::Url,
    version: semver::Version,
}

impl ReleaseAssets {
    fn new(root: &str, version: &str) -> Result<Self, String> {
        let version =
            semver::Version::parse(version).map_err(|_| "The update version is invalid")?;
        let tag = format!("desktop-v{version}");
        let url = crate::endpoint(root, &[&tag])?;
        let key_root = url::Url::parse(root)
            .and_then(|root| root.join("../../raw/"))
            .map_err(|_| INVALID_FEED)?;
        let key_url = crate::endpoint(
            key_root.as_str(),
            &[
                &tag,
                "apps",
                "desktop",
                "packaging",
                "linux-signing-key.asc",
            ],
        )?;
        Ok(Self {
            url,
            key_url,
            version,
        })
    }

    fn asset(&self, name: &str) -> Result<String, String> {
        Ok(crate::endpoint(self.url.as_str(), &[name])?.into())
    }

    fn verified_step(&self, name: &str, command: &[&str]) -> Result<String, String> {
        let mut words = vec![
            "sh",
            "-c",
            VERIFY_RELEASE_SH,
            "pap-verified-update",
            self.url.as_str(),
            self.key_url.as_str(),
            RELEASE_SIGNING_FINGERPRINT,
            name,
        ];
        words.extend_from_slice(command);
        step(&words)
    }
}

fn script_update(
    release: &ReleaseAssets,
    script: Option<&ScriptInstallation>,
) -> Result<(PathBuf, Vec<String>), String> {
    if let Some(script) = script {
        if let Some(command) = &script.command {
            return Ok((command.clone(), script_steps(release, Some(script), true)?));
        }
    }
    let manual = script_steps(release, script, false)?;
    Err(format!(
        "Cannot find a managed Private AI Proxy command link on PATH. Run these commands with the original install and bin directories:\n  {}",
        manual.join("\n  ")
    ))
}

fn script_steps(
    release: &ReleaseAssets,
    script: Option<&ScriptInstallation>,
    backend_stopped: bool,
) -> Result<Vec<String>, String> {
    let version = release.version.to_string();
    let channel = channel_name(build_channel(&version));
    let install_dir = script.map_or(Path::new("/path/to/original/install"), |script| {
        &script.install_dir
    });
    let bin_dir = script
        .and_then(|script| script.command.as_deref())
        .and_then(Path::parent)
        .unwrap_or(Path::new("/path/to/original/bin"));
    let mut install = vec![
        "sh",
        POSIX_INSTALLER,
        "--channel",
        channel,
        "--version",
        &version,
        "--verified-checksums",
        "SHA256SUMS",
        "--install-dir",
        install_dir
            .to_str()
            .ok_or("The install directory is not UTF-8")?,
        "--bin-dir",
        bin_dir.to_str().ok_or("The bin directory is not UTF-8")?,
    ];
    if backend_stopped {
        install.push("--skip-service-stop");
    }
    Ok(vec![release.verified_step(POSIX_INSTALLER, &install)?])
}

fn powershell_argument(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn node_steps(node: &NodeInstallation, spec: &str, windows: bool) -> Result<Vec<String>, String> {
    let Some(words) = node.words(spec) else {
        return Ok(Vec::new());
    };
    if windows {
        return Ok(vec![
            STOP_STEP.into(),
            format!(
                "{} {}",
                words[0],
                words[1..]
                    .iter()
                    .map(|word| powershell_argument(word))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
        ]);
    }
    Ok(vec![step(&words)?])
}

pub(super) fn without_windows_verbatim_prefix(value: &str) -> std::borrow::Cow<'_, str> {
    if let Some(network_path) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{network_path}").into()
    } else {
        value.strip_prefix(r"\\?\").unwrap_or(value).into()
    }
}

fn windows_install_command(directory: &Path, release: &ReleaseAssets) -> Result<String, String> {
    let version = release.version.to_string();
    let directory = directory
        .to_str()
        .ok_or("The install directory is not UTF-8")?;
    let directory = without_windows_verbatim_prefix(directory);
    Ok(format!(
        "$release = {}; $keyUrl = {}; $fingerprint = '{}'; $asset = '{}'; $channel = '{}'; $version = '{}'; $installDir = {}; & {{\n{VERIFY_RELEASE_PS1}}}",
        powershell_argument(release.url.as_str()),
        powershell_argument(release.key_url.as_str()),
        RELEASE_SIGNING_FINGERPRINT,
        WINDOWS_INSTALLER,
        channel_name(build_channel(&version)),
        version,
        powershell_argument(&directory),
    ))
}

/// Runs upgrade `steps` in order, in a scratch directory for what they
/// download, and stops at the first that fails. Each step and its output go
/// to stderr, leaving stdout to the caller's own result.
pub fn run(steps: &[String]) -> Result<(), String> {
    let directory = tempfile::tempdir()
        .map_err(|error| format!("Cannot create a download directory: {error}"))?;
    for step in steps {
        let words = shlex::split(step).ok_or("The upgrade command is invalid")?;
        let (program, arguments) = words
            .split_first()
            .ok_or("The upgrade command is invalid")?;
        eprintln!("$ {step}");
        let status = std::process::Command::new(program)
            .args(arguments)
            .current_dir(directory.path())
            .stdout(std::io::stderr())
            .status()
            .map_err(|error| format!("Cannot run `{step}`: {error}"))?;
        if !status.success() {
            return Err(format!("`{step}` failed"));
        }
    }
    Ok(())
}

/// Upgrade steps for the release root compiled into this build and the
/// version announced by its feed.
fn upgrade_steps(
    installation: Installation,
    root: &str,
    version: &str,
    architecture: &str,
    script: Option<&ScriptInstallation>,
    node: Option<&NodeInstallation>,
) -> Result<(Vec<String>, Option<String>), String> {
    let platform = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let arch = match architecture {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        _ => return Ok((Vec::new(), None)),
    };
    // Mirrors artifactName() in scripts/release-artifacts.mjs.
    let name = |cli: bool, suffix: &str| {
        let kind = if cli { "-cli" } else { "" };
        format!("private-ai-proxy{kind}-{version}-{platform}-{arch}{suffix}")
    };
    let release = ReleaseAssets::new(root, version)?;
    let asset = |name: &str| release.asset(name);
    let command = step;
    let stop = STOP_STEP.to_string();
    Ok(match installation {
        Installation::DesktopApp
        | Installation::SystemPackage
        | Installation::DesktopLinuxRepo
        | Installation::LinuxRepo
        | Installation::DesktopAur
        | Installation::Aur => (Vec::new(), None),
        Installation::DesktopPacman | Installation::Pacman => {
            let file = name(installation == Installation::Pacman, ".pkg.tar.zst");
            let signature = format!("{file}.sig");
            // pacman checks an adjacent .sig against its own keyring. Give the
            // download a different name so gpgv can verify it with our keyring.
            let detached = format!("{signature}.download");
            (
                vec![
                    stop,
                    command(&["curl", "-fLO", &asset(&file)?])?,
                    command(&["curl", "-fL", "-o", &detached, &asset(&signature)?])?,
                    // Keep verification and installation in one step so copied
                    // commands also refuse to install when verification fails.
                    command(&[
                        "sh",
                        "-c",
                        r#"gpgv --keyring "$1" "$2" "$3" && sudo pacman -U "$3""#,
                        "pap-arch-update",
                        ARCH_KEYRING,
                        &detached,
                        &format!("./{file}"),
                    ])?,
                ],
                None,
            )
        }
        Installation::Rpm => {
            let package = asset(&name(true, ".rpm"))?;
            (
                vec![stop, command(&rpm_key_command("install", &package))?],
                None,
            )
        }
        Installation::Deb => {
            let file = name(true, ".deb");
            (
                vec![
                    stop,
                    release
                        .verified_step(&file, &["sudo", "apt", "install", &format!("./{file}")])?,
                ],
                None,
            )
        }
        Installation::Winget => (vec![winget_upgrade()], None),
        Installation::Homebrew => (vec![format!("brew upgrade {HOMEBREW_FORMULA}")], None),
        Installation::Npm | Installation::Pnpm | Installation::Bun | Installation::Yarn => {
            let spec = format!("{PACKAGE_NAME}@{version}");
            (
                node.map(|node| node_steps(node, &spec, cfg!(windows)))
                    .transpose()?
                    .unwrap_or_default(),
                None,
            )
        }
        Installation::WindowsInstallScript => {
            let executable = std::env::current_exe()
                .and_then(fs::canonicalize)
                .map_err(|_| "Cannot locate the installed CLI")?;
            let directory = executable
                .parent()
                .ok_or("Cannot locate the installation directory")?;
            (vec![windows_install_command(directory, &release)?], None)
        }
        Installation::InstallScript => (script_steps(&release, script, false)?, None),
        Installation::Portable => (
            Vec::new(),
            Some(asset(&name(
                true,
                if cfg!(windows) { ".zip" } else { ".tar.gz" },
            ))?),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str =
        "https://example.test/o/r/releases/download/desktop-updates-beta/latest.json";

    #[test]
    fn windows_tool_search_uses_only_absolute_path_entries() {
        let trusted = tempfile::tempdir().unwrap();
        let launcher = trusted.path().join("npm.cmd");
        fs::write(&launcher, "").unwrap();
        let path = [PathBuf::from("."), trusted.path().to_owned()];
        assert_eq!(tool_on_path(&path, "npm", true), Some(launcher));
        assert_eq!(tool_on_path(&[PathBuf::from(".")], "npm", true), None);
    }

    #[test]
    fn homebrew_must_list_the_running_executable() {
        let temp = tempfile::tempdir().unwrap();
        let executable = temp.path().join("private-ai-proxy");
        fs::write(&executable, "").unwrap();
        let executable = executable.canonicalize().unwrap();
        assert!(!homebrew_owns(&executable, "/other/private-ai-proxy"));
        assert!(homebrew_owns(&executable, executable.to_str().unwrap()));
    }

    #[test]
    fn windows_script_uses_its_recorded_directory_and_quotes_it_in_powershell() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().canonicalize().unwrap();
        assert!(InstallReceipt::read(&directory).is_none());
        fs::write(
            directory.join(".private-ai-proxy-receipt"),
            format!("windows-script\n1.2.3-beta.1\n{}", directory.display()),
        )
        .unwrap();
        let receipt = InstallReceipt::read(&directory).unwrap();
        assert_eq!(receipt.installation, Installation::WindowsInstallScript);
        assert_eq!(receipt.install_dir, directory);
        let release =
            ReleaseAssets::new(release_root(FEED).unwrap().as_str(), "1.2.3-beta.1").unwrap();
        let command = windows_install_command(Path::new(r"\\?\C:\O'Brien PAP"), &release).unwrap();
        assert!(command.contains("desktop-v1.2.3-beta.1"));
        assert!(command.contains(r"$installDir = 'C:\O''Brien PAP'"));
        assert!(command.contains("-VerifiedChecksums $sums"));
    }

    #[test]
    fn linux_repo_channel_and_upgrade_command_follow_enabled_sources() {
        let stable = "https://pkg.redpill.ai/apt/dists/stable/main/binary-amd64/Packages";
        let beta = "https://pkg.redpill.ai/apt/dists/beta/main/binary-amd64/Packages";
        assert_eq!(LinuxRepository::apt_channel(""), None);
        assert_eq!(
            LinuxRepository::apt_channel(stable),
            Some(UpdateChannel::Stable)
        );
        assert_eq!(
            LinuxRepository::apt_channel(&format!("{stable}\n{beta}")),
            Some(UpdateChannel::Beta)
        );
        assert_eq!(
            LinuxRepository::Apt.upgrade(Installation::DesktopLinuxRepo),
            "sudo apt update && sudo apt install --only-upgrade private-ai-proxy"
        );
        assert_eq!(
            LinuxRepository::rpm_channel(["private-ai-proxy-testing", "fedora"].into_iter()),
            None
        );
        assert_eq!(
            LinuxRepository::rpm_channel([PACKAGE_NAME, "fedora"].into_iter()),
            Some(UpdateChannel::Stable)
        );
        assert_eq!(
            LinuxRepository::rpm_channel([PACKAGE_NAME, "private-ai-proxy-beta"].into_iter()),
            Some(UpdateChannel::Beta)
        );
        assert_eq!(
            LinuxRepository::Zypper.upgrade(Installation::LinuxRepo),
            "sudo zypper refresh && sudo zypper update private-ai-proxy-cli"
        );
    }

    #[test]
    fn detects_winget_cli_with_its_source_suffix() {
        let packages = Path::new("Microsoft/WinGet/Packages");
        let directory = packages
            .join(format!("{}_source", winget_cli_identifier()))
            .join("private-ai-proxy-cli-1.2.3-windows-x64");
        assert!(winget_package_directory(&directory));
        assert!(!winget_package_directory(
            &packages.join("private-ai-proxy-cli-1.2.3-windows-x64")
        ));
        assert!(!winget_package_directory(
            &packages.join("DstackTEE.PrivateAIProxy_source").join("app")
        ));
        let notice = Installation::Winget.winget_update().unwrap();
        assert_eq!(
            notice.commands,
            ["winget upgrade --id DstackTEE.PrivateAIProxy.CLI --exact"]
        );
        assert!(notice.download_url.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn steps_run_in_order_and_stop_at_the_first_failure() {
        let directory = tempfile::tempdir().unwrap();
        let touch = |name: &str| {
            let path = directory.path().join(name);
            shlex::try_join(["touch", path.to_str().unwrap()]).unwrap()
        };
        let steps = [touch("first"), "false".into(), touch("second")];
        assert_eq!(run(&steps).unwrap_err(), "`false` failed");
        assert!(directory.path().join("first").exists());
        assert!(!directory.path().join("second").exists());
    }

    #[test]
    fn beta_feed_carries_stable_releases_but_stable_never_carries_betas() {
        let belongs =
            |version: &str, feed| belongs_to_feed(&semver::Version::parse(version).unwrap(), feed);
        assert!(belongs("0.2.0", UpdateChannel::Stable));
        assert!(belongs("0.2.0", UpdateChannel::Beta));
        assert!(belongs("0.2.0-beta.10", UpdateChannel::Beta));
        assert!(!belongs("0.2.0-beta.1", UpdateChannel::Stable));
        assert!(!belongs("0.2.0-rc.1", UpdateChannel::Beta));
    }

    #[test]
    fn only_newer_releases_of_the_feed_are_updates() {
        let offers = |current: &str, release: &str, feed| {
            offers_update(
                &semver::Version::parse(current).unwrap(),
                &semver::Version::parse(release).unwrap(),
                feed,
            )
        };
        use UpdateChannel::{Beta, Stable};
        assert!(offers("0.2.0-beta.8", "0.2.0-beta.9", Beta));
        assert!(
            offers("0.2.0-beta.8", "0.2.0", Beta),
            "beta follows a newer stable release"
        );
        assert!(offers("0.2.0-beta.8", "0.2.0", Stable));
        assert!(
            !offers("0.2.0-beta.8", "0.2.0-beta.8", Beta),
            "no reinstall"
        );
        assert!(
            !offers("0.2.0-beta.8", "0.2.0-beta.7", Beta),
            "no downgrade"
        );
        assert!(
            !offers("0.2.0-beta.8", "0.1.9", Stable),
            "switching to stable waits for a newer stable release"
        );
        assert!(!offers("0.2.0", "0.2.1-beta.1", Stable));
    }

    #[test]
    fn channel_feeds_derive_from_the_configured_feed() {
        assert_eq!(
            feed_url(FEED, UpdateChannel::Stable)
                .expect("valid feed")
                .as_str(),
            "https://example.test/o/r/releases/download/desktop-updates-stable/latest.json"
        );
        assert!(feed_url(
            "https://example.test/releases/latest.json",
            UpdateChannel::Beta
        )
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_script_detection_requires_a_receipt_for_the_running_version() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("custom install");
        let directory = root.join("versions/1.2.3");
        fs::create_dir_all(&directory).unwrap();
        assert_eq!(recorded_installation(&directory), None);

        let receipt = directory.join(".private-ai-proxy-receipt");
        fs::write(&receipt, format!("unix-script\n1.2.2\n{}", root.display())).unwrap();
        assert_eq!(recorded_installation(&directory), None);
        fs::write(receipt, format!("unix-script\n1.2.3\n{}", root.display())).unwrap();
        assert_eq!(
            recorded_installation(&directory),
            Some(Installation::InstallScript)
        );
    }

    #[test]
    fn upgrade_steps_name_exact_release_assets() {
        let root = release_root(FEED).expect("valid feed");
        let root = root.as_str();
        assert_eq!(root, "https://example.test/o/r/releases/download/");
        let upgrade_steps = |installation, root, version| {
            super::upgrade_steps(
                installation,
                root,
                version,
                std::env::consts::ARCH,
                None,
                None,
            )
            .unwrap()
        };
        assert_eq!(
            upgrade_steps(Installation::Homebrew, root, "0.1.8").0,
            ["brew upgrade dstack-tee/private-ai/private-ai-proxy"]
        );
        let script = upgrade_steps(Installation::InstallScript, root, "0.1.8-beta.2");
        let words = shlex::split(&script.0[0]).unwrap();
        assert_eq!(words[2], VERIFY_RELEASE_SH);
        assert_eq!(
            words[4],
            "https://example.test/o/r/releases/download/desktop-v0.1.8-beta.2"
        );
        assert_eq!(words[5], "https://example.test/o/r/raw/desktop-v0.1.8-beta.2/apps/desktop/packaging/linux-signing-key.asc");
        assert_eq!(words[7], POSIX_INSTALLER);
        assert_eq!(
            words[8..],
            [
                "sh",
                POSIX_INSTALLER,
                "--channel",
                "beta",
                "--version",
                "0.1.8-beta.2",
                "--verified-checksums",
                "SHA256SUMS",
                "--install-dir",
                "/path/to/original/install",
                "--bin-dir",
                "/path/to/original/bin",
            ]
        );
        assert_eq!(
            upgrade_steps(Installation::DesktopApp, root, "0.1.8"),
            (Vec::new(), None)
        );
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            for (installation, file) in [
                (
                    Installation::DesktopPacman,
                    "private-ai-proxy-0.1.8-beta.2-linux-x64.pkg.tar.zst",
                ),
                (
                    Installation::Pacman,
                    "private-ai-proxy-cli-0.1.8-beta.2-linux-x64.pkg.tar.zst",
                ),
            ] {
                let (commands, _) = upgrade_steps(installation, root, "0.1.8-beta.2");
                assert_eq!(
                    commands[..3],
                    [
                        STOP_STEP.to_string(),
                        format!("curl -fLO {root}desktop-v0.1.8-beta.2/{file}"),
                        format!("curl -fL -o {file}.sig.download {root}desktop-v0.1.8-beta.2/{file}.sig"),
                    ]
                );
                let install = shlex::split(&commands[3]).unwrap();
                assert_eq!(
                    install[2],
                    r#"gpgv --keyring "$1" "$2" "$3" && sudo pacman -U "$3""#
                );
                assert_eq!(
                    install[4..],
                    [
                        ARCH_KEYRING.to_string(),
                        format!("{file}.sig.download"),
                        format!("./{file}")
                    ]
                );
            }
            let (rpm, _) = upgrade_steps(Installation::Rpm, root, "0.1.8");
            let rpm = shlex::split(&rpm[1]).unwrap();
            assert_eq!(rpm[2], RPM_KEY_SCRIPT);
            assert_eq!(
                rpm[4..],
                [
                    RELEASE_SIGNING_FINGERPRINT,
                    RPM_SIGNING_KEY_FILE,
                    RPM_SIGNING_KEY_URL,
                    "install",
                    "https://example.test/o/r/releases/download/desktop-v0.1.8/private-ai-proxy-cli-0.1.8-linux-x64.rpm",
                ]
            );
            let deb = upgrade_steps(Installation::Deb, root, "0.1.8");
            let words = shlex::split(&deb.0[1]).unwrap();
            assert_eq!(words[2], VERIFY_RELEASE_SH);
            assert_eq!(
                words[7..],
                [
                    "private-ai-proxy-cli-0.1.8-linux-x64.deb",
                    "sudo",
                    "apt",
                    "install",
                    "./private-ai-proxy-cli-0.1.8-linux-x64.deb",
                ]
            );
            assert_eq!(
                upgrade_steps(Installation::Portable, root, "0.1.8").1.as_deref(),
                Some("https://example.test/o/r/releases/download/desktop-v0.1.8/private-ai-proxy-cli-0.1.8-linux-x64.tar.gz")
            );
        }
    }

    #[test]
    fn unsupported_architectures_have_no_download_or_asset_commands() {
        for arch in ["arm", "i686", "riscv64"] {
            for installation in [
                Installation::Portable,
                Installation::InstallScript,
                Installation::Deb,
                Installation::DesktopPacman,
            ] {
                assert_eq!(
                    super::upgrade_steps(installation, FEED, "0.1.8", arch, None, None).unwrap(),
                    (Vec::new(), None)
                );
            }
        }
        for (arch, asset_arch) in [("aarch64", "arm64"), ("x86_64", "x64")] {
            let (_, url) =
                super::upgrade_steps(Installation::Portable, FEED, "0.1.8", arch, None, None)
                    .unwrap();
            assert!(url.unwrap().contains(&format!("-{asset_arch}.")));
        }
    }

    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn script_update_verifies_download_before_moving_custom_links() {
        use std::{
            os::unix::fs::{symlink, PermissionsExt},
            process::Command,
        };

        let temp = tempfile::Builder::new()
            .prefix("pap-uninstall-")
            .tempdir()
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        let install = root.join("custom install");
        let bin = root.join("custom bin");
        let tools = root.join("tools");
        let release = root.join("release");
        let data = root.join("data");
        let old = install.join("versions/0.1.7");
        let executable = old.join("private-ai-proxy");
        for directory in [&bin, &tools, &release, &old] {
            fs::create_dir_all(directory).unwrap();
        }
        let write_script = |path: &Path, body: &str| {
            fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        write_script(
            &executable,
            r#"test "$*" = '--yes service stop' || exit 2
printf 'stop\n' >> "$PAP_TEST_STOP_LOG"
flock -n "$PAP_TEST_INSTANCE_LOCK" true"#,
        );
        fs::write(
            old.join(".private-ai-proxy-receipt"),
            format!("unix-script\n0.1.7\n{}", install.display()),
        )
        .unwrap();
        // Existing links can spell the install root through a symlink.
        let old_root = root.join("install alias");
        symlink(&install, &old_root).unwrap();
        for name in ["private-ai-proxy", "pap", "aci"] {
            symlink(
                old_root.join("versions/0.1.7/private-ai-proxy"),
                bin.join(name),
            )
            .unwrap();
        }
        let arch = if cfg!(target_arch = "x86_64") {
            "x64"
        } else {
            "arm64"
        };
        let base = format!("private-ai-proxy-cli-0.1.8-linux-{arch}");
        let payload = release.join(&base);
        fs::create_dir(&payload).unwrap();
        write_script(
            &payload.join("private-ai-proxy"),
            "echo 'private-ai-proxy 0.1.8'",
        );
        for name in ["private-ai-proxy-helper", "private-ai-proxy-service"] {
            write_script(&payload.join(name), "exit 0");
        }
        for name in ["pap", "aci"] {
            symlink("private-ai-proxy", payload.join(name)).unwrap();
        }
        let archive = format!("{base}.tar.gz");
        assert!(Command::new("tar")
            .current_dir(&release)
            .args(["-czf", &archive, &base])
            .status()
            .unwrap()
            .success());
        let installer = fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../scripts/install-private-ai-proxy.sh"),
        )
        .unwrap();
        fs::write(release.join(POSIX_INSTALLER), &installer).unwrap();
        let checksum = Command::new("sha256sum")
            .current_dir(&release)
            .args([&archive, POSIX_INSTALLER])
            .output()
            .unwrap();
        assert!(checksum.status.success());
        fs::write(release.join("SHA256SUMS"), checksum.stdout).unwrap();
        let signer = root.join("signer");
        fs::create_dir(&signer).unwrap();
        fs::set_permissions(&signer, fs::Permissions::from_mode(0o700)).unwrap();
        let gpg = |args: &[&str]| {
            let output = Command::new("gpg")
                .args([
                    "--no-options",
                    "--batch",
                    "--homedir",
                    signer.to_str().unwrap(),
                ])
                .args(args)
                .current_dir(&release)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        gpg(&[
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
            "--quick-generate-key",
            "PAP Test",
            "ed25519",
            "sign",
            "1d",
        ]);
        gpg(&["--armor", "--export", "--output", "linux-signing-key.asc"]);
        gpg(&["--armor", "--detach-sign", "SHA256SUMS"]);
        let listing = String::from_utf8(gpg(&["--with-colons", "--list-keys"])).unwrap();
        let fingerprint = listing
            .lines()
            .find(|line| line.starts_with("fpr:"))
            .and_then(|line| line.split(':').nth(9))
            .unwrap();
        let assets = ReleaseAssets::new(release_root(FEED).unwrap().as_str(), "0.1.8").unwrap();
        write_script(
            &tools.join("curl"),
            r#"while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|--output) output=$2; shift ;;
    https://*) url=$1 ;;
  esac
  shift
done
cp "$PAP_TEST_RELEASE/${url##*/}" "$output""#,
        );

        let path = std::env::join_paths(
            [bin.clone(), tools]
                .into_iter()
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let script = ScriptInstallation::discover(&executable, Some(&path)).unwrap();
        let unlinked = ScriptInstallation::discover(&executable, Some(old.as_os_str())).unwrap();
        let refusal = script_update(&assets, Some(&unlinked)).unwrap_err();
        assert!(refusal.contains("--bin-dir /path/to/original/bin"));
        assert!(refusal.contains(&step(&[install.to_str().unwrap()]).unwrap()));
        assert!(!refusal.contains("--skip-service-stop"));
        let (command, upgrade) = script_update(&assets, Some(&script)).unwrap();
        assert_eq!(command, bin.join("private-ai-proxy"));

        let stop_log = root.join("stop-log");
        let _startup = crate::lock::startup(&data).unwrap().unwrap();
        let _instance = crate::lock::instance(&data).unwrap().unwrap();
        let run = |step: &str| {
            let mut words = shlex::split(step).unwrap();
            assert_eq!(words[6], RELEASE_SIGNING_FINGERPRINT);
            words[6] = fingerprint.into();
            Command::new(&words[0])
                .args(&words[1..])
                .current_dir(&root)
                .env("PATH", &path)
                .env("XDG_DATA_HOME", root.join("changed XDG data home"))
                .env("PAP_TEST_RELEASE", &release)
                .env("PAP_TEST_STOP_LOG", &stop_log)
                .env("PAP_TEST_INSTANCE_LOCK", data.join("instance.lock"))
                .output()
                .unwrap()
        };
        fs::write(
            release.join(POSIX_INSTALLER),
            b"touch \"$PAP_TEST_STOP_LOG\"\n",
        )
        .unwrap();
        let refused = run(&upgrade[0]);
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("checksum did NOT match"));
        assert!(!stop_log.exists(), "the unverified installer ran");
        fs::write(release.join(POSIX_INSTALLER), installer).unwrap();

        let manual = script_steps(&assets, Some(&script), false).unwrap();
        let refused = run(&manual[0]);
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("cannot stop the existing"));
        let updated = run(&upgrade[0]);
        assert!(
            updated.status.success(),
            "{}",
            String::from_utf8_lossy(&updated.stderr)
        );
        assert_eq!(fs::read_to_string(stop_log).unwrap(), "stop\n");
        for name in ["private-ai-proxy", "pap", "aci"] {
            assert_eq!(
                fs::read_link(bin.join(name)).unwrap(),
                install.join("versions/0.1.8/private-ai-proxy")
            );
        }
        assert!(!old.exists());
        assert!(!root.join("changed XDG data home").exists());
        let restarted = Command::new(command).arg("--version").output().unwrap();
        assert!(restarted.status.success());
        assert_eq!(restarted.stdout, b"private-ai-proxy 0.1.8\n");
    }
}
