# Install Private AI Proxy

Private AI Proxy ships as the `pap` CLI and a desktop app. Install the CLI with
the native script, Homebrew, npm, GitHub Releases, or the signed APT, RPM, and pacman
repositories. Install the desktop app from the [Mac App Store](https://apps.apple.com/app/private-ai-proxy/id6814051406),
the Homebrew cask, GitHub Releases, or the signed APT, RPM, and pacman repositories.
[The CLI reference](../apps/desktop/docs/cli.md) describes `pap` and its aliases.

The desktop app supports macOS 14 or later on Apple silicon, and Windows and Linux
on arm64 and x64. Linux CLI archives and CLI-only packages are static musl builds and run
on glibc and musl distributions. Desktop Linux packages include the graphical
app and require glibc 2.39 or newer, GTK 4.14 or newer and WebKitGTK 6.0.

**Upgrading from 0.15.0 on macOS 13** — Upgrade macOS before installing the
0.16.0 desktop app. The direct download's updater can offer the new version
on macOS 13, where the window cannot open. To keep using macOS 13, install
the [standalone CLI](#native-install-recommended) and use the web UI.

**Intel Macs** — 0.16.0 is the last release for Intel Macs, for the desktop app and
the CLI on every install channel. It keeps working but gets no updates, including
security fixes. Do not update past it: `pap update` can still offer a newer
version, which fails to install or, with npm, does not run. Get 0.16.0 from its
[release page](https://github.com/Dstack-TEE/private-ai-gateway/releases/tag/desktop-v0.16.0),
with `--version 0.16.0` on the install script, or with
`npm install --global private-ai-proxy@0.16.0`. If you run the Intel build on
an Apple silicon Mac, reinstall to get the arm64 build.

Install commands default to the stable release. The update and uninstall
instructions apply to 0.12.0 and later. If you are upgrading from 0.1 or an
early 0.2 prerelease,
see [configuration upgrade steps](../apps/desktop/docs/configuration.md#upgrading-from-01-or-a-02-prerelease).

For help with Private AI Proxy, email [support@redpill.ai](mailto:support@redpill.ai).

## Native install (recommended)

The official install scripts download the standalone CLI from GitHub Releases
and need no Node.js or package manager.

### macOS and Linux

Run the official installer from the stable RedPill URL:

```sh
curl -fsSL https://redpill.ai/private-ai-proxy/install.sh | sh
```

To review the script or pass options, download it first:

```sh
curl -fsSLO https://redpill.ai/private-ai-proxy/install.sh
sh install.sh
```

The script supports macOS on Apple silicon, and Linux on arm64 and x86_64. It installs without
root, verifies the release archive against `SHA256SUMS`, validates its contents,
stops the previous user background service during an upgrade, and atomically switches the
three commands. It never edits shell startup files; if `$HOME/.local/bin` is
not on `PATH`, the installer says so, and you add it yourself.

Options:

```text
--channel stable|beta
--version VERSION
--install-dir PATH
--bin-dir PATH
```

The defaults are `${XDG_DATA_HOME:-$HOME/.local/share}/private-ai-proxy` for
versioned files and `$HOME/.local/bin` for commands.

Running either installer without a version reads
`https://pkg.redpill.ai/desktop/<channel>/latest-version`, with `stable` as the
default channel. The beta feed can also carry a newer stable version. The
installers download the selected version from its `desktop-v` release on
GitHub. Use an explicit version to pin an install.

### Windows

Run the official installer from PowerShell:

```powershell
irm https://redpill.ai/private-ai-proxy/install.ps1 | iex
```

To review the script or pass parameters, download it first:

```powershell
Invoke-WebRequest https://redpill.ai/private-ai-proxy/install.ps1 -OutFile install.ps1
powershell -ExecutionPolicy Bypass -File .\install.ps1
```

The script supports Windows x64 and ARM64. It verifies the release ZIP against
`SHA256SUMS`, validates every archive entry, stops the previous user background service,
uses the CLI's ownership-aware registration to update the user PATH, and restores
the previous installation if registration fails.

PowerShell parameters:

```text
-Channel stable|beta
-Version VERSION
-InstallDir PATH
```

The default installation directory is
`%LOCALAPPDATA%\Programs\Private AI Proxy CLI`.

### Verify and install a pinned release

Choose a `desktop-v` tag on [GitHub Releases](https://github.com/Dstack-TEE/private-ai-gateway/releases)
that lists the installer assets. Set the version below to that release's
version without the `desktop-v` prefix. For a beta such as `X.Y.Z-beta.1`, set
the channel to `beta`. Run the commands in a fresh directory with `gpg` and
`gpgv` available.

Download the installer, the signed checksum list, and the public key from the
same tag. Before continuing, confirm that the key file shows a single primary
key with fingerprint `1857 9A14 41C5 278F B2B1 A943 060C 5C65 1FC4 6140`.

#### macOS and Linux release asset

The checksum command uses `shasum`.

```sh
version='X.Y.Z'
channel=stable
repo=https://github.com/Dstack-TEE/private-ai-gateway
tag="desktop-v$version"
(
  set -e
  for file in install-private-ai-proxy.sh SHA256SUMS SHA256SUMS.asc; do
    curl -fsSLo "$file" "$repo/releases/download/$tag/$file"
  done
  curl -fsSLo linux-signing-key.asc "$repo/raw/$tag/apps/desktop/packaging/linux-signing-key.asc"
  gpg --show-keys --with-fingerprint linux-signing-key.asc
)
```

After confirming the fingerprint, verify the signature and checksum before
running the installer with the same version.

```sh
gpg --dearmor --output release-keyring.gpg linux-signing-key.asc &&
  gpgv --keyring "$PWD/release-keyring.gpg" SHA256SUMS.asc SHA256SUMS &&
  awk '$2 == "install-private-ai-proxy.sh"' SHA256SUMS | shasum -a 256 -c &&
  sh ./install-private-ai-proxy.sh --channel "$channel" --version "$version" \
    --verified-checksums "$PWD/SHA256SUMS"
```

#### Windows release asset

```powershell
$ErrorActionPreference = 'Stop'
$version = 'X.Y.Z'
$channel = 'stable'
$repo = 'https://github.com/Dstack-TEE/private-ai-gateway'
$tag = "desktop-v$version"
foreach ($file in 'install-private-ai-proxy.ps1', 'SHA256SUMS', 'SHA256SUMS.asc') {
    Invoke-WebRequest -UseBasicParsing "$repo/releases/download/$tag/$file" -OutFile $file
}
Invoke-WebRequest -UseBasicParsing "$repo/raw/$tag/apps/desktop/packaging/linux-signing-key.asc" -OutFile linux-signing-key.asc
gpg --show-keys --with-fingerprint linux-signing-key.asc
```

After confirming the fingerprint, run the following in the same PowerShell session.

```powershell
gpg --dearmor --output release-keyring.gpg linux-signing-key.asc
if ($LASTEXITCODE -ne 0) { throw 'Could not create the release keyring' }
gpgv --keyring (Join-Path $PWD.Path 'release-keyring.gpg') SHA256SUMS.asc SHA256SUMS
if ($LASTEXITCODE -ne 0) { throw 'Invalid SHA256SUMS signature' }
$entries = @(Get-Content SHA256SUMS | Where-Object { $_ -cmatch '^[0-9a-f]{64}  install-private-ai-proxy\.ps1$' })
if ($entries.Count -ne 1) { throw 'Expected one installer checksum' }
$actual = (Get-FileHash -Algorithm SHA256 .\install-private-ai-proxy.ps1).Hash
if ($actual -ne $entries[0].Substring(0, 64)) { throw 'Installer checksum mismatch' }
powershell -ExecutionPolicy Bypass -File .\install-private-ai-proxy.ps1 -Channel $channel -Version $version -VerifiedChecksums (Join-Path $PWD.Path 'SHA256SUMS')
```

You can also verify GitHub build provenance with `gh attestation verify`.
Pass the local installer path, `--repo Dstack-TEE/private-ai-gateway`, and
`--source-ref refs/tags/desktop-vX.Y.Z` with your exact release tag.

## Homebrew

Install the CLI Formula, or the Cask with the desktop app for macOS, directly
from the official tap. On Homebrew 6+, each fully qualified command
automatically taps the repository and trusts only the item being installed:

```sh
brew install dstack-tee/private-ai/private-ai-proxy
brew install --cask dstack-tee/private-ai/private-ai-proxy
```

To use short names such as `brew install private-ai-proxy` or `brew upgrade
private-ai-proxy`, trust the whole tap first:

```sh
brew tap dstack-tee/private-ai
brew trust dstack-tee/private-ai
brew install private-ai-proxy
brew install --cask private-ai-proxy
```

Trust for an item installed by its fully qualified name persists, so later
upgrades continue to work. Older Homebrew versions do not have tap trust; the
fully qualified one-line commands still work there.

The Formula exposes `pap`, `private-ai-proxy`, and `aci`. Homebrew owns upgrades
and removal for both the Formula and Cask installations.

The tap carries stable releases only and can trail GitHub Releases while a
tap update is pending. Use the native install script or npm for beta releases
or when you need a release the tap does not have yet.

## npm

```sh
npm install --global private-ai-proxy
pap --help
```

npm installs the native executables for the current operating system and CPU
architecture as an optional dependency. Do not install with `--omit=optional`
or `--no-optional`: without that dependency, `pap` only prints the reinstall
command.

Install `private-ai-proxy` for the stable release, `private-ai-proxy@beta` for
the beta channel, or `private-ai-proxy@<version>` to pin an exact published
version. Prerelease ranges can resolve to a platform-specific version such as
`<version>-linux-x64`.

npm installs the same static Linux CLI on glibc and musl distributions. If
`pap` reports that the native package is missing, upgrade npm and reinstall
without `--omit=optional` or `--no-optional`.

## APT on Debian and Ubuntu

Installing or upgrading to a current desktop or CLI DEB configures the signed
APT repository automatically. It uses the keyring shipped in
`/usr/share/keyrings/private-ai-proxy-archive-keyring.gpg`. A prerelease DEB
adds both the stable and beta suites when it creates the source. Future
updates arrive through `sudo apt update && sudo apt upgrade`.

To opt out before installing, preseed debconf for the package you are
installing. Use `private-ai-proxy-cli` in place of `private-ai-proxy` for
the CLI-only DEB.

```sh
echo 'private-ai-proxy shared/private-ai-proxy/add-repository boolean false' | sudo debconf-set-selections
```

APT sources already pointing to this repository are kept as configured. You
can also set up the repository manually before installing the package or when
you have opted out. If a package has already created the source, remove it
before replacing it with the manual setup below. When using the generated
source, edit its `Suites:` line to add or remove `beta`.

Bootstrap the repository key and verify its primary fingerprint before installing
it. The fingerprint must be `1857 9A14 41C5 278F B2B1 A943 060C 5C65 1FC4 6140`.

```sh
curl -fsSLO https://pkg.redpill.ai/private-ai-proxy-archive-keyring.gpg
gpg --show-keys --with-fingerprint private-ai-proxy-archive-keyring.gpg
```

```sh
sudo install -m 0755 -d /etc/apt/keyrings
sudo install -m 0644 private-ai-proxy-archive-keyring.gpg /etc/apt/keyrings/
curl -fsSLO https://pkg.redpill.ai/apt/private-ai-proxy.sources
sudo install -m 0644 private-ai-proxy.sources /etc/apt/sources.list.d/
sudo apt update
sudo apt install private-ai-proxy
```

For the CLI without the desktop app, install `private-ai-proxy-cli`. To opt in
to beta releases, also install the beta source.

```sh
curl -fsSLO https://pkg.redpill.ai/apt/private-ai-proxy-beta.sources
sudo install -m 0644 private-ai-proxy-beta.sources /etc/apt/sources.list.d/
sudo apt update
```

Run `pap update` for the APT upgrade command, or upgrade during your regular
system updates. The keyring in `/etc/apt/keyrings` remains available after
uninstalling the package. Repeat the key setup when the repository certificate
is rotated.

## DNF and Zypper

On DNF systems, installing or upgrading to a current desktop or CLI RPM
configures the repository in `/etc/yum.repos.d/`. DNF verifies packages with the
shipped signing key and uses HTTPS for repository metadata. A prerelease RPM
adds the beta repository alongside stable when it creates the configuration.
Future updates arrive through `sudo dnf upgrade`.

To opt out before installing, set `repo_add_once="false"` in
`/etc/default/private-ai-proxy`. The opt-out applies to both packages.
An existing manual configuration is preserved. On openSUSE, follow the manual
Zypper setup below to receive updates through `sudo zypper update`. DNF users can
also follow the manual setup to enable metadata signature verification or
configure the repository after opting out.
If a package has already created the repo file, remove it before replacing
it with the manual configuration.

Verify the repository key against the same primary fingerprint shown above.
DNF may also request confirmation of the key for repository metadata.

```sh
curl -fsSLO https://pkg.redpill.ai/key.asc
gpg --show-keys --with-fingerprint key.asc
sudo rpm --import key.asc
```

On Fedora and other DNF systems:

```sh
curl -fsSLO https://pkg.redpill.ai/rpm/private-ai-proxy.repo
sudo install -m 0644 private-ai-proxy.repo /etc/yum.repos.d/
sudo dnf install private-ai-proxy
```

On openSUSE systems:

```sh
sudo zypper addrepo --refresh https://pkg.redpill.ai/rpm/private-ai-proxy.repo
sudo zypper refresh
sudo zypper install private-ai-proxy
```

For the CLI without the desktop app, install `private-ai-proxy-cli`. For
betas, enable both repositories by repeating the repository setup with
`private-ai-proxy-beta.repo`. Run `pap update` for the DNF or Zypper upgrade
command. Remove or disable the beta repository to return to stable. Your
package manager will upgrade when a newer stable version is available.

## pacman on Arch Linux

The signed repository carries the desktop app and CLI for x86_64 and aarch64.
Download the repository key and confirm it shows a single primary key with
fingerprint `1857 9A14 41C5 278F B2B1 A943 060C 5C65 1FC4 6140`.

```sh
curl -fsSLO https://pkg.redpill.ai/key.asc &&
  gpg --show-keys --with-fingerprint key.asc
```

After verifying the fingerprint, add the key to pacman's keyring and sign it
locally. Download the stable repository snippet and append it to
`/etc/pacman.conf`.

```sh
sudo pacman-key --add key.asc &&
  sudo pacman-key --lsign-key 18579A1441C5278FB2B1A943060C5C651FC46140 &&
  curl -fsSLO https://pkg.redpill.ai/arch/private-ai-proxy.conf &&
  { printf '\n'; cat private-ai-proxy.conf; } | sudo tee -a /etc/pacman.conf
```

To install the desktop app, which includes `pap`, run the following command.

```sh
sudo pacman -Syu private-ai-proxy
```

For the standalone CLI, run this command.

```sh
sudo pacman -Syu private-ai-proxy-cli
```

Future `sudo pacman -Syu` runs upgrade Private AI Proxy with the rest of the
system. To switch to beta, download
`https://pkg.redpill.ai/arch/private-ai-proxy-beta.conf`, replace the entire
`[private-ai-proxy]` section with its contents, and run `sudo pacman -Syu`.
Configure just one of these sections. The beta repository carries whichever
release is newer between stable and beta. To return to stable, replace
`[private-ai-proxy-beta]` with the stable snippet. Pacman will upgrade any
installed beta when a newer stable version is available.

To uninstall, use `sudo pacman -R private-ai-proxy` or
`sudo pacman -R private-ai-proxy-cli`. If you no longer use the repository,
remove its section from `/etc/pacman.conf` and delete its trusted key with
`sudo pacman-key --delete 18579A1441C5278FB2B1A943060C5C651FC46140`.

## Desktop app and native packages

On macOS, install the desktop app from the
[Mac App Store](https://apps.apple.com/app/private-ai-proxy/id6814051406) or
download the signed DMG from
[GitHub Releases](https://github.com/Dstack-TEE/private-ai-gateway/releases).
GitHub Releases also provides signed Windows NSIS installers, Linux DEB, RPM,
and Arch packages for the desktop app and CLI, and portable CLI archives.

### Verify Linux packages

Download `SHA256SUMS` and `SHA256SUMS.asc` alongside the packages. Download the
Linux public key as `linux-signing-key.asc` from the build commit linked in
the release notes. Verify that its primary fingerprint matches
`1857 9A14 41C5 278F B2B1 A943 060C 5C65 1FC4 6140` before using it.

```bash
gpg --show-keys --with-fingerprint linux-signing-key.asc
gpg --dearmor --output private-ai-proxy-archive-keyring.gpg linux-signing-key.asc
gpgv --keyring "$PWD/private-ai-proxy-archive-keyring.gpg" SHA256SUMS.asc SHA256SUMS &&
  sha256sum --ignore-missing --check SHA256SUMS
```

For an RPM, import the trusted key and verify the embedded package signature.
Set `rpm_file` to the desktop or CLI filename you downloaded.

```bash
sudo rpm --import linux-signing-key.asc
rpmkeys -Kv "$rpm_file"
```

Confirm that the signature reports `OK`, then run `sudo rpm -U "$rpm_file"`.

For an Arch package, set `arch_file` to the downloaded package basename.
Save its matching `.pkg.tar.zst.sig` as `$arch_file.sig.download` so pacman
leaves verification to `gpgv`. Use the shipped keyring. For a first install or
an upgrade from an older package without a keyring, use the keyring you created
above from the verified public certificate.

```bash
keyring=/usr/share/keyrings/private-ai-proxy-archive-keyring.gpg
if [ ! -f "$keyring" ]; then
  keyring="$PWD/private-ai-proxy-archive-keyring.gpg"
fi
gpgv --keyring "$keyring" "$arch_file.sig.download" "./$arch_file" &&
  sudo pacman -U "./$arch_file"
```

The commands use the default Arch policy that permits local installs after
external verification. Use the signed checksum list to verify downloaded
DEBs. DEBs also ship the binary keyring for APT repository metadata
verification.

## Update

For direct releases, `pap update` verifies the target release's OpenPGP-signed
`SHA256SUMS` and the installer or package before stopping the background service. The
updater has its own verifier. The verified installer checks its archive against
the same list. The target release must publish signed checksums.

The install scripts automatically write or refresh `.private-ai-proxy-receipt`
next to the executable on each normal upgrade. Only Unix script installs last
laid down by an older installer without receipt support need a one-time rerun
with their original install and bin directories. Linux native packages and the
Homebrew formula are detected through their package managers. `pap update`
recognizes both automatic and manual repository setups when the source is enabled.

| Installation | How to update |
| --- | --- |
| macOS or Linux install script | Run `pap update`, or use **Install Update** in Settings > About of the web UI. If a managed command link is missing from PATH, rerun the [installer](#macos-and-linux) with the original directories. |
| Linux DEB package | The signed repository is enabled by default. Run `sudo apt update && sudo apt upgrade`. If you opted out, use Settings > About or `pap update` for direct updates. |
| Linux RPM package | DNF enables the package repository by default. Run `sudo dnf upgrade`. On openSUSE, [add the repository manually](#dnf-and-zypper) and run `sudo zypper update`. Without a repository, use Settings > About or `pap update` for direct updates. Older desktop RPMs may need a [manual upgrade](#verify-linux-packages) first. |
| Arch package with the pacman repository | Run `sudo pacman -Syu`. |
| Arch package without the pacman repository | Run `pap update` for both desktop and CLI-only installs. For manual installation, follow [Verify Linux packages](#verify-linux-packages). |
| npm, pnpm, Bun, or Yarn Classic | Run `pap update` and follow the command for your package manager. The npm command uses the prefix where this copy is installed. On Windows, stop the background service with the first command before running the package manager to unlock the executable. |
| Homebrew | For the CLI, run `pap update` to see the formula upgrade command. For the app, run `brew upgrade --cask dstack-tee/private-ai/private-ai-proxy`. |
| Windows PowerShell installer | Run `pap update`. After the CLI exits, the verified installer replaces it in its existing installation directory. |
| Desktop app | Check for updates in Settings > About. For Mac App Store installs, use the App Store. |

Starting with 0.14.0, APT, RPM and Arch package upgrades queue a graceful
restart for a running systemd user service, preserving the protection session
and connected-agent configuration. Configuring a DEB also queues the restart
when `dpkg` replaces the desktop package with the CLI package or vice versa,
or when a first DEB install finds a running systemd user service from the
install script. A stopped service stays stopped. The upgrade can finish while
the service is still draining. Pacman prints a reminder to reopen the app for
desktop packages. If you left the 0.13.0 desktop app open during the upgrade, it
still shows the old `pap service start` message. Quit and reopen the app. From
0.14.0 onward, an app left open during an upgrade shows **Restart required**
with a **Restart App** button. If the backend runs outside systemd or your version
of systemd lacks cross-user access, run `pap service restart` to switch a running
backend to the new version.

Switching between the desktop and CLI packages with APT or DNF runs the
outgoing package's uninstall cleanup. This stops protection and restores the
agent settings managed by Private AI Proxy, including removing provider entries
it created. After installing the other package, run `pap start` as your usual
user, or open the desktop app and choose **Start Protection** if protection
is off. Reconnect any agents you want to use with protection.

## Uninstall

Uninstalling the desktop or CLI package removes any APT or DNF repository file
created by the package. Use `sudo apt purge private-ai-proxy` (or
`private-ai-proxy-cli`) to also clear its debconf configuration. The RPM opt-out
in `/etc/default/private-ai-proxy` persists until you remove it.

To remove a Linux package repository after uninstalling the desktop app or CLI,
remove the configuration for the channels you enabled.

- APT: Remove `/etc/apt/sources.list.d/private-ai-proxy.sources` and, if enabled,
  `/etc/apt/sources.list.d/private-ai-proxy-beta.sources`. Then remove
  `/etc/apt/keyrings/private-ai-proxy-archive-keyring.gpg` and run `sudo apt update`.
- DNF: Remove `/etc/yum.repos.d/private-ai-proxy.repo` and, if enabled,
  `/etc/yum.repos.d/private-ai-proxy-beta.repo`.
- Zypper: Run `sudo zypper removerepo private-ai-proxy` and, if enabled,
  `sudo zypper removerepo private-ai-proxy-beta`.
- pacman: See [pacman on Arch Linux](#pacman-on-arch-linux) to remove the
  repository section and its key.

Before removing a CLI installation without a removal hook, quit the desktop
app if open and run the following as the user who ran Private AI Proxy. If
login supervision is unavailable, continue with the stop and offline restore.

```sh
pap --yes service disable --for-uninstall
pap --yes service stop
pap --yes stop --offline --for-uninstall
```

| Installation | How to remove it |
| --- | --- |
| macOS or Linux install script | Delete the `pap`, `aci`, and `private-ai-proxy` links from the [installer's bin directory](#macos-and-linux) and remove its versioned installation directory. |
| Linux DEB or RPM package | Remove `private-ai-proxy-cli` or `private-ai-proxy` with the package manager. Current packages attempt the cleanup above automatically while preserving the login preference. |
| Arch package | Run `sudo pacman -R private-ai-proxy-cli` or `sudo pacman -R private-ai-proxy`. See [pacman on Arch Linux](#pacman-on-arch-linux) to remove the repository and its key. |
| npm | Run `npm uninstall --global private-ai-proxy`. |
| Homebrew | Run `brew uninstall dstack-tee/private-ai/private-ai-proxy` for the CLI or add `--cask` for the app. |
| WinGet CLI | Run `pap service stop` before `winget uninstall --id DstackTEE.PrivateAIProxy.CLI --exact`. The running background service keeps its executable open and prevents WinGet from removing the package. |
| Windows PowerShell installer | Run `pap --yes cli uninstall` to remove its PATH registration, then delete the [CLI install directory](#windows). |
| Desktop app | On Windows, use **Settings > Apps > Installed apps**. On macOS, choose **Stop Background Service and Quit**, turn off login supervision as described in [CLI distribution](../apps/desktop/docs/cli-distribution.md) if enabled, then move the app to Trash. |

Linux package removal continues if a cleanup step fails. Package switches may
trigger cleanup if the package manager removes the conflicting package. A dpkg
replacement reported as `in-favour` of the other Private AI Proxy package skips
cleanup.

If you already removed the CLI and an agent still points to the Local API,
reinstall the same package or use another `pap` installation to retry
`pap stop --offline --for-uninstall` with the original user data. If you explicitly disabled
login supervision before uninstalling, `pap service enable` turns it back on
after reinstalling.
