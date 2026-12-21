# Private AI Proxy CLI distribution

Private AI Proxy has one CLI, `pap`; [CLI](cli.md) lists its commands and
aliases. The desktop app packages and the standalone CLI packages contain the
same three executables, and none ships a separate `aci` executable:

- `private-ai-proxy`: canonical CLI executable, background service client and integrated ACI
  verifier (normally invoked as `pap serve`).
- `private-ai-proxy-service`: persistent per-user background service.
- `private-ai-proxy-helper`: local agent credential helper.

The background service resolves `private-ai-proxy` and the helper next to the canonical
`private-ai-proxy-service` executable. The CLI resolves `private-ai-proxy-service` next to the canonical
`private-ai-proxy` executable. These sibling paths are a packaging contract, not a PATH
lookup.

## Desktop App Packages

| Platform | Desktop app package | Executable location | CLI registration |
| --- | --- | --- | --- |
| Windows | NSIS | The three executables are siblings in the selected app directory | The installer calls `private-ai-proxy cli install`. It records ownership only when it inserts a current-user PATH entry. |
| macOS | Separate arm64 and x64 DMG apps (only the Mac App Store build is Universal) | `Private AI Proxy.app/Contents/MacOS` | The app registers the bundled CLI automatically on startup without elevation. |
| Linux | DEB, RPM, or Arch package | `/usr/bin` | The package manager owns all three paths; no registration command is required. |

