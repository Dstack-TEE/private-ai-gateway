# Settings files

Private AI Proxy keeps every user setting in two TOML files in one settings
directory, which holds nothing else:

| File | Holds | Permissions |
| --- | --- | --- |
| `config.toml` | Profiles (without keys), the active profile, the Local API and web UI listeners, appearance, notifications, update channel, Protect on launch (`connect-on-launch`, which also protects at login when the background service starts at login), command registration | Owner-only when created; never holds a secret |
| `credentials.toml` | The user's credentials: provider API keys (manual and account sign-in) and the web UI password | Always owner-only: `0600` on macOS and Linux, a protected owner-only DACL on Windows |
| `config.schema.json` | The JSON Schema of `config.toml`, rewritten by each version | Generated |

The layout follows established tools: one `config.toml` like Cargo
(`~/.cargo/config.toml`) and Codex (`~/.codex/config.toml`), with named
`[profiles.<id>]` tables selected by `active-profile` as in Codex; secrets in a
separate owner-only `credentials.toml` like Cargo's `credentials.toml` and the
AWS CLI's `credentials`. Keys are kebab-case, like
[Cargo's configuration](https://doc.rust-lang.org/cargo/reference/config.html),
[`Tauri.toml`](https://v2.tauri.app/develop/configuration-files/) and
[Helix](https://docs.helix-editor.com/configuration.html).
[`pap settings`](cli.md#settings) names each key by its dotted path in the file,
such as `web-ui.port`.

```toml
#:schema ./config.schema.json
active-profile = "work"
appearance = "dark"

[local-api]
port = 4180

[web-ui]
enabled = true
listen-address = "127.0.0.1"

[profiles.work]
name = "Work"
provider = "custom"
remote-url = "https://gateway.example"
```

```toml
# credentials.toml
[profiles.work]
api-key = "sk-..."

[web-ui]
password = "..."
```

The service generates the web UI password when none is set; see
[Web UI](cli.md#web-ui). A `password-hash` in its place comes from an earlier
version and keeps signing in until a new password replaces it.

When you save a key or sign in, the service writes a `[profiles.work.target]`
section beside the key in `credentials.toml`. It records the provider and
normalized URL, plus the account, organization and workspace IDs when present.
If a save is interrupted or the files are synced separately, the service
withholds a mismatched key and reports the profile in `pap settings show`.
Restore the matching profile or save the intended endpoint and key together
(or sign in again). Account cleanup for the affected profile waits until the
files agree. If the profile is missing, the service ignores its bound key
and continues cleanup for unrelated profiles.

Legacy and hand-written entries without a target still work by profile ID.
Re-enter the key to bind it to its current profile.

Existing RedPill and Phala profiles with their previous preset URLs use the
Rapid endpoints when loaded. The next settings write saves the new URLs.
Version 1 profile backups with the previous preset URLs can still be imported.
Saved API keys and account sign-ins carry over.

Usage history, agent connection records, agent tokens, caches, locks and logs
are state, not settings; they stay in the app data directory. So does
`local-state.json` (owner-only), which holds secrets that describe this device
rather than the user: the values a connected agent's credential fields held
before the connection took them over (put back on disconnect), replaced
account keys this device still has to revoke, and verifiers of the browser
sessions signed in to the [web UI](cli.md#web-ui), never their tokens or the
password. Like `agent-connections.json`
beside it, it must not be copied to another device.

## Locations

| Platform | Settings directory | App data (state) |
| --- | --- | --- |
| Linux | `$XDG_CONFIG_HOME/private-ai-proxy` (default `~/.config/private-ai-proxy`) | `$XDG_DATA_HOME/org.dstack.private-ai-proxy` (default `~/.local/share/org.dstack.private-ai-proxy`) |
| macOS (direct download) | `~/.config/private-ai-proxy` | `~/Library/Application Support/org.dstack.private-ai-proxy` |
| macOS (Mac App Store) | `~/Library/Containers/org.dstack.private-ai-proxy/Data/Library/Application Support/org.dstack.private-ai-proxy/Config` | The same path without `Config` |
| Windows | `%USERPROFILE%\.config\private-ai-proxy` | `%APPDATA%\org.dstack.private-ai-proxy` |

The settings directory is always separate from state, so it can be synced as a
whole. It is `~/.config/private-ai-proxy` on every platform, the default of
the [XDG base directories](https://specifications.freedesktop.org/basedir/latest/),
so one dotfiles setup works everywhere; command-line tools such as GitHub CLI
(`~/.config/gh`) and starship (`~/.config/starship.toml`) use `~/.config` on
macOS and Windows too. Only Linux honours `XDG_CONFIG_HOME` (and
`XDG_DATA_HOME`); as the specification requires, a relative value is ignored.
On macOS and Windows an app started from Finder, the Dock or the Start menu
does not see a shell's environment, so honouring the variable there would give
the background service a different settings directory depending on how it was started.
App data follows each platform's convention (Tauri's `app_data_dir`). The Mac
App Store build is sandboxed and cannot write the real home directory, so its
settings stay in the `Config` subdirectory of its container's app directory.
`pap settings show` prints the paths in use.

Home lookup prefers `USERPROFILE` on Windows and `HOME` elsewhere, then the
other variable. When neither is set, it uses the operating system's user
profile or account database. Service logs stay in the app data directory's
`logs` subdirectory.

Set `PRIVATE_AI_PROXY_DEBUG=1` for application debug events in the CLI, desktop
shell and service log. Debug events contain diagnostics only and never request
bodies, prompts, responses, keys or tokens.

On Windows the settings directory is in the user profile, not in the roaming
`%APPDATA%`: roaming profiles and folder redirection of AppData no longer carry
the settings to other machines (sync the directory instead; see
[Syncing between devices](#syncing-between-devices)). Uninstalling with the
installer's option to delete the app data removes `%APPDATA%` and
`%LOCALAPPDATA%` data only; delete `%USERPROFILE%\.config\private-ai-proxy`
yourself to remove the settings and the credentials in `credentials.toml`.
Likewise, on macOS and Linux removing the app leaves `~/.config/private-ai-proxy`.

Overrides follow the existing `PRIVATE_AI_PROXY_*` variables:

- `PRIVATE_AI_PROXY_CONFIG_DIR`: exact settings directory (absolute path).
- `PRIVATE_AI_PROXY_DATA_DIR`: exact app data directory; without a settings
  override the settings live in its `Config` subdirectory (the Mac App Store
  build sets it to its container).
- `PRIVATE_AI_PROXY_HOME`: test home; data in `<home>/.private-ai-proxy`,
  settings in `<home>/.private-ai-proxy/Config`.

## Editing

The desktop app, the web UI and `pap settings set` all change settings through
the background service, which edits the files in place with `toml_edit`, as
`cargo add` edits `Cargo.toml`: only keys whose values changed are rewritten,
so comments, key order and formatting survive. A new `config.toml` starts with
a comment header and a `#:schema ./config.schema.json` directive, so editors
that use taplo (Even Better TOML in VS Code, Zed, Helix and others) complete
and validate keys. `pap settings schema` prints the same schema.

You can also edit either file by hand. The service watches the settings
directory (debounced, like Alacritty and Zed watch theirs) and applies saved
edits immediately, the same way the matching command would: a changed Local
API listener rebinds, a changed active profile, endpoint URL, policy or active
key restarts protection, web UI changes reopen its listener, and the desktop
app reapplies appearance and notification preferences.

A key the app does not know (a typo, or a key from a newer version) is
ignored and reported as a warning with its position
(`config.toml:4:17: web-ui.listenAddress: unknown key, ignored`) in Settings,
`pap settings show`, `pap status` and `pap doctor`; the rest of the file
applies. This is Cargo's "unused config key" warning, collected the same way
(with `serde_ignored`), and matches Alacritty and VS Code, which also warn about
unknown settings instead of rejecting the file.

The removed `require-production-os` key, at the top level or in a profile,
is silently ignored and dropped on the next settings write.

An edit that does not parse or validate is not applied: the previous settings
stay in effect, and the error, with file, line and column
(`config.toml:3:8: invalid type: string "x", expected u16`), is shown in
Settings, `pap settings show`, `pap status` and `pap doctor`. Errors about
`credentials.toml` name the position and key but never quote a value. While a
file is invalid, the app refuses to write it rather than replacing your edit;
fix and save it again. If a file is already invalid when the service starts,
there are no previous settings to keep, so it starts with the defaults for that
file (for `config.toml`: no profiles, default listeners) and shows the error,
as Alacritty and VS Code do with an invalid settings file; saving a fixed file
applies it immediately.

A write reads the file immediately before changing it and replaces it
atomically only if it still holds what was read. If you save the file in that
instant, the app's change fails with a retryable error instead of discarding
your edit, and your edit is applied by the watcher.

The app writes files atomically. A `config.toml` that links elsewhere (as GNU
Stow or chezmoi link dotfiles) is saved to the link's target with the target's
permissions, so the link stays; a read-only target is reported instead. The
watcher watches the settings directory only, so an edit made to the
target itself applies when the service next starts. The app refuses to replace
a symlinked `credentials.toml`; sync the directory rather than linking it.

## Appearance

`appearance` is `system`, `light` or `dark`. The desktop app opens its window
in the saved appearance; the web UI applies it once you sign in (the sign-in
page follows the browser).

On Linux, `system` follows GTK's light or dark preference, which WebKitGTK
uses and which does not always track the desktop's dark style (for example
GNOME's Style setting). Choose `light` or `dark` for a fixed appearance.

## Update channel

Set `update-channel` to `stable` or `beta` with `pap settings set`, or choose the
channel in desktop settings. Direct installations default to the channel of
the installed build. Installations with an APT, DNF, Zypper, or pacman
repository follow the channel configured in the package manager. See
[Updates by installation](distribution.md#updates-by-installation).

## Syncing between devices

The settings directory contains only settings, so it can be synced as a whole
(a dotfiles repository, Syncthing, a cloud folder) on every platform.

- `config.toml` is always safe to sync. Listener addresses and ports apply to
  every synced device.
- `credentials.toml` holds only the user's credentials (API keys, the web UI
  password), so it is safe to sync with `config.toml`, but it is
  plaintext: sync it only through storage you trust with those secrets.
  Otherwise leave it out and enter keys on each device.
- `config.schema.json` is generated; each version rewrites it on start.
- Never sync the app data directory: it is this device's state, including
  `local-state.json`.

## Security

`credentials.toml` is plaintext protected by file permissions, like Cargo's and
the AWS CLI's credential files: owner-only (`0600`) in an owner-only (`0700`)
directory on macOS and Linux. On Windows every write gives it a protected DACL
granting access only to you, LocalSystem and Administrators (what
`icacls /inheritance:r` sets and OpenSSH for Windows requires of private keys),
so it stays owner-only even when `PRIVATE_AI_PROXY_CONFIG_DIR` points outside
your profile. Every write replaces the file with one that is owner-only before
it moves into place, whatever the permissions of the file it replaces, so
there is no moment when another user can read it; `pap doctor` warns when
another user can read the file, on every platform. `local-state.json` in the
app data directory gets the same treatment, and so do agent tokens, which are
owner-only from the moment they are created. Neither file is ever shown by the app:
`settings show`, `status`, diagnostics and logs omit their contents.
Anyone who can read your files as you can read it, which is also true of an
unlocked OS keychain for a process running as you.

On Windows, the OpenClaw integration requires the credential helper to be owned
by the current user, LocalSystem, or the built-in Administrators group. The
helper's DACL may grant modification rights only to those principals.

## Upgrade notes for 0.2.0

- **Credentials leave the OS keychain.** API keys move from the macOS
  Keychain, Windows Credential Manager or Secret Service to
  `~/.config/private-ai-proxy/credentials.toml` (the Mac App Store build keeps
  it in its container; see [Locations](#locations)), a plaintext file readable
  only by you (`0600`). The keychain entries are deleted once the import has
  been verified. Do not sync that file anywhere public, such as a public
  dotfiles repository. The import is tried once: if the keychain is
  unavailable or its prompt is denied, sign in again or re-enter the key of
  any profile that shows none. Only if the app cannot write its own settings
  files during the import does it try again, and may prompt again, on the
  next start.
- **Receipt audits report; they do not block.** Responses stream to your
  agent as they arrive. Each signed receipt is fetched and audited after the
  response was delivered, and a failed audit is reported in Usage; it cannot
  retract bytes the agent already received.
- **Agent model choices stay user-owned.** An agent with no usable model selected
  starts on the first one the service recommends, or on
  `deepseek/deepseek-flash-latest` when it recommends none. Changing an agent's model
  keeps its connection authorized. An unavailable model or one from another provider
  can show a notice. Changing routing or credential settings inside the
  Private AI Proxy provider pauses that agent without restoring its file
  while protection is running. Reconnect projects the recorded settings again,
  and Disconnect or stopping protection restores the saved configuration
  while keeping a default model you selected from another provider.
  PAP accepts JSON with comments and trailing commas in both OpenCode
  `opencode.json` and `opencode.jsonc` files.
  The CLI and desktop app supply PATH and the selected agent's configuration
  overrides when connecting. PAP validates the paths and saves the snapshot
  with the connection for reuse when protection resumes. Browser connections
  use the background service's environment, including any previously saved settings.
  The snapshot excludes inline OpenCode config and the dsh token.
  PAP probes OpenCode on the saved PATH, then on the background service's PATH. On
  Windows, command lookup uses PATHEXT, including npm's `opencode.cmd` shim.
  On macOS and Linux, PAP checks executable ownership and permissions before
  probing. A probe that reports OpenCode 2 selects `providers`. OpenCode 1
  selects `provider`, which both majors read. If OpenCode is missing, the
  probe fails, or OpenCode reports another major, a new connection uses
  `provider` and an existing connection keeps its recorded shape. In a
  scoped Agent Home, PAP skips executable discovery and
  uses `providers` when the file has a `providers` or `policies` key. It
  uses `provider` otherwise.
  Reconnecting moves the PAP entry when the shape changes and preserves
  other providers.
  Oh My Pi keeps its model and settings files in its native configuration tree after [`omp config init-xdg`](https://github.com/can1357/oh-my-pi/blob/49dc75e819b075b9dccdb6bce5e2100195f85a00/packages/coding-agent/src/cli/commands/init-xdg.ts).
  In Oh My Pi's companion `config.yml` or `config.yaml`, a global
  `disabledProviders` entry for Private AI Proxy pauses access. Path-scoped
  provider filters and `enabledModels` restrictions can show a notice while
  the connection stays authorized.
  Adding a Claude Code provider switch pauses access. Reconnect to restore
  Private AI Proxy routing.
- **Model settings follow the model list.** Each agent gets the facts the
  service lists for every model, in the agent's own fields: context and output
  limits, input modalities, tool support, prices and reasoning.
  - Agents list only models they can work with. Coding agents send tool
    definitions with every request, so a model listed without tools, such as
    an OCR model, is left out, as is one past its `deprecation_date`.
  - Reasoning efforts follow the service's contract for each model's
    `reasoning`: listed `supported_efforts` are the efforts Codex, OpenCode,
    Pi, Oh My Pi, OpenClaw and dsh offer, `null` offers every effort the
    service knows, and an omitted list offers no effort choice. `none` is the
    agent's reasoning off. The service's `default_effort` becomes the default in
    Codex, Oh My Pi, OpenClaw and dsh. A model without reasoning metadata keeps
    each agent's own controls for a model it does not know (no effort choices in
    Codex or OpenCode 2).
    The service accepts every effort name and ignores reasoning settings for
    models that do not reason.
  - Claude Code's Opus, Sonnet, Haiku and Fable aliases, which its helper
    subagents and background tasks use, are the default model, and its context
    window and output limit are the default model's. Claude Code applies those
    limits to every model, so after switching models in Claude Code they stay
    the default model's until the next connection. A limit the model does not
    list is removed. Auto mode uses Claude Code's own classifier requests.
    Changing these settings in Claude Code keeps the connection; the changed
    value stays until the model list changes that setting, and disconnecting
    restores the value from before the connection.
  - dsh gets no output limit, which it would reserve from the context window
    and send with every request.
  - Hermes takes no per-model effort setting and sends its own
    `agent.reasoning_effort`, `medium` unless you set one.
- **Agent integration limits.** Claude Code project `.claude/settings.json` and
  `.claude/settings.local.json` can override `ANTHROPIC_BASE_URL`. Codex's
  `managed_config.toml` is outside this integration. Oh My Pi project config
  and non-default roles such as `smol`, `slow`, `plan` and `commit` are not
  routed by this connection.
- **Agent file formatting.** Connecting, stopping and disconnecting keep the
  comments and layout of OpenCode and Codex files. A few formatting details
  are not kept: Claude Code's `settings.json` has its `env` object rewritten
  one key per line, Codex's `config.toml` has Windows (CRLF) line endings
  rewritten as LF, and an OpenCode object-form `model` written on one line is
  restored across several lines.
- Clients do not check whether the gateway runs a production or development dstack
  OS image. A development image permits operator access to the gateway. Users who
  need assurance about the OS image should verify the quote, event log, and VM
  configuration with an independent dstack verifier.
- **Verification failures fail closed.** When verification fails or is
  blocked, connected agents stay pointed at the Local API, which refuses
  their requests until protection is verified again; they never fall back to
  their original provider. The background service keeps retrying the verification, backing
  off to at most a minute, until it passes or protection is stopped. For the
  first 30 seconds after verification is lost, new requests wait for it instead
  of failing, so a routine re-verification only delays them; after that they
  are refused at once with `503` and a `Retry-After` header. A request that was
  already being sent when verification was lost is ended: it may have reached
  the service, so its error says that delivery is unknown and carries no
  `Retry-After`. While the background service itself restarts, the Local API
  listener stays open during its drain and answers new authenticated requests
  with `503` and `Retry-After`; after the old process exits, a client's own
  connection retry applies. A Local API address change rewrites
  them to the new address, unless the background service has not verified a catalog since
  it started; then they keep the previous address, where the Local API no
  longer listens, until verification projects them again.
  Stopping protection, Stop Background Service and Quit, `pap service stop`, Reset settings,
  or disconnecting an agent restores its own configuration. Quitting the app
  from the tray or menu leaves the background service running and the agents pointed at
  it. A background service that is not running cannot restore agents;
  `pap stop --offline` restores them without it. The Windows uninstaller runs
  `pap stop --offline --for-uninstall`.
  Before removing a supervised app on macOS or Linux, turn off **Run in
  background at login** in Settings or run `pap service disable --for-uninstall`. If you
  turned it off in Settings, choose Stop Background Service and Quit to stop the detached
  background service before removing the app. Mac App Store users can use Stop Background Service and Quit.

## Upgrading from 0.1 or a 0.2 prerelease

To carry forward 0.1 settings and credentials, or settings from an early 0.2
prerelease on macOS or Windows, first upgrade to 0.2.0. Open that version and
verify the settings and credentials before installing the current release.
