# @phala/aci-verifier

A TypeScript verifier for [Attested Confidential Inference
(ACI)](../../spec/aci.md), for the browser, Node 20.18+, and Bun 1.4+.
`verifyService(url)`
fetches a service's report with a fresh nonce and returns a full §9.1
transcript, **including the hardware quote**, verified with
[`@phala/dcap-qvl`](https://www.npmjs.com/package/@phala/dcap-qvl) against the
Phala PCCS. Every other check uses Web Crypto: Ed25519, X25519, HKDF, AES-GCM,
SHA-256. A prebuilt ESM bundle (`npm run build:bundle`) drops into a
`<script type="module">`.

The npm package is ESM-only. Browser-aware bundlers select the `browser`
condition automatically; native browser imports can use
`@phala/aci-verifier/browser`. Runtime-aware applications import
`connectAci()` from `@phala/aci-verifier/runtime`; package conditions select
the tested Node or Bun transport. Explicit `/node` and `/bun` entries are also
available. Use the browser entry for document verification and the Node or Bun
entries for a pinned transport.

ACI documents verify over their JCS form (spec Appendix A), so this library
canonicalizes whatever it parsed and hashes foreign bytes (HTTP bodies,
evidence) exactly as observed.

## What it verifies

- **A whole service (§9.1):** `verifyService(url)` fetches the report with a
  fresh nonce and runs the transcript: the quote to the Intel vendor root
  (check 1, via `@phala/dcap-qvl`), the binding chain (checks 2–3), and the
  compose measurement (check 4) when the service publishes `app_compose`.
  Returns `{ verdict, lines, verification, composeHash }`. `verifyQuote` and
  `verifyComposeMeasurement` are the individual checks.
- **Reviewed releases (§1.3):** pass `acceptedReleases` to accept only gateways
  whose compose hash, boot measurements, OS image, VM shape, app ID, KMS CA key,
  and TLS keys all match one reviewed release. `acceptedComposeHashes` pins the
  compose hash alone and does not prove which OS image runs. Without either, the
  measurement is verified and reported, but the verifier does not claim that the
  release was reviewed. See [Pin a release](#pin-a-release).
- **Report binding (§9.1 checks 2–3):** `verifyReportBinding(report, nonce)`
  recomputes the keyset digest over the served `workload_keyset` object's
  JCS form, rebuilds the attestation statement for the nonce you
  supplied, checks it hashes to `report_data`, and checks the keyset is not
  expired. The result carries the established keyset (digest, parsed
  form) for every later check.
- **Receipts (§9.3):** `verifyReceipt(document, keyset, establishedDigest)`
  verifies the Ed25519 signature over the JCS form of the document minus
  its `signature` member, under the keyset entry `key_id` names, and that
  the document binds to the established keyset digest.
  `checkRequestBodyHash` / `checkResponseBodyHash` cover checks 3–4.
- **Sessions (§8, §9.2):** `computeSessionId` hashes the JCS form of the
  parsed session document for comparison against the id a signed receipt
  committed to; `checkSessionEvidence` checks `evidence.data` hashes to
  `evidence.digest`.
- **Aggregator checks (§9.3(5)-(6)):** `receiptTranscript(..., upstream)`
  adds upstream-1 (the serving upstream was verified and cites a session) and
  upstream-2 (the cited session hashes to its id, covers `served_at`, carries matching
  evidence, and is one you pinned with `provider.aci_session_ids`). Pass
  `{ session, pinnedSessions, requiresVerified }`; anything absent is a skip
  with its reason, never a pass.
- **E2EE v2.1 client.** `createE2eeFetch({ transcript })` returns a `fetch` that
  encrypts chat completions, completions, and embeddings under
  [E2EE v2.1](../../spec/e2ee-v2.md#10-version-21) (X25519, Web Crypto only)
  and decrypts their responses, buffered or streamed. Give it a VERIFIED
  `verifyService` transcript with `acceptedReleases` and
  `channel: { e2ee: E2EE_V2_1_X25519 }` (id-2, id-4, and id-6 must pass), and
  pass it as the `fetch` of an OpenAI-compatible SDK. It refuses other POST
  endpoints and never falls back to v2, the legacy scheme, or plaintext. The
  `@phala/aci-verifier/e2ee` entry exports the client, but the transcript it
  needs comes from `verifyService` in the main entry.
  See [Migrate to E2EE v2.1](../../docs/e2ee-v2.1-migration.md).
- **OHTTP E2EE client.** `createOhttpFetch` from `@phala/aci-verifier/ohttp`
  seals every request, headers and credential included, to the gateway's
  post-quantum key under [OHTTP E2EE](../../spec/ohttp-e2ee.md), directly or
  through a relay. See [OHTTP E2EE](#ohttp-e2ee).

A session contains an establishing-evidence snapshot. A reused session does not supply evidence from every later verification round. Session and evidence hashes prove integrity; they do not perform provider-specific deep audit. Fixed session pins require explicit replacement after expiry or material migration.

## Current limits

- **Bounded HTTP artifacts.** Attestation, receipt, and session JSON responses
  are limited to 64 MiB before decoding. Their HTTP deadlines cover headers and
  body. Attestation and session fetches default to 30 seconds to accommodate
  multi-megabyte evidence over slower links, while receipt fetches retain a
  10-second default. Set `timeoutMs` in `verifyService` or `connectAci` to
  override the per-fetch deadline when auditing large sessions.
- **No dstack boot-measurement reconstruction.** `acceptedReleases` compares
  MRTD and RTMR0-2 in the quote with published values. This package does not
  recompute those values from the OS image, and it replays RTMR3 only.
- **No custody check.** §9.1 check 5 (the dstack KMS chain) is not
  implemented in this package; it reports a skip.
- **No TLS observation in a browser.** A browser cannot see the server
  certificate. For E2EE, set `channel.e2ee` and encrypt to a key from the
  verified keyset. For TLS, supply `channel.observedSpkiSha256` from your
  own TLS stack or use a pinned runtime transport. A live run needs one of
  these bindings to pass id-6 (§1.1).
- **No deep audit of upstream evidence (§9.2(4)).** `checkSessionEvidence`
  proves the cited session's `evidence.data` hashes to `evidence.digest` and
  stops there; neither in-tree verifier appraises the evidence itself
  (conformance gaps item 12).
- **Ed25519 receipts only.** A receipt keyed to any other algorithm is
  reported as a failed signature check, not verified.

Verification failures return `{ ok: false, checks }`; malformed input throws.

> **Release status:** Public releases are available from npm. The repository
> builds an ESM package with declarations, validates it with publint and Are The
> Types Wrong, and publishes it with npm provenance from a `clients-v<version>`
> GitHub Release.

Without `acceptedReleases`, this package does not check whether the gateway runs a
production or development dstack OS image. A development image permits operator
access to the gateway. Users who need assurance about the OS image should pass
[`acceptedReleases`](#pin-a-release), or verify the quote, event log, and VM
configuration with an independent dstack verifier. The deprecated
`requireProductionOs` option remains accepted for compatibility and is ignored.

## Usage

For an E2EE v2.1 gateway, verify the attestation before encrypting to its keyset.

```ts
import { readFile } from 'node:fs/promises';
import { E2EE_V2_1_X25519, verifyService } from '@phala/aci-verifier';

// A reviewed release's measurements.json; see "Pin a release".
const release = JSON.parse(await readFile('measurements.json', 'utf8'));
const { verdict, lines } = await verifyService('https://gateway.example', {
  acceptedReleases: [release],
  channel: { e2ee: E2EE_V2_1_X25519 },
});
console.log(verdict.line); // VERIFIED / PARTIAL / NOT VERIFIED
for (const l of lines) console.log(l.status, l.id, l.title);
```

See [Migrate to E2EE v2.1](../../docs/e2ee-v2.1-migration.md) for the encrypted transport.

### Pin a release

Each gateway release publishes a `measurements.json` asset
([Gateway release measurements](../../docs/gateway-measurements.md)). Download and
verify the assets of the releases you reviewed, then pass the parsed objects
unchanged as `acceptedReleases`. `verifyService`, `reportTranscript`, and
`createOhttpFetch` take it as an option, and `connectAci` takes it under `policy`.
Take the file from the release, never from the endpoint you are verifying.

Check id-4 then passes only if one listed release matches on all of these:

| `measurements.json` | Compared with |
| --- | --- |
| `app.compose_hash` | `sha256(app_compose)` and the `compose-hash` event in RTMR3 |
| `os.mrtd`, `os.rtmr0`, `os.rtmr1`, `os.rtmr2` | The registers in the hardware quote |
| `os.image_hash` | The `os-image-hash` event in RTMR3 and `vm_config` |
| `os.image`, `os.vcpus`, `os.memory_bytes` | `vm_config`, as a consistency check |
| `app.app_id` | The `app-id` event in RTMR3 |
| `kms.ca_public_key` (`kms.root_key` in v1) | `id` in the `key-provider` event in RTMR3, whose `name` must be `kms` |
| `tls` | The attested keyset: every listed hostname must have exactly the listed key |

MRTD and RTMR0-2 matching the release prove which OS image runs, not the
`os.image` name. RTMR0 also covers the vCPU count and memory size. Hostnames the
release does not list rely on the attested keyset alone.

`kms.k256_public_key` is not compared. No measured event carries it, and the
signature chain it is recovered from is not bound to the quote. The other `app`
fields are part of the measured compose. Missing evidence, an
empty list, or a malformed entry is an error or a failed check, never a pass.

**Rollouts.** A release that is not in your list is refused: `connectAci` and
`aci.refresh()` fail with `attestation_verification`, and `createOhttpFetch` fails
with `attestation`. During a rollout a hostname can serve the old or the new
release, so list both, and remove the old one after the rollout. Stable releases
are announced as prereleases before rollout, normally three days ahead. Rapid
releases are published at rollout without notice, so a client that pins Rapid
releases fails until you add the new one.

**Migrate from `acceptedComposeHashes`.** Compose-only pins keep working, but do
not prove which OS image runs, so use `acceptedReleases` to rely on the result.
The transcript reports this as a skipped `id-4-note` line, the verdict line names
it, and the package logs one warning per process.
Replace the hashes with the matching releases. If you set both, both must accept
the report.

### OHTTP E2EE

`createOhttpFetch` returns a `fetch` for an OpenAI-compatible SDK. Before it
seals anything sensitive, it confirms the gateway key: it seals an
attestation request with no credential to that key, verifies the report for
its nonce, and accepts the key only if the verified keyset lists it
(OHTTP E2EE §2.2). Requests to any other origin throw, and nothing falls back
to E2EE v2, v1, or plaintext.

```ts
import OpenAI from 'openai';
import { createOhttpFetch } from '@phala/aci-verifier/ohttp';

// `release` is a reviewed measurements.json; see "Pin a release".
const ohttp = createOhttpFetch({
  gateway: 'https://api.example.com',
  acceptedReleases: [release],
});
const client = new OpenAI({ baseURL: 'https://api.example.com/v1', apiKey, fetch: ohttp.fetch, maxRetries: 0 });
```

`maxRetries: 0` turns off the SDK's retries: a failed sealed request must not
be resent, since it may still run.

It runs in Node, Bun, and browser bundlers. A page without a bundler imports
`dist/aci-ohttp.min.js` from the package.

Behind a relay, add `relay: { origin: 'https://relay.example' }`. If the relay
holds the API key, add `holdsApiKey: true` and use your relay credential as
`apiKey`: it goes to the relay outside the seal, and the relay sees each
inference request's model and endpoint.
[`examples/ohttp-relay.mjs`](examples/ohttp-relay.mjs) is a reference relay.

A streamed body is released chunk by chunk as each chunk authenticates. A
stream cut before its final chunk always errors, so do not act on a partial
response, such as a tool call, before the stream ends. Protocol failures
throw `OhttpError` with a `code`; other errors, such as network errors, pass
through unchanged, as with `fetch`.

### Runtime SDK and agent frameworks

Node and Bun applications establish the same instance-scoped, SPKI-pinned
connection and inject its ordinary `fetch` into any HTTP-based
OpenAI-compatible SDK. The connection rejects HTTP, cross-origin requests,
expired identities, and TLS peers whose SPKI is not in the verified workload
keyset.

```ts
import OpenAI from 'openai';
import { connectAci } from '@phala/aci-verifier/runtime';

const apiKey = process.env.ACI_API_KEY;
if (!apiKey) throw new Error('ACI_API_KEY is required');

const aci = await connectAci({
  baseURL: 'https://api.redpill.ai/v1',
  serving: {
    // Every successful POST must carry a receipt and cite verified serving.
    requireVerified: true,
    requireReceipt: true,
  },
});
if (!aci.identity.transcript.verdict.verified) {
  throw new Error(aci.identity.transcript.verdict.line);
}

const openai = new OpenAI({
  baseURL: aci.baseURL,
  apiKey,
  fetch: aci.fetch,
});

const response = await openai.chat.completions.create({
  model: 'z-ai/glm-5.3',
  messages: [{ role: 'user', content: 'Hello' }],
});

// The transport hashes the exact request/response wire bodies while streaming
// and reuses this request's authorization only to fetch its private receipt.
// Verification is on demand, so normal inference latency does not include a
// receipt/session fetch.
const audit = await aci.verifyReceipt();
if (!audit.transcript.verdict.verified) {
  throw new Error(audit.transcript.verdict.line);
}

await aci.refresh(); // Verify a fresh report and rotate the scoped dispatcher.
await aci.close();
```

Install the two ESM packages with `npm install openai @phala/aci-verifier`.
Run the same source under Node 20.18.1+ or Bun 1.4.0+; the `/runtime` export
selects the matching pinned transport. Set `ACI_API_KEY` to the RedPill key.
The SDK adds it to the inference request; `aci.fetch` retains that request's
authorization in its bounded exchange history and reuses it only for the
matching private receipt lookup.

Serving constraints support multipart `POST /v1/audio/transcriptions`
requests (including `FormData`); see [ACI §5.3](../../spec/aci.md#53-serving-constraints-aggregators).
The `X-ACI-Provider` carrier must be US-ASCII; use JSON `\uXXXX` escapes for
non-ASCII string values.

Compatibility change: constrained JSON requests must set
`Content-Type: application/json` (or `application/*+json`). JSON bytes with a
missing or different content type are now refused. In particular, passing
`JSON.stringify(...)` as a `fetch` string body defaults to `text/plain`;
`curl -d` defaults to `application/x-www-form-urlencoded`. Set the JSON content
type explicitly when calling `aci.fetch` or the local proxy.

For release-level pinning, set `policy.acceptedReleases` as described in
[Pin a release](#pin-a-release).

The public API is identical in Node and Bun. Internally, Node passes a scoped
`undici` dispatcher to `fetch`, while Bun passes its documented
[`tls` callback and `proxy` options](https://bun.com/docs/runtime/networking/fetch).
Both adapters use the same hostname/SPKI check and the same quote, policy,
receipt, session, rotation, and lifecycle implementation. Use `/node` or
`/bun` only when a bundler cannot select runtime export conditions correctly.

On Node, `undici` defaults both `headersTimeout` and `bodyTimeout` to
300 seconds (5 minutes). Pass `headersTimeoutMs` and/or `bodyTimeoutMs` to
`connectAci()` (non-negative safe integers in milliseconds; `0` disables the
timeout) to accommodate slow reasoning or large-context requests. These two
options have no effect on the Bun transport. Caller-initiated `AbortSignal`
aborts are rethrown directly rather than wrapped in
`AciConnectionError('channel_binding')`.

`aci.receipts()` lists the bounded in-memory exchange history. A receipt can
only receive a complete transport audit while its exchange is retained; an
unknown id fails instead of returning a misleading verdict with skipped body
hashes. Failed re-verification after an unestablished digest hint reports
`attestation_verification`; `identity_expired` still covers expiry and a send
refused after a verified rotation. Both codes remain in the existing error API.

#### OpenAI Agents SDK

Use a runner-scoped `OpenAIProvider` so one agent stack owns one verified
connection. `setDefaultOpenAIClient()` also accepts this client, but changes a
process-wide default and is a worse fit when several gateways coexist.

```ts
import { Agent, OpenAIProvider, Runner } from '@openai/agents';

const modelProvider = new OpenAIProvider({
  openAIClient: openai,
  useResponses: false,
});
const runner = new Runner({ modelProvider });
const agent = new Agent({
  name: 'Private agent',
  instructions: 'Be concise.',
  model: 'your-model',
});

const result = await runner.run(agent, 'Summarize this document.');
console.log(result.finalOutput);

await modelProvider.close();
await aci.close();
```

`aci.fetch` protects the HTTP model calls only. Agent tools, MCP calls and
tracing use their own transports and remain separate trust boundaries.

#### Vercel AI SDK

```ts
import { createOpenAICompatible } from '@ai-sdk/openai-compatible';
import { generateText } from 'ai';

const gateway = createOpenAICompatible({
  name: 'aci',
  baseURL: aci.baseURL,
  apiKey,
  fetch: aci.fetch,
});
const result = await generateText({
  model: gateway('your-model'),
  prompt: 'Summarize this document.',
});
```

#### LangChain JS

```ts
import { ChatOpenAI } from '@langchain/openai';

const model = new ChatOpenAI({
  model: 'your-model',
  apiKey,
  configuration: {
    baseURL: aci.baseURL,
    fetch: aci.fetch,
  },
});
const result = await model.invoke('Summarize this document.');
```

These integrations use documented transport hooks in
[OpenAI Node](https://github.com/openai/openai-node/blob/main/src/client.ts),
[OpenAI Agents JS](https://github.com/openai/openai-agents-js/blob/main/packages/agents-openai/src/openaiProvider.ts),
[Vercel AI SDK](https://github.com/vercel/ai/blob/main/packages/openai-compatible/src/openai-compatible-provider.ts),
and [LangChain JS](https://github.com/langchain-ai/langchainjs/blob/main/libs/providers/langchain-openai/src/chat_models/base.ts).

This transport does not cover WebSocket model calls. For browser clients,
WebSocket-only frameworks, or software that cannot inject a custom `fetch`, run
`pap serve` and point the framework at its local OpenAI-compatible endpoint
instead.

Or drive the individual checks:

```ts
import {
  verifyReportBinding,
  verifyReceipt,
  checkResponseBodyHash,
} from '@phala/aci-verifier';

// Establish the workload identity for a fresh nonce (§9.1 checks 2–3).
const nonce = Array.from(crypto.getRandomValues(new Uint8Array(32)), (b) => b.toString(16).padStart(2, '0')).join('');
const report = await (await fetch(`${base}/v1/aci/attestation?nonce=${nonce}`)).json();
const v = await verifyReportBinding(report, nonce);
if (!v.ok) throw new Error('report failed: ' + JSON.stringify(v.checks));

// Check the response against its receipt (§9.3). The receipt document
// comes from GET /v1/aci/receipts/{id}, {id} from the X-Receipt-Id header.
const result = await verifyReceipt(receipt, v.keyset!, v.workloadKeysetDigest!);
if (!result.ok) throw new Error('receipt failed: ' + JSON.stringify(result.checks));

// Checks 3–4: the bytes you sent and received match what the receipt commits to.
if (!(await checkResponseBodyHash(result.payload!, responseBytes))) {
  throw new Error('response bytes do not match the receipt');
}
```

## Development

```sh
npm install
npm test      # tsc + node:test; test/vectors.test.ts pins every
              # construction against the ACI and E2EE v2 vector documents
OHTTP_GATEWAY_URL=http://127.0.0.1:18931 node --test dist-test/test/ohttp-live.test.js
              # the OHTTP client and reference relay against a running gateway
npm run test:bun # the same pinned-transport contract on Bun 1.4+
npm run build # emit dist/ (ESM + .d.ts)
```
