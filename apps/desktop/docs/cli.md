# Private AI Proxy CLI

`pap` is the command-line interface of Private AI Proxy. It manages the same
per-user background service as the desktop app, without an open window, and
includes the ACI verification commands. Every installation keeps the
`private-ai-proxy` executable, `private-ai-proxy-service` and the credential
helper together; see [CLI distribution](cli-distribution.md).

`pap` is the preferred command, and `private-ai-proxy` is the canonical
executable name. `aci` is a legacy alias kept for existing scripts. All three
run the same executable with the same commands. On an interactive terminal
outside `--json` and `--json-events`, `aci` prints a one-line note pointing to
`pap`. Use `pap` or `private-ai-proxy` in new scripts and documentation.

For help with Private AI Proxy, email [support@redpill.ai](mailto:support@redpill.ai).

## First Run

```sh
pap profiles login work        # sign in to RedPill or Phala in the browser
pap start                      # verify the service and start protection
pap agents list                # the coding agents found on this machine
pap agents connect codex       # route one through the Local API
```

`pap agents connect` checks the agent ID before starting protection or saving
the connection. When protection is off, the command starts it first and exits
`1` if it cannot verify the service. `--dry-run` previews against the running
background service without starting the background service or protection.

With an API key instead of an account, replace the first step with
`pap profiles add --id work --name Work`, which asks for
the key at a hidden prompt. RedPill and Phala profiles always use their
preset endpoint URLs (`https://rapid.api.redpill.ai` and `https://rapid.inference.phala.com`).
Omitting `--provider` uses RedPill with no `--url` and a custom provider when
`--url` is supplied. To explicitly select Phala, use `--provider phala`.
`pap status` shows what protection is doing and why at any time.

On supported Linux and macOS CLI installations, `pap start` registers the
background service with systemd or launchd, as does `pap agents connect` when it starts
protection. Protection resumes after login and crashes. Both commands report
automatic registration failures as advisory warnings once protection is
verified. Automatic registration skips shells with HTTP proxy overrides, custom XDG
directories for PAP itself or settings that PAP cannot forward, such as
inline OpenCode config.
The first notice names the variables and gives the `pap service enable`
command. Configure those variables in the service manager's environment
first, then run `pap service enable`, which also starts the background service under the
service manager now. PAP path overrides keep automatic supervision
off and require the default PAP paths for `pap service enable`. If the background service
started directly while the manager was unavailable, `pap start` or
`pap service enable` can move it under its already enabled login service.
`pap service disable` stops protection, restores agents, and turns off
supervision. `pap service disable --for-uninstall` also removes provider
entries PAP created while leaving pre-existing provider settings intact. The
Linux and direct macOS app uses this same registration for
**Start background service at login**. **Open at login** opens the app in the
menu bar on macOS and in the tray elsewhere.
On Windows it starts on by default once, and opening the tray starts the
background service. You can also run `pap start` to turn on protection after restarting
the machine.
`pap status` and `pap doctor` show whether the background service starts at login and explain why
automatic registration is skipped when applicable.

When you connect an agent, PAP uses your shell's PATH and the agent's
configuration overrides, such as `CODEX_HOME`. The background service validates and
saves them with that connection so it can resume after a restart or login.
Reconnect from the environment you want to use if you change these settings.
If the configuration file moves, disconnect first so PAP can restore the
old file. `pap agents list` uses your shell's overrides to discover agents
that have no saved connection. On Linux and direct macOS, the desktop app
reads the login shell once when it first needs agent settings after a
graphical launch.

PAP compares only the presence of `OPENCODE_CONFIG_CONTENT` and
`PRIVATE_AI_PROXY_DSH_TOKEN`. A mismatch blocks connection. For a systemd
user service, match the setting using `environment.d` and restart PAP.
On macOS, `launchctl setenv` applies for the current login. For a detached
background service, run `pap service restart` from a shell with the desired setting.

