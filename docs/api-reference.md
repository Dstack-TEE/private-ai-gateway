# HTTP API reference

This reference is for client and control-plane implementers integrating with
the current gateway binary. The ACI wire-format definitions are normative in
the [ACI specification](../spec/aci.md).

## Base behavior

The gateway has one HTTP listener, configured by `bind`. It does not terminate
TLS. A production deployment normally places a TLS endpoint in front of the
listener and forwards the original `Host` header.

All responses, including errors, carry:

| Header | Value |
| --- | --- |
| `X-ACI-Version` | `aci/1` |
| `X-ACI-Keyset-Digest` | digest of the keyset current when the response headers were produced; the exchange's receipt cites the same digest. |

The router permits cross-origin browser requests. Inference handlers read JSON
bodies under a 100 MiB limit. A larger body receives `413` in the surface's JSON
error envelope. The Anthropic envelope includes the request ID; the OpenAI
envelope does not.

Buffered upstream responses default to a 64 MiB operator limit, configurable with
[`max_buffered_response_bytes`](configuration-reference.md#buffered-response-memory), including upstream error
bodies and the decompressed output of Chutes E2EE responses. An advertised
response length over this limit is rejected before reading the body; responses
without a known length are stopped when they exceed the limit. Oversized
responses return `502 upstream_error`. This limit does not apply to responses
forwarded as streams; failures after headers are sent follow the streaming
error behavior below.

## Inference endpoints

| Method and path | Surface | Streaming | ACI E2EE v2 and v2.1 | Notes |
| --- | --- | --- | --- | --- |
| `POST /v1/chat/completions` | OpenAI Chat Completions | Yes | Yes | Primary chat endpoint. |
| `POST /v1/completions` | OpenAI legacy Completions | Yes | Yes | Encrypts `prompt` in E2EE mode. |
| `POST /v1/audio/speech` | OpenAI speech synthesis | No | No; any `x-e2ee-*` header causes `400 e2ee_unsupported_endpoint` before parsing or admission | Buffered audio with exact-byte receipts and character usage; explicit endpoint opt-in. |
| `POST /v1/audio/transcriptions` | OpenAI multipart transcription | No | No; any `x-e2ee-*` header causes `400 e2ee_unsupported_endpoint` before parsing or admission | JSON or verbose JSON; middleware requires explicit endpoint opt-in. |
| `POST /v1/images/edits` | Multipart image editing | No | No; any `x-e2ee-*` header causes `400 e2ee_unsupported_endpoint` before parsing or admission | Up to 16 input images; inline base64 output; separate endpoint opt-in and multipart constraints. |
| `POST /v1/images/generations` | OpenAI Image Generations | No | No; E2EE headers cause `400 e2ee_unsupported_endpoint` before parsing or admission | Buffered JSON with inline `data[].b64_json` only. Middleware requires explicit `supportedEndpoints` opt-in. |
| `POST /v1/rerank` | Reranking | No | No; any `x-e2ee-*` header causes `400 e2ee_unsupported_endpoint` before parsing or admission | Buffered JSON; explicit endpoint opt-in required. |
| `POST /v1/embeddings` | OpenAI Embeddings | No | Yes | Middleware requires an explicit `/v1/embeddings` declaration. The gateway forces a client-supplied `stream: true` back to buffered mode. |
| `POST /v1/responses` | OpenAI Responses create | Yes | No | E2EE headers return `400 e2ee_unsupported_endpoint`. In middleware mode, an eligible candidate that lists `/v1/responses` receives the native request with gateway routing and cache controls removed. Other eligible candidates receive a converted chat completion. |
| `POST /v1/messages` | Anthropic Messages | Yes | No; E2EE headers return `400 e2ee_unsupported_endpoint` | Middleware can translate between Anthropic and OpenAI provider formats. |
| `POST /v1/systemone` | System One structured decisions | No | No; E2EE headers return `400 e2ee_unsupported_endpoint` | Accepts native `model`, `state`, and `questions` fields and returns native `model`, `answers`, and `usage` fields. Middleware forwards the request to candidates that list `/v1/systemone` in `supportedEndpoints`. |

In middleware mode, a candidate with a nonempty `supportedEndpoints` list
must list the upstream endpoint the gateway selects after any conversion.
An omitted or empty list defaults to the text-generation endpoints. Embeddings
and every other endpoint require an explicit declaration. If every candidate is
ineligible for the request, the gateway returns `404 model_not_found`. See
[Endpoint eligibility](control-plane-contract.md#endpoint-eligibility).

In middleware mode, `cache_salt` and `user_cache_secret` are gateway-owned
upstream controls. A non-empty string `cache_salt` can subdivide the
authenticated user's cache partition; caller fields are removed before
forwarding. Supported providers receive a derived per-user, provider-specific
field on text-generation routes. Anonymous requests receive no generated
salt. Direct mode retains existing caller-field behavior. See
[Prefix-cache isolation](prefix-cache-isolation.md).

System One requests and responses are buffered JSON. Middleware preserves in-band
`error` using the shared public error sanitizer, removing upstream metadata.
The gateway passes native `state`, `questions`, and nested `answers` values through
without interpreting question types, scores, probabilities, or confidence. In
middleware mode, `usage` keeps `input_tokens`, `output_tokens`, and the
gateway-added `cost` when present. The endpoint has no E2EE v2 field contract.

Images, rerank and audio require an `Authorization` header in both direct and middleware
modes. Requests missing it receive `401` before parsing, buffering, or admission,
using the bounded discard described in the configuration reference. In middleware
mode, credentials continue through the existing control-plane authorization.

### Reranking

`POST /v1/rerank` takes `model`, string `query`, and 1–1000 `documents` (strings
or `{text: s}`, normalized to strings upstream). Optional fields are `top_n`
(positive integer, clamped to the document count), boolean `return_documents`,
positive `max_tokens_per_doc` and `truncate_prompt_tokens`, and `instruction`
(≤32000 Unicode scalars).
Explicit null `top_n` and `return_documents` are treated as absent.
`user` is accepted and removed; `provider` carries routing policy. `/v2/rerank`
and `/rerank` aliases use `/v1/rerank` for forwarding, opt-in, receipts and metrics.

Responses contain only `id`, `model`, `results` (unique in-range `index`, finite
`relevance_score`, optional `document: {text}`) and `usage`
(`prompt_tokens`, `total_tokens`, gateway `cost` when priced). Results cannot
exceed `top_n`; null documents are absent, and `return_documents: false`
suppresses documents. Billing uses validated input-token usage; absent or
malformed usage produces a receipted `502` instead of a free request. Token
counts must be JSON integers in the pricing system's range, 1..9007199254740991.

### Image generation

Image generation requires string `model` and `prompt` (at most 32,000 Unicode
characters). Request up to `n` images (`n` is an integer from 1 through 10,
default 1); providers may return fewer, and image charges use the returned
count. `n` is forwarded unchanged without retries to fill the count. `size`, `quality`,
`background`, `output_format`, `input_fidelity`, and `moderation` are strings;
`output_compression` is an integer from 0 through 100. Provider-specific values
for the string options are validated upstream. The default `"auto"` values of
`size`, `quality`, and `background` are omitted upstream for both image endpoints.
`response_format` must be absent or `"b64_json"`; the gateway always forwards
`"b64_json"`. `user`,
`safety_identifier`, and `style` are accepted as strings and removed before
forwarding; user identifiers stay private to the gateway. `provider` uses the
existing routing and ACI constraints. Any other field returns `400` with
`error.code: "unknown_parameter"` and `error.param` naming that field. `seed`
is not supported. Non-integer and out-of-range `n` values return
`400 invalid_request_error` with `code: "invalid_parameter"` and `param: "n"`.

The gateway forwards `output_format`. As of 2026-11, NEAR does not document this
option, and its FLUX model can return JPEG bytes when `"png"` is requested.
Check the decoded image format before choosing a filename or content type.

`response_format: "url"`, any `stream` or `partial_images` field, invalid types,
and out-of-range integers return `400`. Images allow 16 concurrent generations
and buffered response bodies per gateway process, with immediate
`429 rate_limit_error` when full and no queue. Admission happens after the capped
upload is read and validated; in middleware mode, it also follows control-plane
admission and route selection. The response body and any pending write buffers
retain the slot until completion, error, or disconnect releases them. There is
no heartbeat while waiting for an image. The buffered upstream response limit
uses the configured operator policy (64 MiB by default). A 2xx response with an
empty `data` array, more images than requested, or any item missing a string
`b64_json` becomes a sanitized
`502 upstream_error` in both routing modes, before receipt hashing and image
billing.

The image response schema contains only top-level `created`, `data`, `usage`,
`size`, `quality`, `output_format`, and `background`; each item retains only
`b64_json` and `revised_prompt`. Usage retains `input_tokens`, `output_tokens`,
`total_tokens`, `input_tokens_details`, `output_tokens_details`, and the gateway
`cost`. `created` is a required integer; a missing or invalid upstream value
is replaced with the current Unix time in seconds. Dimensions and format
fields are strings, and `revised_prompt` is a string or null. Token counts are non-negative
integers; token detail objects retain only non-negative integer `text_tokens`,
`image_tokens`, and `cached_tokens`. `cost` is numeric. Malformed optional
fields are dropped, including structured values under allowed names. Every
successful response has a complete `usage` object with integer `input_tokens`,
`output_tokens`, and `total_tokens`, plus `input_tokens_details` containing
integer `text_tokens` and `image_tokens`. Missing or invalid required counters
are filled with `0`. Optional `output_tokens_details` is omitted when absent;
when present, its missing or invalid `text_tokens` and `image_tokens` are also
filled with `0`. When the provider reports no token usage, all five
counters are `0`; image charges still use the returned image count. Middleware
adds `usage.cost` when pricing applies, including for providers billed per image.
URLs, provider IDs, model IDs, and other fields are removed. Image
receipts have `chat_id: null`; retrieve them using `X-Receipt-Id`. Image pricing
follows the [control-plane pricing contract](control-plane-contract.md#image-generation).

### Image edits

`POST /v1/images/edits` accepts the OpenAI SDK multipart surface: required
`model`, `prompt` (1–32000 Unicode scalars), and either one `image` part or
1–16 repeated `image[]` parts. Mixed names and repeated bare `image` parts are
rejected. Input order is preserved. Images must have PNG/JPEG/WebP magic bytes
and be at most 50 MiB each. Optional `mask` is one PNG at most 4 MiB; optional
`markup` is one PNG within the body limit. `mask` and `markup` are mutually
exclusive. Dimension and transparency validation is left to the provider. The complete
multipart body is limited to 64 MiB, including files, text and framing; aggregate
text is limited to 1 MiB.

Optional forwarded fields are `n` (integer 1–10, default 1), `size`, `quality`,
`background`, `output_format`, `input_fidelity`, `moderation`, and
`output_compression` (integer 0–100). Other optional fields above are strings;
no provider-specific enum is enforced. Non-default parameters are forwarded as-is,
so support depends on the routed provider. Default `auto` values and
`response_format` follow [image generation](#image-generation).
`user`, `safety_identifier`, and `stream=false` are accepted and removed.
Routing/pinning uses `X-ACI-Provider`.

The gateway re-encodes one input as `image`, multiple inputs as ordered repeated
`image[]`, and the optional PNG as `mask` or `markup`. It replaces caller
filenames and MIME headers with safe names and media types detected from bytes.
The receipt hashes these exact encoded bytes. Responses use the sanitized inline
generation schema with 1..n returned images; billing uses the returned count and
provider-reported token usage when configured. URL-only or excess-image successes
produce a receipted `502` without a billable image count, following the
[generation pricing contract](control-plane-contract.md#image-generation).

Gateway limits: `stream=true` and `partial_images` are unsupported by the buffered
path, and `response_format=url` is unsupported by inline-only output. JSON edit
bodies, `file_id`, remote image URLs, and GIF/SVG preview parameters are not
implemented; unknown multipart fields return `400 unknown_parameter`. Edits use
the [shared upload budget and deadline](configuration-reference.md#transcription-routing-and-launch-gate)
and share inference admission with generations.

### Audio transcription

The [audio transcription example](../examples/audio/README.md) configures an
upstream and sends a request.

Send `multipart/form-data` to `/v1/audio/transcriptions`. Required fields are
`model` and exactly one nonempty `file` (up to 25 MiB), with filename extension
`flac`, `mp3`, `mp4`, `mpeg`, `mpga`, `m4a`, `ogg`, `wav`, or `webm`.
The file part must include a filename with a supported extension. In the Node
SDK, use `toFile(buf, 'audio.wav')`; `toFile(buf)` sends `unknown_file` and
returns `400` because that filename has no extension.
No audio decoding or MIME sniffing occurs. Optional fields are `language` (2–3
lowercase ASCII letters), `prompt` (up to 4096 Unicode characters), `temperature`
(0–1), `response_format` (`json`, the default, or `verbose_json`), and `user`
(accepted but removed upstream). `timestamp_granularities[]` (or the spelling
without brackets) accepts `word` and/or `segment`, once each, only with
`verbose_json`; mixing spellings is rejected. `stream=false` is accepted and
removed; `stream=true` or any other value returns `400`. `provider` form fields,
`chunking_strategy`, `include[]`, speaker fields, and all other fields return
`400 unknown_parameter`. Duplicate scalar fields, invalid UTF-8, ambiguous
parts, and malformed multipart return `400`.

Limits: 64 KiB aggregate text, 70-byte boundary, 8192-byte part headers,
255-byte filename, and a whole-body cap of 25 MiB + 128 KiB. Uploads use the
[shared byte budget and 60-second deadline](configuration-reference.md#transcription-routing-and-launch-gate)
(`408 upload_timeout`). A 25 MiB file needs about 3.5 Mbps to finish within
that deadline. Each received chunk reserves only its actual bytes;
`Content-Length` is used only for early 413 rejection. Connections with no
buffered data reserve no upload capacity. Budget exhaustion returns
`429 rate_limit_exceeded` with `Retry-After: 1`. Size failures (`413`) and upload
timeouts (`408`) close the connection. A 16-slot inference admission shared by
transcription and speech follows validation and, in middleware mode, successful control-plane
authorization and route selection. Upload accounting remains held until that
handoff. Response bodies and pending write buffers own inference admission until
completion or disconnect. There are no queue or whitespace heartbeats.

Multipart routing policy uses `X-ACI-Provider: {"aci_verified":true}` with the
same object schema as JSON `provider`. Duplicate headers, values over 8192 bytes,
non-ASCII bytes, malformed/non-object JSON, invalid pins, and unknown `aci_`
members return `400`.
The header is consumed; it never reaches the upstream. JSON endpoints reject
this carrier. The attestation report advertises support as
`service_capabilities.supported_multipart_constraint_endpoints: ["/v1/audio/transcriptions", "/v1/images/edits"]`.
Constrained clients must obtain this capability over their accepted pinned
channel before uploading. Receipt body hashes do not commit to this header;
clients retain their effective policy and check the cited session against it.
TEE-only host policy remains independent.

The gateway forwards the requested response format. NEAR audio automatically
uses verbose output internally to obtain duration while preserving the caller's
output format. It requests word timestamps only when the caller asks. `json` returns
`text`, `usage`, and optional well-formed `languages: [{code: string}]`; verbose output may
also include `language`, `duration`,
`segments`, `words`, and `task`. Nested segment, word, and usage
objects are sanitized by allowlist. Upstream filenames become `audio.<ext>`.
Verbose `duration` always contains the validated raw duration. `language` uses
the upstream string, then the requested language, then an empty string for
unknown. Segment and word items must contain the required schema fields with
valid types; incomplete items are dropped, and empty timestamp arrays are
omitted. Segment `no_speech_prob` is optional because NEAR omits it; the gateway
preserves a supplied numeric value and omits the field when absent.
Audio upstream responses, including error bodies, are capped at the smaller of
`max_buffered_response_bytes` and 8 MiB (`502` on overflow).

As of 2026-11, NEAR Whisper returns no word timestamps even when
`timestamp_granularities[]=word` is requested. Segment timestamps are available
in `verbose_json`; requesting word timestamps does not guarantee a `words` array.

A successful response requires string `text` and a positive numeric duration:
`usage.seconds` with `usage.type == "duration"`, otherwise top-level `duration`.
Top-level `duration` also accepts a numeric string, as returned by vLLM
`verbose_json`; the gateway normalizes it to a JSON number in verbose output.
`usage.seconds` must remain a JSON number.
An invalid preferred duration never falls back. Zero, negative, missing,
nonfinite, and durations above `4294967295` seconds become `502`; the transcript
is withheld and no audio usage is billed. The forwarded receipt is retained.
Audio pricing is USD per second of input audio, billed per started second;
see the [audio pricing contract](control-plane-contract.md#audio-transcription).
Client-visible usage is always `{"type":"duration","seconds":3}` with optional
gateway-priced `cost`; upstream `usage.cost` is discarded. `seconds` is the
billable integer (`2.965` becomes `3`).
Provider token counters are discarded; audio pricing and post reports use
duration only. Verbose `duration` retains the validated raw value.
Receipts have null `chat_id`; fetch by
`X-Receipt-Id`. `request.received` hashes raw client multipart bytes and
`request.forwarded` hashes the exact gateway-encoded bytes sent upstream.

For audio/image header rejections, the refusal is decided before parsing or
admission. The gateway then discards unread bytes without buffering, up to the
endpoint body limit, with a 5-second total deadline, 1-second idle deadline,
and 32 separate discard slots. This preserves the 400 JSON through streaming
reverse proxies for uploads within those bounds. Exhausted slots, excess bytes,
transport errors, or a deadline cause immediate connection closure; upload
capacity and inference permits are never held by the discard.

### Speech synthesis

`POST /v1/audio/speech` takes JSON `model`, `input` (1–4096 Unicode scalars),
and string `voice`. Optional fields are `response_format`
(`mp3|opus|aac|flac|wav|pcm`), `speed` (0.25–4), and `instructions` (≤4096 scalars).
`stream_format: "audio"` is a no-op; SSE is unsupported. JSON `provider` carries
routing/pinning.

The body is exact buffered audio with a validated lowercase `audio/<subtype>`
content type, parameters stripped; empty, malformed or non-audio successes yield receipted
`502`s.
Long input with `wav`/`pcm` output at low speed can exceed the default 64 MiB response cap
(`502`). Successful receipts sign the request's Unicode scalar count via the
[ACI `usage.reported` extension](../spec/aci.md#74-event-vocabulary).
See [speech metering](control-plane-contract.md#speech-routing-and-metering) for billing and pricing requirements.

### Inference responses

The normal provider-backed response path adds:

| Header | Meaning |
| --- | --- |
| `X-Receipt-Id` | Preferred identifier for the signed receipt. |
| `X-E2EE-Applied` | `true` when the gateway encrypted the response under ACI or legacy E2EE, otherwise `false` on normal completed inference responses. |
| `X-E2EE-Version` | E2EE wire version when encryption was applied. |
| `X-E2EE-Algo` | Selected E2EE key algorithm when encryption was applied. |

For a normal streaming call, the gateway sends `X-Receipt-Id` before the stream
is complete. Publication at the first destination terminal requires the source
protocol's own terminal on a route with an established protocol, or clean EOF,
accepted from the provider adapter after any authentication barrier. The selected
backend declares protocol evidence for the shaped upstream wire operation,
including on custom paths. The route protocol always controls decoding and billing;
a contradictory declaration is a routing failure for every streaming operation. An unknown declaration retains EOF publication.
The gateway signs and stores the receipt before returning that terminal's bytes.
The body stays open and reads the source until EOF, emitting no later bytes.
Accounting observes filtered upstream usage in the source protocol through EOF
or disconnect, as on every other response path. Closing after a terminal with a
published receipt leaves it queryable and settles as completed with the usage
observed so far, retaining any failure status. A bridge-generated failure terminal
without an accepted source terminal retains source consumption and EOF
finalization. At clean source EOF, synthesized terminals publish in the poll that
returns them. Cancellation or failure can leave the reserved id unpublished,
including after an error terminal. A receipt proves neither client delivery nor
model-generation completeness. Source-read, decoder or transform failures before
publication can prevent completion and leave no receipt. Later failures retain
their report status even when a receipt already exists. An upstream
non-2xx returned before streaming begins is buffered and does not receive a receipt.

In middleware mode, an unconstrained, non-E2EE stream can be committed as HTTP
`200` before the upstream answers, and that response omits `X-Receipt-Id`; see
[Streaming keepalives and early commit](configuration-reference.md#streaming-keepalives-and-early-commit).

In middleware mode, priced responses carry `usage.cost` unless the control plane
sets [`omitUsageCost`](control-plane-contract.md#post-consultpre). When set,
the gateway removes `usage.cost` and `usage.cost_details` from the client
response before `response.returned` is hashed, while billing and usage reports
remain unchanged. It changes only the usage fields of JSON objects the gateway
can parse.

### Serving provider

In middleware mode, a `/v1/chat/completions` response has a top-level
`provider` string when the control plane sets
[`candidates[].providerName`](control-plane-contract.md#post-consultpre) for the
route that served it, also after a failover. A buffered body carries it once; in
a stream, every chunk with `choices` does, including one that reports an error.
Error bodies, error events without `choices`, and every other endpoint omit it.
An upstream's own `provider` value is removed from a chat response, except from a
body that the [byte path](#event-stream-framing) passes through.

The name is the control plane's statement, not attested evidence. It is part of
the bytes hashed as `response.returned`, which shows that the gateway sent it,
not that it is true. To establish which upstream served a request, use the
receipt's `upstream.verified` event and its session. Under E2EE v2 and v2.1 the
field stays readable, like `model`; the v2.1 response MAC covers it.

### Event-stream framing

SSE fields use WHATWG parsing with LF, CRLF or bare CR line endings and an optional
leading UTF-8 BOM. Only `data` fields dispatch payloads: a bare `[DONE]` or bare
JSON line is an unknown field. A colonless `event` resets the event name. Data
fields join with LF, including empty data fields. At clean EOF, a final block
ending on a complete field line is dispatched even without its blank delimiter;
a genuinely incomplete final line is discarded. A read failure or truncated EOF
before the destination terminal emits the protocol error tail. Invalid UTF-8 in a recognized field
fails the upstream read; it is never replaced with another character.

The gateway returns canonical SSE framing: LF line endings, one space after each
field colon, and fields in `event`, `data`, `id`, `retry` order. Repeated metadata
fields keep the last valid value; invalid `id` or `retry` values and unknown fields
are omitted. Retry values use decimal integer notation. Upstream comments and
empty blocks are omitted; generated errors have no leading blank block. Unedited
data strings retain their text, including JSON
whitespace. JSON changes such as identity rewriting, cost injection or encryption
produce compact JSON. Gateway heartbeats remain `: PROCESSING` comments. Direct
serving emits this heartbeat after 5 seconds of upstream idleness through the same
keep-alive stage as middleware. Its interval is fixed and is not configurable.
Middleware uses `middleware.sse_keepalive_ms`; zero disables middleware heartbeats
and early commitment.

Protocol event names and `[DONE]` data are matched exactly, including whitespace.
Known control names that contradict the payload type fail client output at the
source-control boundary after readable usage is observed. Source observation
continues; invalid UTF-8 and size overflow remain fatal decoder errors.
The middleware response owner uses the protocol meaning assigned at ingress. It
records usage from a failed event and sanitizes native records in place. Native
Chat retains allowlisted chunk fields, content and failure finish reasons; a
finish reason alone does not add an error object. Native Messages retains a
failed delta's content and usage, while error events use the Messages error
sanitizer. Native Responses retains its two terminal forms: `error` and
`response.failed`, with output, usage and cost in the failed response object.
For a failure crossing a bridge, Chat emits an error and one `[DONE]`, Messages
emits an `error` event, and Responses emits `response.failed`. Failure alone does
not create bridge startup events. A bridge closes content already emitted before
its failure terminal, preserving partial output in a failed Responses object.
Sanitization follows every payload's existing schema and identity rules regardless
of unknown or mismatched SSE names; ingress classification determines outcome.
Unrepresentable bridge payloads are upstream transport failures. Multiline JSON data is interpreted and metered
once as one payload.

Failure evidence remains sticky through the source protocol's terminal. Later
source events cannot change that outcome. Publication freezes the received hash
at the accepted source terminal block and suppresses later client output;
source observation continues through EOF. A bridge failure terminal without an
accepted source terminal retains source authentication, full source hashing and
EOF publication. For early publication, `response.received` covers the decoder's
accepted source prefix through the terminal block independently of chunking;
SSE dispatch at CR excludes a following LF from that prefix.
Accounting reads usage only from source payloads in the source protocol,
before conversion. It observes usage through source EOF or client disconnect,
including usage after terminals, failures and malformed records. Chat uses the
latest cumulative usage; Messages merges start and delta counters; Responses uses
its reported response usage. Repeated cumulative values are never added together.
Every usage object is filtered by the source protocol's allowlist before pricing
and reporting, including native Messages and buffered responses. Client usage is a
projection and never a billing input.
After the owner emits a destination terminal for a failed response, no further
records are converted or sent to the client. A native failure record without a
terminal continues normally until its protocol terminal arrives. When conversion,
encoding or E2EE fails, source observation continues synchronously to EOF or client
disconnect, without further client output. The report retains its failure status,
attribution and label and includes usage observed so far; its publication is
delayed until that observation ends. A failure before publication can suppress
the receipt; an already-published receipt remains available. A buffered response that parses but fails conversion
likewise retains filtered source usage on its existing 502 report.
A source terminal alone does not prove a conversion succeeded: the destination
terminal must be produced. Gateway stage failures still fail the response, even
if the destination terminal has already been sent; no error tail is appended
after that terminal.
After an in-band failure, a later upstream read error supplies the report status
and class, including after a failure terminal: a timeout reports 504
`upstream_timeout`, and a reset reports 502 `upstream_transport`. Usage follows
the source rule above.

Application blocks are limited to 16 MiB. A clean EOF between events retains the
existing completion policy: Chat gets a missing `data: [DONE]` marker, while
Messages and Responses receive no fabricated success terminal. Legacy Anthropic
completion conversion emits exactly one typed `data: [DONE]` marker. A body that
explicitly declares a non-SSE content type follows a byte path: valid
JSON objects report filtered source usage before identity rewriting and sanitization,
without adding cost to the client body, while invalid JSON and
non-object bodies pass through. It gets no SSE blank-line suffix or sentinel.
One such body is rewritten: an event stream with another content type, when a
Chat Completions upstream answers a Chat Completions client. Each of its events
that is a JSON object gets the same identity rewriting and sanitization. This
path converts no formats, so between any other pair of formats such a stream
passes through. Its usage is not reported for any pair.
This path retains the 16 MiB buffering bound. Overflow ends the body and records
an upstream `502` with `upstream_transport` and no usage.
If early commit already emitted a heartbeat before upstream headers arrived,
that comment precedes the non-SSE body. Normal non-SSE responses have no heartbeat.
An overflow after early commit retains the protocol's error tail and terminal,
since the gateway already committed event-stream headers.
Streaming E2EE still requires SSE.

Receipt `response.received` hashes the provider adapter's application bytes before
framing normalization or payload edits. `response.returned` hashes the exact bytes
after all edits, heartbeats and optional E2EE. Chutes and 0G envelope opening keep
their verification gates; 0G releases its application `[DONE]` only after verifying
the provider signature.

### Require ACI verification

The request body may contain a gateway-owned provider constraint:

```json
{
  "provider": {
    "aci_verified": true,
    "aci_session_ids": ["0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"]
  }
}
```

`aci_verified` must be a boolean. `aci_session_ids` must be a non-empty array of
bare 64-character lowercase hexadecimal IDs; duplicates are collapsed.
Supplying session IDs implies `aci_verified: true`; combining session IDs with
`aci_verified: false` returns `400`. Any other `provider` field starting with
`aci_` also returns `400`.

The constraint causes the gateway to reject before forwarding when:

- the selected route is not classified as a TEE route,
- the route has no successful verifier result,
- the current session ID is not in the supplied allowlist, or
- the backend cannot enforce the verified binding.

A rejection carries `X-Receipt-Id` for a signed refusal receipt:

| Status | `error.type` | Meaning |
| --- | --- | --- |
| `412` | `session_not_accepted` | None of the pinned `aci_session_ids` is current. Sessions rotate on re-verification; re-list `/v1/aci/sessions` and retry once. |
| `503` | `upstream_verification_failed` | No eligible route passed verification with an enforceable binding. |

A request on a
[TEE-only hostname](configuration-reference.md#tee-only-hostnames) requires ACI
verification even when it sends `aci_verified: false`.

Direct mode removes `aci_verified` and `aci_session_ids` before forwarding the
provider block. Middleware mode sends the original provider block to the
control plane and builds a provider-specific upstream body from the returned
route candidate.

`X-Upstream-Verification` is not supported. Requests that send it receive `400` with
an instruction to use `provider.aci_verified`.

### Receipt ownership

If the inference request includes `Authorization: Bearer <token>`, the gateway
stores a SHA-256 digest of that token as the receipt owner. Receipt lookup then
requires the same bearer token:

- a missing token returns `401`,
- a different token returns `404` so the lookup does not reveal another
  tenant's receipt, and
- an inference request without a bearer token creates a public receipt.

The incoming bearer token is used for receipt ownership and middleware API-key
hashing. Provider credentials come from the upstream config.

### Receipt events in middleware mode

Besides the ACI events, a receipt for a middleware request carries three
extension events, which verifiers that do not know them ignore (ACI §7.4):

| Event | Records |
| --- | --- |
| `middleware.forwarded` | Hash of the body shaped for the selected route |
| `route.selected` | The selected route's `target_route_id` |
| `response.received` | Hash of the upstream response body before response transforms |

Tinfoil `claims.extra` identifies either a signed router release by
`config_repo`, `release_tag` and `release_digest`, or a registry-approved
config by `attestation_format: "v3"`, `config_project`, `config_digest` and
`config_registry_id` with separate `runtime_repo`, `runtime_tag` and `runtime_digest`.

An admitted Tinfoil router response can also add an `upstream.tinfoil_enclave`
extension event. Its `enclave` string records the `Tinfoil-Enclave` header
from the selected response when its value is 1 to 256 bytes.
See [Tinfoil verification](providers/tinfoil/verification.md#channel-binding-and-forwarding).

## Model catalogs

| Method and path | Direct mode | Middleware mode |
| --- | --- | --- |
| `GET /v1/models` | Returns the configured model-router catalog. | Relays `/models` and the query string to the control plane. |
| `GET /v1/models/{subpath}` | `404` | Relays `/models/{subpath}` and the query string to the control plane. |
| `GET /v1/embeddings/models` | `404` | Relays `/embeddings/models` and the query string to the control plane. |
| `GET /v1/providers` | `404` | Relays `/providers` and the query string to the control plane. |
| `GET /v1/endpoints/zdr` | `404` | Relays `/endpoints/zdr` and the query string to the control plane. |

On a [TEE-only hostname](configuration-reference.md#tee-only-hostnames), the
catalog lists only TEE models. Direct mode keeps the models whose configured
upstream has a TEE provider value; middleware mode relays `tee=true` in place
of any client-supplied `tee` parameter. In middleware mode, a request with a
bearer key also relays the key's SHA-256 as `x-api-key-hash`; see the
[control-plane contract](control-plane-contract.md#catalog-endpoints).

## Key usage

In middleware mode, `GET /v1/usage` relays `/usage` to the control plane with
the caller's key hash and query string. The gateway returns the control plane's
status, body, and `Cache-Control` header. If the control plane is unreachable,
the gateway returns `502` with `Cache-Control: no-store`. Direct mode returns
`404`.

## Canonical ACI endpoints

| Method and path | Authentication | Response |
| --- | --- | --- |
| `GET /v1/aci/attestation?nonce=<value>` | Public | Bare ACI attestation report. `nonce` must be exactly 64 lowercase hex characters; any other value returns `400`. The nonce is bound into `report_data`; omitting it binds JSON `null`. `service_capabilities.tee_only` is `true` when the request's hostname is [TEE-only](configuration-reference.md#tee-only-hostnames) and `false` when it allows non-TEE. |
| `GET /v1/aci/receipts/{id}` | Original bearer token for owned receipts | Bare signed receipt. `{id}` accepts `receipt_id` or an upstream chat ID. |
| `GET /v1/aci/sessions/{session_id}` | Public | Full immutable attested-session record, including evidence data when recorded. |
| `GET /v1/aci/sessions?upstream_name=<name>&model=<id>` | Public | Newest-first list of sessions accepted by the upstream verifier right now (before `accepted_releases` enforcement; match a `phala-direct` session's `compose_hash` against `GET /v1/accepted-releases`). The broad list omits evidence data and keeps its digest. |
| `GET /v1/accepted-releases` | Public | The [signed list of accepted releases](configuration-reference.md#accepted-releases) in force: `sha256` of its bytes, `sequence`, `verified_at` (Unix seconds of the last refresh that confirmed it; `null` until one has), and the document as `list`. `404` when the gateway is not configured with one. |

Use a fresh, unpredictable attestation nonce for each trust decision. When
[downstream TLS bindings](configuration-reference.md#downstream-tls-binding)
are configured, fetch the report through the same public hostname used for
inference; the report handlers select the binding by `Host`.

On dstack 0.5, the gateway fills empty RTMR3 runtime digests in
`evidence.event_log` with the canonical SHA-384 digests before serving the
report. A supplied RTMR3 runtime digest that disagrees with its event fields
causes attestation to fail.

The list is exactly the sessions the pin gate accepts now for the queried
channels; it never verifies afresh, so an empty list means no current verified
state. Query `?model=<public alias>`; see [Preflight survey](attested-session-system.md#preflight-survey)
for direct versus middleware routing. `expires_at` is an upper bound; superseded
sessions stay retrievable by id. On `412`, re-list and retry once.

A session's evidence object has two fields. `data` is a
`data:<content-type>;base64,<bytes>` URI holding the exact bytes the verifier
received. `digest` is `sha256:<hex>` over the decoded bytes, not over a parsed
JSON value. When a verifier keeps several upstream responses, `data` is one
`multipart/mixed` URI whose parts carry each response's content type, source
URL, and body, and `digest` covers the whole decoded payload.

The wrapper carries no provider meaning of its own. What the bytes prove is
defined by the provider's verifier, documented on its
[verification page](providers/README.md). The gateway enforces only the
verifier's result and channel binding.

## OHTTP gateway

The gateway serves [OHTTP E2EE](../spec/ohttp-e2ee.md) (E2EE version `3`).

| Method and path | Authentication | Response |
| --- | --- | --- |
| `GET /.well-known/ohttp-gateway` | Public | The gateway key configuration as `application/ohttp-keys`. The keyset lists the same key with `algo` `ohttp-mlkem768-x25519-hkdf-sha256-aes-256-gcm`. |
| `POST /.well-known/ohttp-gateway` | The sealed request's own credential, or a relay's outer `Authorization` | A request sealed as `message/ohttp-chunked-req` gets `200` with `message/ohttp-chunked-res` and `Incremental: ?1`, streamed as the API produces it. A request sealed as `message/ohttp-req` gets `200` with `message/ohttp-res` once the response is complete. A relay's request gets `200` with `text/event-stream` ([below](#relays-that-hold-the-api-key)). Any other content type gets `415`. |

The sealed request is served by the API above, exactly as the same request in
plaintext, except that every inference request is
[TEE-only](configuration-reference.md#tee-only-hostnames) whatever its
hostname. The sealed response carries the API's status, headers, including
`X-Receipt-Id`, and body. Receipts hash the request and response bodies inside
the seal.

A request that does not decrypt under the gateway key gets a plain `400` with
the `ohttp-key` problem type; one shorter than the 7-byte OHTTP header gets a
plain `400` with no body. A `message/ohttp-req` request with an outer
`Authorization` also gets a plain `400`, before it is read. A sealed request
larger than the largest plaintext body limit plus sealing overhead, about 106
MiB, gets a plain `413`.

Refusals after decryption are sealed, and each carries a request id header:

| Condition | Sealed response |
| --- | --- |
| The sealed `Date` is missing, unreadable, or more than 300 seconds from the gateway clock | `400` `application/problem+json` with the `date` problem type and the gateway's `Date` header |
| The authority is not the outer `Host`, the scheme is not `https`, the target is the gateway itself, a header is `X-E2EE-*`, `X-Client-Pub-Key`, `X-Model-Pub-Key`, or `X-Signing-Algo`, or the message is not Binary HTTP | `400 e2ee_invalid_request` |
| The same sealed request was already accepted | `400 e2ee_replay_detected` |
| In middleware mode, the gateway cannot [record the request as seen](control-plane-contract.md#sealed-requests) with the control plane | `503 control plane unavailable` |

### Relays that hold the API key

A relay can pay for its users' requests with its own API key
([spec §5](../spec/ohttp-e2ee.md#5-relays-that-hold-the-api-key)). It sends
the sealed request in the chunked form with its key as the outer
`Authorization`, and names the request's model and path in `E2EE-Model` and
`E2EE-Path`. The sealed request carries no `Authorization`. The relay's key
becomes the request's credential: it owns the receipt and, in middleware
mode, is consulted and billed.

After the `Date` and replay checks, the gateway refuses a relay's request,
sealed, when:

| Condition | Sealed response |
| --- | --- |
| The outer request lacks `E2EE-Model` or `E2EE-Path`, repeats one of them or `Authorization`, or the sealed request also carries `Authorization` | `400 e2ee_credential_conflict` |
| The sealed request is not a `POST` to `/v1/chat/completions`, `/v1/completions`, `/v1/responses`, `/v1/messages`, `/v1/systemone`, `/v1/embeddings`, `/v1/rerank`, `/v1/images/generations`, `/v1/images/edits`, `/v1/audio/speech`, or `/v1/audio/transcriptions`, or has a query string | `403 e2ee_endpoint_not_allowed` |
| `E2EE-Path` is not the sealed path byte for byte, or `E2EE-Model` is not the sealed `model` (the JSON member, or the multipart form field), or the sealed request has no `model` | `400 e2ee_relay_header_mismatch` |

The response is the event stream of
[spec §5.2](../spec/ohttp-e2ee.md#52-response-stream), with
`Cache-Control: no-cache`. On this gateway:

| Member | Meaning |
| --- | --- |
| `request_id` | The sealed response's [request id](#error-handling), the id the gateway logs and bills the request under. |
| `usage` | The cumulative usage the client has received so far, read from the stream's events or, once complete, the JSON body. A Messages stream's usage combines its `message_start` and latest `message_delta`. In middleware mode token usage is what the control plane bills, and includes `cost` when the route is priced unless the control plane sets [`omitUsageCost`](control-plane-contract.md#post-consultpre). Audio speech reports the characters the service counts in the input, `{"type": "characters", "characters": 5}`, once the response succeeds. |
| `error` | An error response gives its own error's `type` and `code`, and the `date` error gives its problem type. In middleware mode, a failure inside a `200` response, such as a broken stream, gives the error type of the recorded status and the failure class as `code`, for example `{"type": "upstream_error", "code": "upstream_transport"}`. |

## Legacy compatibility endpoints

| Method and path | Behavior |
| --- | --- |
| `GET /v1/attestation/report` | Returns the gateway report with dstack-vllm-proxy compatibility fields. Query parameters include `nonce`, `signing_algo`, `version`, and `model`. Not an ACI verification path: see below. |
| `GET /v1/signature/{id}` | Returns the legacy signature wrapper with the canonical ACI receipt nested under `receipt`. |

The legacy report's quote binds `report_data = identity ‖ nonce`. With the
default `version=1`, `identity` is the legacy signing address only. With
`version=2`, it is `SHA256(signing key ‖ TLS SPKI)` for the request host.
Neither form binds the workload keyset, so the report does not attest the
receipt or E2EE keys. Verify `GET /v1/aci/attestation` for those.

Without `model`, the route returns the gateway report on any host. With
`model=<id>`, it answers only on a
[TEE-only hostname](configuration-reference.md#tee-only-hostnames) whose
`/v1/models` catalog lists that id. A listed alias answers for the model its
`alias_target` names. Any other host or model returns `404`, and
a catalog that cannot be read returns `502`. An answered request may add
upstream GPU evidence for supported providers, and Chutes returns its own
multi-instance legacy report. Entries from Chutes VM image 1.6.0 or later also
carry `workload`, the listed `config_id`, `gpu_evidence_raw`, and
`nvswitch_evidence_raw`, which the
[`report_data` check](providers/chutes/verification.md#verification-algorithm)
needs. New ACI verifiers should use the canonical
endpoints and follow the receipt's session reference.

## Operations endpoints

| Method and path | Authentication | Purpose |
| --- | --- | --- |
| `GET /` | Public | Returns `api_version` and `workload_keyset_digest`. |
| `GET /health` | Public | Liveness only. Returns `{"status":"ok"}`. |
| `GET /v1/metrics` | Public | Prometheus text generated by the gateway. |
| `GET /v1/admin/upstreams` | Admin bearer token | Returns the active config digest and a redacted upstream list. |
| `PUT /v1/admin/upstreams` | Admin bearer token | Validates, atomically writes, and activates a replacement JSON array. Wakes the background verification supervisor; the response does not wait for verification. |

[Admin API](configuration-reference.md#admin-api) defines the admin response,
validation, and authentication statuses.

## Middleware failover behavior

The control plane returns ordered route candidates. Middleware mode tries the
next candidate when the provider answers `401`, `402`, `403`, `404`, `429`,
`500`, `502`, `503`, `504`, or `520`–`527` (a proxy in front of the provider
could not reach the node behind it), or any `5xx` whose body carries the
provider's out-of-capacity marker. A `404` means that provider does not serve
the model, so another provider may. A `400`, a `422`, or a failed fetch of a
caller-supplied image URL ends the request, because every candidate would
receive the same input.

When no candidate succeeds and some answered with `429` or the capacity marker,
the gateway waits 2000 ms plus up to 2000 ms of random jitter and retries those
candidates once. When a rejection carried a longer `Retry-After` (in seconds),
the gateway waits that long instead, up to ten seconds. It skips this retry
after ten seconds of forwarding. A control plane can have some candidates asked
in a [first pass](control-plane-contract.md#first-pass) before this walk. The
receipt records the route that served the response. Usage reports carry each
attempt to the control plane.

## Error handling

Middleware errors use the envelope of the requesting surface: OpenAI on the
OpenAI paths and Anthropic on `/v1/messages`.

| Condition | Response |
| --- | --- |
| Control plane denies the request | The status and message the control plane chose. |
| Control plane denies with a rate limit | `429` with `X-RateLimit-Limit`, `X-RateLimit-Remaining`, `X-RateLimit-Reset`, and `Retry-After`. |
| Control plane is unavailable or returns an invalid decision | `503 control plane unavailable`. |
| Control plane allows but names no usable route | `404 model_not_found`. |
| Catalog request cannot reach the control plane | `502 control plane unavailable`. |

[Denials](control-plane-contract.md#denials) defines how a consult response maps
to these statuses.

The following errors use the OpenAI envelope on every path, including
`/v1/messages`: E2EE header and decryption errors, `X-Upstream-Verification`,
invalid JSON, and invalid `provider.aci_*` fields.

Every response to an inference request, refusals included, names the
gateway's request id: `request-id` on `/v1/messages`, `x-typesafe-request-id`
on `/v1/systemone`, and `x-request-id` on the other inference paths. It is
the id the gateway logs the request under and is generated by the gateway,
whichever upstream served the request.

A `429` or `503` that answers for an upstream carries that upstream's
`Retry-After` when it gave one as a number of seconds.

A request that fails after it was accepted is answered the same way in both
modes. The message is fixed wording for the condition; the cause is written to
the gateway log with the request id and is not returned.

| Condition | Response |
| --- | --- |
| Upstream verification refused the request | `503 upstream_verification_failed` or `412 session_not_accepted`, with `X-Receipt-Id`. The message and the receipt's `reason` name the cause from the fixed list below. |
| No route serves the model | `404 not_found_error`, with a message naming the model. |
| The request body is malformed, or the route cannot carry the request | `400 invalid_request_error`, with a message that says what is wrong with the request. |
| The upstream did not answer in time | `504 timeout_error`. |
| The upstream could not be reached, broke off, or failed its channel binding | `502`. |
| The gateway itself failed | `500 internal_error` (`api_error` on `/v1/messages`). |

A failed `upstream.verified` event carries one of the reasons below, and a
`503 upstream_verification_failed` on an OpenAI path carries the matching
`error.code`. The receipt is the gateway's signed statement, so the reason is
always one of these sentences. A verifier's own account of the failure, which
may quote what an unverified upstream returned, goes to the gateway log and
the operator's status view.

| `error.code` | Reason | Meaning |
| --- | --- | --- |
| `evidence_unavailable` | `the upstream's attestation evidence could not be obtained` | The evidence could not be fetched or the verifier could not run. Nothing was judged; a later attempt may succeed. |
| `evidence_invalid` | `the upstream's attestation evidence is malformed or incomplete` | The evidence arrived but a required part is missing or unparsable. |
| `quote_invalid` | `the upstream's hardware attestation did not verify` | The hardware quote, or the GPU attestation with it, did not verify. |
| `binding_mismatch` | `the upstream's attestation is not bound to this verification's nonce, keys or model` | The evidence does not commit to the fresh nonce, the channel key, or the requested model. |
| `keyset_expired` | `the upstream's attested keyset has expired` | The upstream's keyset is past its `not_after`. |
| `provenance_not_accepted` | `the upstream's measured workload is not accepted by this gateway's policy` | The measurement, compose hash, or source provenance is not one the operator accepts. |
| `custody_not_verified` | `the upstream's key custody did not verify` | The key custody evidence did not verify. |
| `policy_rejected` | `the upstream's platform state is not accepted by this gateway's policy` | For example an out-of-date TCB or a debug-mode TD. |
| `no_channel_binding` | `no enforceable channel binding` | Verification pinned nothing the gateway can enforce. |
| `no_verifier` | `no upstream verifier configured` | The route has no verifier. |
| `verifier_misconfigured` | `the upstream verifier is not fully configured` | The route's verifier lacks configuration it needs. |
| `unattributed_response` | `upstream withheld an unverified response without a serving instance` | The response could not be attributed to a verified instance. |
| `not_verified` | `the upstream's attestation was not verified` | The verifier did not accept the upstream and named no cause above. |

A refusal receipt records the refusal's own message as the reason: one of the
sentences above prefixed with `upstream verification failed: `, or the
gateway's fixed sentence when no route or pinned session was eligible or no
verifier result was supplied.

The gateway passes actionable upstream client errors through in its own
envelope, maps upstream authentication failures to gateway errors, and maps a
recognized provider capacity-exhaustion response to `429`.

Streaming failures that occur after response headers are sent, including after
an early commit, are represented inside the stream where the protocol permits
it. Receipt or E2EE finalization errors end the body without forcing a TCP
reset. The statuses middleware reports to the control plane for these failures
are listed under [`POST /consult/post`](control-plane-contract.md#post-consultpost).
