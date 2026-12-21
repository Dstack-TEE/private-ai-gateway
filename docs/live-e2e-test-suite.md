# Run the live end-to-end suite

The live suite starts a local gateway, calls real provider APIs, verifies
returned artifacts, and preserves local artifacts for diagnosis. It is an
operator test, not part of the credential-free CI suite. Configured bearer
tokens are redacted, but request and response bytes remain in the artifacts.

The implementation lives in `scripts/live_e2e/`.

## Design rules

- Never trust unsigned provider metadata. A strict run compares the verifier
  result with reviewed references in `provider_refs/`, not with a live
  endpoint the provider does not sign.
- Never hide provider bugs with post-processing. The cases assert the
  provider's real output. A per-provider parameter such as
  `structured_output_max_tokens` changes the request, never the response.
- Skip rather than fail on unsupported capabilities. A case runs only for
  entries whose `capabilities` list includes it, and the structured-output
  case records `skipped` otherwise.

## What the main runner covers

`scripts/live_e2e/run.py` performs these phases in order:

1. Check tools, credentials, the dstack socket, the gateway port, and optionally the Rust build.
2. Run the provider-verifier bridge for every selected provider. Each result
   must be verified, carry embedded evidence (a digest and a `data:` URI), and
   include the entry's binding type.
3. Start a temporary gateway with generated static and upstream configuration,
   and require `GET /v1/models` to list every entry's `public_model`.
4. Run one chat lifecycle case for each provider with the `chat` capability.
5. Run one embeddings case for each provider with the `embeddings` capability.
6. Run reranking, image generation, image edits, audio transcription and speech
   cases for entries with the corresponding capabilities (below).
7. Run structured-output fidelity cases for `full` and `strict-release` profiles.
8. Write `summary.json` and stop the gateway.

