# E2EE v3

> **Version:** `3`
> **Status:** draft; not yet served by the reference gateway
> **Audience:** client, relay, and service implementers
> **Conformance language:** MUST, SHOULD, and MAY are used in the RFC 2119 sense

E2EE v3 encrypts the whole HTTP exchange between a client and an attested
inference service. The client seals its request with
[Oblivious HTTP](https://www.rfc-editor.org/rfc/rfc9458) to a post-quantum key
that the service's attestation covers. Only the attested workload can open it,
and only the client can open the reply. Everything a request carries is
sealed: method, host, path, headers, and body. Everything a response carries
is sealed too: status, headers, body, and every event of a stream.

Anyone between the client and the service, whether a network observer or a
relay, can forward the exchange but cannot read it, change it, replay it, cut
it short unnoticed, or answer in the service's name.

Relays are first-class. A relay that only forwards hides the client's IP
address from the service, as in any Oblivious HTTP deployment. A relay can
also serve its own users with its own API key: it sees which model and
endpoint each request uses and bills from the usage the service reports as
the stream runs, without seeing any content.

V3 is standard Oblivious HTTP (RFC 9458) carrying Binary HTTP (RFC 9292), with
chunked Oblivious HTTP for streaming and the gateway at its standard location
(RFC 9540). Standard OHTTP clients, libraries, and relays work with it.

## 1. Overview

The service runs one Oblivious HTTP gateway in front of its whole API. A
client:

1. Gets the v3 key and confirms it through the service's attestation (§2).
2. Encodes an ordinary API request as Binary HTTP, seals it to that key, and
   posts it to `/.well-known/ohttp-gateway` (§3).
3. Opens the sealed response, chunk by chunk as it streams in (§4).

Inside the seal, a request is exactly the request the client would send in
plaintext, with the same endpoints, bodies, and credentials. The API key
travels in one of two places:

| Who holds the API key | Where it goes | Endpoints | What a relay sees |
| --- | --- | --- | --- |
| The client | Inside the sealed request | The whole API | Nothing but ciphertext |
| A relay | On the outer request (§5) | Inference endpoints | Model, endpoint, outcome, and usage |

Requests that need no key, such as fetching the attestation report, carry
none.

Every v3 inference request is served by attested TEE upstreams
([ACI §1.2](aci.md#12-aggregators)), whatever hostname it arrives on.

## 2. Keys

### 2.1 The v3 key

The service lists its v3 key in `workload_keyset.e2ee_public_keys`
([ACI §3.1](aci.md#31-workload-keyset)) and advertises `"3"` in
`service_capabilities.supported_e2ee_versions`
([ACI §4.1](aci.md#41-response)):

```json
{
  "key_id": "<stable-id>",
  "algo": "ohttp-xwing-hkdf-sha256-aes-256-gcm",
  "public_key": "<hex of the OHTTP key configuration>"
}
```

`public_key` is the lowercase-hex encoding of one RFC 9458 §3.1 key
configuration:

| Field | Value |
| --- | --- |
| Key identifier | One byte chosen by the service |
| KEM | `0x647a`, X-Wing (ML-KEM-768 + X25519) |
| Public key | The 1216-byte X-Wing public key |
| Symmetric algorithms | Exactly one pair: KDF `0x0001` (HKDF-SHA256), AEAD `0x0002` (AES-256-GCM) |

This is the only suite. There is nothing to negotiate, so there is nothing to
downgrade.

The service also serves this key configuration at
`GET /.well-known/ohttp-gateway` (RFC 9540 §6), where standard OHTTP clients
look for it, as a one-entry `application/ohttp-keys` list: the configuration
behind a 2-byte length (RFC 9458 §3.2).

All replicas of the service share one v3 key, released by an
attestation-gated KMS to each attested replica under
[ACI §3.3](aci.md#33-key-custody-and-replicas) custody, so any replica can
serve any request.

### 2.2 Confirming the key

A client trusts a v3 key only after a report verified with its own nonce
([ACI §9.1](aci.md#91-verify-the-workload-identity)) lists that exact key
configuration. It then keeps using the key until the keyset's `not_after`.

The report can be fetched in plaintext or through v3 itself. Through v3, the
client takes the key configuration from its SDK or from
`/.well-known/ohttp-gateway` (through its relay, if it uses one), seals
`GET /v1/aci/attestation?nonce=<nonce>` to it with no credential, and accepts
the key only if the returned report verifies with that nonce and lists the key
it sealed to. A key held by anyone other than the
attested workload cannot pass this check: the only report that lists a key is
one produced by the workload that holds it. Until the key is confirmed, the
client sends no credential and no prompt.

Fetching the report through v3 keeps a client behind a relay from ever
revealing its IP address to the service. When the service answers with an
`ohttp-key` problem (§4.2), the client fetches the key configuration again and
confirms it the same way.

## 3. Requests

### 3.1 Outer request

```http
POST /.well-known/ohttp-gateway HTTP/1.1
Host: api.example.com
Content-Type: message/ohttp-chunked-req
Incremental: ?1

<chunked encapsulated request>
```

The service accepts both Oblivious HTTP forms:

| Request media type | Format | Response |
| --- | --- | --- |
| `message/ohttp-chunked-req` | [Chunked Oblivious HTTP](https://datatracker.ietf.org/doc/draft-ietf-ohai-chunked-ohttp/) §4 and §6.1 | `message/ohttp-chunked-res`, streamed as it is produced |
| `message/ohttp-req` | RFC 9458 §4.3 | `message/ohttp-res`, sent once complete |

Clients use the chunked form; it serves buffered and streamed endpoints alike.
The non-chunked form lets relays that only forward, and only support it, carry
v3 traffic: every request with its own credential or none works through it,
and a streamed response arrives in one piece once complete. A relay that holds
the API key uses the chunked form (§5).

### 3.2 Sealed request

The sealed content is a Binary HTTP request (RFC 9292, known- or
indeterminate-length), formed exactly as the plaintext request would be:

| Part | Rule |
| --- | --- |
| Method, path, query | Those of the API request |
| Scheme | `https` |
| Authority | The API hostname the client verified. The service refuses any authority that is not one of its own hostnames. |
| `Date` | Required. The client's current time (RFC 9110 format). The service accepts it within 300 seconds of its own clock (§6); a missing or unreadable `Date` gets the `date` problem (§4.2). |
| `Authorization` | The endpoint's usual credential when the client holds the API key. Absent when a relay holds it (§5) or the endpoint needs none. |
| Other headers and body | Those of the API request |

The service ignores connection-specific fields, `Content-Length`, and trailer
fields in the sealed request. It refuses a sealed request that targets
`/.well-known/ohttp-gateway` itself, or that carries headers of an earlier
E2EE version (`X-E2EE-*` or `X-Signing-Algo`).

### 3.3 What the gateway serves

The gateway opens the request and serves it through the service's API, exactly
as if it had arrived in plaintext: same endpoints, same credentials, same
streaming and usage. Inference, model listing, attestation, attested sessions,
and receipts all work through v3, and so does any endpoint the API adds later.

When a relay holds the API key, the request reaches only these inference
endpoints, as a `POST` to exactly one of these paths with no query string:

| Path | Request body |
| --- | --- |
| `/v1/chat/completions` | JSON |
| `/v1/completions` | JSON |
| `/v1/responses` | JSON |
| `/v1/messages` | JSON |
| `/v1/systemone` | JSON |
| `/v1/embeddings` | JSON |
| `/v1/rerank` | JSON |
| `/v1/images/generations` | JSON |
| `/v1/images/edits` | multipart |
| `/v1/audio/speech` | JSON |
| `/v1/audio/transcriptions` | multipart |

The relay's key buys inference for its users; it does not open the relay's
account to them.

## 4. Responses

A response to an encapsulated request is `200` with the response media type
of §3.1. A chunked response also carries `Incremental: ?1`, which tells relays
and proxies to pass each chunk on as it arrives. §5 describes the form a relay
that holds the API key receives. The body is an encapsulated response whose
reply key derives from the request's HPKE context and a fresh response nonce.

The sealed content is the Binary HTTP response the API produced: the real
status, the response headers (including `X-Receipt-Id` and `x-request-id`),
and the body. In the chunked form, the last chunk is the authenticated final
chunk, and a response ends only there.

### 4.1 Buffered and streamed exchanges

Whether a response is buffered or streamed is decided inside the seal, exactly
as in plaintext: by the request's `stream` member, or by the endpoint when it
has no streaming form, such as embeddings, rerank, and images.

The service acts on a request only after the whole request has arrived and
authenticated. A client may send a large body, such as a multipart upload, in
several chunks of up to 16 KiB.

- **Streamed.** Each server-sent event is sealed and sent as soon as the
  endpoint produces it. The final chunk follows the stream's last event.
  Clients parse the Binary HTTP stream, not chunk boundaries.
- **Buffered.** The service sends the response once the endpoint has produced
  all of it, ending with the final chunk. The client reads the complete
  response, then parses the body as the endpoint's JSON or binary result.

The response nonce leaves the service as soon as the request opens, so relays
and proxies see the first response bytes at once.

### 4.2 Error responses

Errors after the request opens are sealed responses with the endpoint's usual
error shape ([ACI §10](aci.md#10-errors)). The client sees the service's real
error. Nobody else does.

Requests that do not open, and a stale `Date`, are reported with the standard
RFC 9458 problem types:

| Problem | Response |
| --- | --- |
| The key identifier or suite is not the current v3 key | Plain `400`, `application/problem+json`, type `https://iana.org/assignments/http-problem-types#ohttp-key` |
| Any other request that does not open | Plain `400` with no detail |
| The sealed `Date` is outside the window | Sealed `400`, `application/problem+json`, type `https://iana.org/assignments/http-problem-types#date`, with the service's `Date` header |

## 5. Relays that hold the API key

A relay can do more than forward bytes: it can serve its own users and pay for
their requests with its own API key. V3 lets it do that while its users'
content stays sealed end to end. In this section, "relay" means a relay that
holds the API key; a relay that only forwards needs nothing from this
section.

### 5.1 Forwarding

The user's client seals an inference request (§3.3) without an
`Authorization` field, in the chunked form. The service rejects an outer
`Authorization` on a `message/ohttp-req` request. The relay forwards the body
unchanged and adds three outer headers:

```http
POST /.well-known/ohttp-gateway HTTP/1.1
Host: api.example.com
Content-Type: message/ohttp-chunked-req
Incremental: ?1
Authorization: Bearer <relay api key>
X-E2EE-Model: <model>
X-E2EE-Path: /v1/chat/completions
```

The user's client sends `X-E2EE-Model` and `X-E2EE-Path` to the relay
alongside the sealed body, so the relay knows what it is forwarding before it
forwards it. The service opens the request and compares both labels with the
sealed request: the path with the sealed path, byte for byte, and the model
with the decoded string value of the `model` field the endpoint routes and
bills on (the JSON member or the multipart form field). Any difference, or a
sealed request without a `model`, rejects the request before it reaches a
model. The relay can therefore rely on the labels for its own
policy: which models and endpoints its users may call, and what each costs.

A request carries at most one credential. The service rejects a request that
has both an outer `Authorization` and a sealed one, and an outer
`Authorization` without both labels. A request refused before it opens gets
the plain response of §4.2; everything after uses the stream of §5.2.

### 5.2 Response stream

The service answers the relay with `Content-Type: text/event-stream`, for
buffered and streamed endpoints alike. Each event is one JSON object:

```text
data: {"chunk":"<base64>","status":200,"request_id":"<id>","usage":{...}}

data: {"chunk":"<base64>","usage":{...}}

data: {"chunk":"<base64>","usage":{...},"final":true}
```

| Member | Event | Meaning |
| --- | --- | --- |
| `chunk` | every | Base64 of the next bytes of the chunked encapsulated response. The first event's chunk begins with the response nonce. Each event carries one sealed chunk with its length prefix. |
| `status` | first | The sealed response's HTTP status. |
| `request_id` | first | The service's request id, for reconciliation and support. |
| `usage` | once known | The latest cumulative usage the service has for the request, updated as the upstream reports it: what the service bills if the exchange ends at this event. It is the endpoint's own `usage` object (Chat Completions, Responses, or Messages format). |
| `error` | when the request fails | `{"type": ..., "code": ...}` from the service's error classification. The message stays sealed. |
| `final` | last | `true` on the event that carries the final chunk. |

For a buffered response, the events arrive together once the response is
complete: the first carries the status, and the last carries the request's
total usage. While a long buffered request runs, such as an image generation,
the service sends an SSE comment line (`: keep-alive`) every 15 seconds so
that idle timeouts do not close the connection. Relays and clients ignore
comment lines.

The decoded `chunk` values, concatenated in order, are exactly the
`message/ohttp-chunked-res` body of §4. The relay passes the events to its
user unchanged, and the user's client reads the chunks from them; or it
concatenates the chunks and serves its user a standard chunked OHTTP
response.

The relay reads `status`, `error`, and `usage` to bill, alert, and cut off
streams in real time. It receives them over TLS from the attested service; it
verifies the service's report and pins its TLS key as any ACI client does
([ACI §9.1](aci.md#91-verify-the-workload-identity), check 6). The user's
client receives the same status and usage inside the sealed response.

## 6. Replay protection

The sealed `Date` must be within 300 seconds of the service's clock, so a
captured request expires within minutes. Within that window, every sealed
request is accepted once: the service records its HPKE encapsulated key
(`enc`) until its `Date` leaves the window, in a record shared by all replicas,
and refuses a repeat. A replayed request never reaches the API. (The reference
gateway keeps this record in its control plane.)

## 7. Client behaviour

A conformant client:

- confirms the v3 key through attestation before it sends any credential or
  prompt (§2.2);
- seals every request with a fresh HPKE context, and never sends the same
  encapsulated request twice;
- on a sealed `date` problem, re-seals the request once with the response's
  `Date`, using a fresh HPKE context;
- accepts a response only when it authenticates in full: in the chunked
  form, up to its final chunk. A stream that ends without it has failed, and
  the client does not act on any part of it, such as a tool call;
- never falls back to an older E2EE version or to plaintext after any error;
- behind a relay that holds the API key, sets a private random `cache_salt`
  in the sealed body, so its prompt cache is its own
  ([prefix-cache isolation](../docs/prefix-cache-isolation.md)).

## 8. Receipts

V3 inference requests get [ACI receipts](aci.md#7-inference-receipts) like
any other inference request:

- `request.received.body_hash` covers the encapsulated request bytes, as
  received.
- `response.returned.body_hash` covers the encapsulated response bytes, the
  `message/ohttp-chunked-res` or `message/ohttp-res` body. For a relay that
  holds the API key, that is the concatenation of the decoded `chunk` values.
- `model` is the sealed request's model.
- `X-Receipt-Id` travels inside the sealed response, so the receipt id reaches
  only the client. A client that holds its own API key fetches the receipt
  through v3 as well. Behind a relay, the receipt belongs to the relay's API
  key: a client that wants it gives the receipt id to the relay, which fetches
  it.

## 9. Security properties

Against any party between the client and the attested service, including a
relay:

- **Confidentiality.** The request and response are readable only by the
  client and the attested workload. A relay that holds the API key also sees
  the labels, status, error class, and usage of §5.
- **Integrity.** Any change to the request or the response fails
  authentication, and a label that differs from the sealed request is
  rejected. Chunks cannot be reordered, dropped, or added.
- **Authenticity.** Only the workload that holds the attested key can produce
  a response the client accepts; the reply key derives from the client's own
  request.
- **Completeness.** A response that is cut short has no authenticated final
  chunk, or fails authentication as a whole, and the client rejects it.
- **No replay.** Each request runs at most once (§6).
- **No downgrade.** One suite, no negotiation, and no fallback.
- **Post-quantum.** X-Wing combines ML-KEM-768 with X25519, so recorded
  traffic stays sealed against a future quantum computer.
- **IP privacy.** A client that reaches the service only through a relay
  never reveals its IP address to the service, and the relay never learns
  what the client asked.
- **TEE-only.** Every v3 inference request is served by attested TEE
  upstreams.

**Scope.** The v3 key is long-lived, as the v2 keys are, so a party that later
obtained it could open traffic it had recorded. Message sizes and timing are
visible on the wire, as with any HTTPS API.

## 10. Errors

V3 adds these sealed error types to [ACI §10](aci.md#10-errors), in its
error shape:

| Type | Status | Meaning |
| --- | --- | --- |
| `e2ee_invalid_request` | 400 | The sealed message is not a valid Binary HTTP request under §3.2. |
| `e2ee_replay_detected` | 400 | The request was already accepted (§6). |
| `e2ee_credential_conflict` | 400 | The request carries both an outer and a sealed credential, or an outer credential without both labels (§5.1). |
| `e2ee_label_mismatch` | 400 | `X-E2EE-Model` or `X-E2EE-Path` differs from the sealed request (§5.1). |
| `e2ee_endpoint_not_allowed` | 403 | A relay's API key was used for a path other than an inference endpoint (§3.3). |

The two RFC 9458 problem types of §4.2 cover a wrong key and a stale `Date`.

## 11. Protocol constants

| Item | Value |
| --- | --- |
| Version | `3` |
| Gateway | `POST /.well-known/ohttp-gateway` (requests), `GET /.well-known/ohttp-gateway` (key configuration) |
| Keyset `algo` | `ohttp-xwing-hkdf-sha256-aes-256-gcm` |
| KEM | `0x647a` (X-Wing) |
| KDF | `0x0001` (HKDF-SHA256) |
| AEAD | `0x0002` (AES-256-GCM) |
| Request media types | `message/ohttp-chunked-req`, `message/ohttp-req` |
| Response media types | `message/ohttp-chunked-res`, `message/ohttp-res`, or `text/event-stream` for a relay holding the API key |
| Relay headers | `X-E2EE-Model`, `X-E2EE-Path` |
| `Date` window | 300 seconds |

## 12. Earlier versions

V3 replaces the earlier E2EE protocols. [E2EE v2 and v2.1](e2ee-v2.md) remain
supported through at least February 10, 2027. The pre-ACI legacy scheme
selected with `X-Signing-Algo` will be retired after v3 ships; its end date is
announced separately.

## 13. References

- [RFC 9458](https://www.rfc-editor.org/rfc/rfc9458): Oblivious HTTP.
- [draft-ietf-ohai-chunked-ohttp-08](https://datatracker.ietf.org/doc/html/draft-ietf-ohai-chunked-ohttp-08):
  Chunked Oblivious HTTP Messages.
- [RFC 9540](https://www.rfc-editor.org/rfc/rfc9540): Discovery of Oblivious
  Services via Service Binding Records (`/.well-known/ohttp-gateway`).
- [RFC 9292](https://www.rfc-editor.org/rfc/rfc9292): Binary Representation of
  HTTP Messages.
- [RFC 9180](https://www.rfc-editor.org/rfc/rfc9180): Hybrid Public Key
  Encryption.
- [draft-connolly-cfrg-xwing-kem-11](https://datatracker.ietf.org/doc/html/draft-connolly-cfrg-xwing-kem-11):
  X-Wing, the hybrid KEM.
- [draft-ietf-hpke-pq-05](https://datatracker.ietf.org/doc/html/draft-ietf-hpke-pq-05):
  post-quantum and hybrid KEMs for HPKE (MLKEM768-X25519, KEM `0x647a`).
- [RFC 9110](https://www.rfc-editor.org/rfc/rfc9110): HTTP Semantics (`Date`).
- [draft-ietf-httpbis-incremental-04](https://datatracker.ietf.org/doc/html/draft-ietf-httpbis-incremental-04):
  Incremental Forwarding of HTTP Messages (`Incremental`).
