# Verification and security model

This page is for developers deciding whether an ACI deployment protects their
inference data. It explains the privacy claim, the evidence behind it, the
checks a client must perform, and the limits that remain.

The [ACI specification](../spec/aci.md) is normative. The
[quickstart](quickstart.md) is the runnable walkthrough.

## The privacy claim

For an accepted ACI request, remote plaintext is limited to the workloads that
must process it:

1. the attested gateway workload, including its client-facing TLS terminator;
   and
2. the accepted provider workloads on the selected route, including a
   confidential router and model runner when they are separate.

The client verifies the gateway and its channel before sending the request.
The measured gateway code then verifies the selected provider and enforces the
provider's attested channel binding before forwarding. A failed required check
stops the request before that hop receives the prompt.

Two parts of this claim come from reviewing the measured release, not from a
check on the report:

- **Which code runs.** The report proves which compose booted. Whether that
  compose and the code it names are acceptable is your decision. You can pin
  reviewed compose hashes, rely on the operator to review its releases, or
  record the hash and review the release later.
- **Where private keys live.** The gateway derives its receipt and E2EE keys
  from dstack KMS inside the TEE, and `pap` can check the receipt key's KMS
  chain. The TLS private key has no such chain. The gateway serves plain HTTP
  behind a TLS terminator, and that key stays inside the TEE only if the
  reviewed compose runs the terminator and keeps its key there.

