# OHTTP E2EE: Oblivious HTTP for attested inference

> **Version:** E2EE `3`
> **Status:** draft; served by the reference gateway
> **Audience:** client, relay, and service implementers
> **Conformance language:** MUST, SHOULD, and MAY are used in the RFC 2119 sense

An ACI service runs a standard
[Oblivious HTTP](https://www.rfc-editor.org/rfc/rfc9458) (OHTTP) gateway at
`/.well-known/ohttp-gateway`, in front of its whole API. Requests use Binary
HTTP (RFC 9292), streaming uses chunked OHTTP, and the key is post-quantum
(X-Wing, MLKEM768-X25519). What this profile adds to plain OHTTP is
attestation: the client confirms that the gateway's key belongs to the
attested workload before it trusts it, so the code that decrypts requests is
known. Standard OHTTP clients, libraries, and relays work with it.

The client seals the whole HTTP exchange. Everything a request carries is
sealed: method, host, path, headers, and body. Everything a response carries
is sealed too: status, headers, body, and every event of a stream. Only the
attested workload can open the request, and only the client can open the
reply.

Anyone between the client and the service, whether a network observer or a
relay, can forward the exchange but cannot read it, change it, replay it, cut
it short unnoticed, or answer in the service's name.

Relays are first-class. A relay that only forwards hides the client's IP
address from the service, as in any OHTTP deployment. A relay can also serve
its own users with its own API key: it sees which model and endpoint each
request uses and bills from the usage the service reports as the stream runs,
without seeing any content.

In ACI, OHTTP E2EE is E2EE version `3`, the successor to
[E2EE v2](e2ee-v2.md).

## 1. Overview

```text
            sealed request                       sealed request
 client  ───────────────────▶  relay  ───────────────────────────▶  OHTTP gateway ─▶ API
         ◀───────────────────  (optional) ◀──────────────────────   (inside the attested workload)
            sealed response                      sealed response
```

A client:

1. Gets the key and confirms it through the service's attestation (§2).
2. Writes an ordinary API request as Binary HTTP, seals it to the key, and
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

Every inference request through the gateway is served by attested TEE
upstreams ([ACI §1.2](aci.md#12-aggregators)), whatever hostname it arrives
on.

This document says "sealed" for what RFC 9458 calls "encapsulated": encrypted
to the gateway's key, or, for a response, to the key derived from the
request.

## 2. Keys

### 2.1 The gateway key

The service lists its gateway key in `workload_keyset.e2ee_public_keys`
([ACI §3.1](aci.md#31-workload-keyset)) and advertises `"3"` in
`service_capabilities.supported_e2ee_versions`
([ACI §4.1](aci.md#41-response)):

```json
{
  "key_id": "<stable-id>",
  "algo": "ohttp-mlkem768-x25519-hkdf-sha256-aes-256-gcm",
  "public_key": "<hex of the OHTTP key configuration>"
}
```

`public_key` is the lowercase-hex encoding of one RFC 9458 §3.1 key
configuration:

| Field | Value |
| --- | --- |
| OHTTP key identifier | The first byte of the SHA-256 hash of the public key, so a new key almost always gets a new identifier. It is separate from the keyset entry's `key_id`. |
| KEM | `0x647a`, MLKEM768-X25519 (X-Wing: ML-KEM-768 + X25519) |
| Public key | The 1216-byte X-Wing public key |
| Symmetric algorithms | Exactly one pair: KDF `0x0001` (HKDF-SHA256), AEAD `0x0002` (AES-256-GCM) |

This is the only suite. There is nothing to negotiate, so there is nothing to
downgrade.

The service also serves its key configurations where standard OHTTP clients
look for them: `GET /.well-known/ohttp-gateway` (RFC 9540 §6) returns an
`application/ohttp-keys` list, in which each configuration sits behind a
2-byte length (RFC 9458 §3.2).

The keyset normally lists one gateway key. While the service changes keys, it
lists both the current and the next, and accepts both. It picks a next key
whose OHTTP key identifier differs from the current key's. A client seals to
any gateway key the keyset lists. Announcing the next key before the switch
lets clients move to it without failed requests.

All replicas of the service share one gateway key, released by an
attestation-gated KMS to each attested replica under
[ACI §3.3](aci.md#33-key-custody-and-replicas) custody, so any replica can
serve any request.

### 2.2 Confirming the key

A client trusts a gateway key only after an attestation report verified with
its own nonce ([ACI §9.1](aci.md#91-verify-the-workload-identity)) lists that
exact key configuration. It then uses the key until the keyset's `not_after`.

The client can fetch the report in plaintext, or through the gateway itself,
which keeps a client behind a relay from ever revealing its IP address to the
service:

1. Take the key configuration from the SDK, or from
   `/.well-known/ohttp-gateway` through the relay.
2. Seal `GET /v1/aci/attestation?nonce=<nonce>` to that key, with no
   credential, and send it.
3. Verify the report against the nonce.
4. Accept the key only if the report lists the key the request was sealed to.

A key held by anyone other than the attested workload cannot pass step 4: the
only report that lists a key is one produced by the workload that holds it.
Until the key is confirmed, the client sends no credential and no prompt.

A client that gets an `ohttp-key` problem (§4.3) fetches the key
configuration again and confirms it the same way for its later requests. It
does not resend the request (§7).

## 3. Requests

### 3.1 Outer request

```http
POST /.well-known/ohttp-gateway HTTP/1.1
Host: api.example.com
Content-Type: message/ohttp-chunked-req
Incremental: ?1

<sealed request>
```

The gateway accepts both OHTTP forms:

| Request media type | Format | Response |
| --- | --- | --- |
| `message/ohttp-chunked-req` | [Chunked OHTTP](https://datatracker.ietf.org/doc/html/draft-ietf-ohai-chunked-ohttp-08) §4 and §6.1 | `message/ohttp-chunked-res`, streamed as it is produced |
| `message/ohttp-req` | RFC 9458 §4.3 | `message/ohttp-res`, sent once complete |

Clients use the chunked form, which serves buffered and streamed endpoints
alike. The non-chunked form is for relays that support nothing else: any
request that carries its own credential, or none, works through it, and a
streamed response arrives in one piece once complete.

### 3.2 Sealed request

The sealed content is a Binary HTTP request (RFC 9292, known- or
indeterminate-length), formed exactly as the plaintext request would be:

| Part | Rule |
| --- | --- |
| Method, path, query | Those of the API request |
| Scheme | `https` |
| Authority | The API hostname the client verified. The gateway refuses an authority other than the hostname the request was sent to. |
| `Date` | Required. The client's current time (RFC 9110 format), accepted within 300 seconds of the service's clock (§6). A missing or unreadable `Date` gets the `date` problem (§4.3). |
| `Authorization` | The endpoint's usual credential when the client holds the API key. Absent when a relay holds it (§5) or the endpoint needs none. |
| Other headers and body | Those of the API request |

The gateway ignores connection-specific fields, `Content-Length`, and trailer
fields in the sealed request. It refuses a sealed request that targets
`/.well-known/ohttp-gateway` itself, or that carries headers of an earlier
E2EE version (`X-E2EE-*`, `X-Client-Pub-Key`, `X-Model-Pub-Key`, or
`X-Signing-Algo`).

### 3.3 What the gateway serves

The gateway decrypts the request and serves it through the service's API,
exactly as if it had arrived in plaintext: same endpoints, same credentials,
same streaming and usage. Inference, model listing, attestation, attested
sessions, and receipts all work through it, and so does any endpoint the API
adds later.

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

The gateway answers a sealed request with `200` and the response media type
of §3.1. A chunked response also carries `Incremental: ?1`, which tells relays
and proxies to pass each chunk on as it arrives. A relay that holds the API
key receives the form described in §5.2 instead.

The sealed content is the Binary HTTP response the API produced: the real
status, the response headers, and the body. The headers include
`X-Receipt-Id` and the request id: `x-request-id`, or `request-id` on
`/v1/messages` and `x-typesafe-request-id` on `/v1/systemone`. A sealed
refusal the gateway makes before the API sees the request uses `x-request-id`.

The response is sealed to a key derived from the request and a fresh response
nonce, so only the client that sent the request can open it.

Because that key derives only from the request's HPKE context, a client can
hand the secret it exported from that context, together with the request's
`enc`, to another process, which can then open the same sealed response: for
example, a browser taking over a stream a server started, or a client that
restarts mid-stream. This needs nothing from the gateway. Whoever holds that
secret can also write responses the client would accept, so the client gives
it only to a process it trusts as much as itself.

### 4.1 Buffered and streamed exchanges

Whether a response is buffered or streamed is decided inside the seal, exactly
as in plaintext: by the request's `stream` member, or by the endpoint when it
has no streaming form, such as embeddings, rerank, and images.

The gateway acts on a request only after the whole request has arrived and
decrypted. A client may send a large body, such as a multipart upload, in
several chunks of up to 16 KiB.

- **Streamed.** Each server-sent event is sealed and sent as soon as the
  endpoint produces it. The final chunk follows the stream's last event.
  Clients parse the Binary HTTP stream, not chunk boundaries.
- **Buffered.** The gateway sends the response once the endpoint has produced
  all of it, ending with the final chunk. The client reads the complete
  response, then parses the body as the endpoint's JSON or binary result.

In the chunked form, the last chunk is the authenticated final chunk, and a
response ends only there. The response nonce leaves the gateway as soon as
the request decrypts, so relays and proxies see the first response bytes at
once.

### 4.2 Errors from the API

Errors after the request decrypts are sealed responses with the endpoint's
usual error shape ([ACI §10](aci.md#10-errors)). The client sees the
service's real error. Nobody else does.

### 4.3 Requests that do not decrypt

The gateway answers these without serving the request. The two problem types
are the standard RFC 9458 ones.

| Problem | Response |
| --- | --- |
| The content type is not one of the two request media types (§3.1) | Plain `415` |
| The request is `message/ohttp-req` and has an outer `Authorization` (§5.1) | Plain `400` with no detail |
| The sealed request is larger than the largest body any endpoint accepts, plus sealing overhead | Plain `413` |
| The body is shorter than the 7-byte OHTTP request header | Plain `400` with no detail |
| The request does not decrypt under any gateway key the service accepts | Plain `400`, `application/problem+json`, type `https://iana.org/assignments/http-problem-types#ohttp-key` |
| The sealed `Date` is outside the window | Sealed `400`, `application/problem+json`, type `https://iana.org/assignments/http-problem-types#date`, with the service's `Date` header |

## 5. Relays that hold the API key

A relay can do more than forward bytes: it can serve its own users and pay for
their requests with its own API key, while its users' content stays sealed end
to end. In this section, "relay" means a relay that holds the API key; a relay
that only forwards needs nothing from this section.

A relay serves `/.well-known/ohttp-gateway` on its own origin, as the gateway
does: `GET` returns the key configuration and `POST` takes requests.

### 5.1 Forwarding

The user's client seals an inference request (§3.3) without an
`Authorization` field, in the chunked form, and sends it to the relay together
with its model and path. The relay forwards the sealed body unchanged and adds
its own key and two relay headers, `E2EE-Model` and `E2EE-Path`:

```http
POST /.well-known/ohttp-gateway HTTP/1.1
Host: api.example.com
Content-Type: message/ohttp-chunked-req
Incremental: ?1
Authorization: Bearer <relay api key>
E2EE-Model: <model>
E2EE-Path: /v1/chat/completions
```

The gateway decrypts the request and checks that the relay headers match
what is sealed inside, before anything reaches a model:

- `E2EE-Path` must equal the sealed path, byte for byte.
- `E2EE-Model` must equal the sealed `model`: the field the endpoint routes
  and bills on (a JSON member, or a multipart form field), compared after
  decoding. A sealed request without a `model` is refused.

If either header differs, the gateway refuses the request. So the relay can
trust the model and endpoint it sees, and decide from them which models and
endpoints its users may call and what each costs.

The gateway makes these checks after the `Date` check and after the replica
enters the request in its own record (§6). A relay therefore cannot retry a
refused request on the same replica with different headers.

Each request is paid for by one key: either the user's key, sealed inside, or
the relay's key, in the outer `Authorization`. The gateway refuses a request
that carries both keys, and a request with the relay's key but without both
relay headers. Relay headers on a request without an outer `Authorization`
are ignored, and the request is handled like any other sealed request.

The relay must send the chunked form. A request with the relay's key in the
non-chunked form (`message/ohttp-req`) gets a plain `400`. Like every refusal
the gateway makes before it can decrypt a request, it is a plain response
(§4.3). Once the gateway has decrypted a relay's request, it answers with the
event stream of §5.2, refusals included.

The relay adds its key only to inference requests. Other requests, such as
fetching the attestation report (§2.2), it forwards as they are.

### 5.2 Response stream

The gateway answers the relay with `Content-Type: text/event-stream`, for
buffered and streamed endpoints alike. Each event is one JSON object:

```text
data: {"chunk":"<base64>","status":200,"request_id":"<id>","usage":{...}}

data: {"chunk":"<base64>","usage":{...}}

data: {"chunk":"<base64>","usage":{...},"final":true}
```

| Member | Event | Meaning |
| --- | --- | --- |
| `chunk` | every | Base64 of the next bytes of the sealed chunked response. The first event's chunk begins with the response nonce. Each event carries one sealed chunk with its length prefix. |
| `status` | first | The sealed response's HTTP status. |
| `request_id` | first | The request id the sealed response carries (§4), for reconciliation and support. |
| `usage` | once known | The usage the client receives: the endpoint's own cumulative `usage` object (Chat Completions, Responses, or Messages format), as the response last reported it. Its token counts are the ones the service bills, and it carries `cost` when the request is priced. An endpoint whose response carries no usage gives the usage the service counts for the request: for speech, the input's characters. |
| `error` | when the request fails | `{"type": ..., "code": ...}` from the service's error classification. The message stays sealed. An error response (status 400 or above) always gives one. A failure inside a `200`, such as a stream that breaks or a Responses `status: "failed"`, gives one only on a gateway with a control plane. |
| `final` | last | `true` on the event that carries the final chunk. A stream that ends without it has failed. |

For a buffered response, the events arrive together once the response is
complete: the first carries the status, and the last carries the request's
total usage. Whenever the stream has been silent for 15 seconds, including
before its first event, the gateway sends an SSE comment line
(`: keep-alive`) so that idle timeouts do not close the connection. Relays
and clients ignore comment lines.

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
request is served only once. For each request that decrypts with its `Date`
in the window, the gateway remembers the request's `enc` (the HPKE value at the
start of every sealed request) until that `Date` leaves the window, and refuses
any later request with the same `enc`.

All replicas share this record; the reference gateway keeps it in its control
plane, and each replica also keeps its own. A replica enters the request in
its own record right after the `Date` check, and in the shared record before
the request has any effect: an inference request at the step that decides
whether to admit it to a model, any other request right after the `Date`
check. A replica that cannot reach the shared record refuses the request with
a sealed `503`. A replayed request never runs.

The `enc` is a reliable way to recognise a request: with X-Wing, a sealed
request opens only with its own `enc`, so changing the `enc` makes the request
fail instead of making it look new.

## 7. Client behaviour

A conformant client:

- confirms the gateway key through attestation before it sends any credential
  or prompt (§2.2);
- seals every request with a fresh HPKE context, and never sends the same
  sealed request twice;
- on a sealed `date` problem (§4.3), checks whether its own clock is wrong.
  Its clock here is the request's `Date` plus the time since it was sent,
  on a clock that never jumps:
  - If the `Date` inside the sealed response is more than 301 seconds ahead
    of the client's clock (the 300-second window plus one second for
    rounding), the client's clock is behind. Its first request was already
    too old when sent and can never run, so the client re-seals the request
    once with that `Date` and a fresh HPKE context.
  - Otherwise the first request may have run, or may still run. The client
    treats the exchange as failed and does not resend it: resending would let
    someone on the path who held back the first request make it run twice;
- on an `ohttp-key` problem (§4.3), treats the exchange as failed and never
  resends it. The problem is not sealed, so anyone on the path can fake it:
  they can let a request run just before a key change, hold back the answer,
  and fake the problem after the change, and a resend would run it twice;
- accepts a response only when it authenticates in full, which in the chunked
  form means up to its final chunk. A stream that ends without it has failed,
  and the client does not act on any part of it, such as a tool call;
- never falls back to an older E2EE version or to plaintext after any error;
- behind a relay that holds the API key, sets a private random `cache_salt`
  in the sealed body, so its prompt cache is its own
  ([prefix-cache isolation](../docs/prefix-cache-isolation.md)).

## 8. Receipts

Inference requests through the gateway get
[ACI receipts](aci.md#7-inference-receipts) like any other inference request:

- `request.received.body_hash` and `response.returned.body_hash` cover the
  request and response bodies inside the seal: the bodies the API processed
  and produced, the same bytes a plaintext request would hash.
- `model` is the sealed request's model.
- `X-Receipt-Id` travels inside the sealed response, so the receipt id reaches
  only the client. A client that holds its own API key fetches the receipt
  through the gateway as well. Behind a relay, the receipt belongs to the
  relay's API key: a client that wants it gives the receipt id to the relay,
  which fetches it.

## 9. Security properties

Against any party between the client and the attested service, including a
relay:

- **Confidentiality.** The request and response are readable only by the
  client and the attested workload. A relay that holds the API key also sees
  the relay headers, status, error class, and usage of §5.
- **Integrity.** Any change to the request or the response fails
  authentication, and a relay header that differs from the sealed request
  is rejected. Chunks cannot be reordered, dropped, or added.
- **Authenticity.** Only the attested workload, or a process the client gave
  its response secret to (§4), can produce a response the client accepts. The
  reply key comes from the client's own request.
- **Completeness.** A response that is cut short has no authenticated final
  chunk, or fails authentication as a whole, and the client rejects it.
- **No replay.** Each request runs at most once (§6, §7).
- **No downgrade.** One suite, no negotiation, and no fallback.
- **Post-quantum.** MLKEM768-X25519 (X-Wing) combines ML-KEM-768 with
  X25519, so recorded traffic stays sealed against a future quantum computer.
- **IP privacy.** A client that reaches the service only through a relay
  never reveals its IP address to the service.
- **TEE-only.** Every inference request through the gateway is served by
  attested TEE upstreams.

**Scope.** The gateway key is long-lived, as the v2 keys are, so a party that
later obtained it could open traffic it had recorded. Message sizes and
timing are visible on the wire, as with any HTTPS API.

## 10. Errors

The gateway adds these sealed error types to [ACI §10](aci.md#10-errors), in
its error shape:

| Type | Status | Meaning |
| --- | --- | --- |
| `e2ee_invalid_request` | 400 | The sealed message is not a valid Binary HTTP request under §3.2. |
| `e2ee_replay_detected` | 400 | The request was already accepted (§6). |
| `e2ee_credential_conflict` | 400 | The request carries both an outer and a sealed credential, or an outer credential without both relay headers (§5.1). |
| `e2ee_relay_header_mismatch` | 400 | `E2EE-Model` or `E2EE-Path` differs from the sealed request (§5.1). |
| `e2ee_endpoint_not_allowed` | 403 | A relay's API key was used for a path other than an inference endpoint (§3.3). |

The two RFC 9458 problem types of §4.3 cover a wrong key and a stale `Date`.

## 11. Protocol constants

| Item | Value |
| --- | --- |
| E2EE version | `3` |
| Gateway | `POST /.well-known/ohttp-gateway` (requests), `GET /.well-known/ohttp-gateway` (key configuration) |
| Keyset `algo` | `ohttp-mlkem768-x25519-hkdf-sha256-aes-256-gcm` |
| KEM | `0x647a` (MLKEM768-X25519, X-Wing) |
| KDF | `0x0001` (HKDF-SHA256) |
| AEAD | `0x0002` (AES-256-GCM) |
| Request media types | `message/ohttp-chunked-req`, `message/ohttp-req` |
| Response media types | `message/ohttp-chunked-res`, `message/ohttp-res`, or `text/event-stream` for a relay holding the API key |
| Relay headers | `E2EE-Model`, `E2EE-Path` |
| `Date` window | 300 seconds |

## 12. Earlier versions

This protocol replaces the earlier E2EE protocols.
[E2EE v2 and v2.1](e2ee-v2.md) remain supported through at least
February 10, 2027. The pre-ACI legacy scheme selected with `X-Signing-Algo`
will be retired after E2EE v3 ships; its end date is announced separately.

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
