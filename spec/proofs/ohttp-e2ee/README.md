# OHTTP E2EE: symbolic model and proofs

A [Tamarin](https://tamarin-prover.com) model of [OHTTP E2EE](../../ohttp-e2ee.md)
(E2EE version 3) and of the parts of [ACI](../../aci.md) it builds on: the
workload keyset (ACI §3.1), the attestation binding (§3.2) and the client's
identity checks (§9.1). The model is written from the two specs alone. Every
rule and lemma in [`ohttp-e2ee.spthy`](ohttp-e2ee.spthy) cites the section it
stands for: "OE §x" for the OHTTP E2EE spec, "ACI §x" for ACI.

One pending change to OE §6 is part of the spec this model follows: "The
reference gateway keeps the shared record in its control plane, and each
replica also keeps its own."

## Running it

Tamarin 1.12.0 with Maude 3.5.1, from nixpkgs. Prove one lemma per run, one
run at a time:

```sh
cd spec/proofs/ohttp-e2ee
nix shell nixpkgs#tamarin-prover -c tamarin-prover --prove=key_confirmation ohttp-e2ee.spthy
```

Each lemma names its own proof strategy (`[heuristic={...}]`, see
[Proof strategy](#proof-strategy)), so no other flag is needed. The times and
memory in the results table come from runs capped at 12 GB:

```sh
systemd-run --user --scope -q -p MemoryMax=12G -p MemorySwapMax=0 \
  timeout 900 nix shell nixpkgs#tamarin-prover -c tamarin-prover \
  --prove=key_confirmation ohttp-e2ee.spthy
```

Some proofs need 9 to 11 GB. Running several at once on one machine will run
out of memory.

## Results

Tamarin 1.12.0, Maude 3.5.1. "Verified" means proved for all traces;
"trace found" means Tamarin built the trace an exists-trace lemma asks for.
Memory is the peak resident size of the prover and Maude together.

| Spec claim | Lemma | Result |
| --- | --- | --- |
| OE §2.2, §7 bullet 1, ACI §3.2, §9.1: key confirmation, including a report fetched through the gateway with an unconfirmed key | `key_confirmation` | verified, 22 s, 0.8 GB, 139 steps |
|  | `quote_after_nonce` | verified, 10 s, 0.6 GB, 12 steps |
|  | `secrets_only_to_confirmed_workload_keys` | verified, 15 s, 0.8 GB, 66 steps |
| OE §2.2: an adversary holding the unconfirmed key can answer the report fetch, but the key is never confirmed | `exec_adversary_answers_unconfirmed_fetch` | trace found, 16 s, 1.1 GB, 16 steps |
| OE §9 Confidentiality (request content and API key, against network and relays) | `request_prompt_secrecy` | verified, 61 s, 1.1 GB, 396 steps |
|  | `request_api_key_secrecy` | verified, 38 s, 0.9 GB, 199 steps |
|  | `relay_api_key_secrecy` | verified, 10 s, 0.6 GB, 3 steps |
| OE §9 Confidentiality (response) | `response_secrecy` | not proven within limits: reached the 12 GB cap (486 s) or the time limit in every strategy tried |
| OE §9 Integrity (request) | `request_integrity` | verified, 74 s, 2.4 GB, 1936 steps |
| OE §4, §9 Authenticity: accepted response is what the workload sent for that request (agreement), accepted once (injectivity) | `response_authenticity` | verified, 149 s, 8.9 GB, 5228 steps |
|  | `response_accepted_once` | verified, 13 s, 0.8 GB, 96 steps |
|  | `first_chunk_origin` | verified, 670 s, 9.4 GB, 5336 steps |
|  | `final_chunk_origin` | verified, 586 s, 10.4 GB, 4780 steps |
| OE §4.1, §7 bullet 4, §9 Completeness: accepted only with the final chunk of the same response; no truncation, reordering or mixing | `completeness_final_chunk` | verified, 71 s, 1.0 GB, 450 steps |
|  | `final_chunk_origin` | verified, 586 s, 10.4 GB, 4780 steps |
|  | `exec_truncated_stream` | trace found, 147 s, 3.4 GB, 28 steps |
| OE §4.2, §4.3: sealed errors and sealed date problems are authentic | `sealed_error_authenticity` | verified, 25 s, 0.8 GB, 126 steps |
|  | `date_problem_authenticity` | verified, 69 s, 0.9 GB, 398 steps |
| OE §6, §9 No replay: a sealed request reaches the API once across replicas (honest control plane) | `no_replay_across_replicas_honest_cp` | verified, 13 s, 0.8 GB, 350 steps |
| OE §6 (pending sentence): once per replica with a dishonest control plane, and no better | `no_replay_per_replica` | verified, 16 s, 0.8 GB, 350 steps |
|  | `exec_dishonest_cp_two_replicas` | trace found, 26 s, 1.6 GB, 16 steps |
| OE §9 "Each request runs at most once" with the §7 date re-seal | `date_retry_runs_request_twice` | **claim falsified**: attack trace found, 191 s, 5.3 GB, 31 steps (finding 1) |
| Same, without the date re-seal | `request_runs_at_most_once_without_retry` | not proven within limits: reached the 12 GB cap (about 260 s) in every strategy tried |
| OE §5.1: relay headers equal the served and the sealed model and path | `relay_headers_equal_served` | verified, 1 s, memory not sampled, 2 steps |
|  | `relay_headers_from_relay` | verified, 10 s, 0.6 GB, 11 steps |
|  | `relay_served_equals_client_sealed` | verified, 12 s, 0.7 GB, 283 steps |
| OE §5.2: the relay bills on the status and usage the client receives | `relay_view_matches_client` | verified, 16 s, 0.7 GB, 88 steps |
| OE §3.3, §5.1: relay key reaches inference endpoints only; at most one credential | `relay_key_inference_only` | verified, 10 s, 0.6 GB, 12 steps |
|  | `at_most_one_credential` | verified, 10 s, 0.6 GB, 5 steps |
| Helpers (proof aids, see Proof strategy) | `retry_typing` | verified, 9 s, 0.6 GB, 36 steps |
|  | `kem_secret_secrecy` | verified, 34 s, 0.9 GB, 217 steps |
|  | `quote_origin` | verified, 10 s, 0.6 GB, 6 steps |
| Sanity: honest flows complete | `exec_own_key` | trace found, 235 s, 7.1 GB, 28 steps |
|  | `exec_confirm_through_gateway` | trace found, 149 s, 3.7 GB, 23 steps |
|  | `exec_relay` | trace found, 202 s, 7.3 GB, 28 steps |
|  | `exec_sealed_error` | trace found, 138 s, 5.7 GB, 32 steps |

Two lemmas are not proven within the limits (12 GB, 15 to 25 minutes).
`response_secrecy`: the response travels only in chunks sealed under a
key derived from the request's KEM secret, which `kem_secret_secrecy`
proves secret, so we expect it to hold; the prover runs out of memory
enumerating where the adversary could have obtained each response
chunk. `request_runs_at_most_once_without_retry` is the control for
finding 1: it should hold, since a prompt is sealed once without the
re-seal and `no_replay_across_replicas_honest_cp` bounds each sealed
request; it too exhausts memory. Both are left in the model, marked.

OE §9 No downgrade holds by construction: the model has one suite, and no
client rule sends plaintext or an older version after an error. OE §9
Post-quantum and TEE-only are outside a symbolic model of this protocol.

## What the model covers

| Spec | In the model |
| --- | --- |
| OE §2.1 key, current and next key, shared by replicas | `Workload_Keyset` lists two gateway keys; every gateway rule can use either, on any replica `$r` |
| OE §2.2 key confirmation, plaintext report | `Client_Fetch_Report_Plaintext`, `Workload_Attest_Plaintext`, `Client_Confirm_Plaintext` |
| OE §2.2 report fetched through the gateway with an unconfirmed key | `Client_Fetch_Report_Sealed` (key chosen by the adversary, no credential, no prompt), `Gateway_Serve_Attestation`, `Client_Confirm_Sealed` |
| OE §3.2 sealed request | `Client_Send_Own_Key`, `Client_Send_Via_Relay`; the gateway opens it in `Gateway_Open_*` |
| OE §3.3 what the gateway serves | `Gateway_Serve_Direct` (sealed credential, any endpoint), `Gateway_Serve_Attestation`, `Gateway_Serve_Relay` (relay key, inference only) |
| OE §4, §4.1 response key and chunks | each gateway response rule; `Client_Recv_First_Chunk`, `Client_Recv_Final_Chunk` |
| OE §4.2 sealed errors | `Gateway_API_Error` |
| OE §4.3 sealed date problem | `Gateway_Date_Problem` |
| OE §5.1 relay key, relay headers, one credential | `Relay_Forward`, `Gateway_Serve_Relay` |
| OE §5.2 status and usage to the relay | `RelayStream` fact, `Relay_Read_Stream` |
| OE §6 Date window, shared and per-replica records, dishonest control plane | `Gateway_Accept`, `Clock_Expire`, `Corrupt_Control_Plane`; record and clock rules are lemma hypotheses (see the header comment in the model) |
| OE §7 client behaviour | confirm before any credential or prompt; fresh HPKE context per request; re-seal once on a date problem (`Client_Date_Retry_*`); accept only up to the final chunk; no rule ever sends plaintext or an older version |
| ACI §3.1, §3.2, §9.1 | the quote signs `h(<h(keyset), nonce, 'aci.report_data.v1'>)` under the hardware key; the client checks the signature, the nonce, and that the keyset lists the key |

### Threat model

The network is a Dolev-Yao adversary: it reads, drops, delays, reorders,
replays and injects every message. On top of that the adversary can:

- run its own gateways and keys, and hand any key configuration to a client
  as "the" key (`Client_Fetch_Report_Sealed` takes the key from the network);
- act as a relay, forwarding-only or holding its own API key
  (`Adversary_Account`), or act as a malicious end user behind an honest
  relay (`Relay_Forward` forwards whatever it is given);
- corrupt clients (`Corrupt_User`) and relays (`Corrupt_Relay`);
- run a dishonest control plane: lemmas that rely on the shared replay record
  take its honesty as a hypothesis, and lemmas without that hypothesis hold
  with any control plane;
- learn a gateway private key through `Reveal_Gateway_Key`. Every secrecy and
  authenticity lemma is conditional on no reveal of the key in question.

The hardware root of trust is a signing key used only by genuine attested
workloads (`Hardware_Root`).

### Abstractions

- **Primitives are perfect.** X-Wing is a KEM in which only the private key
  recovers the shared secret. HPKE's key schedule, the export and the
  response key derivation are random oracles. AES-256-GCM is an AEAD: it
  opens only with the right key and the right nonce counter and AAD.
  Signatures are unforgeable.
- **Binary HTTP request** is the tuple `<path, Date, credential, model,
  body>`. The path stands for method and path; `'p_inf'` stands for all
  inference paths of OE §3.3, `'p_attest'` for `GET /v1/aci/attestation`.
  Authority, query and other headers are left out.
- **Chunked response** is two chunks: a first chunk (status and first
  output, AAD empty) and the final chunk (rest and usage, AAD `final`). The
  gateway emits both in one step; the adversary chooses which reach the
  client. A request is one final chunk.
- **Non-chunked form** (`message/ohttp-req`, OE §3.1) is not modelled.
- **One keyset** that lists two keys. A one-key keyset is this keyset with
  the second key unused. Key rotation over time and `not_after` expiry are
  not modelled.
- **Relay policy** is not modelled: an honest relay forwards whatever model
  and path its user names. The relay-to-service leg and the event stream
  back are a secure channel (TLS pinned under ACI §9.1 check 6).
- **The Date window** is a clock event `Expired(d)` per Date value: before
  it, the Date is inside the window; after it, outside.

### Assumptions beyond the spec

1. **The KEM is ciphertext-binding**: two different `enc` values never give
   the same shared secret. The free symbolic KEM has this property built in.
   OE §6 keys the replay record on `enc`; see finding 4.
2. **Verifier policy checks fold into the hardware signature.** ACI §9.1
   checks 1, 4 and 5 (hardware, provenance, custody) are modelled as "the
   quote is signed by the hardware key", which only the genuine workload
   uses.
3. **One service clock** for all replicas.
4. **Order of gateway checks**: the Date is checked before the replay
   records, and the records are written only after the request decrypts. The
   spec fixes neither (finding 5).
5. **The sealed date problem carries the service's Date inside the seal.**
   OE §4.3 says "with the service's `Date` header" without saying where
   (finding 6).
6. **The relay-to-service channel is authentic and confidential**, as OE
   §5.2 describes for the response direction; the model also uses it for the
   request that carries the relay's key.
7. **The client keeps its exported secret.** Handing the exported secret to
   another process (OE §4) is not modelled; see finding 3 for what it
   allows.

Integrity and authenticity lemmas are stated for requests sealed to a
workload key (`WorkloadKey(cfg)`). A client only seals credentials and
prompts to such keys (`secrets_only_to_confirmed_workload_keys`); the one
request it sends to an unconfirmed key, the report fetch, may be answered by
whoever holds that key, which is why the report itself carries the proof.

## Proof strategy

The model is large for Tamarin, so the proofs need help. None of it changes
what is proved:

- **Tactics** (`tactic: ohttp`, `auth`, `resp`, `resp_final`, `combine`,
  `client_state`, `credential`) only reorder the goals Tamarin solves. Each
  says in a comment what it puts first. A tactic cannot make a false lemma
  true.
- **Role labels.** Gateway private keys, client KEM secrets, API keys,
  prompts and API output are wrapped in private constructors (`gsk`, `css`,
  `akey`, `prm`, `res`). The adversary can never build these terms, only
  receive them in a message, which is also true of the fresh values inside.
  The labels stop the prover from guessing that, say, a prompt might be a
  gateway key.
- **`retry_typing`** is a sources lemma proved by induction: a re-sealed
  request carries the body and credential of an original request.
- **Reused helper lemmas**, each proved on its own first: `kem_secret_secrecy`,
  `quote_origin`, `relay_api_key_secrecy`, `request_integrity`,
  `first_chunk_origin`, `final_chunk_origin`. `response_authenticity` hides
  two of them it does not need (`hide_lemma`), which keeps it under the
  memory cap.
- **Clock and replay records** are hypotheses of the replay lemmas rather
  than global restrictions (see the comment at the top of the model). Every
  other lemma holds with or without them.
- **Injective agreement** is split in two lemmas: `response_authenticity`
  (the accepted response is what the workload sent for that request) and
  `response_accepted_once` (a client accepts at most one response per sealed
  request).
- **Sanity lemmas** name the events of the flow they show, so that the
  search follows that flow.

## Spec findings

Most important first. Each has the spec text, what the model shows, and a
suggested edit.

### 1. A date-problem retry runs one request twice (OE §6, §7, §9 "No replay")

**Spec.** §9: "**No replay.** Each request runs at most once (§6)." §7: "on
a sealed `date` problem, re-seals the request once with the response's
`Date`, using a fresh HPKE context". §6 keeps a request's `enc` "until its
`Date` leaves the window".

**What the model shows.** Tamarin finds this trace
(`date_retry_runs_request_twice`, an exists-trace lemma that names the
attack's events), with an honest shared record, an honest clock and no key
reveal:

1. The client seals request R1 with Date d1 and sends it.
2. The adversary on the path delivers R1. The gateway accepts it (d1 is in
   the window), records `enc1`, and the API runs the prompt. The adversary
   drops the response, so the client is still waiting.
3. Time passes until d1 leaves the window, and with it the record of `enc1`.
4. The adversary replays R1. The gateway checks the Date, finds it outside
   the window, and answers with a sealed `date` problem, sealed under R1's
   own context. The adversary delivers it to the client.
5. The client opens it (it is authentic: `date_problem_authenticity`), and,
   as §7 requires, re-seals the same request with the service's Date. The
   gateway accepts the new `enc2`, and the API runs the prompt a second
   time.

The replayed bytes never reach the API (`no_replay_across_replicas_honest_cp`
holds); the client's own re-seal does. The request runs twice and is billed
twice: to the client's key, or to the relay's key behind a relay. The
adversary has to hold the request until its Date leaves the window: up to
300 seconds after sending, less when the client's clock runs behind the
service's, and no time at all when two replicas' clocks disagree at the edge
of the window.

**Suggested fix (spec text).** In §7, replace the date bullet with:

> on a sealed `date` problem, re-seals the request once with the
> response's `Date`, using a fresh HPKE context, but only when the
> response's `Date` differs from the client's own clock by more than the
> window. Otherwise its clock is right and the request was held in transit:
> the exchange has failed, and the client does not re-seal it.

If the client's clock is off by more than the window, the gateway refuses
the original request whenever it arrives, so the re-sealed request is the
only one that runs. If the clock is right, a date problem can only come from
a delayed request, which might already have run. An alternative on the
service side is to keep each served `enc` for longer than clients wait for
a response, check the record before the Date, and answer a recorded `enc`
with `e2ee_replay_detected` instead of a date problem. That needs a bound on
how long clients wait, which the spec does not have.

### 2. Behaviour when the shared record is unreachable is unspecified (OE §6)

**Spec.** §6 (with the pending sentence): "in a record shared by all
replicas … The reference gateway keeps the shared record in its control
plane, and each replica also keeps its own."

**What the model shows.** With an honest shared record, a sealed request is
served at most once across all replicas
(`no_replay_across_replicas_honest_cp`). Without it, only once per replica
(`no_replay_per_replica`), and `exec_dishonest_cp_two_replicas` shows two
replicas serving the same request. A replica that falls back to its own
record when the control plane is down is, for replay, the same as a
dishonest control plane. The spec does not say whether a replica serves a
request it cannot check against the shared record.

**Suggested fix.** Add to §6: "A replica that cannot consult the shared
record refuses the request." If availability matters more, say instead
that a replay can then run once per replica, and weaken §9 to match.

### 3. The exported secret also lets its holder forge responses (OE §4, §9 "Authenticity")

**Spec.** §4: a client "can hand the secret it exported from that context,
together with the request's `enc`, to another process, which can then open
the same sealed response." §9: "Only the workload that holds the attested
key can produce a response the client accepts."

**What the model shows.** The response key is derived from the exported
secret, `enc` and the response nonce only. Whoever holds the exported secret
can derive the key for any response nonce, so it can both read the response
and produce one the client accepts. This follows from the key derivation
itself; the model leaves the hand-off out, and the authenticity lemmas hold
for clients that keep the secret. Request content is not exposed: the
exported secret does not give the request key.

**Suggested fix.** Add to the §4 paragraph: "The exported secret lets its
holder read and also produce responses to that request; hand it only to a
process trusted as much as the client itself." In §9 Authenticity, say "a
response the client accepts" holds for a client that has not handed on its
exported secret.

### 4. No replay rests on the KEM being ciphertext-binding (OE §6)

**Spec.** §6 records "the request's HPKE encapsulated key (`enc`)".

**Observation.** HPKE's key schedule takes the KEM shared secret, not
`enc`, so a second `enc` that decapsulates to the same shared secret would
open the same request and get past the record. X-Wing rules this out (its
combiner hashes the X25519 ciphertext, and ML-KEM's re-encryption check
gives any other ML-KEM ciphertext an unrelated key), and the model assumes
it (assumption 1). The spec could say so, so that a future suite change
keeps the property: "`enc` identifies the request because the KEM is
ciphertext-binding."

### 5. Order of the Date check, the records and decryption is unspecified (OE §6)

The model writes the records only after the request decrypts and its Date
is inside the window. If a gateway recorded `enc` before authenticating the
request, anyone who sees a request in flight could send garbage with the
same `enc` first and burn it. Suggest adding to §6: "The gateway records a
request only after it decrypts and its `Date` is inside the window."

### 6. Where the date problem's `Date` sits is ambiguous (OE §4.3)

§4.3: "Sealed `400` … with the service's `Date` header." The client re-seals
with that Date (§7), so it must be authenticated. If it were on the outer
response, an on-path party could pick the Date the client re-seals with.
Suggest: "with the service's `Date` header inside the sealed response."

### 7. Smaller wording points

- **ACI §3.3 vs OE §2.1.** ACI §3.3 says "ACI defines no key sharing
  between replicas"; OE §2.1 has all replicas share one gateway key under
  the third custody option (attestation-gated KMS). Not a contradiction,
  but ACI §3.3 could point to E2EE extensions that define sharing.
- **Report fetch behind a key-holding relay.** §2.2 fetches the report
  through the relay with no credential, and §3.3 keeps the relay's key off
  non-inference paths. §5.1 could say that a request its user sends without
  model and path is forwarded without the relay's key, as a forwarding-only
  relay would.
- **IP privacy wording.** §9 "the relay never learns what the client asked"
  reads as covering the model and endpoint, which a key-holding relay sees by
  design (§5, §9 Confidentiality). Suggest "never learns the content of the
  request".

## Out of scope

- Side channels: message sizes and timing (OE §9 Scope).
- TEE compromise, other than the explicit reveal of a gateway key.
- Computational security of the primitives. The symbolic model treats them
  as perfect. Other analyses cover the pieces: a Tamarin analysis of
  Oblivious HTTP's privacy properties
  ([Cloudflare, "Stronger than a promise"](https://blog.cloudflare.com/stronger-than-a-promise-proving-oblivious-http-privacy-properties/)),
  a computational CryptoVerif analysis of HPKE
  ([ePrint 2020/1499](https://eprint.iacr.org/2020/1499)), and X-Wing's own
  security proof
  ([draft-connolly-cfrg-xwing-kem](https://datatracker.ietf.org/doc/draft-connolly-cfrg-xwing-kem/)).
- Receipts (OE §8), E2EE v1 and v2, and the implementation. Reviews compare
  this model with the spec, not with code.
- Keyset expiry (`not_after`) and key rotation over time.
- The non-chunked form (`message/ohttp-req`).
- **IP privacy** (OE §9) as observational equivalence was not attempted.
  In this model a client behind a relay sends nothing straight to the
  service: key confirmation goes through the gateway, sealed, with no
  credential (`Client_Fetch_Report_Sealed`), and the relay learns no
  content (`request_prompt_secrecy`, `request_api_key_secrecy`). Whether the
  service can link two requests from the same client is an equivalence
  property. Trace properties of this model already approach the memory
  limit, so a diff-equivalence proof of the whole model is not practical
  here. The Cloudflare analysis above covers unlinkability for standard
  OHTTP, which this profile uses unchanged.
