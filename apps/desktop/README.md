# Private AI Proxy

<a href="https://apps.apple.com/app/private-ai-proxy/id6814051406"><img alt="Download on the Mac App Store" src="https://toolbox.marketingtools.apple.com/api/badges/download-on-the-mac-app-store/black/en-us?size=250x83" height="40"></a>

[![npm](https://img.shields.io/npm/v/private-ai-proxy?label=npm)](https://www.npmjs.com/package/private-ai-proxy)

Private AI Proxy is the local client for confidential AI services. It
verifies an ACI service, exposes a machine-local API, and projects that API into
supported coding agents without giving those agents the provider credential.
It ships as a desktop app and the `pap` CLI, which both manage one per-user
background service. This directory holds all of them and their packaging.

On macOS, closing the main window with the red button or ⌘W keeps Private AI
Proxy in the menu bar and removes it from the app switcher and Dock. Pinned
Dock shortcuts stay in place. Choose **Open Private AI Proxy** in the menu
bar to restore the window and Dock icon. Minimize (⌘M) and Hide (⌘H) keep
the Dock icon.

For help with Private AI Proxy, email [support@redpill.ai](mailto:support@redpill.ai).

Private AI Proxy and the remote Private AI Gateway are independent projects that
share only neutral protocol crates; [Architecture](docs/client-architecture.md#project-boundary)
describes the boundary.

## Documentation

Using Private AI Proxy:

- [Install](../../docs/private-ai-proxy-install.md): the CLI and the desktop app
- [CLI reference](docs/cli.md): every `pap` command, including connecting agents
- [Settings files](docs/configuration.md): profiles, credentials, and listeners
- [Account login](docs/account-login.md): Phala and RedPill sign-in
- [Changelog](CHANGELOG.md)

Working on it:

- [Architecture](docs/client-architecture.md): components, project boundary,
  and verification ownership
- [CLI distribution](docs/cli-distribution.md): package contents and the release
  contract
- [Distribution architecture](docs/distribution.md): release orchestration and
  updates
- [npm distribution](npm/README.md)
- [Mac App Store preparation](docs/mac-app-store.md)
- [Codex baseline and catalog refresh](docs/codex-catalog.md)
- [Live end-to-end test](e2e/README.md)
- [ACI specification](../../spec/aci.md)

## Repository Layout

| Path | Responsibility |
| --- | --- |
| `src/nsh` | Native Shell TSX screens shared by the desktop and browser |
| [`tui`](tui/README.md) | Standalone Native Shell terminal interface for managing PAP through the CLI |
| `src/shared` | Generated contracts, transports and shared presentation logic |
| `ext/pap-host` | Native Shell Rust bridge, operating system integration and updates |
| `src-tauri` | Installer metadata, artwork and platform hooks for the prebuilt NSH executable |
| [`cli`](cli/README.md) | The `pap` CLI, the only command-line surface (arguments, output, completions), ACI relying-party verifier, local streaming proxy, and the `private-ai-proxy-service` entry point |
| `core` | Client side shared by the app, CLI and background service: contracts, the management API and its client, the local endpoint, the `config.toml` model, paths |
| `runtime` | Persistent background service: controller, settings files, the management API server, verifier sessions, usage, account login, web UI |
| `agent-bridge` | Coding-agent bridge: Local API proxy, agent tokens, catalog, reversible agent configuration, and the `private-ai-proxy-helper` binary |
| `../../crates/aci-protocol` | Shared ACI wire types and deterministic encoding rules |
| `../../crates/aci-verify` | Shared policy-neutral ACI verification mechanisms: report binding, dstack event-log replay and KMS custody chain, declared TLS selection |
| [`brand`](brand/dstack/README.md) | Source branding and icon assets |
| [`npm`](npm/README.md) | npm packaging of the CLI |
| `scripts` | Reproducible build, packaging, and release tooling |

Every package ships the same three sibling executables; see
[CLI distribution](docs/cli-distribution.md).

## Request Path

```text
coding agent
    -> Local API with an agent-scoped token
    -> in-process verifier over a verified ACI channel
    -> confidential AI service
```

Identity, policy, credential ownership, and model admission gate request
delivery. Response bytes stream immediately. Signed receipts are fetched and
audited afterward; an audit failure updates Usage but cannot retract bytes that
were already delivered. Usage keeps each checked receipt, shown in the request's
receipt details and printed by [`pap usage show <id> --receipt`](docs/cli.md#coverage).

The Local API exposes `GET /v1/models` and `GET /v1/usage`, plus
`POST /v1/chat/completions`, `POST /v1/messages`, `POST /v1/messages/count_tokens`,
`POST /v1/responses`, `POST /v1/responses/compact`, `POST /v1/systemone`,
`POST /v1/embeddings`, `POST /v1/images/generations`, `POST /v1/images/edits`,
`POST /v1/audio/transcriptions`, `POST /v1/audio/speech`, and `POST /v1/rerank`.
System One, embeddings, image generation and edits, audio transcription,
speech, and rerank are available only to the local-tools token. All inference
routes require a verified session and a model from its catalog.

`GET /v1/usage` accepts any active Local API token and reads the profile key's
usage from the verified gateway. The Local API forwards the query and returns
the gateway's status, body, and `Cache-Control` without caching or recording
the lookup in Usage. The response body stops streaming if credentials or the
verified session are revoked during delivery.

Embeddings use the OpenAI buffered JSON format. Choose a model from the
gateway's `/v1/embeddings/models` catalog or one that advertises `embeddings`
in `/v1/models` under `output_modalities`. When an embeddings request needs
a model absent from the regular catalog, the Local API loads the separate
embedding catalog and caches it for the verified session. Unknown embedding
models can trigger a refresh at most once a minute. Usage records the
gateway's reported prompt tokens and cost on responses up to 64 MiB. The
verifier audits the signed receipt after delivery. The Local API requests
uncompressed inference responses so it can read usage from the same bytes
that the receipt covers.

System One and image generation accept native buffered JSON.
Image generation additionally requires the model to advertise `image` in
`output_modalities` and the remote gateway to support the endpoint. Image
responses pass through unchanged, including `data[].b64_json`; usage and cost
are captured when reported by the service, with a 64 MiB capture limit for
image responses. Usage also records the images a successful response returned
(`len(data)`, which the gateway bills), and a transcription's billed seconds
(`usage.seconds` when `usage.type` is `duration`); the app and
`pap usage list` show them in place of a media request's zero token counts.
Missing usage is not estimated. The request body limit is
32 MiB and the upstream call timeout is 660 seconds.

Audio transcription accepts multipart/form-data with a unique UTF-8 `model`
text part. The catalog must explicitly advertise `transcription` in
`output_modalities`; eligibility does not depend on `input_modalities`.
Models advertising `transcription` output are excluded from
chat, Messages, and Responses. Models such as Gemini that accept audio and text
and advertise only `text` output keep their chat endpoints.
Multipart inspection is bounded to 16 parts and 64 KiB of aggregate
text within the existing 32 MiB body limit. File parts are drained without
collecting another file buffer. JSON and speech/rerank routes reject multipart.

Image edits use the gateway's multipart surface with a 64 MiB body limit,
up to 16 PNG, JPEG, or WebP images, and a 1 MiB aggregate text limit. Speech
accepts the JSON request used by OpenAI's `audio.speech.create` and returns
binary audio unchanged. Its billed Unicode scalar count comes only from the
accepted receipt's signed `usage.reported` event. Rerank accepts JSON
`model`, `query`, and `documents` fields and records provider token usage.

Multipart bytes, Content-Type, and the `X-ACI-Provider` serving constraints are
preserved for verification. All Local API inference routes, including JSON
routes, reject duplicate or invalid Content-Type headers and Connection
nominations of Content-Type or X-ACI-Provider.

Only agents that are both linked and currently protected are authorized on the
Local API. Stopping protection, Stop Background Service and Quit, `pap service stop`, Reset
settings, or disconnecting restores the owned configuration; quitting the app
from the tray or menu leaves the background service running and the agents pointed at it.
A verification failure or block, a network loss, and a restart for an update,
a profile switch or a settings change keep linked agents pointed at the Local
API, which refuses them until protection is verified again, so their requests
never fall back to the original provider. A Local API address change during
the session rewrites them to the new address from the last verified catalog;
when this background service has not verified a catalog yet, they keep the previous address,
where the Local API no longer listens, until verification projects them again. If neither the new address nor the old
one can be bound, agents stay pointed at an address with no listener, which
refuses them. External edits are preserved and incomplete restoration is kept
retryable.

A background service that is not running restores nothing, so agents it left projected
(for example after an update installed without relaunching the app) keep
pointing at the Local API until `pap stop --offline` restores them without a
background service. The Windows uninstaller and Linux package removal hooks attempt
cleanup automatically. Before moving the macOS app to the Trash, choose
**Stop Background Service and Quit** and turn off login supervision if enabled, or run these
commands as the user who ran Private AI Proxy. If login supervision is
unavailable, continue with the last two commands.

```sh
pap --yes service disable --for-uninstall
pap --yes service stop
pap --yes stop --offline --for-uninstall
```

See the [uninstall guide](../../docs/private-ai-proxy-install.md#uninstall)
for other installation methods and recovery steps.

## Development

Requirements:

- Node.js 22.22.2 or later in the 22.x series, 24.15.0 or later in the 24.x series, or 26 and newer
- npm 12.2.3
- Rust 1.100.1 with rustfmt and clippy
- [Native Shell 0.10.0](https://nsh.dev/docs/installation), including the web component
- macOS 14+, Windows 10 1809+, or Linux with GTK 4.14+ and WebKitGTK 6 development packages
- Xcode 26 or newer when generating the adaptive macOS icon

Install dependencies and run the desktop app:

```bash
cd apps/desktop
npm ci
npm run dev
```

Build a local package:

```bash
npm run dist
```

Build only the `pap` CLI:

```bash
cd apps/desktop
cargo build --package private-ai-proxy --bin private-ai-proxy
```

The CLI, service, agent bridge, shared core and installer metadata use the desktop
workspace lockfile. Cargo writes their build output to `apps/desktop/target`
unless `CARGO_TARGET_DIR` is set.

Native Shell loads `src/nsh/App.tsx` on desktop and web. The desktop target links
`ext/pap-host` as a separate Cargo workspace. The browser uses the existing
same-origin API and event stream. Run `npm run build:web` before building the service
to embed the site. See [Web UI](docs/cli.md#web-ui) for sign-in and
[packaging](packaging/nsh/README.md) for release prerequisites.

## Native Shell components

Screens import shared controls from `src/nsh/ui`. The controls use `nsh/base` for keyboard, focus and accessibility behavior. Reuse the icon registry in `ui/icons.ts` and the bundled publisher and provider marks in `ui/Marks.tsx`. Model IDs use the publisher before the first slash, with a generic icon for unknown publishers. Keep neutral surfaces, borders and inputs on the NSH default palette and define app tokens in `src/nsh/theme.json`. The manifest supplies the same light and dark theme on macOS, Windows, Linux and Web. Adapt layout to the available width and gate features on capabilities. Keep API calls in the screens and their domain helpers.

Run `npm run dev:ui` from `apps/desktop` to open the standalone component preview. The root `Preview.tsx` entry loads the same manifest and theme as the application. Use the appearance selector to compare light and dark modes. CI renders both in Chromium. The examples use local state and work independently of the service. Add examples for new controls and states in `src/nsh/Preview.tsx`.

## Verification

Run the focused checks from `apps/desktop`. CI runs `nsh test .` for the Rust host and colocated NSH tests, including delayed update responses and sheet interactions.

```bash
nsh check .
nsh test .
npm run check
npm run test:release

cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

Renderer DTOs in `src/shared/contracts.generated.ts` are generated from the
Rust contracts with `npm run generate:contracts`; `cargo test` fails when the
committed file is stale.

The Rust suites cover protocol verification, local proxy behavior, lifecycle,
configuration transactions, recovery, usage, and native command boundaries.
Run `npm run test:ui` with the Chromium build for the locked Playwright version. The tests package the web app and preview, verify sign-in cancellation, compare both appearance screenshots, and exercise keyboard selection, form controls and dialog dismissal at phone width. The desktop workflow uses the pinned Playwright Noble image to keep fonts and browser versions reproducible. For intentional changes, run `npm run build:web` and `npm run build:ui` first. In the workflow’s Playwright image, mount `apps/desktop` as the working directory and run `node_modules/.bin/playwright test --config tests/ui/playwright.config.mjs --update-snapshots`. Inspect the changes in `tests/ui/screenshots` before committing. The WebKit sign-in check runs against the packaged application under its Content Security Policy.

## Overview And Usage

Overview shows up to three installed agents. Choose **View all** to manage
the full list. Returning through the Usage tab restores the selected filters
and chart metric. **View all** in Recent usage opens the unfiltered view.
The last matching first page stays visible during refresh.
When the history has changed, the chart reserves its space while loading
fresh data. Signing out clears these in-memory selections and results.

## Profiles And Credentials

Profiles contain a name, provider, endpoint URL, and authentication method.
[Settings files](docs/configuration.md) describes where profiles and their
credentials are stored, and [Account login](docs/account-login.md) covers the
Phala and RedPill sign-in flows. The renderer, `config.toml`, agent
configuration, command arguments, and diagnostics never receive the raw saved
credential.

## Model Catalog

Open a model to see its full name, ID and prices. The catalog keeps the main
prices visible as the window narrows and moves cache prices and context
length into the model details.

The verified live catalog (`GET /v1/models` through the ACI verifier) supplies
the app's model list. Every listed model is offered on the Chat Completions,
Messages and Responses surfaces unless its `output_modalities` excludes text;
image and transcription surfaces require an explicit `image` or
`transcription` output modality. A model that lists `supported_endpoints`, as
OpenRouter's `endpoints` and LiteLLM's `supported_endpoints` do, is offered on
exactly those paths instead (`/v1/chat/completions` also covers Messages and
Responses); this decides the routes, the Local API examples and the agents'
pickers. Models the service recommends (the entry's `priority`, lowest first)
lead the list. The rest follow newest first (`created`), then by id, wherever the catalog is shown: `GET /v1/models`,
the app, and connected agents' pickers.

After verification the app also reads the gateway's `/v1/embeddings/models`
through the verifier and shows those models on the Models page, in the
Embeddings example and in `pap models list`, under a catalog revision that
covers both lists. Verification never waits for that list: if it is slow or
fails, the app shows the main catalog and logs a warning. Agents call no
embedding models, so it does not change their catalog or rewrite their
configuration. A model the service marks `uncensored: true` shows an
Uncensored badge next to TEE.

The app's Models page and `pap models list` give each model a kind, derived
from `output_modalities` in the RedPill web catalog's order: `decisions`,
`embeddings`, `transcription`, then `image` for a model that outputs images
but no text, with `speech` and `rerank` selected from their explicit output
modalities. Everything else is a chat model.
Prices are shown in the kind's unit: per million input and output tokens, per
image (`image_generation`), per minute of audio (`audio_transcription`), or
per million speech characters (`speech`). A token-priced model also shows its
non-zero cache read and write rates. The Models page searches by name or id,
marks a model Deprecated or Deprecating from its `deprecation_date`, and opens
a model's details (description, modalities, context, max output, capabilities
and every price) when its row is clicked.

The catalog is read when a session is verified and again every 10 minutes
while it is protected (`pap models list --refresh` reads it at once). A request
for a model it lacks also reads it again, at most once a minute, so a model the
service just added works on its first request. A failed
refresh keeps the catalog the session has. When the catalog changes, connected
agents' configurations are rewritten from it; an agent that reads its models
only at startup, such as Codex's app server, needs a restart to see them
(see [Codex catalog](docs/codex-catalog.md)).

## Branding

Product identity is committed where each consumer reads it:

- `nsh.json` names the app, window title, identifier and URL scheme. Keep
  `src-tauri/tauri.conf.json` in sync for the installer metadata, publisher,
  artwork and DMG layout. `core/src/brand.rs` defines the product name,
  identifier and publisher for Rust, and its unit test fails when
  they differ from the config. The identifier names the data directory and
  credential namespace, so a mismatch would split user data.
- `core/src/brand.rs` also holds the byline and the support link, and derives
  the default service from `ServiceProvider::DEFAULT`; the renderer receives
  the byline and the providers as generated contracts. Prose and the byline
  write the brand as upstream does, lowercase `dstack` ("by dstack TEE", as in
  the installer wordmark); "Dstack TEE" appears only as the publisher and
  copyright holder, the organization's registered name.
- `package.json` `bugs.email`: the support contact, used as the Linux package
  maintainer address.
- Images: `src-tauri/icons/` (from `tauri icon`, plus the Icon Composer project
  `AppIcon.icon` that `npm run build` compiles on macOS), the tray icons
  `assets/tray/{protected,unprotected}.svg` (NSH tints these templates to match
  the macOS menu bar or Windows taskbar text), Linux panel icons
  `assets/tray/{protected,unprotected}-linux.png` (a white or #8A8A8A mark
  on a black disc for contrast on light and dark panels),
  `src/nsh/assets/app-icon-{light,dark}.png`,
  and the installer images
  `src-tauri/installer/brand-header.bmp` (150×57), `brand-sidebar.bmp`
  (164×314, the NSIS sizes) and `brand-dmg-background.png` (660×440, matching
  `bundle.macOS.dmg`).

Source artwork and its provenance are in [`brand/dstack`](brand/dstack/README.md).
Regenerate the desktop icons with Tauri's icon command, then commit the files
that `bundle.icon` lists:

```bash
npm exec tauri icon brand/dstack/icon/app-icon.png -- -o /tmp/icons
```

A second brand updates the manifest, installer config, `brand.rs`, app assets
and support contact together. Its identifier gives it a separate data and credential
namespace. The default identifier `org.dstack.private-ai-proxy` also differs
from earlier beta builds.

## Packaging And Releases

`.github/workflows/desktop-native.yml` builds the desktop app installers, the
Linux packages and the portable CLI archives.
[CLI distribution](docs/cli-distribution.md) defines what each package contains
and the release contract: tags, assets, signing and channels.
[Distribution architecture](docs/distribution.md) covers release orchestration
and how each installation updates.

## Design Rules

- Keep policy, persistence, verification, and lifecycle in Rust.
- Keep renderer components presentation-only and use NSH and `ext/pap-host` for OS integration.
- Prefer one implementation and one source of truth over compatibility layers.
- Treat profiles, credentials, agent configuration, and update installation as
  explicit transactions with recoverable failure states.
- Do not add browser-only runtime branches to production code.
- Do not duplicate Gateway producer logic in the Proxy verifier.
- Preserve user-owned configuration and fail closed when ownership is ambiguous.