See [Standalone CLI](cli-distribution.md#standalone-cli).

## Discover Commands

Run `pap` without arguments to print the command summary to standard output
and exit with status `0`. Use `pap --help` for detailed help and
`pap <command> --help` for help with a specific command.

`pap completions bash` prints shell completion code without installing it or
changing shell configuration. It registers the name you run. Use
`pap completions bash` for `pap`, `private-ai-proxy completions bash` for the
canonical name, or
`aci completions bash` for the legacy alias. Other supported shells are listed
in its help.

## ACI Commands

These commands are the relying party of the
[ACI protocol](../../../spec/aci.md):

| Command | Purpose |
| --- | --- |
| `pap verify <url>` | Fetch the attestation report with a fresh nonce, run the spec 9.1 identity checks, and print the transcript. Exits 0 only when the verdict is `VERIFIED`. |
| `pap audit` | Run the same checks offline over saved artifacts (report, receipt, bodies, session); see `audit --help` for inputs. |
| `pap sessions <url>` | Audit the service's current attested sessions (spec 9.2), optionally under a `--require-claim` policy. The ids that pass are what you pin (spec 5.3). |
| `pap send <url>` | Send one chat completion over the pinned channel, then verify its receipt and the session it cites. |
| `pap curl <https-url> -- [options]` | Verify the service, then run system curl for one request with the attested TLS key pinned. |
| `pap serve <url>` | Run a [local verifying proxy](#local-verifying-proxy) that streams over the pinned channel and audits receipts after delivery. |

`verify`, `audit`, `sessions`, `send` and `curl` do not start the background service
service or read the settings files.

Attestation, receipt, and session responses are size-bounded: 64 MiB for
attestation documents, 64 MiB for session listings, 64 MiB for session records,
and 64 KiB for receipts. Each attestation, session, and receipt response must
arrive within 30 seconds, including headers and body. Session audits may take
longer in total when there are many sessions; `send`'s session fetch uses the
same per-response bound. Service verification also has a 30-second overall
deadline; a timeout fails closed.

Human-readable fields replace terminal controls, including line breaks and
tabs, with spaces. Transcript explanations render each sanitized line behind a
`|` gutter. Echoed streamed replies in `send` preserve line breaks and tabs.
JSON output and captured body bytes are unchanged.

When stdout's reader closes, output ends quietly. Other output failures make
`send` fail; `serve` reports them on stderr and continues serving.

Online verification fetches the quote's DCAP collateral only from the Phala
PCCS (`https://pccs.phala.network`). The collateral is Intel-signed and checked
to Intel's root; the id-1 detail names the PCCS, and a failure reports why the
fetch failed, including the underlying transport or HTTP error.

For both preset and custom endpoints, id-1 shows the TCB status and any
advisory IDs in the CLI and the Privacy dialog. Accepted statuses other
than `UpToDate` and `SWHardeningNeeded`, such as `OutOfDate`, show a
warning while protection stays available.

Online commands (`verify`, `send`, `serve`, `sessions`, and `curl`) reject URLs
containing a username or password, and a service base URL with a query or
fragment, so no secret in a URL reaches their output. Supply credentials
through their documented API key inputs or curl's header-file option instead.

The pinned channel uses the TLS keys the verified report declares for the
host: every attested TLS key when none is domain-scoped, otherwise only the
entry its `downstream_tls_binding` names (spec 4.2). A failed verification or a
pin mismatch stops the request.

`send` reads the API key from the `ACI_API_KEY` environment variable or, with
`--api-key-stdin`, from stdin (as `docker login --password-stdin` does), never
from an argument that other local processes can see.

Use `pap send <url> --max-tokens <N>` to limit the generated response to a
positive number of tokens. This sends `max_tokens: N` in the chat completion
body; when omitted, no token limit is sent.

### Verification Policy

`verify`, `audit`, `sessions`, `send`, `curl` and `serve` accept the same
policy flags:

| Flag | Meaning |
| --- | --- |
| `--accept-compose <hex>` | Compose hash to accept; repeatable. Without it the compose measurement is verified and reported, and you appraise its provenance yourself. |
| `--accept-subject app-id:0x<hex>` | Measured dstack app-id to accept for key custody; repeatable. |
| `--accept-dstack-kms-root-public-key <hex>` | dstack KMS secp256k1 (k256) root public key the key-custody chain must end at, compressed hex; repeatable. This is not the KMS CA public key. |

A nonempty `--require-claim` policy always fails closed when no session can be
audited, including direct services and unverified or missing-session receipts.

Key custody (check id-5) is checked when both custody flags are given; one
without the other is an error. The receipt key's dstack KMS signature chain
must then end at an accepted root, anchored on the app-id that the verified
event log measures. The report's self-asserted `image_digest` is never an
anchor: nothing measured corroborates it (spec 4.1), so any app under the same
KMS root could claim it. Without the custody flags id-5 is an honest skip; no
trust anchors are built in.

Clients do not check whether the gateway runs a production or development dstack
OS image. A development image permits operator access to the gateway. Users who
need assurance about the OS image should verify the quote, event log, and VM
configuration with an independent dstack verifier.

### Offline audit

Report, receipt, and session files use the same size limits as live artifact
fetches: 64 MiB, 64 KiB, and 64 MiB respectively. Oversized files are rejected
before JSON parsing.

`pap audit` receipt-only options (`--request-body`, `--response-body`,
`--session`, `--require-claim`, `--pin`, and `--require-verified`) require
`--receipt`; using one without it is a usage error (exit 2).

### One pinned curl request

```sh
pap curl https://rapid.api.redpill.ai/v1/chat/completions -- \
  --fail-with-body --no-buffer \
  --header @auth-headers.txt \
  --header 'content-type: application/json' \
  --data-binary '{"model":"MODEL_ID","messages":[{"role":"user","content":"Hi"}],"provider":{"aci_verified":true}}'
```

Create `auth-headers.txt` with an `Authorization: Bearer …` line and restrict
its permissions to your user. Passing the file path keeps the key out of the
process argument list; do not pass a literal authorization header in argv.

`pap curl` verifies a fresh service report under the
[verification policy](#verification-policy) flags, then starts system curl with
the attested TLS key pinned. The response stays on stdout and verification
output goes to stderr; with `--json` the transcript is one JSON line on stderr.
This command does not audit the response receipt; use `pap send` or
`pap serve` when that is required.

curl also validates the certificate chain against the system CA store, so the
service needs a CA-issued certificate. Production deployments normally have one.

The wrapper supports a single URL and these curl request options:

| Options | Purpose |
| --- | --- |
| `--header`, `-H`, `--data`, `-d`, `--data-raw`, `--data-binary`, `--json`, `--form`, `-F`, `--upload-file`, `-T`, `--request`, `-X` | Build the request. |
| `--fail`, `-f`, `--fail-with-body`, `--no-buffer`, `--silent`, `-s`, `--show-error`, `-S`, `--include`, `-i`, `--verbose`, `-v`, `--compressed`, `--head`, `-I` | Control output and transfer behavior. |
| `--output`, `-o`, `--max-time`, `--connect-timeout` | Write the result or set timeouts. |

Put options after `--` and give each value-taking option a separate argument.
Additional URLs, redirects, proxy or TLS overrides, config files, and other
curl options are rejected; this is deliberately not a general curl parser. The
URL is never globbed, so `[1-3]` or `{a,b}` in it is sent as written.

| Exit code | Meaning |
| --- | --- |
| 125 | pap refused the request or could not start curl: invalid options, failed verification, or curl missing. curl did not run. |
| Signal N (Unix) | curl received signal N; shells normally report this as 128 + N. |
| Any other | curl's own exit code; 0 is success. |

On Unix, pap replaces itself with curl after verification, so curl keeps the
same PID, receives signals directly, and determines the exact exit status or
signal. Windows starts curl and waits for its exit code. Child processes do
not inherit the CLI alias variable (`PRIVATE_AI_PROXY_ALIAS`).

Command-line usage errors, such as a missing URL, exit 2 before verification.

### Local verifying proxy

`pap serve <url>` verifies the service, prints the transcript, and refuses to
start unless the verdict is `VERIFIED`. It then listens on plain HTTP at
`127.0.0.1:4180` (`--listen` changes the address), so any OpenAI- or
Anthropic-compatible client can use it as a local base URL.
[Quickstart step 4](../../../docs/quickstart.md#4-use-it-as-a-local-endpoint)
walks through it against a live service.

Both the proxy and its control listener (`127.0.0.1:4183`, changed by
`--control`) bind only loopback addresses by default. Non-loopback addresses,
including wildcard binds, require `--allow-network-access`. These listeners
use plain HTTP, so allow network access only on a trusted network.

Both listeners reject a request with HTTP 403 unless `Host` is an IP literal
(IPv4 or bracketed IPv6, optionally with a port), `localhost` on a loopback
listener, or a name supplied with repeatable `--client-host NAME`. A supplied
name is accepted with or without the listener's port, case-insensitively, on
both listeners. The value must be a hostname without a port, path, scheme or
userinfo. Other names, missing or duplicate Host headers, and malformed hosts
are refused before handling the request. IP literals and `localhost` cannot be
rebound by DNS; adding a `--client-host` name is an explicit DNS-rebinding
trade-off, so add only names you control.

For example, a Docker container can reach a host-running proxy by its Docker
host name:

```sh
pap serve https://gateway.example \
  --listen 0.0.0.0:4180 --control 0.0.0.0:4183 \
  --allow-network-access --client-host host.docker.internal
curl http://host.docker.internal:4180/v1/models
```

A re-verification timeout keeps the previously trusted identity and releases
queued requests to retry the normal failure path.

Requests:

- Every method and path is forwarded to the same path on the service over the
  pinned channel, with headers passed through in both directions except
  hop-by-hop headers. Bodies are never logged or written to disk.
- A POST that carries E2EE request headers (E2EE v2 or the legacy transport)
  is rejected with HTTP 400 instead of forwarded. Send plaintext bodies.
- Every JSON POST body gets `provider.aci_verified: true` (spec 5.3), so an
  aggregator refuses rather than serve the request through an unverified
  upstream. `--allow-unverified` drops this demand.
- When verified serving or session pins are active, JSON request bodies must
  have an object top level, and `provider` must be an object or `null`.
  `provider: null` is treated like an absent provider and receives the local
  constraints. If present, `provider.aci_session_ids` must be an array of
  strings. Malformed JSON shapes are rejected locally with HTTP 400 before an
  upstream call; non-JSON POST bodies pass through unchanged.
- Session pinning is opt-in, in one of two ways that cannot be combined.
  - `--session <id>` (repeatable) defines a fixed accepted set. Each POST uses
    the intersection with its own pins, or this set when it has none, and a
    request whose pins are disjoint from it is rejected locally. The set is
    never refreshed: when the service refuses a superseded pin, its HTTP 412
    reaches the client unchanged.
  - `--require-claim <name[=source]>` derives the pin set from the audited
    current sessions, and `serve` refuses to start when no session satisfies
    the policy. When the service refuses a superseded pin (HTTP 412), the
    proxy re-derives the set and retries the request once.

  Both imply verified serving and cannot be combined with
  `--allow-unverified`.

Responses:

- Responses stream through byte-exact while the proxy digests the wire bytes.
  Receipt checks never delay delivery or retract delivered bytes.
- After a client disconnects, the proxy gives the upstream response up to
  three seconds to finish. It audits a complete response as usual, including
  when the client closes after the stream's terminal event. At the deadline,
  it closes any unfinished upstream response and records its receipt exchange
  as cancelled.
- For each POST response with an `X-Receipt-Id`, the proxy records the receipt
  id and body digests, keeping the last 256 exchanges. After delivery it
  fetches the receipt and the session it cites, using the request's bearer
  token only for that fetch, and runs the spec 9.3 and 9.2 checks. The audit
  also requires the cited session to be one of the request's pins (9.3(6)) and
  to satisfy `--require-claim` (9.2(3)).
- A 2xx POST response without a receipt header is flagged as failed at once
  (spec 5.2), since it can never be audited.

A keyset rotation blocks forwarding until a fresh verification passes. A
changed `X-ACI-Keyset-Digest` on a response triggers it, and so does a
handshake the pin refuses, since a rotated TLS key aborts the connection
before any response exists. A failed re-verification keeps the old pin. After a
successful one, the refused request is sent once more if the identity it was
admitted under still holds, and otherwise gets a retryable 503.

Standalone `serve` also opens a control listener on `127.0.0.1:4183`
(`--control` changes it; the web UI uses 4182), backed by the same receipt
store. `GET /receipts` lists recent exchanges, newest first.
`POST /receipts/<id>/verify` runs that receipt's audit again and returns the
verdict as JSON; send the service's `Authorization` header if the receipt fetch
needs it. `pap start` runs the same verifier inside the background service, which
opens neither listener: agents reach it through the Local API, and Usage keeps
its receipt audits.

`--json-events` (or the global `--json`) emits JSON Lines on stdout: `ready`
after verification and once the listeners are bound, with `proxy_url`,
`control_url` and the active `policy`; `request_complete` for each request and
its optional `receipt_id`; `blocked` when forwarding fails closed;
`identity_updated` after a successful re-verification; `identity_renewed` for
same-family refreshes, with the same identity payload; and `fatal` before an
unsuccessful exit. Human diagnostics stay on stderr.

## Lifecycle

```sh
pap service start
pap profiles list
pap start --profile work --timeout 90
pap status
pap stop
pap service stop --yes
```

`service start` starts the background service; Protect on launch
(`connect-on-launch`) may also start protection, including at login when the
background service starts at login. `start` waits for verified
protection. `stop` stops protection and restores managed agent configuration
but keeps management available.
`service stop` shuts down the background service. Closing the desktop app does not stop it.
`service restart` restarts the background service without ending the protection session:
agents stay pointed at the Local API, which answers again once the new background service
has verified the service.
When the background service has exited, `service stop` uses the same offline restoration
as `stop --offline`. Both end the saved session and restore agents through the
same journal and instance lock, including after a crash, supervised shutdown,
or Windows sign-out. Each connection is kept for the next time you start
protection.
Uninstall cleanup records its intent in the connection journal, so a later
`stop --offline --for-uninstall` completes the provider removal if the background service
exits first.
Running it again changes nothing. It holds the background service's instance lock while it
works and is refused while a background service runs; use `stop` or `service stop` then.
The Windows uninstaller runs it after `service disable --for-uninstall` and
`service stop`; if it fails, the
uninstaller shows why and asks whether to uninstall anyway, keeping the restore
data (a silent uninstall continues and logs why). If the app data was also
to be deleted, it cancels instead, since the app data holds the restore data.
On macOS and Linux, run `pap service disable --for-uninstall` before removing a supervised
CLI or desktop installation, or turn off **Start background service at login** in
Settings and then choose Stop Background Service and Quit. On Windows, uninstall removes the
app's Open at login entry. Mac App Store builds restore
agents through the app's Stop Background Service and Quit.
Stopping first restores the coding-agent configuration; if that fails, `service
stop` is refused so agents are not left pointing at a stopped Local API: it
reports that the background service keeps running, and the service log has the reason. Mac
App Store builds stop anyway. SIGTERM and SIGINT always stop the background service.
A supervised background service preserves its active protection session and agent
routing so they resume after verification on the next launch. A standalone
background service ends protection and restores agents on a signal. A failed restore is
logged and retried when it next starts. A signal during `service stop` waits
for that request and handles shutdown itself only if the request was refused.
On Windows, signing out or shutting down ends the
windowless background service without this sequence; the next start resumes the
protection session it left, and until then agents stay pointed at the Local API.
On an orderly service stop or restart, the Local API closes its listener and
lets in-flight requests finish while the verifier is still running. Running
management commands get up to 10 seconds. The Local API uses the time left in
the first 18 seconds of shutdown, then closes any requests that are still open
and stops the verifier. Open management connections and leftover background
tasks get up to 5 seconds each. The process has a 30-second shutdown watchdog.

Clients reach the background service through a socket in a per-user directory that does not
depend on how the session was started: `XDG_RUNTIME_DIR`, else `/run/user/$UID`,
on Linux, and the user's `/var/folders/…/T/` on macOS. A 0.2 beta background service
started with a custom `TMPDIR`, or on Linux without `XDG_RUNTIME_DIR`, listens
elsewhere: newer clients do not find it, and a new background service cannot start while it
runs. Stop it with the old build's `pap service stop`, or sign out or restart.

On Windows the background service starts detached from the console, like Node's `detached`
processes, but inside the caller's job object: a job that ends its processes
when it closes, as some remote shells and CI runners use, ends the background service too.

The user session survives transport failures, retries and profile changes until
protection is explicitly stopped. After an abnormal background service exit, its session ID
and usage can be resumed; verification and forwarding permission are never
restored from disk.

## Status

Human `status` summarizes the background service PID/version, active profile and provider,
saved credential presence, a settings file error, Local API exposure, TEE
identity/checks, catalog size and current-session usage. Retained
catalogs are labeled cached when protection is inactive. Reported costs are
session totals, not a billing reconciliation. Request contents and tokens are
never included in this summary. `--json` retains the full existing state shape.

Every command that prints a state (`status`, `status --watch`, `start`, `stop`,
profile, settings and web UI changes, and account sign-in) prints it as the
management API sends it: the state's fields plus `protection`, the
presentation derived from them (`phase`, such as `protected` or
`profileRequired`; `title`; `tone`; and `action`, the operation the
protection switch offers). `protection` is additive and always describes the
state it accompanies.

When the service answers but fails a verification check, such as a TLS key
that is not in its attested keyset (id-6), protection stays off (fail closed).
`start` exits `1` with code `service_verification_failed` and a message naming
each failed check, its spec section and detail, and what to do. The protection
session stays on, so the background service keeps retrying with backoff until `stop`.
`status` keeps the reason visible, also while a retry runs:

```text
Not protected (verification failed; retrying)
…
Checks: 5/7 passed, 1 failed, 0 skipped, 1 note
  Failed: id-6 the channel actually used is bound to the attested keyset (TLS SPKI or E2EE key) [9.1(6)]
…
Retry: verifying again (attempt in progress)
Error: Service verification failed: id-6 … [9.1(6)] — observed SPKI sha256:… is NOT an attested entry clients pin. The service's TLS certificate is not in its attested keyset. The operator must restart or fix the gateway; protection stays off.
```

While a retry is in progress, human output replaces transient verifier progress
with `Retry: verifying again (attempt in progress)`.

In JSON, `gateway.verificationFailed` is `true`, `gateway.protection.phase` is
`verificationFailed`, `gateway.checks` holds the transcript with the failed
check's `status` `fail`, and `gateway.error` holds the message. While a retry
runs they stay until its result replaces them. A verdict without a failed
check, such as PARTIAL or an incomplete report, is reported the same way and
names the verdict. The desktop app shows **Verification failed**, with
**Retrying…** while it retries, the failed check and the start of its reason;
the privacy dialog shows the full message.
The service log records it at warn level. `pap verify URL` prints the full
transcript without the background service.

Read-only commands do not start a missing background service. A successful `status` means
the query succeeded, not that protection is active: inspect `gateway.status`
and `gateway.configurationVerification` in JSON. Connection and configuration
states do not by themselves establish a verified inference session.

## Settings

Settings live in `config.toml` and the user's credentials in `credentials.toml`.
[Settings files](configuration.md) covers their locations, contents, hand
edits and syncing.

```sh
pap settings show                          # settings in effect and both file paths; never secrets
pap settings set appearance dark           # edits config.toml in place, keeping comments
pap settings set local-api.port 4190       # a key is its dotted path in config.toml
pap settings schema > config.schema.json
```

A `settings set` key is the setting's dotted path in `config.toml`, the way
`git config` and `cargo config get` name keys: `appearance`,
`connect-on-launch`, `update-channel`, `auto-cli-registration`,
`notifications.enabled` (and `.gateway`, `.local-api`, `.verification`),
`local-api.listen-address`, `local-api.allow-network-access`, `local-api.port`,
`local-api.client-host`, the same four under `web-ui.`, `web-ui.enabled` and
`web-ui.password`. `settings show` prints the settings under the same names.

`settings set` changes go through the background service like the desktop app's Settings
page. Hand edits apply as soon as they are saved, and `settings show` reports
invalid edits and unknown keys; see [Editing](configuration.md#editing).

### Reset Settings

`pap settings reset --yes` stops protection, disconnects managed agents, and
returns every setting in `config.toml` except the profiles and the active
profile to its default (including the Local API listener), and replaces the
web UI password with a new generated one. Profiles, their API keys, the Local
API token and usage history are kept.
The same operation is available under Settings > Advanced in the desktop app, which
also disables Open at login. CLI installation and system notification permission
are unchanged. Failures are reported; retry after resolving the reported conflict.

## Web UI

The background service can also serve the desktop app's interface to a browser, like the
web dashboards of other proxy tools. It is off by default, listens on
`127.0.0.1` unless you allow network access, and is not available in the Mac
App Store build. Set it up in the desktop app's Settings > Web UI, or with the
settings command; changes apply immediately without restarting the service:

```sh
pap settings set web-ui.enabled true
pap web-ui password show              # the sign-in password; treat the output as a secret
pap app open --web                    # opens or prints the address
pap settings set web-ui.port 4182     # default; must differ from the Local API (4180)
pap settings show                     # settings, file paths, and the web UI address or bind error
pap settings set web-ui.enabled false # closes the listener and ends every browser session
```

Browsers sign in with a password. As code-server does on first run, the service
generates one (128 random bits from the operating system, as 32 hex digits)
when none is set and keeps it in the owner-only `credentials.toml`, next to the
provider API keys, so the desktop app and CLI can show it like the Local API
key. The desktop app's Settings > Web UI shows it with Copy and **Generate New
Password**; in a terminal:

```sh
pap web-ui password show              # asks first; --yes for scripts
pap web-ui password rotate            # generates a new one and signs out every browser
printf '%s\n' "$PASSWORD" | pap settings set web-ui.password --value-stdin --yes
pap settings set web-ui.password      # or type your own at a hidden prompt
```

A password you choose must be at least 12 characters (at most 256); there are
no other composition rules. Do not reuse a personal password: it is stored in
plain text so the app can show it. It is never accepted as a command-line argument:
pass it on stdin with `--value-stdin` (one trailing newline is dropped) or at
the hidden prompt. Changing or rotating the password ends every browser
session. Earlier versions kept only an Argon2id hash of a chosen password; it
keeps signing in, but cannot be shown until you rotate it or set a new one.

Its port may be any of 1–65535, while the Local API requires 1024 or above: the
Local API port is written into every connected agent's configuration and must
bind for protection to work, whereas a web UI bind failure is only reported in
its status. The listener otherwise uses the same rules as the Local API's
`local-api.listen-address`, `local-api.allow-network-access` and
`local-api.client-host`, under `web-ui.` keys:

| Key | Default | Meaning |
| --- | --- | --- |
| `web-ui.password` | generated | Sign-in password you choose instead of the generated one. Read from stdin or a hidden prompt and kept in `credentials.toml`. |
| `web-ui.listen-address` | `127.0.0.1` | IPv4 or IPv6 address to bind. |
| `web-ui.allow-network-access` | `false` | Required before binding any non-loopback address. |
| `web-ui.client-host` | unset | Hostname or IP in the printed address and accepted as `Host`. Required when listening on `0.0.0.0` or `::`. |

Changing the address, port or client host moves the listener at once and ends
every browser session. If the address cannot be opened (for example, `Port 4182
is already in use on 127.0.0.1`), the service keeps running and reports the
error in `pap status`, `pap settings show` and the desktop app's Settings page.

Open `http://HOST:PORT/` (the client host or, without one, the listen address)
and sign in with the password. The desktop app's Web UI settings have **Open in
Browser**, and in a terminal:

```sh
pap app open --web
pap web-ui password show
```

`pap app open` still opens the installed desktop app when one is present and a
graphical session is available. Without either, or with `--web`, it opens the
web UI address in a browser in a local graphical session (never a terminal
browser) and prints it. The address carries no secret. When the web UI is off,
it asks `Web UI is off. Enable it on <address>:<port>? [y/N]`; `--yes` enables it without prompting, and `--non-interactive` without
`--yes` fails with a hint to run `pap settings set web-ui.enabled true`.

Signing in sets a session cookie, so reloading and other tabs of the same
browser share the session until it ends. As in code-server, sessions do not
time out and outlast a restart or upgrade of the service; a page left open
across an upgrade reloads to match the new version. Sessions end
when the page signs out (Settings > Connections > Sign Out), when the password
changes (also in `credentials.toml` while the service is stopped), when the web
UI is turned off or the running service moves its listener, when settings are
reset, when the service starts with the web UI off, and, for the least recently
used of 16 open sessions, when another browser signs in. The page then returns
to the sign-in page. Browsers cannot read or change the password; as
with code-server and Jupyter, it is managed outside the browser.

Security model:

- The password is kept in the owner-only `credentials.toml`, like the provider
  API keys, because the desktop app and CLI show it; a hash beside it would
  protect nothing from someone who can read that file. Settings reads,
  `status`, `settings show`, diagnostics and logs never include it. Sign-in
  compares SHA-256 digests in constant time. A hash kept by an earlier
  version is verified with Argon2id until replaced.
- Sessions are server-side. The browser holds only a 256-bit random token in a
  `pap_session_<port>` cookie with `HttpOnly; SameSite=Strict; Path=/` and a
  400-day `Max-Age`, the longest browsers keep; page scripts never see it.
  The service keeps only an HMAC-SHA256 of the password keyed by that token, in
  memory and in the owner-only `local-state.json`. It neither opens a session
  nor allows guessing the password without the token, and it stops matching
  once the password differs.
- If `local-state.json` is damaged or cannot be written, signing in and out
  still works but is not saved, and the service logs a warning: a new session
  then ends with the service, and a session signed out meanwhile can return
  after a restart. Changing the password ends it for good.
- The cookie cannot be `Secure` because the listener
  speaks plain HTTP, even on loopback. Cookies are not scoped to a port, so the
  name carries the port: a local web UI and a tunneled one on another port keep
  separate sessions. Signing out, and any response to an ended session,
  expires the cookie.
- The management socket or named pipe, restricted to the current user, is the
  root of trust: only the desktop app and CLI read, rotate or set the password
  over it. The web UI answers those methods as unknown.
- The listener binds `127.0.0.1` by default. A non-loopback address fails
  closed unless `web-ui.allow-network-access` is `true`.
- Requests must carry an allowed `Host`: the bound `IP:PORT`, the client
  `HOST:PORT`, `127.0.0.1:PORT` (or `[::1]:PORT`) when bound to every
  interface, and `localhost:PORT` when loopback reaches the listener. Browsers
  resolve `localhost` only to loopback (RFC 6761), so, as in Syncthing's GUI, no
  page can rebind it. Any other name is refused, which blocks DNS rebinding.
- Cross-site request forgery (following the OWASP CSRF cheat sheet): every
  request that is not a `GET` or `HEAD` must carry an `Origin` that names that
  same host exactly, or it is refused even with a valid cookie; this is the
  primary defense, since pages on another port of the same host are the same
  site to `SameSite`. `SameSite=Strict` keeps the cookie off requests started
  by other sites as defense in depth. Reads carrying `Sec-Fetch-Site` or
  `Referer` must also name this host. Mutations are `POST` with a JSON body
  (sign-out is `DELETE`), which HTML forms cannot send; `GET` never changes
  state; no CORS access is ever granted, so cross-origin pages cannot read
  responses; and the CSP sets `form-action 'none'` and `frame-ancestors 'none'`.
- The page and its assets load without a session; every `/api` route except
  sign-in requires one. Sign-in attempts and rejected API requests draw from a
  per-client rate limit: a burst of 10, then
  one every 3 seconds, answered with `429` and `Retry-After`. A wrong password
  and an unset one get the same answer. Each IPv4 address and IPv6 /64 has its
  own budget, so one client cannot delay sign-ins from others. Clients reaching
  a loopback listener through a TCP forwarder all appear as that forwarder and
  share its budget. At most two password checks run at once across all
  clients, which bounds Argon2 memory however many addresses send requests.
  A password you choose for a network listener should be long and unique.
- Browser requests run through the same command admission and dispatch as the
  management endpoint, and errors carry the same sanitized messages as the
  desktop app. Responses set a restrictive CSP, `nosniff`, `no-store` and
  `no-referrer`.
- A session has the same authority as the desktop app, including reading the
  Local API token. Treat an open session like an unlocked desktop app.

The browser UI degrades desktop-only integration:

| Feature | Web behavior |
| --- | --- |
| Profile import and exports | Browser file picker and downloads; browser paths are never sent to the service. |
| Clipboard and external links | Browser clipboard and allowlisted HTTPS tabs. |
| Open at login, tray/menu state | Hidden. Protect on launch remains shared with the background service. |
| OS notifications | Hidden. |
| Software updates | Settings > About announces a newer release in the saved channel with the exact upgrade steps for the background service's installation. For installs made by the macOS or Linux install script, **Install Update** has the service [run them](#updates-from-the-web-ui). |
| CLI registration | Hidden. |
| Account sign-in | RedPill and Phala both use a device code, so the sign-in can be approved from any browser; no callback reaches the service machine. |

### Updates from the Web UI

Where the macOS or Linux install script installed PAP, Settings > About offers
**Install Update** once the saved channel has a newer release. After a
confirmation the background service runs its own `pap update`, which verifies
the release as it does in a terminal. The browser sends no version, address,
channel or path. Every other installation needs root, another package manager
or its files unlocked, so its page shows the command only.

The updater outlives the service it replaces: under systemd it runs in the
transient user unit `private-ai-proxy-update.service`, elsewhere in its own
session. If systemd cannot create the unit, nothing is installed and the page
says so.

- One update runs at a time; a second request is refused.
- If the feed, a download made before the service stops, or the verification
  fails, the service keeps running and the page shows the reason.
- If the installation fails after the service stopped, the previous version
  starts again and the page says that the update was not installed.
- If neither version answers within ten minutes, the page stops waiting and names
  the commands to run on the host.
- After an update, protection resumes and the page reloads into the new version.

The updater's output is in `update.log` in the [logs directory](#logs), which
holds the latest attempt only.

### Remote Access

Prefer these options, in order. Sign in with the password from
`pap web-ui password show`.

1. **SSH tunnel.** Keep the listener on loopback and forward it:

   ```sh
   # Remote shell
   pap settings set web-ui.enabled true --yes

   # Local shell
   ssh -N -L 4182:127.0.0.1:4182 user@example-host
   ```

   Then open `http://127.0.0.1:4182/` locally. The local and remote ports must
   match, because the service checks the exact `Host` header.

2. **Tailscale.** Keep the listener on loopback and forward the port to your
   tailnet with a raw TCP forwarder. WireGuard encrypts the traffic, and only
   devices your tailnet policy allows can connect. Set the client host to the
   machine's MagicDNS name so the printed address and the `Host` check match:

   ```sh
   tailscale serve --bg --tcp 4182 tcp://127.0.0.1:4182
   pap settings set web-ui.client-host example-host.tailnet-name.ts.net --yes
   pap settings set web-ui.enabled true --yes
   pap app open --web    # http://example-host.tailnet-name.ts.net:4182
   ```

   Use `--tcp`, not the default HTTPS proxy: that proxy presents an `https://`
   origin on port 443, which the service rejects. Remove the forwarder with
   `tailscale serve --tcp=4182 off`.

3. **Direct LAN listening.** Bind a LAN address only on a network you trust:

   ```sh
   pap settings set web-ui.allow-network-access true --yes
   pap settings set web-ui.listen-address 192.168.1.20 --yes
   # or every interface, with the name clients use:
   # pap settings set web-ui.client-host studio.local --yes
   # pap settings set web-ui.listen-address 0.0.0.0 --yes
   pap app open --web    # http://192.168.1.20:4182
   ```

   The connection is **unencrypted HTTP**. Anyone who can observe or
   intercept traffic on that network can read the password as it is sent, the
   session cookie and every page, including the Local API token, and can
   act as the signed-in user. Use this only on a trusted network with a
   password you use nowhere else, and never expose the port to the internet,
   through port forwarding or otherwise. The desktop app's Settings page shows the
   same **Non-loopback** warning and asks for confirmation before saving.

Browsers treat plain HTTP on any address other than `127.0.0.1` as insecure, so
over Tailscale or a LAN the copy buttons are unavailable; select and copy text
instead.

## Profiles And Credentials

```sh
pap profiles show work
pap profiles edit work --name "Work gateway"
pap profiles verify work
pap profiles export --output profiles.json
pap profiles import profiles.json --yes
```

Adding, editing and verifying a profile use the background service's verification and
credential-storage policy. `profiles add` requires an unused profile ID.
Verification can change the active profile and
restart protection; it is not a read-only probe. `profiles verify` on the
profile that is protecting, without a new key, attests the service again where
it runs and, for an unchanged service, keeps its requests and streams; with a new key or another profile it says that
protection restarts before it asks, and reports the session once it has
resumed. The service is verified before anything is saved: when verification
fails, nothing is saved and the command exits `1` with the reason, as `start`
reports it. Verification attests the service and reads its model list; a
service that lists models without authentication does not reject a wrong key
there, so a bad key first shows as `service_key_rejected` on a request.
Replace a saved key with `pap profiles verify <id> --replace-key` (hidden
prompt) or `--key-stdin`. To restore an account credential, run
`pap profiles login <id>`. For RedPill, `--funding subscription|balance` picks the
billing method, and with Subscription `--balance-use` or `--no-balance-use` picks
whether the key may bill the account balance beyond the plan (off by default; see
[account login](account-login.md#device-code-and-cli)). Phala chooses both on its
browser approval page, so the flags are refused for Phala; `pap profiles show <id>`
reports the key's current `funding` and `overflowToCredits` when Phala Cloud does. Credentials use a hidden prompt
or explicit `--key-stdin`. Never pass a credential as an argument. Changing an
endpoint URL requires a credential for that destination, not implicit forwarding
of the old one. Exported profiles do not contain credentials.

`pap profiles use ID` exits `0` once the switch is applied and prints the
resulting status. While protection is on, it restarts on the new profile, so
that status may still be reconnecting or show why protection could not start
or verify. A profile without a credential is refused while protection is on,
and neither the active profile nor protection changes.

`pap profiles show ID` writes `Verified at` as a local time and adds, for a
RedPill or Phala account the service can read, what the app shows beside the profile:
the account balance with any promo credits, and the weekly subscription usage
or `Subscription inactive`. With `--json` they are, when the account reports
them, `subscriptionInactive`, `balanceUsd`, `grantedUsd` (decimal strings as
the service reports them), `planName`, `usedPercent` and `resetsAt`; a field
the account does not report is left out.

`--key-stdin` is for a pipe or redirected file, not a terminal.

## Automation

Use `--json --non-interactive` for data and `--yes` only for changes you intend
to approve. These flags are independent: JSON and non-interactive mode never
imply consent. Results go to stdout; failures go to stderr. Watch mode emits
one JSON snapshot per line: the current state, then one per change (0.1
also repeated an unchanged snapshot every second). Human-readable output is
not a parsing contract.

`pap status --json` and `pap service start --json` report the background service as the
management API's `GET /api/version` answers it: `apiVersion`, `product`,
`version`, `instanceId`, `processId` and `executable` (0.1 named the first
field `protocolVersion`). The local version response can also include
`agentPathOverrides` as an object mapping selector names to path strings,
`agentValidationOverrides` as an array of variable names, an
`acceptsAgentEnvironment` capability flag and a `supervised` boolean.
`pap start --json` and `pap status --json` include `agentPathWarnings` when applicable.
`pap doctor --json` reports the same warnings under `warnings.agentPaths`.
The `pap status --json` and `pap doctor --json`
reports include a `loginService` object. Its `enabled` and `active` booleans
report login registration and current activity independently. They describe
the login service managed by the OS. The `reason` field is `null` for an
ordinary state, or one of `disabled_by_user`, `skipped_environment_overrides`,
`automatic_registration_unavailable`, `path_overrides`, `unsupported`,
`service_manager_unavailable`, or `inspection_failed`. When PAP cannot inspect
the service, both booleans are false and the reason explains why. The
`detail` field contains human-readable text. `pap start --json` and
`pap agents connect --json` include `supervisionNotice` when they produce an
automatic registration warning. A command that fails prints
`{"error": {"code": "CODE", "message": "MESSAGE"}}` on stderr. `error.code` is
the background service's stable error code, such as `invalid_state`, `busy` or
`revision_conflict`, or `command_failed` for a failure the CLI reports itself;
`error.message` is text for people. Human-readable errors start with `error:`.
0.1 always reported `command_failed` and prefixed the message with the background service's code (`CODE: MESSAGE`). The desktop app
and the web UI receive the same `code` and `message`.

For reviewed agent changes, obtain a preview first:

```sh
pap --json agents connect codex --model MODEL --dry-run
pap --json --yes agents connect codex --model MODEL --revision REVISION
```

`pap --json agents list` reports `recorded: true` for every saved connection
and `connected: true` only while the agent's configuration routes it through
the Local API. A connection suspended because protection is off has its own
configuration restored: it reports `connected: false` (recorded but inactive)
until protection resumes.

Use the returned revision with the same agent, direction and options. A changed
configuration is rejected rather than silently re-previewed and approved.
When reviewing a connection while protection is off, run `pap start` before
previewing so the revision includes the verified model catalog.
Do not automatically retry mutations after a timeout or lost connection: they
may have completed. Query state before deciding what to do next.

Exit status is `0` for successful execution, `2` for invalid command arguments,
and `1` for operation failures. With `--json`, failures have an `error` object
with `code` and `message`. Argument errors use `invalid_arguments`; operation
errors use the background service's code, or `command_failed`. Classify failures by
`code`, never by parsing message text, and do not assume all failures are
retryable. `sessions --json` prints the service verification transcript on
stdout when verification fails, while still exiting nonzero and reporting the
failure on stderr. Every rejected session includes a human-readable `error`
describing fetch or audit failures, failed integrity checks, or unmet claims.
Human output shows the same reason with terminal control characters neutralized.

`doctor` reports every independent check, even when some fail. In that case it
prints the partial report on stdout and exits nonzero; the `errors` object
identifies failed checks. `settings` names the settings files; an invalid file
is an error. `warnings` lists problems that do not fail `doctor`: a
`credentials.toml` other users can read (`credentials`), profiles without a
saved credential (`profileCredentials`, with a command to replace it), and
unknown settings keys (`settingsFiles`). The `update` check is advisory: when
the release feed is unreachable it reports an `error` inside `update` without
failing `doctor`. `logs` is the directory of the service's log files.

### Magpie

Start protection with `pap start`, then add the Local API as a custom provider
in [Magpie](https://github.com/yetone/magpie).

```sh
magpie provider add "Private AI Proxy" url=http://127.0.0.1:4180/v1 key="$(pap token show)"
```

Magpie [skips automatic balance probes on loopback hosts](https://github.com/yetone/magpie/blob/main/internal/provider/balance_probe.go).
To show the balance in Magpie, replace `<id>` with the provider ID and set the
usage URL and balance field.

```sh
magpie provider set <id> balance=http://127.0.0.1:4180/v1/usage balance.path='$balance'
```

After running `pap token rotate`, update the provider's key in Magpie with the
new Local API token.

## Logs

The background service writes its diagnostics to `service.<date>.log` in the
`logs` directory of the app data directory (`pap doctor` prints the path), one
file per day with the last seven kept, like Ollama's `~/.ollama/logs`. The
CLI and the desktop app print theirs on stderr. Only this app's own events are
logged, not its libraries'. The service log also records startup, every
protection status change and error, and each shutdown step. An update started
from the web UI writes to `update.log` beside it. Logs never contain API keys,
tokens or the web UI password. The exported diagnostics report names the
directory with the home directory shown as `~`.

## Coverage

| Core capability | CLI |
| --- | --- |
| Background service and protection lifecycle | `service start/stop/restart/status`, `start`, `stop [--offline]`, `status --watch` |
| Background service supervision on Linux and macOS | `service enable/disable` |
| Browser management UI | `settings set web-ui.enabled true`, `web-ui password show`/`rotate`, `settings set web-ui.password --value-stdin`, `web-ui.listen-address`/`web-ui.allow-network-access`/`web-ui.client-host`, `app open --web` |
| Profile sign-in, inspection, verification and selection | `profiles login/list/show/add/edit/verify/use/remove` |
| Credential replacement and removal | `profiles verify --key-stdin`, `token clear-credential` |
| Agent configuration review and restoration | `agents list/connect/disconnect/disconnect-all` |
| Verified model catalog | `models list [--refresh] [--kind] [--search]`, `models show` |
| Usage, signed receipts, filtering, pagination, CSV and deletion | `usage list/show [--receipt]/export/clear` |
| Settings (`config.toml`) and its schema | `settings show/set/schema` |
| Local inference token | `token show/rotate` |
| Web UI password | `web-ui password show/rotate`, `settings set web-ui.password` |
| Configuration backups and redacted diagnostics | `profiles import/export`, `diagnostics` |
| CLI registration and app opening | `cli status/install/uninstall`, `app open` |
| Installation and connection diagnostics | `doctor` |
| Package upgrades | `update` |

When a system package owns the command, `pap --json cli status` reports
`systemManaged: true`. Settings → Advanced shows the command directory and
leaves removal to the package manager.

`models list` shows each model's id, name (with `[Uncensored]` when the
service marks the model `uncensored`, and `(Deprecated)` or
`(Deprecating <date>)` once the service sets a deprecation date, a calendar
date written in UTC as in the app), kind as the
app labels it (`Text`, `Embeddings`, `Decisions`, `Images`, `Transcription`,
`Speech` or `Rerank`) and price in the kind's unit, with the rates the app's
table for that kind shows: per million input and output tokens for text and
decisions models (and non-zero cache read and write rates for text models), per
million input tokens for embeddings and rerank models, per image, per minute of
audio, or per million speech characters. `--kind` takes the catalog's kind id
(`chat`, `embeddings`, `decisions`, `image`, `transcription`, `speech` or
`rerank`) and `--search` matches the name or id without regard to case, as the
Models page's tabs and search do; both filter the `--json` `models` too.
`models show <id>` prints the details dialog: kind, TEE, Uncensored, description,
deprecation, inputs and outputs, context and maximum output (not for image or
transcription models), capabilities, and every price that applies.

`usage list` starts with the Usage page's summary of the matching records
(requests, failed or rejected, billed media, tokens, reported cost and the
protected share of forwarded requests), then shows each record's id, local
time, agent (`Local API` for the Local API's own key), model (or path), usage,
reported cost and result (as the app shows it, such as `Protected`, `Cancelled`
or `Upstream failed`). When a client cancels before a response arrives,
the record has status 0 because no HTTP status was received. Delivery to the
service is unconfirmed. Usage is billed images, audio duration, or speech
characters of a media request, then its token count. `usage show <id>` prints
the receipt dialog: verdict, request, outcome, network, usage, cost, receipt
ID, notes and verification details. `status` adds a `Media` line to the
session usage once the session has billed images, audio, or speech, and prints
`Warning:` with the check's id, title and spec section for each check that
passed with a caveat. A request's cost in `usage show`, like prices, is exact
to six decimals with at least two, such as `$0.40`, `$0.000035` or `-$1.50`.
Balances, promo credits, the session cost in `status`, and the summary and
per-request costs in `usage list` show cents from $1 up, such as `$14,022.58`,
and below $1 up to four significant digits with at least two decimals, such as
`$0.2146`, `$0.000123` or `$0.50`. The app writes
the same figures; the CLI always groups digits in English style, while the app
follows the system locale.

Usage time filters take Unix seconds or a duration before now, such as `30m`,
`24h` or `7d`. Without `--since` the CLI covers all records; the app's Usage
page starts at the last 7 days. List pagination uses `--cursor` and
`--limit`; CSV export covers all records matching its filters, not just the
currently displayed page, and ends with the `image_count`, `audio_seconds`,
and `speech_characters` columns. Exports refuse existing destination files.

`usage show <id> --receipt` prints the signed receipt document (ACI spec §7.2)
the record's audit checked, byte for byte as the service returned it, to archive
or re-verify offline with `pap audit --receipt`. Receipts hold hashes and
verification metadata, never request or response content. They stay in the
local usage database, and `usage clear` deletes them with the records.
Requests already forwarded when you clear history can finish, but their late
usage reports and receipts stay out of the cleared history. An audit
reads at most 64 KiB of a receipt (the spec's test vector is under 1 KiB); a
larger document fails the audit without being checked or saved, so `--receipt`
reports that no receipt is saved, as it does before the audit finishes.

On Linux and direct macOS installations, `service enable` starts the background service
under the user service manager and configures it to start at login and after
crashes. On Windows, the desktop app manages **Open at login**. Notification
permissions and installer-based app updates are managed by the desktop app or
the OS installer. `doctor` also reports whether the saved update
channel (`settings set update-channel beta|stable`) has a newer release and shows
upgrade steps for this installation. `pap update` updates installs from the
official macOS, Linux, and Windows scripts. It verifies the target release's
OpenPGP-signed `SHA256SUMS` and the installer before stopping the background service or
handing off to the Windows installer. For supported package installations it
either performs the update or prints the package manager command. It directs
desktop app and portable archive users to their update source.
For updates performed by `pap` on macOS or Linux, connected agents stay
pointed at the Local API while the background service is stopped. Protection resumes
after the replacement, or the previous background service restarts if installation fails.
See [Updates by installation](distribution.md#updates-by-installation).
Shared notification preferences are available through `settings`. Grant
notification permission separately in the OS.