Under the TEE threat model, the gateway operator, model operator, and cloud host
cannot inspect protected workload memory. That holds for every workload the
key policy admits, as described in [What the key policy admits](#what-the-key-policy-admits),
not only for the release whose report you checked. The local application still
sees the prompt and response. The accepted remote workloads also see plaintext
because they must process it.

This is not a promise from an API header. It is a policy decision based on
hardware evidence, measured software, attested keys, and enforced channels that
the relying party checks independently.

> [!IMPORTANT]
> Every hostname is [TEE-only](configuration-reference.md#tee-only-hostnames)
> unless the operator lists it in `allow_non_tee_domains`. On a hostname that
> allows non-TEE, a request fails closed only under the constraints in
> [Require ACI verification](api-reference.md#require-aci-verification).
> Without one, the gateway may route the request to a non-TEE upstream, such as
> an `openai-compatible` or `anthropic` route, which receives the plaintext
> outside any TEE. Only verified TEE routes serve a request that sends
> `provider.aci_verified: true` or `provider.aci_session_ids`, or that arrives
> on a TEE-only hostname. The receipt's `upstream.verified` event records
> `required: false` for a best-effort request.

### What the key policy admits

dstack binds the gateway's keys to a pair: the key provider (the KMS, named by
its root key) and the app ID. The KMS releases those keys to any CVM that the
KMS policy and the app's policy admit: every authorized compose hash, every
admitted OS image, and every allowed device, for as long as the keys are in
use. Each such workload derives the same receipt, E2EE, and cache-affinity
keys, so a later admitted release can decrypt E2EE traffic recorded earlier
and sign receipts as the same gateway.

The privacy claim above therefore holds for that admitted set, not for one
release. To judge it, read the policy behind the pair: the app contract for
the app ID and the KMS contract's OS-image allowlist, as described in dstack's
[on-chain governance](https://github.com/Dstack-TEE/dstack/blob/verifier-v0.6.6/docs/onchain-governance.md).
[Release measurements](gateway-measurements.md) publish the gateway's
`app.app_id` and KMS root keys.

## Who receives what

| Component | Inference content | Other information |
| --- | --- | --- |
| Local client or agent | Plaintext prompt and response | API key and all local context |
| Attested gateway workload | Plaintext after TLS or E2EE termination | Requested model, credential, routing constraints, and provider response |
| Accepted provider workload or route | Plaintext needed for routing or inference | Gateway-side provider credential and request metadata |
| Optional external control plane | No prompt or response body | Bearer-token hash, model, endpoint, routing options, request features including a cache-affinity key, usage, and status metadata |
| Cloud host and workload operator | Not while every workload holding the keys is one the [key policy admits](#what-the-key-policy-admits) | Network timing, addresses, sizes, and operational metadata |

### What leaves the request path

The gateway does not log or report prompts, completions, or upstream error
messages. Of an upstream response body, its `usage` object and, for successful
image generation, image count, size, and quality are reported. Image bytes and
prompts remain inside the inference path.
This table lists everything that leaves the request path, so you can check it
against the code:

| Destination | Contents | Defined in |
| --- | --- | --- |
| Pre-request consult to the control plane | Gateway request ID, SHA-256 of the API key, the requested model, the public endpoint, the caller's `provider` routing object, the TEE-only host flag, and, unless `middleware.send_request_features` is `false`, request features: a token estimate, input modalities, tool and response-format flags, reasoning intent, and the cache-affinity key (`prefixHash`, with `sessionKind`) | `consult_pre` in `src/middleware/control.rs`, `src/middleware/request_features.rs` |
| Catalog request to the control plane | The catalog path and query string, the TEE-only `tee=true` override, and, when the request carried a bearer key, its SHA-256 as `x-api-key-hash` | `catalog_get` in `src/middleware/control.rs` |
| Usage report to the control plane | Request ID, endpoint, status, `terminal` flag, timings, streaming flag, attempt index, selected route, requested model, the upstream's `usage` object, successful image count/size/quality, the consult's routing and billing fields echoed back unchanged, `errorSource`, a failure class in `errorMessage`, the upstream's request identifier (`upstreamRequestId`), and the cache-affinity key (`prefixHash`, `sessionKind`) | `PostReport` in `src/middleware/types.rs` |
| Receipt | SHA-256 hashes of the request and response bodies, never the bodies | `src/aci/receipt.rs` |

Two properties make this checkable:

- `errorMessage` carries no message text. Its type is `ErrorClass`, an enum
  with no string-bearing variant, so the value is one token from a closed list,
  such as `upstream_timeout` or `stream_truncated`. An upstream error body is
  read only to choose a class (`classify_upstream` in
  `src/middleware/errors.rs`).
- `upstreamRequestId` carries no message text either. It is the upstream's
  request-id response header or the `id` of a success body, and it is kept only
  when it is at most 128 characters drawn from letters, digits, and `_.:-`
  (`src/aci/upstream/request_id.rs`). Anything else is left out.
- `tests/middleware_completion.rs` plants a marker in upstream error text on the
  buffered, streaming, and in-band stream paths. It captures every log event at
  `TRACE` and fails if the marker appears in any log line or usage report.

The requested model name and the caller's `provider` object are forwarded as
the caller sent them, so do not put secrets there. The `usage` object is the
upstream's, forwarded as received.

The gateway has no access log and no per-request outcome line. It logs its own
errors, such as a failed control-plane call, an upstream timeout, or a response
that fails partway (`stream_abort`, the one line that carries a request ID).
Such a line can name the requested model or the request host. It never carries
request or response content.

`prefixHash` is the key for cache-affinity routing: an HMAC-SHA256, truncated
to 32 hex characters, of either the client's `prompt_cache_key` or, failing
one, the conversation's opening two messages. The gateway derives the HMAC key
from dstack KMS, which releases it only to workloads the
[key policy admits](#what-the-key-policy-admits). The control plane can see
when two requests share a cache key or an opening — identical openings map to
one key — but it cannot test a guessed key or opening against the hash, and it
never receives either. `prompt_cache_key` is only a routing hint: it does not
select, pin or verify an attested session. To pin one, use
`provider.aci_session_ids` with `provider.aci_verified`. See the
[control-plane contract](control-plane-contract.md) for every field.

Provider workloads can have their own internal routing, telemetry, or storage
boundaries. Accept only the claims that the provider verifier actually proves.
The [provider verification index](providers/README.md) records those differences.

## How privacy is enforced

ACI protects the path in three stages.

### 1. Before the client sends data

The client fetches `GET /v1/aci/attestation` with a fresh random nonce and
checks the ACI §9.1 chain:

1. The hardware quote verifies to an accepted TEE vendor root.
2. The quote binds `report_data`, which binds the nonce and the digest of the
   served workload keyset.
3. The keyset has not expired.
4. Measured evidence supports source or release provenance accepted by policy.
5. Private-key custody satisfies the relying party's policy.
6. The channel used for inference terminates at a TLS or E2EE key in that
   attested keyset.

The last check matters. A valid quote beside an ordinary HTTPS connection does
not protect the request if TLS terminates outside the accepted workload. The
Rust CLI and the Node and Bun runtime clients pin the connection to the TLS key
the attested keyset lists for that host. The pin proves which key the
connection used. That the key's private half stays in the TEE follows from the
reviewed compose, as described in [The privacy claim](#the-privacy-claim).

The browser verifier can check the quote, binding chain, measurement, receipts,
and sessions. Browser APIs do not expose the peer certificate, so browser-only
code cannot enforce the TLS SPKI pin.

### 2. Before the gateway forwards data

For a request that requires verified serving, the attested gateway verifies
the selected provider under its configured policy and forwards the prompt only
over a connection that enforces the verified TLS SPKI or provider E2EE key.
Each candidate is checked on its own; one verified origin or channel never
authorizes another. The steps, caching, and re-verification are in
[Request-time flow](upstream-verification-lifecycle.md#request-time-flow).

### 3. After the response

The gateway signs a per-request receipt under a key from its attested keyset.
The receipt commits to:

- the request body the gateway processed;
- the body forwarded after any gateway rewrite;
- the upstream verification result and cited session;
- the exact response bytes returned, including raw SSE framing; and
- the gateway keyset digest established for the exchange. The response header
  and receipt carry that same digest; a renewal keeps the keys and provenance
  and only extends `not_after`.

Replicas may expose different expiry times for the same key family. A freshly
verified family member remains continuous while its own keyset is unexpired.
An unknown digest hint triggers fresh verification, but the attestation may
reach another replica. Successful verification of any valid member restores
future sends; a receipt still needs its exact digest established and fails
its audit if that member cannot be obtained. The verifier does not enforce
a monotonic version or provide rollback protection between unexpired members.

The receipt stores hashes, not plaintext request or response bodies. For an
aggregator, its `upstream.verified` event cites a content-addressed attested
session. The session preserves the provider channel binding, typed claims, and
evidence used by the verifier.

A receipt proves what the attested gateway recorded. A deep session audit lets
the relying party reappraise the provider evidence instead of accepting the
gateway's `verified` label alone.

For streaming responses, publication at the first destination terminal requires
the source protocol's own terminal on a route with an established protocol, or
clean EOF, accepted from the provider adapter after any authentication barrier.
The selected backend declares protocol evidence for the shaped upstream wire
operation, including on custom paths. The route protocol always controls decoding
and billing; a contradictory declaration is a routing failure for every streaming
operation. An unknown declaration retains EOF publication.
The gateway publishes before returning the first destination terminal's bytes.
The body then stays open, reading the source until EOF while emitting no bytes
after the destination terminal. Accounting observes allowlisted upstream usage
in the source protocol through EOF or disconnect; settlement remains at source
EOF. The received hash covers the accepted source prefix through its
terminal block, or all source bytes at clean EOF; the returned hash includes the
destination terminal's final wire bytes. Later source bytes are excluded from the
received hash. A disconnect after a terminal with a published receipt settles as
completed with the usage observed so far, retaining any failure status.

A bridge-generated failure terminal without a source terminal retains normal
source consumption and EOF finalization. At clean source EOF, synthesized
terminals publish in the poll that returns them. Middleware source-read, decoder
or transform failures before publication can prevent completion and leave no
receipt. Later failures retain their report status while an already-published
receipt remains available. Cancellation or failure can leave a reserved receipt id
unpublished even after an error
terminal. Publication proves neither client delivery nor model-generation
completeness.

### Audit the receipt

Given an established workload keyset and the exact request and response bytes,
a relying party checks:

1. The receipt `signature` verifies over the JCS form of the document without
   its `signature` member, using the `receipt_signing_keys` entry named by
   `key_id`.
2. `api_version` is `aci/1`, and `workload_keyset_digest` names a digest the
   client established in the admitted renewal family, with that keyset still
   valid at `served_at`.
3. `request.received.body_hash` matches the plaintext request wire body. For
   E2EE v2 and v2.1, it instead matches the compact JSON body reconstructed
   after replacing encrypted fields with their decrypted values.
4. `response.returned.body_hash` matches the exact bytes received from the
   wire, including ordered SSE framing and any encrypted response fields.
5. A required aggregated request has an `upstream.verified` event with
   `required: true`, `result: "verified"`, and a `session_id`.
6. The full session hashes to that ID, its evidence hashes to
   `evidence.digest`, the receipt's `served_at` falls inside its validity
   window, and its claims satisfy local policy.

Compare `request.forwarded.body_hash` with `request.received.body_hash` to
detect a gateway rewrite. Whether that rewrite is acceptable remains local
policy. A missing or failed required check makes the response unacceptable.

Fail-closed verification and session-pin refusals also carry `X-Receipt-Id`.
Their receipts commit to the original request, the failed upstream event, and
the exact error body, so a client can verify that the attested gateway refused
before forwarding.

## Proof layers

| Layer | Artifact | What it proves | What it does not prove by itself |
| --- | --- | --- | --- |
| Gateway identity | Attestation report | Fresh TEE evidence binds the gateway keyset and measured workload | That the relying party approves the measured release |
| Client channel | Observed TLS certificate or E2EE key | Inference bytes terminate at a key in the attested keyset | Provider-side privacy after the gateway |
| Provider path | Attested session | The gateway verified and enforced a provider binding with recorded evidence | Claims the provider verifier left `unknown` |
| Exchange integrity | Signed receipt | Request, rewrite, response, and serving record are bound to the attested gateway | An external timestamp or non-repudiable public log |

Every layer has a different job. An `x-receipt-id` alone proves nothing until
the client fetches the receipt, verifies its signature and body hashes, and
checks the cited session under its own policy.

## Pin an upstream session

To accept only provider sessions you audited, list their IDs in
`provider.aci_session_ids`. A binding rotation creates a new session ID, so a
pin never silently accepts a new channel. The wire behavior is in
[Require ACI verification](api-reference.md#require-aci-verification), and the
audit and pinning commands are in the
[quickstart](quickstart.md#4-use-it-as-a-local-endpoint).

## E2EE v2 and v2.1

E2EE v2 is an optional compatibility extension that encrypts supported content
fields between the client and the attested gateway workload. The quote-bound
`e2ee_public_keys` entry is the key-provenance anchor. Field AAD binds the
ciphertext to its model, field path, nonce, timestamp, direction, and response
ID.

Version 2.1 is the one to use. It adds a per-request secret that the client
seals to the gateway key along with a digest of the request body. An
intermediary in front of the gateway, such as a relay that terminates the
client's TLS, then cannot read replies, inject or edit messages, or downgrade
the request. Version 2 resists only intermediaries that observe traffic without
changing it. The gateway lists each v2.1 key under its own `algo` in the
attested keyset. A client that finds one uses v2.1 and never falls back.

Neither version hides content from accepted workloads on the inference path,
and neither defines encryption for every API field or endpoint. Both cover Chat
Completions, Completions, and Embeddings as specified in the
[E2EE v2 protocol](../spec/e2ee-v2.md). V2.1 also encrypts tool-call
arguments. To adopt it, see [Migrate to E2EE v2.1](e2ee-v2.1-migration.md).

The extension is frozen and supported through at least February 10, 2027.
E2EE v3 is the planned replacement.

## Build a verifier policy

The same report is not automatically acceptable to every user. A production
policy should state at least:

| Policy input | Decision to make |
| --- | --- |
| Hardware roots and TCB states | Which TEE vendors, collateral sources, debug states, and TCB statuses are accepted? |
| Boot and OS measurements | Which dstack or other platform images are accepted, and how are their measurements reconstructed? |
| Workload release | Which RTMR3-bound compose hashes or equivalent measured releases were reviewed? |
| Source provenance | How does the measured artifact map to public source and build provenance? |
| Key custody | Which KMS roots and derivation chains establish custody for receipt, E2EE, and TLS keys? |
| Provider evidence | Which verifier versions, channels, claim sources, and model paths are accepted? |
| Rotation and expiry | How are overlapping releases, keysets, and session changes handled? |

The `pap` CLI verifies the DCAP quote, the nonce and keyset binding, expiry,
the RTMR3 compose measurement, and the TLS key the report declares for the
host. Policy flags narrow what it accepts:

| Flag | Policy input it enforces |
| --- | --- |
| `--accept-compose <hash>` | Workload release |
| `--accept-subject app-id:0x<hex>` with `--accept-dstack-kms-root-public-key <k256-key>` | Key custody for the receipt-signing key; the key is the KMS secp256k1 root, published as `kms.k256_public_key` in [release measurements](gateway-measurements.md#verify-the-receipt-key-custody) |

Without a custody policy, the CLI reports custody as skipped. The TypeScript
verifier does not check custody.

The dstack event-log reference is upstream
[`cc-eventlog` at `verifier-v0.6.3`](https://github.com/Dstack-TEE/dstack/tree/verifier-v0.6.3/dstack/cc-eventlog).
Rust and TypeScript port its V1/V2 digest, preimage and replay semantics.
Rust uses the pinned upstream crate only as a test oracle: its `serde_jcs`
dependency forces `serde_json/float_roundtrip`, which breaks the desktop's
historical connection-config recovery. Rust can switch to the crate when
upstream drops or gates that dependency. TypeScript awaits an upstream JS/wasm
package. Both recompute every RTMR3 runtime digest, check any advertised digest,
require replay to the quoted RTMR3, and select the first runtime `compose-hash` before
`system-ready`, following upstream `find_event`. V2 additionally requires the
supplied preimage to match both the advertised digest and the canonical JCS
event bytes. Legacy V1 logs with omitted or empty digests still have to
reproduce the quoted RTMR3 from their event fields.
V1 runtime names containing an ASCII colon fail replay because V1 uses the
colon to separate the name from the payload. This follows
[dstack 0.6.6's runtime event validation](https://github.com/Dstack-TEE/dstack/blob/verifier-v0.6.6/dstack/cc-eventlog/src/runtime_events.rs#L143-L154).
RTMR3 entries of other types are rejected because their payload binding cannot
be reconstructed. Shared fixtures generated with upstream check both ports. Regenerate them from
the repository root with `cargo run -q -p aci-verify --example dstack_event_vectors > clients/verifier-ts/test/fixtures/dstack_event_vectors.json`.
This authenticates the compose measurement when combined with quote verification;
release acceptance remains caller policy.

The unpublished Rust `aci-verify` API now follows upstream `TdxEvent`:
`DstackEventLog.digest` and `event_payload` are decoded byte vectors (use
`hex::encode` for display), with upstream-compatible `version` and `preimage` fields.
The JSON wire format remains hex strings.

`pap` does not check whether the gateway runs a production or development dstack
OS image. The TypeScript verifier checks boot measurements and the OS image only
against releases passed as
[`acceptedReleases`](../clients/verifier-ts/README.md#pin-a-release). A development image permits operator access to the gateway. Users who
need assurance about the OS image should verify the quote, event log, and VM
configuration with an independent dstack verifier.

Do not turn an unproven field into a stronger claim. A reported repository,
commit, image, model ID, or TCB status remains a label until the applicable
measurement and policy corroborate it. For example, the `aci-service` upstream
field `accepted_image_digests` matches the self-reported
`source_provenance.image_digest`, which no measurement binds, so it is not a
security control. Pin measured app IDs instead.

The legacy `GET /v1/attestation/report` endpoint is not an ACI verification
path. By default its quote binds only the legacy signing address and the nonce;
`version=2` adds the TLS SPKI for the request host. Neither binds the workload
keyset. Verify `GET /v1/aci/attestation` instead.

## Non-goals and remaining exposure

Even when every applicable check passes:

- The measured code is trusted to implement the privacy policy correctly.
  Attestation identifies code; it does not prove that the code is bug-free.
- Exact model-weight provenance remains unknown unless the provider verifier
  supplies and checks suitable evidence.
- The service sees network and account metadata. ACI does not hide client IP,
  timing, request size, model choice, or credential use. An OHTTP relay is a
  separate metadata-privacy layer.
- Receipts are self-timed records, not externally ordered or timestamped
  statements. Durable non-repudiation needs a transparency service. The
  reference implementation keeps receipts in memory for one hour and loses
  them on restart, so fetch them promptly. Its session store is not an
  externally witnessed log.
- GPU attestation proves properties of a GPU only to the extent recorded by
  the provider verifier. It may not prove a hardware binding between that GPU
  and the serving CPU TEE.
- Local agents, tools, MCP servers, browser automation, shell commands, and
  telemetry can expose data outside the model HTTP path.
- Availability is not guaranteed. Failing closed can turn verifier, collateral,
  or channel failures into a service outage.

This guidance does not cover:

- state the gateway persists in `state_dir` across releases, and what a later
  release can read from it;
- migration between dstack app-key epochs;
- whether the app owner gives notice before admitting a new compose or OS
  image;
- the history of the KMS OS-image allowlist and of previously authorized
  composes;
- the upstream table, which an operator can replace through the admin API or
  pull from the control plane at runtime, and which is not measured; and
- receipt retention beyond the one hour the reference implementation keeps
  receipts in memory.

## Continue

- Run the [ACI quickstart](quickstart.md).
- Compare current [provider verification](providers/README.md).
- Inspect the [attested-session system](attested-session-system.md).
- Look up artifact endpoints and legacy routes in the [HTTP API reference](api-reference.md#canonical-aci-endpoints).
- Read the normative [ACI specification](../spec/aci.md).
- Track known [implementation gaps](reviews/aci-spec-conformance-gaps.md).
