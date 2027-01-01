//! Release channel policy shared by the in-app updater and notify-only installs.
//!
//! The desktop DMG, NSIS, DEB, and RPM installs download and verify signed
//! packages through the NSH host. Every other installation belongs to a
//! package manager or was installed by hand, so it only learns that a newer
//! release exists and shows the exact steps that install it.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    config::{self, UpdateChannel},
    distribution,
};

mod install;
mod node;
mod release;
pub use install::install;
use node::NodeInstallation;

const LINUX_REPOSITORY_URL: &str =
    include_str!("../../packaging/linux-repository-url.txt").trim_ascii();
const RELEASE_DOWNLOAD_ROOT: &str =
    "https://github.com/Dstack-TEE/private-ai-gateway/releases/download/";
const PACKAGE_NAME: &str = "private-ai-proxy";
const HOMEBREW_FORMULA: &str = "dstack-tee/private-ai/private-ai-proxy";

/// The channel feed configured for release builds; development builds have none.
pub const RELEASE_FEED: Option<&str> = option_env!("TAURI_UPDATER_ENDPOINT");

const INVALID_FEED: &str = "Updates are not configured correctly for this build.";

const RELEASE_SIGNING_FINGERPRINT: &str = "18579A1441C5278FB2B1A943060C5C651FC46140";
const POSIX_INSTALLER: &str = "install-private-ai-proxy.sh";
const WINDOWS_INSTALLER: &str = "install-private-ai-proxy.ps1";

