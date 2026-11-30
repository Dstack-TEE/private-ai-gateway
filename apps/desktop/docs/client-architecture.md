# Private AI Proxy architecture

Status: implemented.

## Responsibilities

| Component | Responsibility | Implementation |
| --- | --- | --- |
| Private AI Gateway | Remote attested inference service and signed receipts | `src/aggregator`, `src/middleware` |
| Private AI Proxy | Desktop app, `pap` CLI and backend service: profiles, agent connections, verification and usage | `apps/desktop` |
| Local backend | Sessions, configuration transactions, local API and verifier task ownership | `apps/desktop/runtime`, `apps/desktop/agent-bridge` |
| `private-ai-proxy` | The `pap` CLI: management and ACI protocol commands | `apps/desktop/cli` |
| `private-ai-proxy-service` | Per-user backend entry point | `apps/desktop/cli/service.rs` |

## Project boundary

`private-ai-proxy` composes the managed CLI's Clap command tree with its ACI
commands. The `cli` crate is the only command-line surface: management
arguments, execution, output and completions live in
`apps/desktop/cli/manage`. The ACI commands and the verifying proxy
(`cli/serve.rs`, which the backend also runs in managed mode) form the crate's
library, built once for both executables. The backend crates contain no
argument parsing or terminal prompting.
There is one user-facing executable, whose commands and aliases are in
[CLI](cli.md), and one relying-party verifier. Managed mode adds lifecycle
events for process integration and post-delivery receipt auditing.
The Private AI Proxy package owns the user-facing CLI, its managed service binary,
and its relying-party ACI modules under `apps/desktop/cli/aci`; shared protocol
encoding lives in `crates/aci-protocol` and shared policy-neutral verification
mechanisms in `crates/aci-verify`. The CLI always includes its managed
runtime because every supported build and package ships both executable targets.

Private AI Gateway and Private AI Proxy are independent projects. Gateway owns
its service-side ACI implementation; PAP owns its relying-party verification,
audit, and local-proxy implementation. Neither Rust package imports the other;
both depend on the neutral `aci-protocol` crate for wire types and deterministic
encoding, and on the neutral `aci-verify` crate for policy-neutral verification
mechanisms (report binding, dstack event-log replay and KMS custody chain,
declared TLS selection). Each project keeps its own appraisal, trust anchors,
and DCAP quote verification, and retains its own workspace and lockfile.

