# Live end-to-end test

Tests a Linux x64 desktop package against the live RedPill service
with every supported coding agent: Claude Code, Codex, DeepSeek Harness,
OpenCode, Pi, Oh My Pi, OpenClaw and Hermes. `Desktop live E2E` (`.github/workflows/desktop-e2e.yml`)
runs it nightly and before tagging any beta or stable release
([Live end-to-end test](../docs/distribution.md#live-end-to-end-test)).

`run.sh` verifies the package against the release's `SHA256SUMS` and starts a
fresh `ubuntu:24.04` container. There it installs the package, Node.js and
each agent with the agent's official installer as an unprivileged user. It
checks that every agent reports its resolved version, and runs each agent once
so that it creates the configuration folder Private AI Proxy detects. Once no
process of that user is left running, `agents.test.mjs` (`node:test`) starts
protection with a RedPill profile and checks, for each agent:

1. it is detected;
2. after a user setting is written to its configuration and
   `pap agents connect <id> --model z-ai/glm-5.3-flash`, the agent's one-shot
   command replies `PAP-OK` through its default model (surrounding quotes,
   `*`, backticks and trailing punctuation are ignored);
3. every usage record the reply created is HTTP 200 and Verified;
4. `pap agents disconnect` keeps that user setting and restores the rest of
   the agent's configuration files, apart from the provider definitions kept
   by design;
5. the agent's old token gets 401.

It also saves a second profile, `redpill-alt`, for the same service and key,
and switches back to `redpill` if adding it changed the active profile. With
the agents that passed connected again, the test asks `run.sh` to disconnect
the container from its Docker network, confirms the service is unreachable,
and runs `pap profiles use redpill-alt`, which restarts protection on a
profile it cannot verify now. The phase must be `reconnecting` or
`interrupted`, each agent's configuration must still point at the Local API,
every agent token and the Local API client token must get 503
`gateway_not_verified`. Once it observes the failed verification, the test
snapshots usage, sends those probes, and checks that no newly recorded request
left the device; a failure lists each such request with its agent, time and
status. Releases up to 0.2.0-beta.11 withdraw agent tokens during an outage
and answer 401 instead, so that check fails for them. After the network is
reconnected, protection must be Protected again within three minutes, with the
tokens accepted and a real reply through one agent. Finally, `pap stop` must
restore every agent and revoke every token, and `pap service stop` must leave
them restored.

When an agent's one-shot command times out or does not reply `PAP-OK`, the
failure shows why: the last 40 lines of its stdout and stderr and its latest
new usage record for that reply (HTTP status, verification and detail), with the
API key, agent tokens and anything shaped like a credential masked.

The reply keeps its normal 240-second timeout. A timeout reports an unfinished
upstream response, including the model and agent, only when the latest new
usage record reached the service (`leftDevice: true`), returned HTTP 200 and
still has verification pending (`null`). Before
starting the reply, the test snapshots that agent's usage record IDs; older
records are excluded even if they share the reply's timestamp. If that snapshot
cannot be read, the failure keeps the usual timeout message and reports usage
as unreadable. Upstream failures appear as `UPSTREAM` in the summary's reply
column. No replies are retried.

On failure, a run of at least 500 identical non-whitespace characters in either
output stream adds an informational line with the character and full run
length. Output content never stops the command or classifies an upstream
failure: long base64 values, separators and progress bars can be legitimate.

The output ends with one row per agent and the result of each phase.

The version resolver and reply diagnostics have offline tests (no API key or
Docker required):

```sh
node --test apps/desktop/e2e/resolve-versions.test.mjs apps/desktop/e2e/reply.test.mjs
```

## Run locally

Requirements: Node.js 22+, Docker, `sha256sum`, `jq`, and the GitHub CLI for release or workflow-artifact downloads.
Nothing is built. Containers are removed afterwards.

```sh
export PAP_E2E_API_KEY=...          # a RedPill API key
apps/desktop/e2e/run.sh             # the newest desktop-v* release
apps/desktop/e2e/run.sh --tag desktop-v0.2.0-beta.11
apps/desktop/e2e/run.sh --deb path/to/private-ai-proxy-0.2.0-linux-x64.deb
apps/desktop/e2e/run.sh --agents opencode --opencode-v2   # OpenCode 2 only
apps/desktop/e2e/run.sh --systemd --matrix ubuntu-deb-opencode
apps/desktop/e2e/run.sh --systemd --run 46130472381 --matrix arch-pacman-opencode
unset PAP_E2E_API_KEY
```

`--agents` installs and tests only the listed agent ids. `--opencode-v2`
installs OpenCode 2 with its own installer instead of OpenCode 1; both provide
the `opencode` command, so the workflow tests OpenCode 2 in a second job with
`--agents opencode`.

`--deb` needs the package's `SHA256SUMS` in the same directory. The key is
piped to the test's stdin and from there only to `pap profiles add
--key-stdin` inside the container: it is never an argument, printed, or
written outside the container. The processes that see it (`node` and `pap`)
run from root-owned absolute paths with the system `PATH`; only the agents
search the directories their installers write to (`AGENT_PATH`). A run
takes about 10 minutes and sends about a dozen tiny prompts.

`--systemd` runs the supervised-user-service matrix in disposable systemd
containers. Use `--packages DIR` with a package-only artifact downloaded by
CI, or `--run` for a completed `desktop-native.yml` package-only workflow run.
Both paths verify `SHA256SUMS` or the GitHub artifact digest before
installation. Use `--tag` for a published release. The script row can also
use the checkout's installer with the CLI archive from a package-only
artifact. The nvm/npm row uses published releases. Each row upgrades from the most
recently published stable desktop release with a lower version than the
target. Use `--from-tag` locally or `from_tag` in a dispatch to select a
different older stable release. A run with no eligible release logs the
reason and exercises clean install and uninstall.

The DEB rows cover Debian 12 and 13 and Ubuntu 22.04 and 24.04. They install
verified local packages with APT and cover resuming an unpacked upgrade with
`dpkg --configure -a`. The Ubuntu 24.04 candidate row also uses `dpkg`
to replace the CLI DEB with the desktop DEB and back while the user service
is running, and checks which executable systemd starts. The Arch row signs
both packages and a local repository with a throwaway key, requires package
and database signatures, and upgrades with `pacman -Syu`. For candidate
packages, it also checks that `pap update` shows that command while offline.
The native package rows check that the package manager replaces active
backends before any `pap` command and leaves stopped and disabled user units
inactive. They compare the persisted session and OpenCode configuration
across the restart and exercise the helper without a user manager. The Arch
row checks two active users, that the hook skips a chroot, and that candidate
CLI and desktop upgrades print zero and one reopen reminders, respectively.
The AlmaLinux 9 row exercises DNF on
Enterprise Linux 9.
The Fedora 41 row covers the
local-file DNF upgrade. Fedora 43 also uses DNF for the unsigned same-run
packages in the pre-tag gate. On a signed tag run, Fedora 43 runs
`rpm -U <file>` with stock RPM 6 settings and no pre-imported key, as the
0.11.1 updater did. The row requires exit code 0 and a `NOKEY` warning for
key `e90a5ec37b792504`. A fresh container repeats the upgrade with
`%_pkgverify_level signature`. When RPM rejects the package with `NOKEY`,
the harness prints the documented import command, imports the key and
retries the upgrade. Both variants check the upgraded lifecycle through
uninstall.

The script row checks the new install receipt and, for targets with installer
restart support, checks that the installer replaces the running backend before
reboot. It checks that a live session resumes without `pap start`. For older
published targets it checks the documented stopped state and runs `pap start`
before the relogin check. The npm row installs the exact target version into
the same nvm prefix. The default `NODE_VERSION=latest` for this installation
resolves to the latest Node 24 release. All rows check the CLI version, that
the enabled login service starts the upgraded backend, and that a saved
Private AI Proxy preference survives. Live runs connect OpenCode and make a
request before the upgrade, then check the connection and make a request after
relogin.
The installed CLI supplies the RedPill preset during profile setup, so the
upgrade exercises the previous release's saved profile.
Keyless runs compare the user's OpenCode configuration. Afterward the
package removal hook or the documented script/npm uninstall sequence must
remove the service and command links and strictly restore the user's
OpenCode configuration.

For a failed systemd row, download the `systemd-failure-<job>-<row>` artifact
from the workflow run. It contains the available PAP status, doctor output,
systemd unit properties, and the tail of the user-unit journal. The harness
withholds files containing the live API key. Local runs print the path to
the retained evidence directory.

The full no-tag workflow builds the current Linux x64 and arm64 packages.
The live agent and systemd package rows use the Linux x64 artifacts.
Nightly and manual no-tag runs check the hosted shell installer and nvm/npm
against the latest published stable desktop release if one exists. When
a dispatch supplies `tag`, all selected systemd rows use that published
release. The shell installer receives the exact version and its channel,
and the npm row installs
`private-ai-proxy@<version>` from the registry. A manual dispatch on a branch
other than `main` or with `skip_request: true` runs the install rows without
the live key.

## Release gate

The **Release gate** job runs on `main` for a full, manually dispatched live run
without a tag. Nightly runs skip the deprecated `macos-x64` rows, so they have
no gate.
It requires all same-run package builds, both live agent jobs, the Linux
systemd rows, macOS DMG, Windows NSIS and the Windows script rows to pass.
[Pre-tag runbook](../docs/distribution.md#pre-tag-live-e2e-gate)

Published-stable jobs appear as `published stable <version> channel check`
and report the health of the published channels independently of the gate.
A channel check failure can make the overall workflow red while **Release
gate** passes. Tagged dispatches test the requested version wherever the
channel can install it.

## macOS and Windows installs

Desktop live E2E runs the following rows on GitHub-hosted runners. Select a
single row with `matrix` on a manual dispatch, or set it to `native` to run
every macOS and Windows row.

| Row | Package source |
| --- | --- |
| `macos-arm64-dmg`, `macos-x64-dmg` | Same-run or tagged release DMG, copied to `/Applications` |
| `windows-x64-nsis`, `windows-arm64-nsis` | Previous stable, then the same-run or tagged installer in silent `/UPDATE` mode |
| `macos-arm64-homebrew`, `macos-x64-homebrew` | Official Homebrew formula |
| `windows-x64-script`, `windows-arm64-script` | Previous stable, then the checkout's PowerShell installer and same-run CLI archive. The published row uses the official hosted installer |

With a `tag` input, the DMG and NSIS rows verify the tagged release's
installers against `SHA256SUMS`, and the Windows script uses the exact version
and its channel. Without `tag`, those desktop installers come from the current
run. The published script and Homebrew rows use the latest stable `desktop-v`
tag. The candidate Windows script rows check that the installer itself restarts
the running backend and preserves settings and OpenCode configuration. The
matrix annotates the run with Homebrew skips when the requested version is
a beta or the tap has yet to update to the requested stable version.

The NSIS rows verify both installers when they come from a published release.
They request the same backend shutdown mode as the in-app updater, then run
the installer and replay the login entry. Same-run installers must also refuse
`/UPDATE` while the old backend is running, and, when a PREINSTALL check fails
in `/UPDATE /R` mode after that shutdown, relaunch the installed app so it
restarts the backend. The tests check the updated CLI
and backend versions, Windows Open at Login, the user preference and the
OpenCode configuration. Live NSIS runs also check that the OpenCode connection
and verified protection resume. The same-run NSIS rows reinstall the candidate
silently and use `/P` to upgrade with a newer setup bundle containing the same
candidate binaries. Both paths must replace a running backend and preserve its
session on live runs. A reinstall
over a stopped backend must leave it idle. The DMG rows cover installation only. The
macOS in-app upgrade uses a separate app bundle archive. The native host
checks for updates, downloads the archive and verifies its signature.

The macOS rows inspect the backend's LaunchAgent and replay a login with
`launchctl bootout` and `bootstrap`. The Windows desktop rows replay the
quoted HKCU `Run` command and check that it starts the installed backend. The
Windows standalone CLI has no login registration. Windows rows exercise the
backend's session-preserving `pap service restart`.

Pull requests and dispatches off `main` run without a key. They check the
installed aliases, backend start and restart, `pap doctor`, uninstall, and
that cleanup preserves an existing OpenCode configuration. Schedule and
dispatch on `main` also use `PAP_E2E_API_KEY` from `desktop-e2e` to verify a
profile and exercise OpenCode before and after restart. These runs leave
OpenCode connected and check that uninstall restores the original config and
removes the PAP-created provider. Pass `skip_request: true` to dispatch just
the native smoke on `main` with `matrix: native`.

Manual cleanup uses `pap --yes service disable --for-uninstall`,
`pap --yes service stop`, and `pap --yes stop --offline --for-uninstall`.
A row fails if its published CLI lacks a required flag. Uninstall must restore
the original OpenCode configuration.

Dispatch `Desktop live E2E` with `matrix: windows-winget` and leave `tag`
empty to test the current Windows x64 artifacts without an API key. The row
uses the same manifest generator as stable submissions and serves the EXE
and ZIP from loopback on the runner. It verifies silent install and uninstall
of both packages, plus CLI aliases, backend start and Doctor. The disposable
runner uses the [winget-pkgs sandbox setting](https://github.com/microsoft/winget-pkgs/blob/master/Tools/SandboxTest.ps1)
for the unsigned installer prompt.

## Versions

`versions.env` defaults Node.js, Bun and every agent to `latest`, one line
each. Before starting the container, `run.sh` resolves each channel to an exact
release from its installer's official source: npm's `dist-tags.latest`, Claude
Code's native release channel, OpenCode 2's update API, GitHub's latest release
for Bun and Hermes, and nodejs.org's release index for Node's 24.x line.
`OPENCODE_VERSION` selects OpenCode 1 and `OPENCODE_V2_VERSION` OpenCode 2.
Lookups retry network errors, HTTP 429 and 5xx up to three times, waiting
one, two and four seconds; an exhausted lookup fails the run before installation.
The versions under test appear at the start and in the final summary, including
when installation fails. Installers still have to report those exact versions.
The Codex catalog baseline (`agent-bridge/resources/codex/manifest.json`) is
reviewed and refreshed separately; the test deliberately exercises the latest
Codex against it.

To reproduce a run, set exact versions in `versions.env` or override them in
the environment, which takes precedence, for example
`CODEX_VERSION=0.163.0 apps/desktop/e2e/run.sh --tag desktop-v0.6.1`.
Hermes uses its release tag (for example `HERMES_VERSION=v0.22.2`) and that
tag's own `scripts/install.sh`, since the current installer expects the current
source tree. Its Python dependencies come from the tag's hash-verified
`uv.lock`. npm transitive dependencies intentionally follow the current
releases; there is no publish-date cutoff.
Claude Code and OpenCode self-updates are off (`DISABLE_AUTOUPDATER`,
`OPENCODE_DISABLE_AUTOUPDATE`), and so is DeepSeek Harness telemetry
(`DSH_TELEMETRY_DISABLED`). DeepSeek Harness is installed from npm without its
install scripts; its one-shot command is `dsh headless`. For dsh the reply step
also checks the composed configuration with `--dump-config`: `acp` and the
default model point at the Local API, the headless credential store is enabled,
DeepSeek web search is disabled, and the
shipped `acp` row still has only `provider` and `model`, the fields the
connection replaces. It also replays the connected provider through a
`--patch` overlay against a local recorder. That must receive no
`max_completion_tokens` and no `developer` message, and `max_tokens` when the
model declares an output limit.

The installer scripts are not checksummed. Apart from Hermes', they are
served from unversioned URLs and change independently of the agent release
they install, so a pinned checksum would fail on unrelated installer edits.
The installed version check catches an installer that ignores its pin.