Every request in these cases is buffered. Receipt hashing over streamed SSE
bytes is covered only by `streaming_smoke.py`; see
[Auxiliary scripts](#auxiliary-scripts).

### Lifecycle case

For each entry with the `chat` capability, the case:

1. Sends a chat completion and requires a 2xx response with an `id` and an
   `x-receipt-id` header.
2. Fetches `/v1/aci/attestation` with a fresh nonce and the receipt from
   `/v1/aci/receipts/{receipt_id}`.
3. Spot-checks the legacy `/v1/signature/{chat_id}` wrapper for its
   `text`, `signature`, `signing_address`, and `signing_algo` fields.
4. Runs `pap audit` offline on the report, receipt, the one attested session
   the receipt cites, the nonce, and the exact request and response bytes. Offline, the audit skips the hardware-quote and
   live-channel checks, so the case requires no failed check and passes on:
   - the nonce and keyset binding and the keyset expiry;
   - the receipt signature under the attested keyset and its keyset digest;
   - `request.received.body_hash` against the exact client body and the
     response hash against the exact response body; and
   - a verified `upstream.verified` event that cites a session, and that
     session's content address and binding.
5. Requires a request the gateway rewrote, such as a mapped model ID, to show
   as a `request.forwarded.body_hash` that differs from
   `request.received.body_hash`.
6. Fetches each cited session, recomputes its ID from the fetched bytes,
   requires the entry's `binding` type, checks the evidence digest, and
   requires `tee_attested` to be asserted.

### Audio transcription case

`audio_transcriptions` provider capability runs
`cases/audio_transcriptions.py` against `/v1/audio/transcriptions` using the
committed 94,958-byte [synthetic spoken WAV](../scripts/live_e2e/fixtures/README.md) in both `json` and `verbose_json`
formats. It checks required field types, recognizable fixture
words, positive integer billable seconds, response allowlists, null chat id,
received/returned body hashes, the serving attested session, and offline
`pap audit`. Artifacts preserve the exact raw multipart upload for audit.
The provider list includes NEAR `openai/whisper-large-v3` and a Privatemode
`whisper-large-v3` entry explicitly marked pending pinned-proxy verification.
Pending entries are skipped by default; select the provider explicitly for a
diagnostic probe. The latter is intentionally blocked by the gateway's encrypted-path allowlist;
it is not a launch-ready provider. No live provider call is part of unit tests.

Before launch, test `json` duration and `verbose_json` per provider.
NEAR's native JSON contains only `text`, so the gateway automatically requests
verbose output internally for NEAR audio while preserving the caller's format.
Run on an authorized test CVM, then delete the CVM. Do not enable production
routes until client fail-closed releases and control-plane audio ingestion ship.

### Image generation case

For each entry with the `images` capability, `cases/images.py` sends one
`POST /v1/images/generations` request (`n=1`, `size=512x512`, 300-second timeout).
It requires inline `b64_json`, rejects URL output, decodes strict base64, and
checks PNG, JPEG, or WebP magic. It fetches the receipt by `X-Receipt-Id`, checks
`endpoint == "/v1/images/generations"` and null `chat_id`, resolves the attested
session, and runs `pap audit` against the exact request and response bytes.
The NEAR entry is `near-ai-live-images`, using
`black-forest-labs/FLUX.2-klein-4B` and TLS SPKI binding:

```bash
CARGO_BUILD_JOBS=2 python3 scripts/live_e2e/run.py --profile quick --provider near-ai-live-images
```

This requires `NEARAI_API_KEY`, `DSTACK_VERIFIER_URL`, a dstack SDK socket, and
`pap`; it consumes one image generation. The standalone verifier forwards
`NEARAI_API_KEY` to the authenticated NEAR attestation endpoint and redacts it
from saved requests. Strict-release uses the reviewed model entry in
`provider_refs/near-ai.json` and requires `tls_spki_sha256`.
This verifies the router TLS channel, not the downstream image model instance,
workload, or weights. NEAR image responses carry no token usage; billing uses
`images.count` and the gateway's synthesized `usage.cost`.
Credential-free coverage includes a buffered 120-second upstream delay using
Tokio's controllable clock in `tests/middleware_completion.rs`, so CI does not
wait two minutes and no heartbeat can turn an image into an SSE response.

### Rerank, image edit and speech cases

These cases use `cases/lifecycle.py` to fetch and verify the report, receipt,
attested session, and exact request/response bytes with `pap audit`.

| Capability / case | Endpoint and checks | Provider entry / model |
| --- | --- | --- |
| `rerank` / `cases/rerank.py` | `/v1/rerank`: one ranked result, numeric relevance score, positive input-token usage and response allowlist. | `near-ai-live-rerank` / `Qwen/Qwen3-Reranker-0.6B` |
| `images_edits` / `cases/images_edits.py` | `/v1/images/edits`: committed `fixtures/edit.png`, inline image schema/base64/magic checks, exact multipart hash and null receipt `chat_id`. | `near-ai-live-images-edits` / `black-forest-labs/FLUX.2-klein-4B` |
| `speech` / `cases/speech.py` | `/v1/audio/speech`: nonempty WAV audio, audio content type and signed `usage.reported` Unicode scalar count. | `tinfoil-live-speech` / `qwen3-tts` (voice `ryan`) |

The NEAR entries require `NEARAI_API_KEY` and `DSTACK_VERIFIER_URL`; speech
requires `TINFOIL_API_KEY`. All three use TLS SPKI binding and the suite's
normal dstack socket and `pap` prerequisites. Select an entry with `--provider`
as for the image generation case. Each selected case consumes provider quota.

### Embeddings case

For each entry with the `embeddings` capability, the case sends a fixed
`POST /v1/embeddings` request and checks the OpenAI-compatible shape: a
non-empty `data[]` whose first `embedding` is numeric and not all zero.
Embeddings responses carry no `id`, so the case looks up the receipt with the
`x-receipt-id` response header. It then runs the same audit, requires
`receipt.endpoint == "/v1/embeddings"`, and checks the receipt events and cited
sessions as the lifecycle case does. To run it, pass `--providers-file` with an
entry for an embeddings model that your gateway can attest. For a Chutes TEE
embedding deployment, [the standalone probe](../examples/live_chutes_embedding.rs)
also exercises the encrypted transport.

The suite does not run load tests, availability measurements, browser verification, or every auxiliary smoke script in `scripts/live_e2e/`.

## Run the local multi-upstream smoke test

The credential-free local smoke suite builds a smoke image and runs two mock ACI upstreams and one router gateway with Docker Compose. All three mount the [forwarded dstack socket](local-development.md#connect-to-the-dstack-sdk). It does not call the live provider matrix.

It needs Docker with the Compose plugin, `curl`, `jq`, `cargo`, `sha256sum`, `awk`, and `openssl`. `scripts/local_multi_upstream_smoke.sh --help` lists the ports and paths it uses.

```sh
DSTACK_SOCK=/tmp/aci-dstack-sock-dev.dstack.sock \
  scripts/local_multi_upstream_smoke.sh
```

The script checks direct model routing, TLS-bound ACI-service verification, chat and embeddings receipts, attested sessions, runtime config replacement, and metrics. It tears down the Compose stack on exit unless `KEEP_STACK=1` is set.

Use this suite after changes to the ACI-service adapter, routing, receipts, sessions, config replacement, or the deployment-facing HTTP surface.

## Run the Phala multi-upstream smoke test

`scripts/phala_multi_upstream_smoke.sh` runs the same checks on Phala Cloud. It builds and pushes a smoke image (or deploys `IMAGE_REF`), deploys two mock ACI upstreams and one router CVM with a mounted upstream config, and checks routing, receipts, and metrics.

```sh
scripts/phala_multi_upstream_smoke.sh --help
scripts/phala_multi_upstream_smoke.sh
```

It needs `docker buildx`, the `phala` CLI, `curl`, `jq`, `cargo`, `sha256sum`, and `awk`, and writes compose files, reports, receipts, and metrics under `WORK_DIR` (default `/tmp/private-ai-gateway-smoke-router`). The script does not delete the CVMs it deploys.

## Prerequisites

Install the [development prerequisites](local-development.md#prerequisites) and
build the gateway:

```sh
uv sync --locked
cargo build --bin private-ai-gateway
```

The main provider matrix requires the credentials named in `scripts/live_e2e/providers.json`:

```sh
export TINFOIL_API_KEY='...'
export NEARAI_API_KEY='...'
export CHUTES_API_KEY='...'
```

The ignored 0G Private Computer live test exercises the native
`0g-private-computer` provider directly against the 0G router
(`router-api-cloud.0g.ai`), without a
gateway process. It reads the 0G API key from a file outside the repository,
for example `~/.config/private-ai-gateway/0g-api-key`:

```sh
export PRIVATE_AI_GATEWAY_0G_API_KEY_FILE=~/.config/private-ai-gateway/0g-api-key
cargo test --test 0g_private_computer_live -- --ignored --nocapture
```

It verifies the private-tier candidates for `glm-5.3`, or for the model in
`PRIVATE_AI_GATEWAY_0G_MODEL`, given as the provider's on-chain model id such as
`0GM-1.0-35B-A3B` (route preview, on-chain
record, DCAP quote, boot chain, signer), then sends a buffered completion, a
streamed completion, and a buffered JSON-mode completion with `reasoning_effort`
(both sealed). Each must open and its provider signature must verify; the
stream must end in `[DONE]`, and the JSON-mode content must parse as a JSON
object. `PRIVATE_AI_GATEWAY_0G_CHAIN_RPC_URL`
overrides the default chain RPC `https://evmrpc.0g.ai`. The test skips when the
key file variable is unset, missing, or empty. The key is held only in memory
and never printed. It sends live inference, so it is an operator check and does
not run in CI.

The runner loads a dotenv file before reading the environment. Its default is `.env` in the parent directory of this repository, not `.env` inside the repository. Override it explicitly when needed:

```sh
uv run python scripts/live_e2e/run.py --env-file .env
```

Do not commit provider credentials or generated upstream configuration.

### dstack socket

The temporary gateway needs a dstack key provider. By default the suite expects:

```text
unix:/tmp/aci-dstack-sock-dev.dstack.sock
```

Start a local dstack simulator or [forward a trusted test CVM socket](local-development.md#connect-to-the-dstack-sdk) to that path before running the suite. Use `--dstack-endpoint` to select another endpoint.

Preflight and the gateway launcher set `DSTACK_VERIFIER_URL` to `http://localhost:18080` when it is not already set, so the NEAR AI and Phala direct verifiers use that dstack verifier during the run. NEAR AI entries declare this variable as a prerequisite.

The run uses the vendored Python verifier unless `PRIVATE_AI_VERIFIER_DIR` overrides it; see [Install dependencies](local-development.md#install-dependencies).

## Run a preflight check

Preflight catches missing credentials, missing executables, a missing Unix socket, a busy port, and a failed gateway build without sending inference requests:

```sh
uv run python scripts/live_e2e/preflight.py \
  --env-file .env \
  --port 18086
```

Preflight also requires the Private AI Proxy CLI, which the lifecycle and embeddings cases use for `pap audit`: `PAP_BIN` if set, else `pap` on `PATH`.

Use `--no-build` only when the binary was already built and the goal is to avoid another compilation pass.

## Run the suite

Run the default quick profile against every configured provider:

```sh
uv run python scripts/live_e2e/run.py \
  --env-file .env \
  --profile quick
```

The runner writes its terminal result to `summary.json` in the artifact
directory printed at startup. Treat the run as successful only when the
selected cases are marked passed and the process exits with status 0, subject
to the warning at the top of this page.

Select one or more entries with repeated `--provider` arguments. A selector can match the entry name, provider type, or public model alias:

```sh
uv run python scripts/live_e2e/run.py \
  --env-file .env \
  --provider tinfoil-live \
  --provider chutes-live
```

Pass `--port 0` to allocate a free local port automatically.

## Profiles

| Profile | Provider verification | Chat, embeddings, and images | Structured outputs |
| --- | --- | --- | --- |
| `quick` | Live verifier result and channel-binding checks | Yes | No |
| `full` | Same as `quick` | Yes | Yes, for entries with the capability |
| `strict-release` | Also checks the configured model and expected binding against `provider_refs/<provider>.json` | Yes | Yes, for entries with the capability |

Strict references are allowlists, not recorded golden responses. The strict check validates that the selected model is accepted and that the verifier emitted the expected binding type. It does not pin every claim, measurement, or evidence byte.

`--skip-provider-verify` skips the standalone bridge phase. Gateway requests still use the verifier configured for their provider, so this option does not turn constrained inference into unverified forwarding.

## Provider matrix format

The providers file is a JSON array. Required fields are:

| Field | Meaning |
| --- | --- |
| `name` | Unique test entry and generated upstream name. |
| `provider` | Gateway provider type. |
| `base_url` | Provider HTTPS origin. |
| `public_model` | Model alias exposed by the temporary gateway. |
| `upstream_model` | Provider model identifier. |
| `api_key_env` | Environment variable containing the provider credential. |
| `binding` | Channel-binding type the verifier must return. |

Optional fields are:

| Field | Meaning |
| --- | --- |
| `capabilities` | Cases to enable, including `chat`, `embeddings`, `images`, `audio_transcriptions`, and `structured_outputs`. Other labels document provider features for auxiliary tests. |
| `requires` | Additional environment variables preflight must find. |
| `structured_output_max_tokens` | Token limit for the structured-output case, default `512`. Reasoning models can exhaust that budget before generating `message.content`. The Tinfoil and NEAR AI chat entries use `2048`. |
| `verification_refresh_seconds` | Per-upstream verifier refresh interval. |
| `session_refresh_seconds` | Provider session refresh interval. |
| `chutes_e2ee_api_base` | Alternate Chutes E2EE discovery origin. |
| `chutes_chute_ids` | Map from upstream model to known chute identifier. |
| `chutes_e2ee_discovery_rounds` | Number of Chutes discovery passes. |
| `chutes_e2ee_discovery_interval_seconds` | Delay between Chutes discovery passes. |
| `privatemode_manifest_log_path`, `privatemode_proxy_image_digest` | Required for `privatemode`. The runner writes a matching static `privatemode_proxy` policy with the shared API credential's path and SHA-256; run the official proxy yourself at `base_url`. The standalone verifier phase defers to the gateway, so `strict-release` rejects `privatemode` entries. |
| `accepted_subjects` | Upstream `accepted_subjects` pins, for example the `tdx-measurement:sha256:` pins `armet-ai` requires or the `gcp-cs-image:sha256:` pins `trustedrouter` requires. |

Example:

```json
[
  {
    "name": "provider-live",
    "provider": "tinfoil",
    "base_url": "https://inference.example",
    "public_model": "live-model",
    "upstream_model": "provider/model-id",
    "api_key_env": "PROVIDER_API_KEY",
    "binding": "tls_spki_sha256",
    "capabilities": ["chat", "streaming", "structured_outputs"],
    "structured_output_max_tokens": 1024
  }
]
```

Validate a new entry with the quick profile before adding a strict reference. A strict reference should come from a reviewed provider policy, not from copying the first observed value.

## Artifacts

The default artifact root is:

```text
/tmp/private-ai-gateway-live-e2e/<UTC-like local timestamp>/
```

Choose another root with `--artifacts-dir`. Each run includes:

- `summary.json`, including the selected profile and phase results;
- `aggregator.log`;
- `aggregator-upstreams.redacted.json`;
- standalone provider-verifier requests with credentials redacted;
- provider-verifier outputs;
- exact request, response, report, and receipt bytes for each lifecycle case;
- user-verification summaries;
- fetched session records and compact summaries;
- structured-output inputs, outputs, and summaries when enabled.

The runner writes each provider key into the temporary gateway's upstream config as `bearer_token`, and removes the key's environment variable from the gateway process. The gateway passes credentials to the verifier bridge as JSON on stdin, never through the environment or arguments.

The runner removes its temporary directory, which holds the generated gateway config and state, on exit. `KEEP_LIVE_E2E=1` keeps it for debugging. The kept directory contains the real provider keys in `upstreams.seed.json` and `state/upstreams.json`, so delete it when you are done. The artifact directory does not hold those keys, but it can contain model inputs, outputs, attestation evidence, endpoints, and public identity material. Handle it as test records.

## Auxiliary scripts

The main runner does not dispatch every script in the directory. Run these separately when their narrower behavior is under test:

| Script | Purpose |
| --- | --- |
| `streaming_smoke.py` | Streams a chat completion and checks that the receipt's `response.returned` hash matches the exact SSE bytes. The main runner does not test streaming. |
| `chutes_session_smoke.py` | Chutes session discovery and request behavior. |
| `chutes_rate_probe.py` | Chutes rate and capacity observations. |
| `router_refresh_smoke.py` | Boots one router upstream (`near-ai` or `tinfoil`) and checks that background refresh re-verifies its session with no inference traffic. |
| `router_session_smoke.py` | Sends two models through one router upstream and checks that both receipts cite the same session. |
| `bfcl_v4.py` | BFCL tool-calling evaluation. See [Run the BFCL evaluation](#run-the-bfcl-evaluation). |
| `user_verify.py` | Verifies a received response. See [Verify a received response](#verify-a-received-response). |

[Test per-user cache salts on a disposable CVM](cache-salt-cvm-test.md) covers prompt-cache partitioning against a deployed gateway; its scripts live in `scripts/cache_salt_cvm/`.

Read each script's `--help` output before use. These tools call live systems and can consume provider quota. Run the router smokes from `scripts/`, for example `uv run python live_e2e/router_session_smoke.py tinfoil`.

## Verify a received response

`scripts/live_e2e/user_verify.py` answers "I received this response; did it come from the verified gateway and a verified upstream?" It fetches the gateway report with a fresh nonce, the receipt, and the session the receipt's `upstream.verified` event cites, then runs `audit` on them:

```sh
uv run python scripts/live_e2e/user_verify.py \
  --base-url https://gateway.example \
  --chat-id <chat-id-or-receipt-id> \
  --bearer-token "$TOKEN" \
  --request-body request.json \
  --response-body response.json
```

`--chat-id` accepts either the response's chat ID or the `x-receipt-id` value. `--request-body` and `--response-body` are optional; with them, the audit also checks the request and response hashes. To audit saved artifacts offline, pass `--report-file` and `--receipt-file`, plus `--session-file` and `--nonce` when available. `--pap-bin` defaults to `PAP_BIN`, else `pap`.

The output is the `pap audit --json` transcript: a `checks` array with each check's ID, spec section, status, and detail, and a `verdict` with the pass, fail, and skip counts. The exit status is non-zero unless the verdict is `VERIFIED`.

## Run the BFCL evaluation

`scripts/live_e2e/bfcl_v4.py` runs the Berkeley Function Calling Leaderboard v4 through a local gateway over Chat Completions. It measures native tool-call and multi-turn fidelity; `run.py` stays the source of truth for report, receipt, and binding verification.

```sh
uv run python scripts/live_e2e/bfcl_v4.py \
  --providers-file scripts/live_e2e/providers.glm.json \
  --test-category single_turn,multi_turn \
  --max-cases 20 \
  --no-build
```

The wrapper needs a BFCL checkout at `--bfcl-dir` (default `BFCL_DIR`, or `../gorilla-bfcl/berkeley-function-call-leaderboard`). It exposes each provider under a BFCL-supported OpenAI Chat Completions model key (`--bfcl-model`), then runs BFCL's own `generate` and `evaluate` commands.

| Flag | Meaning |
| --- | --- |
| `--test-category` | BFCL category or group, repeated or comma-separated. Default `single_turn,multi_turn`. |
| `--sample-rate` | Fraction of cases per category. Default `0.01`. |
| `--sample-mode` | `deterministic` (default) spreads samples by case ID; `random` uses `--sample-seed`. |
| `--min-per-category` | Minimum cases per category. Default `2`, because BFCL's leaderboard step needs two latency points. |
| `--max-cases` | Cap on total cases, keeping a spread of categories. |
| `--provider`, `--port`, `--dstack-endpoint`, `--artifacts-dir`, `--env-file`, `--no-build` | Same meaning as for `run.py`. |

`scripts/live_e2e/providers.glm.json` compares three served GLM variants through
their respective attestation and transport paths. It uses GLM 5.3 on Tinfoil,
GLM 5.3 Flash on NEAR AI, and GLM 5.1 on Chutes. Scores reflect both the
model variant and the provider.

## Failure diagnosis

Start with `summary.json`, then inspect `aggregator.log` and the failing provider directory.

| Failure | First checks |
| --- | --- |
| Missing environment variable | Confirm `--env-file`, the selected matrix entry, and `api_key_env` or `requires`. |
| Missing dstack socket | Start the simulator or pass the correct `--dstack-endpoint`. |
| Provider verification failure | Inspect `provider-verifier-output.json`, then compare it with the provider policy in `docs/providers/`. |
| Binding-type mismatch | Check the matrix `binding` and the verifier's `channel_bindings`. Do not weaken the expectation without reviewing the provider protocol. |
| Gateway never becomes ready | Inspect `aggregator.log`, generated model aliases, and port ownership. |
| Receipt or session assertion failure | Compare the raw receipt, session artifact, and the [API reference](api-reference.md) before changing the test. |
| Strict-reference failure | Confirm the model and policy really changed before updating `provider_refs/`. |

For credential-free validation, use the [repository checks](local-development.md#run-the-repository-checks) instead of the live suite.