/// Stage the trusted release certificate if it is absent from the RPM database.
#[cfg(target_os = "linux")]
pub fn prepare_rpm_signing_key(scratch: &Path) -> Result<Option<PathBuf>, String> {
    if ownership_query("rpmkeys", &["--list", RELEASE_SIGNING_FINGERPRINT]).is_some()
        || ownership_query("rpm", &["-q", &release::rpm_key_package()?]).is_some()
    {
        return Ok(None);
    }
    let key = scratch.join("linux-signing-key.asc");
    fs::write(&key, release::PUBLIC_KEY).map_err(|_| "Could not stage the RPM signing key")?;
    Ok(Some(key))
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

/// The versioned GitHub release page for "What's new".
pub fn release_page(version: &str) -> Result<url::Url, String> {
    let version = semver::Version::parse(version).map_err(|_| "The update version is invalid.")?;
    url::Url::parse(RELEASE_DOWNLOAD_ROOT)
        .map_err(|_| INVALID_FEED)?
        .join(&format!("../tag/desktop-v{version}"))
        .map_err(|_| INVALID_FEED.into())
}

/// The static update manifest of `feed` derived from the configured feed.
pub fn feed_url(configured: &str, feed: UpdateChannel) -> Result<url::Url, String> {
    let mut url = url::Url::parse(configured).map_err(|_| INVALID_FEED)?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(
            url.path(),
            "/desktop/beta/latest.json" | "/desktop/stable/latest.json"
        )
    {
        return Err(INVALID_FEED.into());
    }
    url.set_path(&format!("/desktop/{}/latest.json", channel_name(feed)));
    Ok(url)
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
            can_install: false,
            package_url: None,
            download_url: None,
        })
    }
    pub fn delegates_updates(self) -> bool {
        matches!(
            self,
            Self::Homebrew | Self::Npm | Self::Pnpm | Self::Bun | Self::Yarn
        )
    }
    /// Whether `pap update` installs releases here without root, another
    /// package manager or replacing files in use.
    fn updates_unattended(self) -> bool {
        self == Self::InstallScript
    }

    pub fn uses_verified_release(self) -> bool {
        matches!(
            self,
            Self::InstallScript
                | Self::WindowsInstallScript
                | Self::Deb
                | Self::Rpm
                | Self::Pacman
                | Self::DesktopPacman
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
        Self::read_for(directory, directory)
    }

    fn read_for(receipt_dir: &Path, directory: &Path) -> Option<Self> {
        let receipt = fs::read_to_string(receipt_dir.join(".private-ai-proxy-receipt")).ok()?;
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

/// Identify the backend that the installer owns. On Unix the old version
/// still exists beside the new one, including installs made before receipts.
pub(crate) fn installer_backend(
    bundled: &Path,
    running_version: &str,
    install_dir: Option<&Path>,
) -> Option<PathBuf> {
    let bundled_dir = bundled.parent()?;
    let directory = if cfg!(windows) {
        let install_dir = fs::canonicalize(install_dir?).ok()?;
        let receipt = InstallReceipt::read_for(bundled_dir, &install_dir)?;
        if receipt.installation != Installation::WindowsInstallScript
            || bundled_dir == install_dir
            || bundled_dir.parent() != install_dir.parent()
            || recorded_installation(&install_dir) != Some(Installation::WindowsInstallScript)
        {
            return None;
        }
        install_dir
    } else {
        let receipt = InstallReceipt::read(bundled_dir)?;
        if install_dir.is_some() || receipt.installation != Installation::InstallScript {
            return None;
        }
        let version = semver::Version::parse(running_version).ok()?;
        let versions = fs::canonicalize(receipt.install_dir.join("versions")).ok()?;
        let directory = versions.join(version.to_string());
        if fs::canonicalize(&directory).ok()? != directory {
            return None;
        }
        directory
    };
    let expected = directory.join(bundled.file_name()?);
    let executable = fs::canonicalize(&expected).ok()?;
    (executable == expected && executable.is_file()).then_some(executable)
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
    Pacman,
    Zypper,
}

impl LinuxRepository {
    fn apt_channel(targets: &str) -> Option<UpdateChannel> {
        let has_target = |suite| {
            let prefix = format!("{LINUX_REPOSITORY_URL}/apt/dists/{suite}/main/binary-");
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

    fn pacman_channel(
        repos: &str,
        servers: impl Fn(&str) -> Option<String>,
    ) -> Option<UpdateChannel> {
        let prefix = format!("{LINUX_REPOSITORY_URL}/arch/");
        [
            ("private-ai-proxy-beta", UpdateChannel::Beta),
            (PACKAGE_NAME, UpdateChannel::Stable),
        ]
        .into_iter()
        .find_map(|(id, channel)| {
            let configured = repos.lines().any(|line| line.trim() == id)
                && servers(id)
                    .is_some_and(|urls| urls.lines().any(|url| url.trim().starts_with(&prefix)));
            configured.then_some(channel)
        })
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
            Self::Pacman => "sudo pacman -Syu".into(),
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
        Installation::Pacman => {
            let repos = ownership_query("pacman-conf", &["--repo-list"])?;
            let channel = LinuxRepository::pacman_channel(&repos, |id| {
                ownership_query("pacman-conf", &[&format!("--repo={id}"), "Server"])
            })?;
            Some((LinuxRepository::Pacman, channel))
        }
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
        can_install: false,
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
            (Installation::Aur, true) => Installation::DesktopAur,
            (_, true) if linux_repository().is_some() => Installation::DesktopLinuxRepo,
            (Installation::Pacman, true) => Installation::DesktopPacman,
            (_, true) => Installation::DesktopApp,
            (_, false) if linux_repository().is_some() => Installation::LinuxRepo,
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
                            && target.file_name() == Some(OsStr::new(distribution::CLI))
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
    /// Whether the background service can run those steps for the web UI.
    pub can_install: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub package_url: Option<String>,
    /// Portable archive to extract into a fresh directory.
    pub download_url: Option<String>,
}

/// Download progress sent by the native host to the desktop UI.
#[derive(Clone, Debug, Serialize, ts_rs::TS)]
#[serde(tag = "event", content = "data")]
pub enum DownloadEvent {
    #[serde(rename_all = "camelCase")]
    Started {
        content_length: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    Progress {
        chunk_length: usize,
    },
    Finished,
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
    /// The release page of the update the app prepared.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub release_url: Option<String>,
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
        .map_err(|_| "The installed version is invalid.".to_string())?;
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
    let (commands, download_url) = match (&latest, repository) {
        (Some(_), Some((manager, _))) => (vec![manager.upgrade(installation)], None),
        (Some(version), None) => upgrade_steps(
            installation,
            RELEASE_DOWNLOAD_ROOT,
            &version.to_string(),
            std::env::consts::ARCH,
            node,
        )?,
        (None, _) => (Vec::new(), None),
    };
    Ok(UpdateNotice {
        installation,
        channel,
        current_version: current_version.into(),
        version: latest.map(|version| version.to_string()),
        can_install: installation.updates_unattended() && !commands.is_empty(),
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

pub struct PreparedReleaseUpdate {
    directory: tempfile::TempDir,
    restart: PathBuf,
    command: Command,
    #[cfg(target_os = "linux")]
    rpm_key: Option<PathBuf>,
}

impl PreparedReleaseUpdate {
    pub fn restart_command(&self) -> &Path {
        &self.restart
    }

    pub fn apply(mut self) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        if let Some(key) = self.rpm_key {
            let status = Command::new("sudo")
                .args(["rpm", "--import"])
                .arg(key)
                .stdout(std::io::stderr())
                .status()
                .map_err(|_| "Could not run RPM key import")?;
            if !status.success() {
                return Err("Could not import the RPM signing key".into());
            }
        }
        #[cfg(windows)]
        {
            // Windows locks the running executable. The apply process waits
            // for this command to exit and owns the directory after it starts.
            self.command
                .spawn()
                .map_err(|_| "Could not start the verified release installer")?;
            let _ = self.directory.keep();
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let status = self
                .command
                .current_dir(self.directory.path())
                .status()
                .map_err(|_| "Could not start the verified release installer")?;
            status
                .success()
                .then_some(())
                .ok_or_else(|| "The verified release installer failed".into())
        }
    }
}

/// Prepare the exact release before the caller acquires the backend's update locks.
pub async fn prepare_release_update(
    installation: Installation,
    version: &str,
) -> Result<PreparedReleaseUpdate, String> {
    RELEASE_FEED.ok_or("Update checks are unavailable in this build")?;
    let release = ReleaseAssets::new(RELEASE_DOWNLOAD_ROOT, version)?;
    let platform = ReleasePlatform::current(std::env::consts::ARCH)
        .ok_or("This platform has no release downloads")?;
    let asset = match installation {
        Installation::InstallScript => POSIX_INSTALLER.to_owned(),
        Installation::WindowsInstallScript => WINDOWS_INSTALLER.to_owned(),
        Installation::Deb => platform.name(version, true, ".deb"),
        Installation::Rpm => platform.name(version, true, ".rpm"),
        Installation::DesktopPacman | Installation::Pacman => platform.name(
            version,
            installation == Installation::Pacman,
            ".pkg.tar.zst",
        ),
        _ => return Err("This installation does not use direct release updates".into()),
    };
    let installer_archive = match installation {
        Installation::InstallScript => Some(platform.name(version, true, ".tar.gz")),
        Installation::WindowsInstallScript => Some(platform.name(version, true, ".zip")),
        _ => None,
    };
    let directory =
        tempfile::tempdir().map_err(|_| "Could not create a private update directory")?;
    let executable = std::env::current_exe().map_err(|_| "Could not locate this command")?;
    let script = (installation == Installation::InstallScript)
        .then(|| {
            ScriptInstallation::current()
                .ok_or("Rerun the installer with the original install and bin directories to record the installation")
        }).transpose()?;
    let restart = match &script {
        Some(script) => script.command.as_ref().ok_or(
            "Cannot find a managed Private AI Proxy command link on PATH. Rerun the installer with the original install and bin directories.",
        )?.clone(),
        None => executable.clone(),
    };
    release::stage(
        release.url.as_str(),
        &asset,
        installer_archive.as_deref(),
        directory.path(),
    )
    .await?;
    #[cfg(target_os = "linux")]
    let rpm_key = if installation == Installation::Rpm {
        prepare_rpm_signing_key(directory.path())?
    } else {
        None
    };
    let channel = channel_name(build_channel(version));
    let asset_path = format!("./{asset}");
    let mut command = match installation {
        Installation::InstallScript => {
            let script = script.ok_or("Cannot locate the script installation")?;
            let bin = restart
                .parent()
                .ok_or("Cannot locate the command link directory")?;
            posix_install_command(&script.install_dir, bin, channel, version)
        }
        Installation::WindowsInstallScript => {
            let install_dir = executable
                .parent()
                .ok_or("Cannot locate the installation directory")?;
            windows_install_command(directory.path(), install_dir, channel, version)?
        }
        Installation::Deb => {
            let mut command = Command::new("sudo");
            command.args(["apt", "install", &asset_path]);
            command
        }
        Installation::Rpm => {
            let mut command = Command::new("sudo");
            command.args(["rpm", "-U", &asset_path]);
            command
        }
        _ => {
            let mut command = Command::new("sudo");
            command.args(["pacman", "-U", &asset_path]);
            command
        }
    };
    command.stdout(std::io::stderr());
    Ok(PreparedReleaseUpdate {
        directory,
        restart,
        command,
        #[cfg(target_os = "linux")]
        rpm_key,
    })
}

fn posix_install_command(
    install_dir: &Path,
    bin_dir: &Path,
    channel: &str,
    version: &str,
) -> Command {
    let mut command = Command::new("sh");
    command
        .args([
            POSIX_INSTALLER,
            "--channel",
            channel,
            "--version",
            version,
            "--verified-checksums",
            "SHA256SUMS",
            "--skip-service-stop",
        ])
        .arg("--install-dir")
        .arg(install_dir)
        .arg("--bin-dir")
        .arg(bin_dir);
    command
}

struct ReleaseAssets {
    url: url::Url,
}

impl ReleaseAssets {
    fn new(root: &str, version: &str) -> Result<Self, String> {
        let version =
            semver::Version::parse(version).map_err(|_| "The update version is invalid.")?;
        let url = crate::endpoint(root, &[&format!("desktop-v{version}")])?;
        Ok(Self { url })
    }

    fn asset(&self, name: &str) -> Result<String, String> {
        Ok(crate::endpoint(self.url.as_str(), &[name])?.into())
    }
}

struct ReleasePlatform {
    os: &'static str,
    arch: &'static str,
}

impl ReleasePlatform {
    fn current(architecture: &str) -> Option<Self> {
        let os = if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        };
        let arch = match architecture {
            "aarch64" => "arm64",
            "x86_64" => "x64",
            _ => return None,
        };
        Some(Self { os, arch })
    }

    // Mirrors artifactName() in scripts/release-artifacts.mjs.
    fn name(&self, version: &str, cli: bool, suffix: &str) -> String {
        let kind = if cli { "-cli" } else { "" };
        let Self { os, arch } = self;
        format!("private-ai-proxy{kind}-{version}-{os}-{arch}{suffix}")
    }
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

fn windows_install_command(
    directory: &Path,
    install_dir: &Path,
    channel: &str,
    version: &str,
) -> Result<Command, String> {
    let windows_path = |path: &Path| {
        path.to_str()
            .map(|value| without_windows_verbatim_prefix(value).into_owned())
            .ok_or("The installation path is not UTF-8")
    };
    let pid = std::process::id();
    let command = format!(
        "$ErrorActionPreference = 'Stop'; $scratch = $env:PAP_UPDATE_SCRATCH; try {{ \
        $parentProcess = Get-Process -Id {pid} -ErrorAction SilentlyContinue; \
        if ($parentProcess -and !$parentProcess.WaitForExit(30000)) {{ throw 'The running CLI did not exit' }}; \
        & (Join-Path $scratch '{WINDOWS_INSTALLER}') -Channel $env:PAP_UPDATE_CHANNEL -Version $env:PAP_UPDATE_VERSION -InstallDir $env:PAP_UPDATE_INSTALL_DIR -VerifiedChecksums (Join-Path $scratch 'SHA256SUMS') \
        }} finally {{ Remove-Item -LiteralPath $scratch -Recurse -Force }}",
    );
    let system_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .ok_or("Cannot locate Windows PowerShell")?;
    let mut powershell =
        Command::new(system_root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    powershell
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &command,
        ])
        .env("PAP_UPDATE_SCRATCH", windows_path(directory)?)
        .env("PAP_UPDATE_INSTALL_DIR", windows_path(install_dir)?)
        .env("PAP_UPDATE_CHANNEL", channel)
        .env("PAP_UPDATE_VERSION", version);
    Ok(powershell)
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
    node: Option<&NodeInstallation>,
) -> Result<(Vec<String>, Option<String>), String> {
    let Some(platform) = ReleasePlatform::current(architecture) else {
        return Ok((Vec::new(), None));
    };
    let release = ReleaseAssets::new(root, version)?;
    let asset = |name: &str| release.asset(name);
    Ok(match installation {
        Installation::DesktopApp
        | Installation::DesktopLinuxRepo
        | Installation::LinuxRepo
        | Installation::DesktopAur
        | Installation::Aur => (Vec::new(), None),
        Installation::DesktopPacman
        | Installation::Pacman
        | Installation::Rpm
        | Installation::Deb
        | Installation::WindowsInstallScript
        | Installation::InstallScript => (vec!["private-ai-proxy update".into()], None),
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
        Installation::Portable => (
            Vec::new(),
            Some(asset(&platform.name(
                version,
                true,
                if cfg!(windows) { ".zip" } else { ".tar.gz" },
            ))?),
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = "https://pkg.example.test/desktop/beta/latest.json";

    #[cfg(unix)]
    #[test]
    fn installer_restart_resolves_the_previous_backend_inside_the_receipted_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let versions = root.join("versions");
        let previous = versions.join("0.11.1");
        let current = versions.join("0.12.0");
        fs::create_dir_all(&previous).unwrap();
        fs::create_dir_all(&current).unwrap();
        fs::write(
            current.join(".private-ai-proxy-receipt"),
            format!("unix-script\n0.12.0\n{}", root.display()),
        )
        .unwrap();
        let service = "private-ai-proxy-service";
        let previous_backend = previous.join(service);
        fs::write(&previous_backend, []).unwrap();
        let candidate_backend = current.join(service);
        assert_eq!(
            installer_backend(&candidate_backend, "0.11.1", None),
            Some(previous_backend)
        );

        // Even a version-shaped path cannot lead to a different installation.
        let other_install = root.join("other-install");
        fs::create_dir(&other_install).unwrap();
        fs::write(other_install.join(service), []).unwrap();
        std::os::unix::fs::symlink(other_install, versions.join("0.11.0")).unwrap();
        assert_eq!(installer_backend(&candidate_backend, "0.11.0", None), None);
    }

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
    fn windows_script_uses_its_recorded_directory() {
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
    }

    #[test]
    fn linux_repo_channel_and_upgrade_command_follow_enabled_sources() {
        let stable = format!("{LINUX_REPOSITORY_URL}/apt/dists/stable/main/binary-amd64/Packages");
        let beta = format!("{LINUX_REPOSITORY_URL}/apt/dists/beta/main/binary-amd64/Packages");
        assert_eq!(LinuxRepository::apt_channel(""), None);
        assert_eq!(
            LinuxRepository::apt_channel(&stable),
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
    fn pacman_repository_requires_a_matching_server_and_prefers_beta() {
        let repos = "core\n private-ai-proxy\nextra\nprivate-ai-proxy-beta\n";
        let server = |id: &str| match id {
            PACKAGE_NAME => Some(format!("{LINUX_REPOSITORY_URL}/arch/stable/x86_64\n")),
            "private-ai-proxy-beta" => Some(format!(
                "https://mirror.example/repo\n{LINUX_REPOSITORY_URL}/arch/beta/x86_64\n"
            )),
            _ => panic!("unexpected repository query for {id}"),
        };
        assert_eq!(
            LinuxRepository::pacman_channel(repos, server),
            Some(UpdateChannel::Beta)
        );
        assert_eq!(
            LinuxRepository::pacman_channel(repos, |id| {
                if id == "private-ai-proxy-beta" {
                    Some(format!("{LINUX_REPOSITORY_URL}/arch-other/"))
                } else {
                    server(id)
                }
            }),
            Some(UpdateChannel::Stable)
        );
        assert_eq!(
            LinuxRepository::pacman_channel(repos, |_| Some("file:///local/repo".into())),
            None
        );
        assert_eq!(
            LinuxRepository::pacman_channel("private-ai-proxy-other\n", server),
            None
        );
        assert_eq!(LinuxRepository::pacman_channel(repos, |_| None), None);
    }

    #[test]
    fn pacman_repository_uses_a_full_system_upgrade() {
        for installation in [Installation::LinuxRepo, Installation::DesktopLinuxRepo] {
            assert_eq!(
                LinuxRepository::Pacman.upgrade(installation),
                "sudo pacman -Syu"
            );
        }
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
    fn shared_feed_rules() {
        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(rename_all = "lowercase")]
        enum Decision {
            Advance,
            Hold,
            Reject,
        }

        #[derive(Debug, Deserialize)]
        struct Case {
            version: String,
            channel: UpdateChannel,
            current: String,
            expected: Decision,
        }

        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../tests/fixtures/release-feed-rules.json"))
                .expect("shared feed rules fixture parses");
        for case in cases {
            let version = semver::Version::parse(&case.version).expect("valid candidate version");
            let current = semver::Version::parse(&case.current).expect("valid current version");
            assert_eq!(
                belongs_to_feed(&version, case.channel),
                case.expected != Decision::Reject,
                "{case:?}"
            );
            assert_eq!(
                offers_update(&current, &version, case.channel),
                case.expected == Decision::Advance,
                "{case:?}"
            );
        }
    }

    #[test]
    fn switching_to_stable_waits_for_a_newer_stable_release() {
        let current = semver::Version::parse("0.2.0-beta.8").unwrap();
        let offers = |release: &str| {
            offers_update(
                &current,
                &semver::Version::parse(release).unwrap(),
                UpdateChannel::Stable,
            )
        };
        assert!(offers("0.2.0"));
        assert!(!offers("0.1.9"));
    }

    #[test]
    fn channel_feeds_derive_from_the_configured_feed() {
        assert_eq!(
            feed_url(FEED, UpdateChannel::Stable)
                .expect("valid feed")
                .as_str(),
            "https://pkg.example.test/desktop/stable/latest.json"
        );
        assert!(feed_url(
            "https://example.test/releases/latest.json",
            UpdateChannel::Beta
        )
        .is_err());
    }

    #[test]
    fn release_pages_use_the_versioned_github_release() {
        assert_eq!(
            release_page("1.2.0-beta.1").unwrap().as_str(),
            "https://github.com/Dstack-TEE/private-ai-gateway/releases/tag/desktop-v1.2.0-beta.1"
        );
        assert!(release_page("../../evil").is_err());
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
        let root = RELEASE_DOWNLOAD_ROOT;
        let steps = |installation, version| {
            super::upgrade_steps(installation, root, version, "x86_64", None).unwrap()
        };
        assert_eq!(
            steps(Installation::Homebrew, "0.1.8").0,
            ["brew upgrade dstack-tee/private-ai/private-ai-proxy"]
        );
        for installation in [
            Installation::DesktopPacman,
            Installation::Pacman,
            Installation::InstallScript,
            Installation::WindowsInstallScript,
            Installation::Deb,
            Installation::Rpm,
        ] {
            assert!(installation.uses_verified_release());
            // Only this one needs neither root nor its files unlocked.
            assert_eq!(
                installation.updates_unattended(),
                installation == Installation::InstallScript
            );
            assert_eq!(
                steps(installation, "0.1.8-beta.2").0,
                ["private-ai-proxy update"]
            );
        }
        assert_eq!(steps(Installation::DesktopApp, "0.1.8"), (Vec::new(), None));
        let release = ReleaseAssets::new(root, "0.1.8").unwrap();
        assert_eq!(
            release.asset(POSIX_INSTALLER).unwrap(),
            "https://github.com/Dstack-TEE/private-ai-gateway/releases/download/desktop-v0.1.8/install-private-ai-proxy.sh",
        );
        if cfg!(target_os = "linux") {
            assert_eq!(
                steps(Installation::Portable, "0.1.8").1.as_deref(),
                Some("https://github.com/Dstack-TEE/private-ai-gateway/releases/download/desktop-v0.1.8/private-ai-proxy-cli-0.1.8-linux-x64.tar.gz")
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
                    super::upgrade_steps(installation, RELEASE_DOWNLOAD_ROOT, "0.1.8", arch, None)
                        .unwrap(),
                    (Vec::new(), None)
                );
            }
        }
        for (arch, asset_arch) in [("aarch64", "arm64"), ("x86_64", "x64")] {
            let (_, url) = super::upgrade_steps(
                Installation::Portable,
                RELEASE_DOWNLOAD_ROOT,
                "0.1.8",
                arch,
                None,
            )
            .unwrap();
            assert!(url.unwrap().contains(&format!("-{asset_arch}.")));
        }
    }

    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn script_installer_moves_custom_links_while_backend_is_locked() {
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
        for name in distribution::commands() {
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
            "test \"$*\" = '--version' || exit 2\nprintf 'private-ai-proxy 0.1.8\\n'",
        );
        for name in distribution::binaries().filter(|&name| name != distribution::CLI) {
            write_script(&payload.join(name), "exit 0");
        }
        for name in distribution::aliases() {
            symlink("private-ai-proxy", payload.join(name)).unwrap();
        }
        let archive = format!("{base}.tar.gz");
        assert!(Command::new("tar")
            .current_dir(&release)
            .args(["-czf", &archive, &base])
            .status()
            .unwrap()
            .success());
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../scripts/install-private-ai-proxy.sh"),
            release.join(POSIX_INSTALLER),
        )
        .unwrap();
        let checksum = Command::new("sha256sum")
            .current_dir(&release)
            .arg(&archive)
            .output()
            .unwrap();
        assert!(checksum.status.success());
        fs::write(release.join("SHA256SUMS"), checksum.stdout).unwrap();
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
        let command = script.command.unwrap();
        assert_eq!(command, bin.join("private-ai-proxy"));

        let stop_log = root.join("stop-log");
        let _startup = crate::lock::startup(&data).unwrap().unwrap();
        let _instance = crate::lock::instance(&data).unwrap().unwrap();
        let run = |command: &mut Command| {
            command
                .current_dir(&release)
                .env("PATH", &path)
                .env("XDG_DATA_HOME", root.join("changed XDG data home"))
                .env("PAP_TEST_RELEASE", &release)
                .env("PAP_TEST_STOP_LOG", &stop_log)
                .env("PAP_TEST_INSTANCE_LOCK", data.join("instance.lock"))
                .output()
                .unwrap()
        };
        let mut manual = Command::new("sh");
        manual
            .args([POSIX_INSTALLER, "--version", "0.1.8"])
            .arg("--install-dir")
            .arg(&install)
            .arg("--bin-dir")
            .arg(&bin);
        let refused = run(&mut manual);
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("cannot stop the existing"));
        let updated = run(&mut posix_install_command(
            &script.install_dir,
            &bin,
            "stable",
            "0.1.8",
        ));
        assert!(
            updated.status.success(),
            "{}",
            String::from_utf8_lossy(&updated.stderr)
        );
        assert_eq!(fs::read_to_string(stop_log).unwrap(), "stop\n");
        for name in distribution::commands() {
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