`pap start/stop` retain managed profiles, user-session continuity and reversible
agent configuration. The backend runs the same verifier implementation as
`pap serve` as an owned Tokio task (see [Verifier execution](#verifier-execution)).
[CLI distribution](cli-distribution.md) lists the executables each package
ships.

## Crate boundaries

| Crate | Package | Responsibility |
| --- | --- | --- |
| `cli` | `private-ai-proxy` | Every command-line surface, the ACI verifier, `pap serve`, and the `private-ai-proxy-service` entry point that injects the verifier into the backend |
| `core` | `private-ai-proxy-core` | Client side shared by every process: renderer contracts, the management API (command table, typed errors) and its HTTP client, the local endpoint, backend launch, shared UI API, release-channel update checks, the `config.toml` model, its validation and JSON Schema, app paths, locks and owner-only file primitives |
| `runtime` | `private-ai-proxy-runtime` | The backend: controller, the settings files (`config.toml`, `credentials.toml`: in-place edits and live reload), device-local secrets (`local_state`), the management API server and command dispatch, verifier session state machine (`verifier_session`), usage store, account login, web UI, wake monitoring |
| `agent-bridge` | `private-ai-proxy-agent-bridge` | Loopback Local API proxy, agent tokens, verified catalog, reversible agent configuration, and `private-ai-proxy-helper` |
| `src-tauri` | `private-ai-proxy-desktop` | Tauri shell: windows, tray, menus, notifications, updates |

Dependencies point one way: `src-tauri` → `core`; `agent-bridge` → `core`;
`runtime` → `agent-bridge`, `core`; `cli` → all three. The desktop shell only
talks to the backend over its management API, so it links neither the backend nor the agent
bridge (no HTTP server, SQLite, keyring, agent config editors or CLI parser). The
backend binary lives in `cli` because it injects the in-process verifier, which
`cli` owns, into `runtime` through `VerifierLauncher`.

"Gateway" names the remote Private AI Gateway. The renderer, desktop shell,
web UI and backend ship together (clients require a matching `BUILD_VERSION`, and
web UI sessions end when the service restarts), so their internal contract,
command and event names can change in one release. Only persisted data keeps
older names: the `gateway` notification preference, which covers local
protection problems, is stored under that key.

## Module boundaries

- Renderer `index.tsx` owns bootstrap and `router.tsx` the routes: in the web UI
  every page is behind a session check (`beforeLoad` redirects to `/sign-in`,
  TanStack Router's authenticated routes); `app.tsx` composes the window and its
  dialogs. `features/` contains pages and dialogs, `hooks/` owns reusable
  interactions, and `lib/` contains presentation rules and the live desktop API
  binding. Features never import the app.
- Dialogs are shadcn `Dialog`s in the one window, in the desktop app and the web
  UI alike. Decisions (`useConfirm`) and failure alerts share one
  `AlertDialog` on every platform, like WinUI's ContentDialog and libadwaita's
  AlertDialog, one request at a time. A query, or a mutation whose failure has
  a fixed title, reports through its `meta.errorTitle`; any other failure goes
  through `useReportFailure`. A destructive decision focuses Cancel,
  so Return never starts it; any other focuses its action.
  The shell injects the platform (`<html data-platform>`) for platform
  behaviour such as tooltip delays and drag regions; every platform and the
  web UI use the same shadcn styles. Tray and menu items show the window and
  leave the page or dialog they ask for in the shell, which announces it with
  `pap://navigate`. The window takes it (`take_navigation`) once its state has
  loaded and on each event, so a request made while the app starts is handled
  once, with the real profiles. One requested while a dialog is
  open shows once it closes, and one requested while a confirmation asks for an
  answer is dropped, as with an alert. The macOS menu bar's Check for Updates…
  also sends `pap://check-for-updates`, so the window checks again at once, as
  Settings > About's Check for Updates does, and Settings shows the result; a
  failed check the user asked for is also reported in an alert. One app-level handler runs every native
  menu item, the tray's and the menu bar's. The window shows no success
  messages: the changed value, closed dialog or save panel is the feedback.
  Failures show inline in their dialog, form or settings row, and in an alert
  for other in-window actions, including app-menu items, with a focused OK.
  Failed tray actions are only logged, like other tray apps; the tray and the
  window show the state that applies, and system notifications report
  background failures.
- The window shows only the app's own pages (and the development server in a
  development build); other http(s) links, `target=_blank` ones included, and
  `window.open` open in the default browser, and other schemes are blocked.
  The opener plugin's link handler opens `target=_blank` links; the capability
  lets it open only `http://` and `https://` URLs. Copying the Local API token,
  from the tray or from a copy the renderer marks secret (`copy_text` with
  `secret`), keeps it out of clipboard history: Windows' history, cloud and
  monitoring exclusion formats, macOS's `org.nspasteboard.ConcealedType`, and
  on Linux, which has no standard, KDE's `x-kde-passwordManagerHint`, which
  other clipboard managers may ignore.
- Runtime `controller.rs` owns shared state and launch; its private modules group
  lifecycle, profiles, account login, credentials, agents and local endpoints.
  The same locks and transaction guards span these implementation modules.
- Agent registry, provider data, projection, discovery and validation are separate
  modules. Apply, disconnect, recovery and rollback stay together in transactions.
- OAuth provider/HTTP/billing helpers and verifier events are separate from their
  session owners. Tauri command modules adapt the shared runtime to the API.
- `core/src/ui_methods.rs` is the one list of renderer methods; it generates
  `ui_api::Method`, the Tauri command functions, their invoke handler and the
  Tauri app manifest, while `src-tauri/capabilities` grants them to windows.
  `src-tauri/src/native_commands.rs` lists the shell's own commands for the
  same handler and manifest, and a test checks that the capability grants
  exactly the desktop commands. Event names and payload types, the supported
  agents, project links and web UI defaults come from Rust as generated
  constants and types in `src/shared/contracts.generated.ts`.
  A method is either the management command of the same name or composed by a
  `Host` (tray state, Open at login, notifications) from commands. Its
  parameters and result are the command's `rpc` request or the host method's
  `ui_api::requests` one; they generate `UiRequests` and `UiResponses`, which
  type the transports' `call`, so a renderer that disagrees with Rust fails
  typechecking. The names
  are the Tauri command names and the web RPC paths, so the renderer, the CLI
  and both transports use one name per command. The desktop shell runs methods with its own host
  and sends commands to the service; the service answers browsers' methods with
  its own. The renderer builds one `DesktopApi` from a transport and platform
  primitives. The backend numbers the states it publishes (`sequence`), so the
  window keeps the newest state whether a read, an event or a command result
  brings it.
- Core tests are grouped by behavior. Layout, color and asset-name assertions are
  excluded; authorization, recovery, ownership, accounting and cache isolation
  remain covered. Self-spawned tests retain explicit, checked test selectors.

## Lifecycle

- `status`, `doctor`, and help/version do not launch the backend. `service start`
  and `start` explicitly launch it without opening a window.
- Closing or quitting the UI leaves the backend and protection running. The tray's
  Stop Background Service and Quit action requests confirmation, then shuts down the backend.
- Closing the window hides it to the tray (and, on macOS, removes the Dock
  icon) only while the tray can bring it back: its icon exists and, on Linux,
  a StatusNotifier host is registered (stock GNOME has none). Otherwise the
  window minimizes, so the taskbar or the Dock reopens it. A launch at login
  starts in the tray the same way, waiting up to 10 s for a panel that starts
  alongside it; otherwise it shows the window minimized (unless the user
  already opened it).
- Notifications follow the saved preferences from startup. The failed verifications
  a background service reports when it first answers are history; only later ones alert.
  The system permission is requested the first time the app sees protection
  running, however it started (the window, the tray, Protect on launch, a
  resumed session or `pap start`), not at launch. Desktop notifications cannot
  open a page when clicked (the notification plugin ignores actions on
  desktop), so a protection alert says its cause and the others name where to look.
- The desktop shell starts the backend in the background; until it answers,
  the window shows it as starting. When a detached backend crashes, the open
  app attempts up to four restarts per minute. The startup gate prevents
  restarts during updates. The UI also offers Start Background Service.
- On supported Linux and direct macOS installs, the user service manager
  starts the backend at login and restarts it after a crash. Use **Start
  background service at login** in Settings to change that. **Open at login** opens
  the app in the tray and defaults on once on Windows.
- Protect on launch (`connect-on-launch`) applies at backend startup. With
  the login service enabled, it starts protection when the backend starts
  at login, even if the app stays closed.
- Native wake monitoring also belongs to the backend: IOKit on macOS, power
  callbacks on Windows, and login1 on Linux. Recovery does not need an open UI.
- The service acquires its instance lock before loading state; a second
  backend exits, and a client that started it waits for the one that won.
- `startup.lock` is the installer gate, a reader-writer file lock: clients
  starting the backend hold it shared, so they never wait for each other;
  an installer or updater holds it exclusively while it stops the backend and
  replaces files, and clients report it after 5 s instead of waiting.
- Shutdown enters draining before taking the exclusive operation gate, waits
  for existing mutations, restores managed agent configuration (an update
  restart keeps it for the updated backend to resume), stops listeners,
  and awaits process exit. Before sending shutdown, a client opens its process
  observer (Linux pidfd, macOS kqueue registration or Windows process handle),
  so a reused PID cannot redirect the wait. Linux kernels without usable
  pidfds retain signal-zero polling. When a client requested it, failure to restore
  leaves management available for recovery instead of closing the inference
  listener halfway through shutdown; a signal or the owning app's exit stops
  regardless.
- An owned verifier task performs attestation, TLS pinning and receipt audits in
  the backend process. Task failure publishes the error/reconnect state;
  explicit stop cancels the task after first revoking the published forwarding
  session.

## Verifier execution

Managed inference has one local HTTP listener. After authenticating the Agent,
the Local API proxy swaps in the provider credential and calls the verified service
directly with the request body and typed attribution context. The verifier makes
the sole remote HTTP hop over its attestation-bound TLS client. Lifecycle events
use a direct callback, and request delivery, usage and receipt-audit updates all
flow through `ProxyEvent`.

The verifier runs as a task owned by the backend, so it shares the backend's
lifetime and has no separately reachable port; stopping or losing the backend
drops its only request path. Standalone `pap serve` runs the same verifier
behind its own listeners, described in
[Local verifying proxy](cli.md#local-verifying-proxy).

## Security and Protocol

Local management is one HTTP API (`core/src/protocol.rs`) the service serves on
its private endpoint and, for the web UI, on TCP, as Docker Engine serves one
API on `unix://` and `tcp://`: `GET /api/version` (local endpoint only: it
names the process and its executable), `POST /api/rpc/{command}` with the
command's parameters as a JSON object, and `GET /api/events`, a server-sent
event stream that starts with a state snapshot. Errors are
`{"error": {"code", "message"}}` with a stable code and the HTTP status of its
Docker `errdefs` class; Tauri commands reject with the same `{code, message}`
and `--json` reports the same code. It is separate from the local inference HTTP API. An
inference key never authorizes administration.

The local endpoint is a Unix socket or a Windows named pipe; peers are
authenticated by their OS user, as Tailscale's LocalAPI authenticates its Unix
socket peers. Unix endpoints live in a validated private per-user directory,
are `0600`, and check the peer UID in both directions (`SO_PEERCRED` or
`getpeereid`). Endpoint paths are shortened for Unix socket limits. Only an
instance-lock owner may reclaim a stale socket, and only the socket inode
owned by a listener is removed when it closes. The listener checks its socket
identity every second while accepting and rebinds the same endpoint if the
socket or its runtime directory was removed. If logind removes all of
`/run/user/$UID`, recovery resumes once logind recreates that directory; the
backend cannot recreate it under the root-owned `/run/user`. It repairs an
existing directory's permissions to `0700` only when the directory is real and owned by the user;
connecting clients reject insecure directories without changing them. A runtime
directory owned by another user is reported explicitly.

The MAS service keeps its management socket in the short `pap-ipc` directory at
the root of its own App Container. It does not fall back to `/private/tmp`, which
is outside the sandbox's writable container boundary.

The service also resolves the persisted Home bookmark before Agent work and holds
the resulting security-scoped access for that work; a status check never grants
only a temporary scope that is dropped before the scan.

Windows uses a protected current-user DACL, rejects remote clients, protects the
first pipe instance, and verifies both peer process token SIDs.
Same-user malicious code and OS administrators are outside this isolation boundary.

Clients check `GET /api/version` on each connection before calling and refuse
another build. Shutdown names the expected instance ID. Update validation also
checks that the running executable belongs to the current installation. A
browser session may run only the renderer's methods other than the web UI
password's; the shutdown, export and maintenance commands and the password are
the local owner's. Authorization follows the command decoded from the path,
never the path's spelling: no spelling of `set_web_ui_password` reaches it from
a browser. The
local endpoint runs at most 64 requests at once and bounds response and
event sizes and exports; accept errors such as `EMFILE` back off for a second
instead of stopping the service, and malformed or disconnected clients close
only their own connection. axum's server sets no header read timeout; the
endpoint's peers are the same OS user.

The optional web UI is a second, browser-facing transport owned by the service.
Its listener settings share `ListenConfig` and `listen::resolve` with the Local
API, so non-loopback addresses fail closed without confirmation. Setting
changes apply live and bind failures are reported in state. Requests that pass
the web UI's sign-in, `Host` and `Origin` checks run through the same router,
admission and dispatch as the local endpoint, and its state stream is fed from
the controller's state channel. Mac App Store builds omit it.
[Web UI](cli.md#web-ui) describes its password, sessions and security model.

Agent changes retain preview/revision/apply validation. CSV exports are streamed
one row at a time into a newly created private file; existing targets and symlinks
are not overwritten. Cells a spreadsheet would read as a formula get a leading
`'` (OWASP CSV injection). The usage database is versioned by
`PRAGMA user_version` through `rusqlite_migration`; a database written by a newer
release is refused, not rewritten, and usage stays in memory for that run. Provider credentials persist only in the owner-only
`credentials.toml` ([Settings files](configuration.md)), so UI-free operation
on an unattended machine needs no unlocked OS keychain.

## Application identity

The display name is Private AI Proxy, with by dstack TEE attribution.
The application identifier is `org.dstack.private-ai-proxy`; storage and
credential services use the new identity. The local client key is `sk-pap-`
followed by 64 lowercase hexadecimal characters; it authenticates local
inference, not backend administration. Old beta configuration is not migrated.

Windows uses the official Tauri NSIS template with branded artwork and
no legacy-installation branches. Linux packages use the Private AI Proxy name.

## Sources

Repository: https://github.com/Dstack-TEE/private-ai-gateway
Primary contracts: `apps/desktop/cli/args.rs`, `apps/desktop/cli/manage/args.rs`,
`apps/desktop/core/src/protocol.rs`, `apps/desktop/cli/serve.rs`,
`apps/desktop/runtime/src/verifier_session.rs`,
`apps/desktop/scripts/package-cli.mjs`.

Official contracts: [Rust file locks](https://doc.rust-lang.org/1.89.0/std/fs/struct.File.html#method.try_lock),
[Tauri NSIS hooks](https://v2.tauri.app/distribute/windows-installer/),
[Windows pipe security](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights),
[XDG runtime directories](https://specifications.freedesktop.org/basedir/latest/),
[Secret Service](https://specifications.freedesktop.org/secret-service/latest/ch01.html),
[Apple power notifications](https://developer.apple.com/library/archive/qa/qa1340/_index.html),
[CoreFoundation run-loop sources](https://github.com/apple-oss-distributions/CF/blob/main/CFRunLoop.h),
[Windows power callbacks](https://learn.microsoft.com/en-us/windows/win32/api/powerbase/nf-powerbase-powerregistersuspendresumenotification),
[login1 signals](https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.login1.html).