When updating a Windows desktop installation in place and the installed CLI supports upgrade resume,
the installer stops the running background service in update mode and starts it
from the upgraded installation. This preserves the protection session and agent
settings. A stopped background service stays stopped. The standalone uninstall
hook calls `private-ai-proxy --yes service disable --for-uninstall`, then
`private-ai-proxy --yes service stop`, before removing files. It then calls
`private-ai-proxy --yes stop --offline --for-uninstall`, which restores agents that a background service
that was not running left pointed at the Local API and completes uninstall
provider cleanup. For an in-app update, the app stops the background service in update
mode, keeping agents pointed at the Local API for the next background service. The
native host runs the installer with `/UPDATE`, which checks that the background service
has exited and holds the instance lock through file replacement.
Silent setup (`/S`), a passive upgrade to a newer version (`/P`), and
choosing **Do not uninstall** on the interactive maintenance page can update
in place. **Uninstall before installing** and a same-version passive reinstall
run the old uninstaller first. The uninstaller stops the service and restores
agent settings. In-place replacements of older releases without upgrade resume
also stop the service and restore agent settings. The installer holds the
[`startup.lock` installer gate](client-architecture.md#lifecycle) through
file replacement, including after the updater UI exits. The hooks never use
`setx`, rewrite an unrelated PATH entry, kill processes by image name, or elevate themselves. A conflicting
unrelated `private-ai-proxy.exe` aborts installation. The Windows workflow contains native
install/status/uninstall checks, but successful execution on the Windows CI
runner and a fresh interactive-terminal PATH check remain release gates.

On macOS, the app attempts user-level CLI registration asynchronously on startup
after it is launched from a stable location. It does not register while running
from a mounted disk image or App Translocation. Registration does not block the
window or gateway. Settings > Command Line retains startup errors and supports
retrying after the app is moved. Removing the command there disables automatic
registration until the user installs it again.

With the background service running, CLI-only users can disable the same preference with
`pap --yes settings set auto-cli-registration false` before `pap cli uninstall`.

The registration is idempotent and never replaces an unrelated command. To
register manually without opening the app:

```bash
"/Applications/Private AI Proxy.app/Contents/MacOS/private-ai-proxy" cli install
```

The preferred command path is `~/.local/bin/pap`; `private-ai-proxy` and `aci`
are installed beside it. All three resolve to the canonical executable.
Registration does not edit shell startup files, so the user
must add `~/.local/bin` to PATH if needed. `--directory` accepts an existing,
current-user-owned directory that is not writable by other users.
`/usr/local/bin` on macOS is reserved for an already-authorized installer or
administrator context; `private-ai-proxy` never requests elevation itself.

## Standalone CLI

Every platform publishes a portable archive containing the three sibling
executables plus the `pap` and `aci` shortcuts. The optional web UI renderer
is embedded in `private-ai-proxy-service`; it adds no loose runtime files or
native desktop shell. Windows uses ZIP with `.cmd` forwarding scripts; macOS and Linux archives use tar.gz with
symlinks.

Extract each version into a fresh directory rather than overlaying older files.
Run `pap cli install` from a stable extracted location when PATH registration
is wanted.

Every alias tells the executable its name, so `aci` can print its legacy note.
Symlinks (Linux packages, archives and `pap cli install` on macOS and Linux)
carry it in `argv[0]`, and the npm package's `aci` entry passes it as `argv0`
to the native binary. A `.cmd` script cannot set `argv[0]`, so the Windows
shims, written like npm's `cmd-shim` with `setlocal` and `%~dp0`, set
`PRIVATE_AI_PROXY_ALIAS=%~n0` for the executable instead; processes the CLI
starts never inherit it, including system curl (`pap curl` replaces the CLI
process on Unix and starts and waits for curl on Windows).

Linux also publishes CLI-only DEB, RPM, and Arch Linux packages. They install the three real
executables under `/usr/libexec/private-ai-proxy` and package-owned
`/usr/bin/private-ai-proxy`, `pap` and `aci` symlinks. This relies on `private-ai-proxy` canonicalizing itself before it
locates `private-ai-proxy-service`. [nfpm](https://nfpm.goreleaser.com/) builds
every Linux package, desktop app and CLI-only, in all three formats
(`scripts/package-linux.mjs`). The desktop app package includes the CLI, so it
provides `private-ai-proxy-cli`, and each package conflicts with the other; the
DEBs also declare `Replaces` so dpkg swaps one for the other (Debian Policy
7.6.2). RPM and Arch packages declare no `Obsoletes` or `replaces`, which would
swap them on every system upgrade. The packages do not check for running
processes; [Updates by installation](distribution.md#updates-by-installation)
explains why and what happens to a running background service. The in-app updater
pauses the user-owned background service before invoking the native installer and preserves an
active session so protection can resume after fresh verification when the app
restarts.

Linux CLI archives, npm packages and CLI-only Linux packages use static musl
executables. They do not load glibc or NSS modules. musl ignores glibc
`nsswitch.conf` modules, so LDAP/SSSD user and home lookup and mDNS are
unavailable. Account and home directory lookup follows the environment and
standard library behavior, so `HOME` must be set when no passwd entry is
available. If the home directory cannot be determined, commands fail with
`Cannot determine the home directory`.

Installed Linux desktop packages and direct macOS app bundles automatically
register the background service with the user's service manager. On supported CLI installations the first
successful `pap start` registers it. The background service starts at login and after a
crash. A shutdown signal while supervised preserves its protection session
and agent routing, and protection resumes after verification on the next start.
`pap service disable` stops the background service, ends protection, restores agents, and
turns off supervision. Before uninstalling a supervised desktop app or CLI,
run `pap service disable --for-uninstall`. The uninstall form removes provider
entries PAP created while preserving pre-existing provider settings.

Automatic registration skips shells with agent or proxy settings such as
`HTTPS_PROXY`, `ALL_PROXY`, or `NO_PROXY`. The desktop app or `pap start` reports
the variables that caused the skip once per installation. Configure those
variables in the service manager's environment first, then run
`pap service enable` to opt in. PAP path overrides keep automatic supervision
off and require the default PAP paths for `pap service enable`.

| Installation | Registration | Runs |
| --- | --- | --- |
| Linux desktop or CLI DEB, RPM, Arch package | the package's `/usr/lib/systemd/user/private-ai-proxy.service` | `/usr/bin/private-ai-proxy-service --supervised` for the desktop or `/usr/libexec/private-ai-proxy/private-ai-proxy-service --supervised` for the CLI |
| Linux npm, install script, archive | `$XDG_CONFIG_HOME/systemd/user/private-ai-proxy.service` (defaults to `~/.config/systemd/user/`), written with the same settings | `<command> service run` |
| Direct macOS app | `~/Library/LaunchAgents/org.dstack.private-ai-proxy.backend.plist` | `<App>.app/Contents/MacOS/private-ai-proxy service run` |
| macOS npm, install script, Homebrew, archive | `~/Library/LaunchAgents/org.dstack.private-ai-proxy.backend.plist`, with `RunAtLoad` and `KeepAlive` on a failed exit | `<command> service run` |

`<command>` is the entry on `PATH` that links to the installed command, which
install scripts and Homebrew keep across upgrades, or else the command's own
path, which npm keeps within the same global prefix. `pap start` registers by
itself when one of those holds. For an archive used directly, run `pap service
enable`. Before moving an archive or changing the npm global prefix, run
`pap service disable` from the old installation, then `pap service enable`
from the new one. If the old installation is already gone, remove its
registration after checking which command it runs.

PAP owns a generated unit or plist only when its contents and file identity
match the ownership record in PAP's data directory. An identical file created
by hand, managed by another tool, or generated by an earlier draft build counts
as user-owned. To switch an earlier draft registration to the new build, unload
or disable it with the service manager, remove the confirmed old registration,
and run `pap service enable`. PAP uses the installed systemd unit for native
packages and leaves that package file in place when disabling supervision.
On macOS, PAP checks the plist source and arguments of the loaded job before
starting or unloading it.

Before moving the macOS app, turn off **Start background service at login** or run
`pap service disable` from the app bundle at its current location. Moving the
bundle while enrolled leaves the LaunchAgent pointing at the old location,
which the moved app reports as foreign. Move the app back and disable the
service before moving it again. If the old location is unavailable, inspect
`~/Library/LaunchAgents/org.dstack.private-ai-proxy.backend.plist` and confirm
it points to your old Private AI Proxy app. Unload the job with
`launchctl bootout "gui/$(id -u)/org.dstack.private-ai-proxy.backend"` if it
is loaded, delete that plist, and turn the setting on from the new location.

PAP leaves a mask, per-service drop-in, or foreign registration alone. Global
policies such as Fedora's shutdown timeout can coexist with supervision.
Effective overrides to execution or to the restart policy prevent adoption.
Where no user manager is reachable, commands launch the background service directly.
Once the manager is available, `pap start` or `pap service enable` can hand
that background service over to the already enabled service. If the manager rejects the
start or the replacement misses the readiness deadline, PAP restarts the
detached background service when no replacement is running. It preserves the session and
still reports the manager error. Without systemd lingering,
the manager starts at login. PAP leaves the lingering setting alone.

`pap stop` ends protection and leaves the background service running. `pap service stop`
stops the background service and ends protection. After a supervised shutdown, it can
also restore agents and clear the saved session offline. The service manager
treats an IPC stop as a clean exit. The background service starts again the next time the user manager
starts or when you run `pap service start`. If port 4180 is busy, the background service
remains available for status and configuration so you can free the port or
choose another. Rerunning the install script for a release that supports
installer restarts keeps the protection session and agent routing, as
`pap update` does on macOS and Linux. The Unix script switches the command
links before restarting the background service. If the restart fails, the new version
is already installed. Run `pap start` if protection is down. If the old background service
is still running, rerun the installer with the same options.

The PowerShell script stops the background service in update mode before replacing its
directory and starts the new background service afterward. An idle installation stays idle.
Earlier target releases, including 0.12.0, still use `pap service stop`.
Run `pap start` after installing one of those targets to turn protection back on.

A plain `systemctl --user restart` would find that background service holding the instance
lock: the unit's background service exits with status 75 (already running), and
`RestartPreventExitStatus=75` keeps systemd from retrying it. Both the desktop
app and its CLI use the same registration.

The web UI renderer comes from `npm run build:web` in `apps/desktop`, which
writes `runtime/web-dist` for the CLI package's default `web-ui` feature. Plain
Cargo builds work without it and print a warning; enabling the web UI in such a
build reports that its assets are not built. `npm run build:sidecars` builds the
bundle before compiling Rust, and CLI packaging refuses to run without it. Mac
App Store sidecars are built without default features, so they omit the web UI.

CI extracts every portable archive and CLI-only native package, then runs the
packaged `private-ai-proxy` with a private temporary app home and loopback port. The smoke
starts the sibling `private-ai-proxy-service`, checks status, persists an appearance setting,
stops it, and verifies repeated query-only status remains `not_running`. It does
not configure a provider or access credentials.

## Release Contract

Releases are cut by merging the release-please PR. The release tag then builds
and publishes the GitHub release, the updater feeds, the Mac App Store build
(stable only) and npm; see
[Release orchestration](distribution.md#release-orchestration) and
[npm distribution](../npm/README.md#release). The official shell installers
read the updater feeds, so they need no release step. The Homebrew tap
[`Dstack-TEE/homebrew-private-ai`](https://github.com/Dstack-TEE/homebrew-private-ai)
is not part of the tag pipeline; the
[install guide](../../../docs/private-ai-proxy-install.md#homebrew) explains
how it is updated.

`Desktop Native Shell` is also the package-smoke entry point. A manual run on a branch
builds unsigned test packages of the committed version and never creates a
release; `package_only` skips the full verification.

- Tags are `desktop-v<semver>` and titles are `Private AI Proxy v<semver>`.
- Beta versions use `x.y.z-beta.n`; stable versions use `x.y.z`.
- Release notes are the release's `CHANGELOG.md` section, which the release
  job places with `scripts/release-notes.mjs` between the download links
  (installers and CLI archives per platform, and the Mac App Store for stable
  versions) and the integrity details below. GitHub also lists the
  assets, including `SHA256SUMS` and its OpenPGP signature `SHA256SUMS.asc`.
  Follow the [Linux verification steps](../../../docs/private-ai-proxy-install.md#verify-linux-packages)
  to verify the checksum list and downloaded assets.
  `gh attestation verify <file> --repo Dstack-TEE/private-ai-gateway` checks
  their build provenance. With `--predicate-type https://cyclonedx.org/bom` it
  checks a package's CycloneDX SBOM attestations instead.
- Public assets use `private-ai-proxy-<version>-<platform>-<arch>.<format>` or
  `private-ai-proxy-cli-<version>-<platform>-<arch>.<format>`.
- Stable Private AI Proxy releases become the repository's Latest release. Beta releases
  and updater-feed releases never replace Latest. Stable releases also advance
  the beta updater feed when they are newer than its latest beta.

Windows Authenticode signing is optional. When `WINDOWS_CERTIFICATE` (a base64
PFX) and `WINDOWS_CERTIFICATE_PASSWORD` are configured in the protected
environment, CI imports the certificate only for the Windows package job. Tauri
signs the application, bundled executables, and NSIS installer during packaging;
CI verifies the resulting signatures and removes the certificate afterward.
Unsigned Windows builds are valid release artifacts but may trigger stronger
SmartScreen warnings. macOS direct-download builds are signed with a
Developer ID certificate and notarized.

Linux release RPMs carry embedded signatures and install the armored public
certificate. Arch releases ship detached `.pkg.tar.zst.sig` files. DEB and
Arch packages install the binary keyring for APT or `gpgv`.
See [Linux release signing](distribution.md#linux-release-signing) for the
release order and key rotation procedure.

## Updates

[Updates by installation](distribution.md#updates-by-installation) describes
how every installation updates.

| Installation | Updates |
| --- | --- |
| DEB | Downloads configure the signed APT repository by default. Use `apt upgrade` after refreshing the package lists. |
| RPM | Downloads configure the repository on DNF systems. Use `dnf upgrade`. On openSUSE, add the repository manually and use `zypper update`. |

`pap update` shows the upgrade command for both automatic and manual
repository setups. See the [APT](../../../docs/private-ai-proxy-install.md#apt-on-debian-and-ubuntu)
and [DNF and Zypper](../../../docs/private-ai-proxy-install.md#dnf-and-zypper)
instructions for opting out.

AppImage is intentionally unsupported. Its temporary mount cannot provide a
stable executable lifetime for a background service that survives the UI process. Existing
AppImage installations cannot automatically change bundle type and require a
manual migration to a native package.

Arch packages use the standard `.pkg.tar.zst` format for x86_64 and aarch64.
Install `private-ai-proxy-cli` from the [signed pacman repository](../../../docs/private-ai-proxy-install.md#pacman-on-arch-linux)
to get updates with `sudo pacman -Syu`. For a GitHub Releases install,
download the package and its matching signature, verify with `gpgv` and the
release keyring, then install the local file with `sudo pacman -U`.
The [install guide](../../../docs/private-ai-proxy-install.md#verify-linux-packages)
has the commands for first installs and upgrades.
