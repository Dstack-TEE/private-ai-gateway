# Configuration reference

Private AI Gateway reads one static JSON file at startup and owns one writable
state directory. Upstream routes have a separate JSON schema because operators
can replace them at runtime.

Unknown fields are rejected in both schemas.

## Static Gateway Config Fields

Set `PRIVATE_AI_GATEWAY_CONFIG_PATH` to a readable JSON file. The binary does
not expose the individual static fields as environment variables. Provider
verifier child processes use the bridge variables listed under
[Environment Variables](#environment-variables).

Operators configure `state_dir`, not the individual writable files inside it.
The gateway creates the directory on startup and owns the files within it.

Minimal container configuration:

```json
{
  "bind": "0.0.0.0:8086",
  "state_dir": "/var/lib/private-ai-gateway",
  "dstack_endpoint": "unix:/var/run/dstack.sock"
}
```

### Static fields

| Field | Type | Default | Contract |
| --- | --- | --- | --- |
| `bind` | string | `127.0.0.1:8086` | TCP listener address. The gateway serves HTTP and does not terminate TLS. |
| `state_dir` | string | `/var/lib/private-ai-gateway` | Writable directory owned by one gateway process. An empty string is rejected. |
| `upstream_config_seed_path` | string | unset | Read-only upstream JSON copied to `<state_dir>/upstreams.json` only when the active file is missing or whitespace-only. |
| `upstream_pull` | object | unset | Authenticated HTTPS source for the complete runtime upstream config. See [Upstream pull](#upstream-pull). |
| `accepted_releases` | object | unset | A signed list of accepted `phala-direct` releases: where it is published and which workflow must have signed it. Requires `accepted_releases_seed_path`. See [Accepted releases](#accepted-releases). |
| `accepted_releases_seed_path` | string | unset | Read-only copy of the list to start from. Its `sequence` is the lowest the gateway will ever put in force. Required with `accepted_releases`, and a startup error without it. |
| `admin_token` | string | unset | Bearer token for the upstream admin API. Admin routes return `404` when unset. |
| `admin_token_sha256` | hex string | unset | SHA-256 the admin token must match, whether it comes from `admin_token`, `PRIVATE_AI_GATEWAY_ADMIN_TOKEN`, or `PRIVATE_AI_GATEWAY_ADMIN_TOKEN_FILE`. Startup fails on a missing or mismatched token. |
| `keyset_not_after_seconds` | positive integer | `2592000` | Lifetime of a sealed workload keyset. The gateway re-seals the same keys with a fresh `not_after` once half the lifetime has passed, so the served keyset digest changes then. Zero is rejected. |
| `attested_session_ttl_seconds` | positive integer | `3600` | Validity of newly sealed attested sessions, independent of receipt retention and verifier-cache TTL. Zero, negative, non-integer and unrepresentable expiry values are rejected. Existing documents keep their original expiry. |
| `subject` | string | unset | Optional policy-interpreted workload-keyset subject. The gateway publishes it but generic verifiers do not trust it without an acceptance policy. |
| `direct_serving` | boolean | `false` | Report `service_capabilities.serving: "direct"` for a workload that performs inference itself and has no upstream hop. Setting it together with `middleware` is a startup error. |
| `tls` | object | empty | Downstream certificate bindings published in the attested keyset. See [Downstream TLS binding](#downstream-tls-binding). |
| `dstack_endpoint` | string | dstack SDK default | dstack SDK endpoint. `unix:/path` and `unix:///path` are normalized to `/path`; HTTP endpoints pass through to the SDK. |
| `middleware` | object | unset | Enables the in-process middleware and external control-plane client. See [Middleware fields](#middleware-fields). |
| `privatemode_proxy` | object | unset | Static policy for an official Privatemode proxy co-deployed in the measured Compose. Required before a `privatemode` route can load. See [Privatemode proxy](#privatemode-proxy). |
| `allow_stale_tcb` | boolean | `false` | Admit a `phala-direct` upstream whose platform TCB status is not `UpToDate`, as long as it is not `Revoked`. The session records the stale status and refutes `tcb_up_to_date`. When false, any status other than `UpToDate` fails verification. Upstream config cannot set this. See [Phala direct verification](providers/phala-direct/verification.md#verification-algorithm). |
| `accepted_dstack_kms_root_ca_public_keys` | string array | The Phala, Base, Ethereum and Fast Ethereum KMSes published at [cloud.phala.com/reference-values](https://cloud.phala.com/reference-values) | Root CA public keys, as lowercase hex of the DER SubjectPublicKeyInfo, of the dstack KMSes a `phala-direct` upstream may boot its keys from. An upstream that booted from any other key provider fails verification. Setting it replaces the default; an empty list rejects every `phala-direct` upstream. Upstream config cannot set this. Not the same as the per-upstream `accepted_dstack_kms_root_public_keys`, which holds KMS root signing keys for `aci-service`. See [Phala direct verification](providers/phala-direct/verification.md#kms). |
| `accepted_dstack_app_ids` | object | unset | dstack app IDs a `phala-direct` upstream may run as, keyed by the root CA public key of the KMS that serves them. Each key must also be in `accepted_dstack_kms_root_ca_public_keys`; each value is a list of 20-byte app IDs as 40 lowercase hex characters without `0x`. When set, the RTMR3-measured app ID must be listed under the attested KMS. Unset leaves the app ID unchecked, and the gateway logs a warning at startup. An empty object rejects every `phala-direct` upstream. Upstream config cannot set this, and per-upstream `app-id:` subjects do not widen it. See [Phala direct verification](providers/phala-direct/verification.md#app-id). |
| `allow_non_tee_domains` | string array | `[]` | Hostnames whose requests may reach non-TEE upstreams. Every other hostname is TEE-only. Entries are hostnames without a scheme, port, or path, matched lowercase; an invalid entry is a startup error. See [TEE-only hostnames](#tee-only-hostnames). |
| `upstream_verification_concurrency` | positive integer | `4` | Maximum concurrent background verifier-cache refreshes, including initial verification. Limits pressure on the shared verifier sidecar; request-time verification is independent. |
| `max_buffered_response_bytes` | positive integer | `67108864` (64 MiB) | Operator resource limit for each buffered upstream response, including error bodies, metadata/attestation reads, and decrypted Chutes gzip output. Streaming success responses are not collected under this limit. See [Buffered response memory](#buffered-response-memory). |

Do not set `upstream_verification_concurrency` in production until the rollback
window has passed: the older binary rejects unknown static configuration fields.

Before rolling back to a binary without `attested_session_ttl_seconds`, remove
that field if explicitly configured: older binaries reject it as unknown.
Rollback restores the earlier admission/citation and streaming-retention bugs.
`receipt_ttl_seconds` remains a service-library setting with default `3600`;
it is not a static gateway configuration field. There is no environment or
per-provider override for session validity.

### Buffered response memory

`max_buffered_response_bytes` is a gateway memory policy, not a maximum derived
from the embeddings API. Buffered receipts and response canonicalization require
complete upstream bodies; this setting bounds each collected body and Chutes'
decompressed output. A body above the configured value returns a sanitized
`502`. Initial buffer reservation remains capped at 1 MiB. Concurrent requests,
parsing, decryption, and canonicalization can retain additional copies, so this
is not a total process-memory budget. Audio transcription responses are capped at the
smaller of this setting and 8 MiB.

Canonical ACI service attestation fetches use this same configured limit.

The default remains 64 MiB. Very large float-format embedding batches can exceed
it: raising the limit permits those responses at a higher per-request memory
cost. Select a value using the deployment's memory and concurrency budget.
Current official [OpenAI Python SDK](https://github.com/openai/openai-python/blob/10f9dd012363229a6c6f3fddb73403427fcd5eef/src/openai/lib/_parsing/_embeddings.py)
and [Node SDK](https://github.com/openai/openai-node/blob/2ac178e958fce3d4bc3ae7c5ebcb4cad7244bdf7/src/lib/embeddings.ts)
request base64 by default and decode it locally; raw HTTP defaults to float, and
PAG preserves an explicitly requested `encoding_format`.

Like `upstream_verification_concurrency`, this setting has no environment or
per-provider override. It follows the configured-buffer policy used by
[Envoy](https://www.envoyproxy.io/docs/envoy/latest/api-v3/extensions/filters/http/ext_proc/v3/processing_mode.proto#enum-extensions-filters-http-ext-proc-v3-processingmode-bodysendmode).
Remove the field before rolling back to a binary that does not recognize it.

### Runtime state files

The gateway derives these paths from `state_dir`:

| Path | Mutability | Purpose |
| --- | --- | --- |
| `upstreams.json` | Replaced through the admin API or `upstream_pull` | Active upstream routes and credentials. |
| `sessions.jsonl` | Append and periodic compaction | Attested-session records. |
| `sessions.jsonl.lock` | Advisory lock | Prevents two gateway processes from owning one session log. |

[Storage: compacted JSONL](attested-session-system.md#storage-compacted-jsonl)
describes how the gateway replays and compacts `sessions.jsonl`.

Do not share one state directory between running gateway processes. The second
process fails to acquire the session-log lock.

### Seed behavior

When `upstream_config_seed_path` is set, startup follows this order:

1. Read `<state_dir>/upstreams.json` if it exists.
2. Keep it when it contains any non-whitespace bytes.
3. Otherwise read and validate the seed.
4. Copy the validated seed to the active path.

An existing active file wins even if a new deployment changes the seed. Replace
the active config through `PUT /v1/admin/upstreams` or reset the state volume as
an explicit operator action.

## Upstream pull

`upstream_pull` lets each replica fetch the complete runtime config without
requiring the control API to reach replica-private addresses. The gateway sends
the dedicated token only in an `Authorization: Bearer` header over HTTPS and
refuses redirects so the credential cannot move to another origin.

| Field | Type | Default | Contract |
| --- | --- | --- | --- |
| `upstream_pull.url` | string | required | HTTPS URL returning schema version 1 with an `upstreams` array. Credentials and fragments are rejected. |
| `upstream_pull.token` | string | required | Dedicated 32 to 256 byte machine credential. It must differ from `admin_token` and `middleware.control_token`. Newlines are rejected. |
| `upstream_pull.refresh_seconds` | positive integer | `300` | Successful polling cadence. Replicas apply ±10% jitter; failures retry with bounded exponential backoff. |
| `upstream_pull.request_timeout_seconds` | positive integer | `90` | Whole-request timeout, including response transfer. Responses larger than 4 MiB are rejected. |

A pulled config is parsed, validated, and built completely before the active
file and in-memory router are atomically replaced. Invalid responses and HTTP
or TLS failures retain the last valid local config. An unchanged digest is not
rewritten. On a new replica whose local config is empty, failure of the initial
pull aborts startup so an empty router cannot enter the load-balancer pool.
When a pull installs a new configuration, added and edited upstreams with
verifier routes start with empty caches. Editing any field, including model
mappings and routing fields, rebuilds that upstream's verifier. Upstreams whose
full configuration is unchanged retain their caches, and warm successful
entries keep their expiry-based schedule. Failing targets lose retry deferral.
In-flight refreshes are canceled, and targets that are still due are retried
under the new configuration.

## Accepted releases

Upstream routes and their `accepted_subjects` are runtime config: they come
from the admin API or `upstream_pull`. `accepted_releases` adds a check whose
policy does not: the static, measured config names a list published elsewhere
and the workflow that signs it, and the gateway holds `phala-direct` upstreams
to what that list says.

| Field | Type | Default | Contract |
| --- | --- | --- | --- |
| `accepted_releases.url` | string | required | HTTPS URL of the list. |
| `accepted_releases.signer_identity` | string | required | Identity of the GitHub Actions workflow that signs the list, as written in the signing certificate: `https://github.com/<owner>/<repo>/.github/workflows/<file>.yml@refs/heads/<branch>`. The repository in it is also where the signature is fetched from. Any other shape is a startup error. |
| `accepted_releases.refresh_seconds` | positive integer | `300` | Polling cadence. Replicas apply ±10% jitter; failures retry with bounded exponential backoff. |
| `accepted_releases.request_timeout_seconds` | positive integer | `30` | Timeout of each fetch. |
| `accepted_releases.require_for_phala_direct` | boolean | `false` | Refuse every `phala-direct` upstream whose compose hash the list does not accept, whatever each workload's `enforce` says. See *Holding every `phala-direct` upstream* below. |

The list:

```json
{
  "schema": "accepted-releases/v1",
  "sequence": 7,
  "workloads": {
    "example": {
      "models": ["org/model"],
      "enforce": true,
      "releases": [
        {
          "release": "example/2026-01-01",
          "apps": [
            {"kms": "base", "app_id": "<40 lowercase hex>", "compose_hash": "<64 lowercase hex>"}
          ]
        }
      ]
    }
  }
}
```

A workload names the models it serves, the releases accepted for them, and for
each release the dstack apps it covers, each named by its KMS and app ID, with
the compose hash it measures to there. The gateway holds an upstream to the
compose hashes; the KMS and app ID are checked for shape only. A list with an unknown
member or another `schema` is refused whole. A model named by two workloads
accepts the releases of both, and the two must agree on `enforce`.

**The check.** For a request that requires verification and asks for a model
whose workload has `enforce: true`, the upstream that serves it must be a
verified `phala-direct` upstream whose measured compose hash is one of that
model's accepted hashes. Any other upstream is refused before the request
leaves the gateway, with the failure `provenance_not_accepted`; in middleware
mode the next candidate is tried. The key is the model the client asked for,
compared without regard to case, and not the route or upstream type chosen for
the request, so the check cannot be stepped around by routing the model
elsewhere. It holds for the names the list gives a model: list every name a
model is served under, because a request under another name is not held to the
list. A request that names no model is held to the list by the model of
the upstream chosen for it. A model the list does not name, a workload with
`enforce: false`, and a request that does not require verification are never
refused by this check. Per-upstream `accepted_subjects` still apply: an
upstream must pass both.

**Holding every `phala-direct` upstream.** `enforce` follows the model: it also
keeps an enforced model off every other provider, and it does not reach a model
name the list lacks. `require_for_phala_direct: true` follows the upstream
instead. For a request that requires verification, a `phala-direct` upstream is
refused unless its measured compose hash is accepted for the model the client
asked for or, when the list does not name that model (an alias, for example),
for any model on the list. Upstreams of other providers are not affected, so a
model can still be served by several. The refusal is the same
`provenance_not_accepted`, and the next candidate is tried. The setting is in the
measured config, so a client can check that it is on; the list cannot turn it
off. `enforce` keeps its meaning, and both checks apply.

With it on, accept a release before a node that runs it takes traffic, and
revoke one only after no node runs it. To keep a request on such upstreams
altogether, combine it with a `provider.only` the gateway holds ([`middleware.provider_names`](#middleware-fields)).

**The signature.** The gateway fetches the list, then the GitHub artifact
attestation for its SHA-256 from
`https://api.github.com/repos/<owner>/<repo>/attestations/sha256:<digest>`,
and accepts the list only if a Sigstore bundle shows that `signer_identity`
signed exactly those bytes on a GitHub-hosted runner. Nothing is trusted
because of where it was fetched from. Sigstore's trust root is refreshed when
it can be reached and otherwise taken from the copy already on disk.
The attestation is fetched only when the list's digest changes.

**Sequence.** `sequence` only moves forward: a verified list whose bytes
differ from the one in force is refused unless its `sequence` is higher. Every
change to the list, a revocation included, must raise it. The seed is the floor, so a
gateway that lost its state cannot be handed an older signed list in which a
since-revoked release is still accepted. The seed is part of the measured
deployment and is not signature-checked. Ship a seed at least as new as the
last revocation.

**Failures.** A failed fetch or verification keeps the list in force; there
is no expiry. A verified list is kept at `<state_dir>/accepted-releases.json`
and used at the next start when it was verified for the same `signer_identity`
and is not older than the seed (the first refresh after a restart still
verifies the signature once); failing to write it does not stop the list taking
effect. Startup waits at most 20 seconds for the first refresh and continues on
the list it has.

**What clients see.** `GET /v1/accepted-releases` returns the list in force
and `verified_at`, the Unix time a refresh last confirmed it is the signed
list now published; `null` means the gateway has not confirmed it since it
started. A client matches the `compose_hash` in a `phala-direct` session
against the list to see which release an upstream runs.

Accept a new release before revoking the one it replaces, and turn `enforce`
on only after every node of the workload runs an accepted release: once it is
on, a node running anything else serves no request that requires verification.

## Downstream TLS binding

The gateway does not serve TLS, but it can attest the leaf certificate keys
used by a TLS terminator inside the same attested workload. Configure one mounted
leaf certificate for each public hostname.
[Bind public TLS identities](../deploy/README.md#bind-public-tls-identities)
has a two-domain example.

| Field | Contract |
| --- | --- |
| `tls.domain_certificates` | Array of unique domain and certificate entries. An empty array disables configured downstream bindings. |
| `tls.domain_certificates[].domain` | Hostname without a scheme, port, path, whitespace, comma, or trailing dot. Matching is lowercase. |
| `tls.domain_certificates[].certificate_path` | Non-empty path to a PEM or DER leaf certificate readable at startup. |

At startup, the gateway parses each first PEM certificate (or the DER file),
computes `SHA256(SubjectPublicKeyInfo)`, and places the digest and domain in the
workload keyset. Raw digest input is not supported.

When at least one domain binding exists, both canonical and legacy attestation
handlers require a `Host` that matches a configured domain. The report includes
the selected `attestation.evidence.downstream_tls_binding`. Unknown or malformed
hosts return `404` instead of an unbound report.

The TLS terminator that holds these certificates' private keys runs inside the
attested workload; [Bind public TLS identities](../deploy/README.md#bind-public-tls-identities)
covers its setup and key custody.

## TEE-only hostnames

Every hostname is TEE-only unless the static `allow_non_tee_domains` field
lists it. The gateway matches the request's `Host` header, lowercased and
without a port. A request whose `Host` is missing or malformed is TEE-only, so
the component in front of the gateway must forward the original `Host`.

On a TEE-only hostname:

- inference requires ACI verification as if the client sent
  `provider.aci_verified: true`, and a client `aci_verified: false` is ignored;
- a model with no attested route fails closed with
  `503 upstream_verification_failed`;
- `/v1/models` lists only TEE models. With middleware, the catalog relay
  replaces any client `tee` query parameter with `tee=true`, and the
  pre-consult carries `tee: true` so the control plane can deny a non-TEE
  model, normally with `404`. Without middleware, the gateway lists only
  models whose configured upstream has a TEE
  [provider value](#provider-values);
- the [legacy attestation report](api-reference.md#legacy-compatibility-endpoints)
  answers a `model=<id>` request for models in that catalog. A hostname that
  allows non-TEE refuses every `model=<id>` request.

Attestation reports state the policy of the hostname they were requested
through in `service_capabilities.tee_only`.

## Middleware fields

The optional middleware runs in the gateway process. It calls an external
control plane over HTTP or HTTPS and then calls the ACI service in-process.

```json
{
  "middleware": {
    "control_url": "https://control.example",
    "control_token": "<control-plane-bearer-token>"
  }
}
```

| Field | Type | Default | Contract |
| --- | --- | --- | --- |
| `middleware.control_url` | string | required | Non-empty base URL. `/consult/pre`, `/consult/post`, and catalog paths are appended to it. |
| `middleware.control_token` | string | unset | Optional bearer token sent to the control plane. Blank strings are treated as unset. |
| `middleware.control_timeout_ms` | integer | `60000` | Timeout for pre-consult and catalog requests. A failed pre-consult denies the inference request. |
| `middleware.control_post_timeout_ms` | integer | `10000` | Timeout for post-request usage reports. Failure does not change a served response. |
| `middleware.sse_keepalive_ms` | integer | `5000` | Interval for pre-header processing comments and post-header idle heartbeats. Zero disables both. See [Streaming keepalives and early commit](#streaming-keepalives-and-early-commit). |
| `middleware.send_request_features` | boolean | `true` | Send content-derived features in pre-consult: a low-biased token estimate, closed-enum modalities, tool and response-format flags, reasoning intent, and an optional cache-affinity key (`prefixHash` with `sessionKind`): an HMAC, under a gateway key derived from dstack KMS, of the client's `prompt_cache_key` or of the conversation's opening two messages. No prompt text is sent. Set false to omit the `request` block. |
| `middleware.provider_names` | object | `{}` | Maps each lowercase provider name a request uses to the upstream `provider` values it stands for, for example `{"alpha": ["phala-direct"]}`. When every name in `provider.only` is a key, the gateway drops control-plane candidates of any other provider; so it does for `provider.order` when `allow_fallbacks` is `false`. It drops candidates of every `provider.ignore` name that is a key. It answers `404` if none remains. Other names are left to the control plane. Upstreams that share a `provider` value are not told apart. |

The control plane must implement the
[control-plane contract](control-plane-contract.md).

### Streaming keepalives and early commit

`middleware.sse_keepalive_ms` applies to middleware. Zero disables both middleware
idle heartbeats and early commitment. Direct serving uses the same keep-alive stage
with a fixed 5-second interval; it has no configuration setting or early commit.

The interval starts when the gateway begins forwarding to an upstream. If an
eligible stream has no upstream response headers after one interval, the
gateway commits `200 text/event-stream` and emits `: PROCESSING` comments until
the upstream answers. After the response opens, the same interval drives idle
heartbeats.

Only unconstrained, non-E2EE requests are eligible. The gateway does not commit
early when the request carries `provider.aci_verified`, pinned session IDs, or
E2EE headers. It also waits while the candidate in flight has already failed
once in this request, as in the delayed capacity retry, because that attempt
usually ends in an HTTP status such as `429` that the client should receive.

An early-committed response cannot carry `X-Receipt-Id` because the upstream
has not yet been selected. After a successful stream, the receipt is available
by response `id`. The early `X-ACI-Keyset-Digest` header and eventual receipt
share one keyset snapshot, including across renewal. Admission at or after that
keyset's `not_after` ends the stream with an in-band `503`, reports
`gateway/keyset_expired`, and issues no receipt (ACI §5.2). With the default
30-day lifetime and half-life renewal, this normally requires a wait of about
15 days, so it is mainly relevant to very short configured lifetimes.
If forwarding fails after the early commit, the gateway sends
the surface's in-band error event, carrying the status the response would
otherwise have used, and drafts no receipt. The control-plane usage report also
records that real failure status rather than the HTTP `200` already sent to the
client.

### Failure accounting

Middleware mode accounts for failed requests in the control-plane usage
pipeline, with one report per attempt. See
[`POST /consult/post`](control-plane-contract.md#post-consultpost) for the
fields, the reported denials, and the `errorMessage` values.

## Upstream configuration

The seed and active upstream files use a JSON array. Each entry owns one
provider origin and maps one or more public model IDs to provider model IDs.

```json
[
  {
    "name": "tinfoil-primary",
    "provider": "tinfoil",
    "base_url": "https://inference.tinfoil.sh",
    "models": {
      "confidential-chat": "gpt-oss-120b"
    },
    "bearer_token": "<provider-api-key>"
  }
]
```

In direct mode, the public model ID selects the first configured route for that
model. Middleware route IDs have this exact form:

```text
<upstream name>:<public model ID>
```

The gateway rewrites the request's top-level `model` to the provider model ID
before provider verification and forwarding. The receipt commits to both the
client-observed body and the provider-facing body.

### Provider values

| Value | Classification | Transport and verifier |
| --- | --- | --- |
| `openai-compatible` | non-TEE | OpenAI-compatible HTTP with no provider verifier. |
| `anthropic` | non-TEE | Native Anthropic HTTP using `x-api-key` and `anthropic-version: 2023-06-01`; requires `path`. |
| `aci-service` | TEE | Native Rust ACI report, dstack/DCAP, KMS-custody, and TLS-SPKI verifier. |
| `tinfoil` | TEE | Tinfoil verifier through the Python bridge and TLS-SPKI enforcement. |
| `near-ai` | TEE | NEAR AI verifier through the Python bridge, external dstack verifier, and TLS-SPKI enforcement. |
| `chutes` | TEE | Per-instance attestation and encrypted Chutes E2EE transport. |
| `secret-ai` | TEE | SecretVM CPU, GPU, workload, and inference-SPKI verifier. |
| `phala-direct` | TEE | Direct Phala Inference Guard or dstack-vllm-proxy verification through the Python bridge and TLS-SPKI enforcement. |
| `privatemode` | TEE | Official Privatemode proxy co-deployed in the measured Compose; the proxy owns attestation and E2EE. Forbids `bearer_token` and `path`, and `base_url` must equal static `privatemode_proxy.base_url`. |
| `armet-ai` | TEE | Per-model non-dstack Intel TDX endpoint: DCAP quote, report_data bound to nonce, TLS SPKI, GPU evidence and model, measurement pin, mandatory NRAS GPU check, and TLS-SPKI enforcement through the Python bridge. |
| `0g-private-computer` | TEE | 0G router, private tier only: native verification of each provider broker (on-chain record, DCAP quote, boot chain, signer) and native 0G E2EE with signature-verified responses. `base_url` is the 0G router itself as a root HTTPS URL (`https://router-api-cloud.0g.ai`, not the hosted gateway at `router-api.0g.ai`); requires `bearer_token`, `zg_chain_rpc_url`, `zg_serving_contract` and `accepted_subjects` boot-chain pins; forbids `path`. See [0G Private Computer verification](providers/0g-private-computer/verification.md). |

TEE classification makes a route eligible for `provider.aci_verified`. A
successful provider verifier and enforceable binding are still required at
request time.

### Cache partition derivation and rotation

Middleware cache partitioning is automatic, with no new configuration option.
See [Prefix-cache isolation](prefix-cache-isolation.md)
for provider mapping and supported request paths.

Let `lp(x) = u32_be(byte_length(x)) || x`, and let `HMAC` mean HMAC-SHA256.
The gateway obtains a dedicated 32-byte key `K` from dstack KMS using path
`aci/cache-salt-hmac-sha256/v1` and purpose `aci.cache-salt.hmac-sha256.v1`.
This key is separate from the request-feature `prefixHash` key.

```text
user_secret = HMAC(K,
  "private-ai-gateway/cache-salt/v1" || lp(decimal_ASCII(userId)) || [lp(caller_salt)])
provider_salt = lowercase_hex(HMAC(user_secret,
  "private-ai-gateway/cache-salt/provider/v1" || lp(provider_tag)))
```

`caller_salt` is included only for a non-empty JSON string in `cache_salt`;
other values are ignored. `provider_tag` is the stable serialized provider
name. The result is 64 hex characters.
The control plane's authenticated `userId` is the isolation boundary; this
assumes an honest control plane. No user ID is sent in the salt field.

The key stays in the TEE and is requested only when middleware is enabled;
KMS release errors fail startup. Stable KMS application identity/key preserves
partitions across restarts and replicas. To rotate, bump both the path and
purpose version constants in `src/dstack.rs` and deploy that reviewed version.
Rotation invalidates every old partition and causes a global cache cold start;
there is no dual-read of old caches. Changing the KMS application/key has the
same cache-lifecycle effect.

See [Prefix-cache isolation](prefix-cache-isolation.md)
for privacy, provider limitations, and anonymous/direct-mode behavior.

### Upstream fields

| Field | Type | Default | Contract |
| --- | --- | --- | --- |
| `name` | string | required | Unique non-empty upstream name. |
| `provider` | enum | `openai-compatible` | One provider value from the table above. |
| `base_url` | string | required | Non-empty provider origin. `secret-ai`, `armet-ai` and `0g-private-computer` require a root HTTPS URL without user info, path, query, or fragment. |
| `path` | string | unset | Upstream path for chat requests. Leading `/` is added when missing. See [Chat request path](#chat-request-path). |
| `models` | object | required | Non-empty map of public model ID to non-empty provider model ID. |
| `bearer_token` | string | unset | Provider credential. The gateway never returns its value from the admin API. For `anthropic`, this becomes `x-api-key`. |
| `streaming_usage` | `"final"` or `"continuous"` | unset | Deployment-wide OpenAI streaming usage flags. `final` forces `include_usage`; `continuous` also forces `continuous_usage_stats`. Omission preserves existing behavior. Applies only to streamed chat/legacy completions before receipt hashing and upstream encryption. |
| `basic_auth` | boolean | `false` | Send `Authorization: Basic <bearer_token>`. Allowed only for `openai-compatible` and `chutes`, and requires a token. |
| `accepted_subjects` | string array | unset | Accepted measured ACI-service subjects, optional SecretAI measured-workload pins, optional [Phala Direct compose pins](providers/phala-direct/verification.md#compose-pins), optional [Tinfoil pins](providers/tinfoil/verification.md#release-pins) of the form `tinfoil-release:sha256:<64 lowercase hex>` or `tinfoil-config:sha256:<64 lowercase hex>` (release-only lists reject registry configs), or required `armet-ai` and `0g-private-computer` pins. For ACI service, use `app-id:0x<hex>` values derived from RTMR3-verified evidence. For `armet-ai`, at least one `tdx-measurement:sha256:<64 lowercase hex>` value is required; an empty or unset list is rejected at load. For `0g-private-computer`, at least one `tdx-boot-chain:sha256:<64 lowercase hex>` boot-chain pin is required on the same terms; see [0G boot-chain pins](providers/0g-private-computer/verification.md#boot-chain-pins). See [ArmetAI verification](providers/armet-ai/verification.md#required-configuration). |
| `accepted_image_digests` | string array | unset | ACI-service source image allowlist. Not a security control: it matches the report's self-declared `source_provenance.image_digest`, which no measurement binds, so a listed digest admits any app under an accepted KMS root that reports it. Use measured `app-id:` values in `accepted_subjects`. |
| `accepted_dstack_kms_root_public_keys` | string array | unset | ACI-service accepted dstack KMS root public keys. |
| `pccs_url` | string | Phala PCCS from `dcap_qvl` | PCCS used by the native ACI-service and 0G DCAP verifiers. |
| `verifier_cache_seconds` | positive integer | `300` | Provider-verification cache lifetime. Zero is rejected. |
| `connect_timeout_seconds` | positive integer | `10` | Upstream HTTP connect timeout. Zero is rejected. |
| `read_timeout_seconds` | positive integer | `600` | Upstream HTTP read timeout. Zero is rejected. |
| `verifier_request_timeout_seconds` | positive integer | `60` | Provider verification timeout. Zero is rejected. |
| `verification_refresh_seconds` | integer | `max(verifier_cache_seconds - verifier_request_timeout_seconds, verifier_cache_seconds / 2, 1)` | Background refresh period p, measured from verification start. The default normally leaves at least half the cache TTL between starts, so a long verifier timeout cannot make refresh continuous while still leaving half the TTL for replacement verification to finish before expiry. It is 240 seconds with defaults and 150 seconds when the cache is 300 seconds and the timeout is 600 seconds. Zero disables background verification for this entry. A shorter evidence lifetime can move the next refresh to the freshness deadline minus the refresh lead. A failure with a valid cache entry can trigger one [early retry](upstream-verification-lifecycle.md#cache-and-background-refresh). |
| `session_refresh_seconds` | integer | `45` for Chutes; disabled otherwise | Chutes nonce-session refresh cadence. Zero disables it. |
| `chutes_e2ee_api_base` | string | `https://api.chutes.ai` | Chutes discovery, evidence, and E2EE API base. Chutes only. |
| `chutes_chute_ids` | object | unset | Map of provider model ID to chute UUID. Keys must appear in `models` values. Chutes only. |
| `chutes_e2ee_discovery_rounds` | integer from 1 to 10 | `3` | Evidence discovery attempts per verification. Chutes only. |
| `chutes_e2ee_discovery_interval_seconds` | non-negative integer | `0` | Delay between discovery rounds. Chutes only. |
| `zg_chain_rpc_url` | string | required for `0g-private-computer` | HTTPS 0G chain JSON-RPC endpoint the verifier reads provider records from, independently of the router. Treated as a credential: the admin API does not return it. `0g-private-computer` only. |
| `zg_serving_contract` | string | required for `0g-private-computer` | 0G InferenceServing contract address, `0x` + 40 hex (mainnet: `0x47340d900bdFec2BD393c626E12ea0656F938d84`). `0g-private-computer` only. |

See [Cache and background refresh](upstream-verification-lifecycle.md#cache-and-background-refresh)
for scheduling, failure retries, concurrency, and cache-warmth limits.

An `aci-service` entry must provide at least one accepted subject or image
digest and at least one accepted KMS root public key. The verifier rejects an
empty acceptance policy. The upstream keyset does not need to self-assert the
accepted subject; the verifier derives the `app-id:0x<hex>` subject from
measured evidence.

### Chat request path

Chat requests, including Anthropic `/v1/messages` requests converted to the
upstream's chat format, go to the upstream's `path`. Without `path` they go to
`/v1/chat/completions`. A native `anthropic` upstream requires `path`, normally
`/v1/messages`. `/v1/completions`, `/v1/embeddings`, and `/v1/responses` keep
their public path.

Chutes-specific and `zg_*` fields on another provider are rejected. For private Chutes
origins that use Basic authentication, follow the
[private Chutes configuration](providers/chutes/configuration.md).

### Empty configuration

A missing, empty, or whitespace-only `upstreams.json` parses as an empty route
list. An explicit empty array has the same meaning. The identity, attestation,
metrics, and admin endpoints remain available; inference model routing fails
until routes are configured.

## Admin API

The admin API reads and replaces the active upstream config:

| Method and path | Behavior |
| --- | --- |
| `GET /v1/admin/upstreams` | Returns `config_path`, `config_digest`, and the redacted `upstreams` array. |
| `PUT /v1/admin/upstreams` | Takes a complete upstream JSON array and returns the same shape for the new active config. |

Every admin route requires `Authorization: Bearer <admin_token>`. When
`admin_token` is unset, the routes return `404`. A missing token returns `401`
and a wrong token returns `403`.

Redaction replaces each `bearer_token` with `bearer_token_configured: true` or
`false`. `config_digest` is `sha256:<hex>` over the gateway's own JSON
serialization of the active config. It is a local version stamp, not a
canonical JSON (JCS) digest.

A `PUT` validates the complete array before it writes a temporary file and
renames it over the active path. An invalid array returns `400` and leaves the
active config unchanged. After the write succeeds, the gateway swaps the
in-memory router and verifier state, then wakes the background verification
supervisor. [Configure upstreams after startup](../deploy/README.md#configure-upstreams-after-startup)
shows both calls with `curl`.

## Source provenance

Source provenance is not a JSON config field. The binary reads
`/etc/git-launcher/gateway.conf` when present and accepts:

```text
REPO_URL=https://github.com/Dstack-TEE/private-ai-gateway.git
COMMIT_SHA=<full-40-or-64-character-hex-commit>
WORK_DIR=/var/lib/git-launcher/private-ai-gateway
LAUNCHER_SOURCE=https://<launcher-repository>@<40-character-hex-commit>
SOURCE_SHA256=<64-character-hex-or-empty>
BUILD_OUTPUT_SHA256=<64-character-hex>
```

`REPO_URL` and `COMMIT_SHA` are required when the file exists. A branch, tag,
short hash, or non-hex commit is rejected. When the launcher file is absent, the
report omits source provenance.

A launcher that builds the gateway may also write `LAUNCHER_SOURCE` (its own
source, `https://…@<40-hex commit>`), `SOURCE_SHA256` (the gateway source pin it
checked, empty when unset) and `BUILD_OUTPUT_SHA256` (the built binary's
SHA-256). Missing keys are not reported; malformed values fail startup. The
report carries them as:

```json
"source_provenance": {
  "repo_url": "…",
  "repo_commit": "…",
  "image_digest": null,
  "image_provenance": {
    "launcher_source": "<LAUNCHER_SOURCE>",
    "source_sha256": "<SOURCE_SHA256 or null>"
  },
  "build_output_sha256": "<BUILD_OUTPUT_SHA256>"
}
```

`build_output_sha256` is a provenance extension field, outside renewal-family
identity ([ACI §3.1](../spec/aci.md#31-workload-keyset)), because two replicas'
builds are not guaranteed to be byte-identical.

The report's `source_provenance` field is the gateway's own statement of these
values, not evidence. The evidence is the measured `app_compose` preimage that
the report also publishes. The native ACI-service verifier checks that it
hashes to the RTMR3-bound `compose-hash` event. That integrity check does not
decide whether the launcher, repository revision, image, compiler, or
dependencies are approved. Verifier policy must make those acceptance
decisions. `launcher_source` and `source_sha256` can be checked against that
evidence: the launcher image digest is in the measured compose, the image's
GitHub build attestation names `launcher_source`, and the source pin is a
literal in the measured compose.

## Privatemode proxy

`privatemode_proxy` is static deployment policy, so the admin API cannot point
routes at another proxy or change the measured pins.

| Field | Contract |
| --- | --- |
| `base_url` | Internal HTTP(S) origin of the co-deployed proxy. Paths, credentials, queries, and fragments are rejected. |
| `manifest_log_path` | Absolute path to the proxy's manifest-history log, mounted read-only. Accepts the legacy timestamp/path and v1.64 timestamp/path/secret-ID formats. The latest complete entry, including `observed_secret_id` when available, is reported as unbound observation metadata. |
| `credential_path` | Absolute path to the Compose secret mounted into both gateway and proxy. The gateway checks it at startup and never forwards it. |
| `credential_sha256` | SHA-256 of that credential. The renderer derives it from `PRIVATEMODE_API_KEY`; a mismatch fails startup. |
| `proxy_image_digest` | OCI digest of the proxy image pinned in the same Compose, as `sha256:<64-hex>`. |

For `privatemode`, dstack Compose owns the proxy process, image pin, shared
manifest-history volume, restart policy, and private network. Mutable routes
must match the static origin and cannot set `bearer_token` or `path`; all share
the measured Compose credential. The gateway validates the credential digest, requires the proxy's
`/readyz` readiness probe to succeed, reports the latest logged manifest and secret ID as explicitly
unbound metadata, and forwards only to the encrypted v1.64 handlers. Separate
credentials require separate measured deployments.
See [Privatemode verification](providers/privatemode/verification.md).

## Secrets and measured compose

dstack publishes the measured compose as `app_compose` in every attestation
report, so never put plaintext credentials in it. Supply secrets through the
deployment's encrypted environment, KMS, or a mounted secret, and keep only
variable references in the manifest. An encrypted variable's value is neither
published in `app_compose` nor bound by the compose hash.

## Environment Variables

The gateway process and provider-verifier children use:

| Variable | Use |
| --- | --- |
| `PRIVATE_AI_GATEWAY_CONFIG_PATH` | Required path to the static gateway config. |
| `PRIVATE_AI_GATEWAY_ADMIN_TOKEN` | Optional runtime admin token overriding static `admin_token`. |
| `PRIVATE_AI_GATEWAY_ADMIN_TOKEN_FILE` | Optional path to a file holding the admin token, such as a Compose secret, read when `PRIVATE_AI_GATEWAY_ADMIN_TOKEN` is unset. Surrounding whitespace is trimmed; an empty or unreadable file fails startup. |
| `RUST_LOG` | `tracing_subscriber` filter. Defaults to `info`. |
| `PRIVATE_AI_VERIFIER_DIR` | Optional Python verifier checkout override consumed by provider-verifier child processes. See [Install dependencies](local-development.md#install-dependencies). |
| `DSTACK_VERIFIER_URL` | External verifier URL consumed by NEAR AI and PhalaDirect bridge code. Those adapters default to `http://localhost:8080` when unset. |

The repository entrypoint and deployment manifest also use:

| Variable | Use |
| --- | --- |
| `PRIVATE_AI_GATEWAY_CACHE_DIR` | Toolchain and build cache root. Defaults to `/var/lib/private-ai-gateway/cache`. |
| `CARGO_HOME` | Cargo cache override used by `entrypoint.sh`. Defaults to `$PRIVATE_AI_GATEWAY_CACHE_DIR/cargo`. |
| `RUSTUP_HOME` | Rustup state override used by `entrypoint.sh`. Defaults to `$PRIVATE_AI_GATEWAY_CACHE_DIR/rustup`. |
| `CARGO_TARGET_DIR` | Cargo output override used by `entrypoint.sh`. Defaults to `$PRIVATE_AI_GATEWAY_CACHE_DIR/target`. |
| `PRIVATE_AI_GATEWAY_ADMIN_TOKEN` | Compose interpolation for the static config's admin token in `compose.yaml`. `compose.privatemode.yaml` instead mounts it as a Compose secret read through `PRIVATE_AI_GATEWAY_ADMIN_TOKEN_FILE`. |
| `PRIVATE_AI_GATEWAY_ADMIN_TOKEN_SHA256` | Non-secret digest rendered into `compose.privatemode.yaml` as `admin_token_sha256`. |
| `PRIVATEMODE_API_KEY` | Encrypted deployment input mounted as one Compose secret into the gateway and proxy. The renderer derives `PRIVATEMODE_CREDENTIAL_SHA256` from it. |

Provider credentials belong in the upstream config or the deployment mechanism
that renders it. The live test harness reads its own provider key variables; see
the [testing guide](live-e2e-test-suite.md).

### Streaming usage policy

Set `streaming_usage` on an upstream entry through the existing admin upstream
configuration API. It applies to every model mapped by that entry, independently
of its provider name. Enable `continuous` only after checking that the endpoint
accepts the flag; acceptance does not guarantee partial usage frames.

The policy preserves unrelated client stream options and forces the requested
booleans true. `final` does not remove a continuous flag supplied by the client.
Neither mode adds flags to nonstream requests, Responses, embeddings, or native
Anthropic messages. When `path` is configured alongside the policy, it must end
in `/chat/completions` or `/completions`. The usage the upstream sends reaches
the client whether or not the client asked for it. With direct forwarding,
`final` adds a closing chunk with an empty `choices` array, and `continuous`
adds `usage` to every chunk.

Existing configurations without this field keep their behavior: middleware
continues requesting `include_usage`, while direct forwarding adds no new flags.
Removing the field restores that behavior.

Upgrade every gateway before sending this field. An older gateway rejects a
configuration that contains it and keeps its previous configuration. The gateway
also saves the configuration it receives, and an older gateway cannot start from
a saved configuration that contains the field. Before rolling a gateway back,
remove the field and wait until every gateway has picked up the change.

### Transcription routing and launch gate

Middleware audio candidates must explicitly list `/v1/audio/transcriptions` in
`supportedEndpoints`. Runtime `path: "/v1/audio/transcriptions"` is
rejected for Chutes, 0G Private Computer, and
Anthropic. Privatemode retains its existing encrypted-path allowlist: audio is
blocked until multipart encryption/decryption is verified in the exact pinned
v1.64.0 proxy image (`sha256:cf046abd3f6cbccccc69cc742533607235b756cb497f8d23d4b02f42fc223334`).
Public source refs did not establish that support; do not add an unencrypted
fallback. NEAR's launch model is `openai/whisper-large-v3`. Its native `json`
response contains only `text`, without the duration needed for billing. The
gateway therefore always requests `verbose_json` internally for NEAR audio
and preserves the caller's requested output format. Other providers receive
the requested format. No word timestamps are added unless requested.

Transcription limits are process constants: 25 MiB file, 64 KiB text,
16 inference slots shared with speech, and 8 MiB upstream response.
Transcription and image-edit uploads share one process-wide 402 MiB byte budget
(16 × (25 MiB + 64 KiB + 64 KiB)) and a 60-second read deadline; six full-size
edit uploads use 384 MiB, leaving 18 MiB. See the
[API reference](api-reference.md#image-edits) for edit limits.
Upload bytes are charged chunk by chunk
until handoff or drop; connections with no buffered data and declared
`Content-Length` do not reserve upload capacity.
Header-based audio/image refusals discard unread bytes without buffering up to
the endpoint body limit, with a separate 32-connection cap, 5-second total
deadline and 1-second read-idle deadline. A full discard cap closes immediately;
this phase holds neither upload bytes nor inference permits.
Requests with `Expect: 100-continue` receive the final header refusal immediately
and close without reading the body or sending `100 Continue`. Upload size
failures and read timeouts also close the connection; byte-budget exhaustion
returns `429 rate_limit_exceeded` with `Retry-After: 1`.
`private_ai_gateway_audio_failures_total{reason}` uses fixed
reasons `upload_rejection`, `admission_rejection`, `malformed_duration`, and
`response_size_failure`, without audio, prompts, or filenames.
