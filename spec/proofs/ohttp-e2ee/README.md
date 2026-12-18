# OHTTP E2EE: symbolic model and proofs

A [Tamarin](https://tamarin-prover.com) model of [OHTTP E2EE](../../ohttp-e2ee.md)
(E2EE version 3) and of the parts of [ACI](../../aci.md) it builds on: the
workload keyset (ACI §3.1), the attestation binding (§3.2) and the client's
identity checks (§9.1). The model is written from the two specs alone. Every
rule and lemma cites the section it stands for: "OE §x" for the OHTTP E2EE
spec, "ACI §x" for ACI. [Spec findings](#spec-findings) lists the spec text
this model led to and what is still open.

Two files:

- [`ohttp-e2ee.spthy`](ohttp-e2ee.spthy): the full model.
- [`ohttp-e2ee-reduced.spthy`](ohttp-e2ee-reduced.spthy): a smaller model
  for response secrecy and the replay property under the date and
  `ohttp-key` rules, which do not finish in the full model within the
  limits. It also models the key change over time (OE §2.1) and the plain
  `ohttp-key` problem (OE §4.3, §7), which the full model leaves out. Its
  soundness argument is under [The reduced model](#the-reduced-model).

## Running it

Tamarin 1.12.0 with Maude 3.5.1, from nixpkgs. Prove one lemma per run, one
run at a time, under a memory cap:

```sh
cd spec/proofs/ohttp-e2ee
systemd-run --user --scope -q -p MemoryMax=12G -p MemorySwapMax=0 \
  timeout 600 nix shell nixpkgs#tamarin-prover -c tamarin-prover \
  --prove=key_confirmation ohttp-e2ee.spthy
```

Each lemma names its own proof strategy (`[heuristic={...}]`, see
[Proof strategy](#proof-strategy)), so no other flag is needed, except for
the attack on the superseded `ohttp-key` rule, which exists only with
`-D=SUPERSEDED_KEY_RULE`:

```sh
systemd-run --user --scope -q -p MemoryMax=12G -p MemorySwapMax=0 \
  timeout 600 nix shell nixpkgs#tamarin-prover -c tamarin-prover \
  --prove=superseded_key_rule_attack -D=SUPERSEDED_KEY_RULE ohttp-e2ee-reduced.spthy
```
 Some proofs
in the full model need up to 7.2 GB; running several at once on one machine
will run out of memory.

Tamarin prints one wellformedness warning per file, both expected: the full
model's derivation check times out, and in the reduced model
`Client_Send_Own_Key` matches the `akey(~ak)` that only `Register_User`
creates.

## Results

Tamarin 1.12.0, Maude 3.5.1, every run capped at 12 GB and 600 s.
"Verified" means proved for all traces; "trace found" means Tamarin
built the trace an exists-trace lemma asks for. Memory is the peak
resident size of the prover and Maude together. Lemmas marked "reduced
model" are in `ohttp-e2ee-reduced.spthy`.

| Spec claim | Lemma | Result |
| --- | --- | --- |
| OE §2.2, §7, ACI §3.2, §9.1: key confirmation, including a report fetched through the gateway with an unconfirmed key | `key_confirmation` | verified, 22 s, 0.8 GB, 139 steps |
|  | `quote_after_nonce` | verified, 10 s, 0.6 GB, 12 steps |
|  | `secrets_only_to_confirmed_workload_keys` | verified, 15 s, 0.7 GB, 66 steps |
| OE §2.2: an adversary holding the unconfirmed key can answer the report fetch, but the key is never confirmed | `exec_adversary_answers_unconfirmed_fetch` | trace found, 18 s, 1.0 GB, 16 steps |
| OE §9 Confidentiality: the relay and the network never see request content or API keys | `request_prompt_secrecy` | verified, 59 s, 1.1 GB, 396 steps |
|  | `request_api_key_secrecy` | verified, 37 s, 0.9 GB, 199 steps |
|  | `relay_api_key_secrecy` | verified, 10 s, 0.6 GB, 3 steps |
| OE §9 Confidentiality: responses | `response_secrecy` | verified, 99 s, 1.1 GB, 812 steps (reduced model) |
| OE §9 Integrity: the workload opens exactly the request the client sealed | `request_integrity` | verified, 73 s, 2.4 GB, 1936 steps |
|  | `request_integrity_timed` | verified, 10 s, 0.5 GB, 130 steps (reduced model) |
| OE §4, §4.1, §9 Authenticity, Integrity, Completeness: the accepted response is what the workload sent for that request, both chunks from one response (agreement), accepted once (injectivity) | `response_authenticity` | verified, 310 s, 6.0 GB, 3316 steps |
|  | `response_accepted_once` | verified, 12 s, 0.7 GB, 96 steps |
|  | `exec_truncated_stream` | trace found, 146 s, 3.3 GB, 28 steps |
| OE §4.2, §4.3: sealed errors and sealed date problems (`Date` inside the seal) are authentic | `sealed_error_authenticity` | verified, 30 s, 1.2 GB, 498 steps |
|  | `date_problem_authenticity` | verified, 30 s, 1.2 GB, 498 steps |
| OE §6, §9 No replay: a sealed request reaches the API once across replicas (honest shared record; a replica without it refuses) | `no_replay_across_replicas_honest_cp` | verified, 14 s, 0.7 GB, 350 steps |
| OE §6: once per replica with a dishonest control plane, and no better | `no_replay_per_replica` | verified, 16 s, 0.8 GB, 350 steps |
|  | `exec_dishonest_cp_two_replicas` | trace found, 27 s, 1.7 GB, 16 steps |
| OE §6, §7 date and `ohttp-key` rules, §2.1 key change, §9 "Each request runs at most once": a prompt runs at most once, re-seal, key change and real or forged `ohttp-key` problems included | `prompt_runs_at_most_once` | verified, 68 s, 2.9 GB, 3944 steps (reduced model) |
|  | `exec_reseal_clock_behind` | trace found, 8 s, 0.4 GB, 15 steps (reduced model) |
| OE §7: without the one-sided condition, a request runs twice ([finding](#why-the-re-seal-condition-is-one-sided)) | `two_sided_rule_attack_clock_within` | **attack** trace found, 12 s, 0.6 GB, 24 steps (reduced model) |
|  | `two_sided_rule_attack_clock_ahead` | **attack** trace found, 9 s, 0.5 GB, 25 steps (reduced model) |
| OE §7 `ohttp-key` rule, §4.3, §2.1: a forged `ohttp-key` problem never makes a prompt run twice | `forged_key_problem_no_double_run` | verified, 18 s, 0.8 GB, 592 steps (reduced model) |
|  | `exec_forged_key_problem` | trace found, 8 s, 0.4 GB, 12 steps (reduced model) |
|  | `exec_key_change` | trace found, 14 s, 0.7 GB, 20 steps (reduced model) |
| OE §7: the superseded `ohttp-key` rule (resend if the re-confirmed keyset no longer lists the key) runs a request twice ([finding](#why-the-client-never-resends-after-ohttp-key)) | `superseded_key_rule_attack` | **attack** trace found, 16 s, 0.9 GB, 25 steps (reduced model, `-D=SUPERSEDED_KEY_RULE`) |
| OE §5.1, §9 Integrity: relay headers equal the served and the sealed model and path | `relay_headers_equal_served` | verified, 1 s, memory not sampled, 2 steps |
|  | `relay_headers_from_relay` | verified, 10 s, 0.6 GB, 11 steps |
|  | `relay_served_equals_client_sealed` | verified, 12 s, 0.7 GB, 283 steps |
| OE §5.2: the relay bills on the status and usage the client receives | `relay_view_matches_client` | verified, 16 s, 0.7 GB, 88 steps |
| OE §3.3, §5.1: relay key reaches inference endpoints only; at most one credential | `relay_key_inference_only` | verified, 10 s, 0.6 GB, 12 steps |
|  | `at_most_one_credential` | verified, 10 s, 0.6 GB, 5 steps |
| Helpers | `retry_typing` | verified, 31 s, 0.7 GB, 36 steps |
|  | `retry_typing` | verified, 7 s, 0.4 GB, 32 steps (reduced model) |
|  | `kem_secret_secrecy` | verified, 132 s, 0.9 GB, 217 steps |
|  | `quote_origin` | verified, 14 s, 0.6 GB, 6 steps |
|  | `first_chunk_origin_attest` | verified, 32 s, 1.0 GB, 224 steps |
|  | `first_chunk_origin_own` | verified, 260 s, 5.1 GB, 2302 steps |
|  | `first_chunk_origin_relay` | verified, 415 s, 5.7 GB, 2846 steps |
|  | `final_chunk_origin_attest` | verified, 28 s, 1.0 GB, 196 steps |
|  | `final_chunk_origin_own` | verified, 227 s, 5.4 GB, 2041 steps |
|  | `final_chunk_origin_relay` | verified, 376 s, 5.9 GB, 2585 steps |
|  | `prompt_origin` | verified, 13 s, 0.5 GB, 174 steps (reduced model) |
| Sanity: honest flows complete | `exec_own_key` | trace found, 254 s, 7.2 GB, 28 steps |
|  | `exec_confirm_through_gateway` | trace found, 155 s, 3.7 GB, 23 steps |
|  | `exec_relay` | trace found, 206 s, 7.2 GB, 28 steps |
|  | `exec_sealed_error` | trace found, 137 s, 5.7 GB, 32 steps |
|  | `exec_date_problem_reseal` | trace found, 204 s, 4.1 GB, 21 steps |

OE §9 No downgrade holds by construction: the model has one suite, and no
client rule sends plaintext or an older version after an error. Nor does any
client rule send the same sealed request twice (OE §7). OE §9 Post-quantum
and TEE-only are outside a symbolic model of this protocol.

What the lemmas do not say:

- Secrecy is proved for prompts, API output and API keys. Paths and model
  names are public constants: hiding such guessable values is an
  equivalence property, like IP privacy (see [Out of scope](#out-of-scope)).
- With one inference-path constant, the path half of
  `relay_served_equals_client_sealed` holds by construction. The model half
  carries the argument, and the gateway checks both headers the same way.
- The relay's view is modelled for served requests (status and usage). The
  `error` member a relay receives for a failed request is not modelled.
- `prompt_runs_at_most_once` assumes that no gateway key is revealed, not
  only the key the request was sealed to.
- The key change is one change: of the two keys a keyset lists, either may
  be retired once. A key that comes back later is not modelled.

## What the model covers

| Spec | In the model |
| --- | --- |
| OE §2.1 key, current and next key, shared by replicas | `Workload_Keyset` lists two gateway keys; every gateway rule can use either, on any replica `$r` |
| OE §2.1 key change: both keys listed and accepted, then the old one retired | reduced model: `Retire_Gateway_Key`; restrictions `KeyAcceptedUntilRetired` (the gateway opens no request under a retired key) and `KeyListedUntilRetired` (a client confirms only a key the keyset still lists) |
| OE §4.3 plain `ohttp-key` problem | reduced model: `Gateway_Key_Problem` answers a request under a retired key with the public constant `'ohttp-key'`; anyone can send that constant |
| OE §2.2 key confirmation, plaintext report | `Client_Fetch_Report_Plaintext`, `Workload_Attest_Plaintext`, `Client_Confirm_Plaintext` |
| OE §2.2 report fetched through the gateway with an unconfirmed key | `Client_Fetch_Report_Sealed` (key chosen by the adversary, no credential, no prompt), `Gateway_Serve_Attestation`, `Client_Confirm_Sealed` |
| OE §3.2 sealed request | `Client_Send_Own_Key`, `Client_Send_Via_Relay`; the gateway opens it in `Gateway_Open_*` |
| OE §3.3 what the gateway serves | `Gateway_Serve_Direct` (sealed credential, any endpoint), `Gateway_Serve_Attestation` (no credential), `Gateway_Serve_Relay` (relay key, inference only) |
| OE §4, §4.1 response key and chunks | each gateway response rule; `Client_Recv_First_Chunk`, `Client_Recv_Final_Chunk` |
| OE §4.2, §10 sealed errors | `Gateway_API_Error`, for any request that decrypted |
| OE §4.3 sealed date problem, `Date` inside the seal | `Gateway_Date_Problem` |
| OE §5.1 relay key, relay headers, one credential; requests without a credential forwarded without the relay's key | `Relay_Forward`, `Gateway_Serve_Relay`; a key-less forward is plain forwarding, which the network adversary already does |
| OE §5.2 status and usage to the relay | `RelayStream` fact, `Relay_Read_Stream` |
| OE §6 decrypt, check `Date`, record; shared and per-replica records; a replica without the shared record refuses | `Gateway_Open_*`, then `Gateway_Accept` (every accept writes both records); `Clock_Enter`, `Clock_Expire`; record honesty is a lemma hypothesis |
| OE §7 client behaviour | confirm before any credential or prompt; fresh HPKE context per request; the date rule (`Client_Date_Retry_*`, with its clock condition in the reduced model); accept only up to the final chunk; no rule ever sends plaintext or an older version |
| OE §2.2, §7 `ohttp-key` rule | reduced model: `Client_Key_Problem` ends the exchange and never resends it; `Client_Reconfirm_Key` marks the re-confirmation for later requests. The superseded rule (resend if the re-confirmed keyset no longer lists the key) is `Client_Resend_After_Key_Problem`, present only with `-D=SUPERSEDED_KEY_RULE` |
| ACI §3.1, §3.2, §9.1 | the quote signs `h(<h(keyset), nonce, 'aci.report_data.v1'>)` under the hardware key; the client checks the signature, the nonce, and that the keyset lists the key |

The sealed `503` a replica sends when it cannot reach the shared record is a
refusal with no other effect, so it is not modelled: in the model a request
is accepted only through both records.

## Threat model

The network is a Dolev-Yao adversary: it reads, drops, delays, reorders,
replays and injects every message. On top of that the adversary can:

- run its own gateways and keys, and hand any key configuration to a client
  as "the" key (`Client_Fetch_Report_Sealed` takes the key from the network);
- act as a relay, forwarding-only or holding its own API key
  (`Adversary_Account`), or act as a malicious end user behind an honest
  relay (`Relay_Forward` forwards whatever it is given);
- corrupt clients (`Corrupt_User`) and relays (`Corrupt_Relay`);
- run a dishonest control plane, which lets the shared record accept a
  request twice: lemmas that rely on the shared record take its honesty as a
  hypothesis, and lemmas without that hypothesis hold with any control plane;
- learn a gateway private key through `Reveal_Gateway_Key`. Every secrecy and
  authenticity lemma is conditional on no reveal of the key in question.

The hardware root of trust is a signing key used only by genuine attested
workloads (`Hardware_Root`). There is one (`HardwareRootOnce`): several
genuine roots would behave alike.

## Abstractions

- **Primitives are perfect.** X-Wing is a KEM in which only the private key
  recovers the shared secret, and a different `enc` never gives the same
  secret (OE §6 states that replay protection relies on this; the free
  symbolic KEM has it built in). HPKE's key schedule, the export and the
  response key derivation are random oracles. AES-256-GCM is an AEAD: it
  opens only with the right key and the right nonce counter and AAD.
  Signatures are unforgeable.
- **Binary HTTP request** is the tuple `<path, Date, credential, model,
  body>`. The path stands for method and path; `'p_inf'` stands for all
  inference paths of OE §3.3, `'p_attest'` for `GET /v1/aci/attestation`.
  Authority, query and other headers are left out. The attestation endpoint
  is the only one served without a credential; any other request without
  one gets a sealed error.
- **Chunked response** is two chunks: a first chunk (status and first
  output, AAD empty) and the final chunk (rest and usage, AAD `final`). The
  gateway emits both in one step; the adversary chooses which reach the
  client. A request is one final chunk.
- **Non-chunked form** (`message/ohttp-req`, OE §3.1) is not modelled.
- **One keyset** that lists two keys. A one-key keyset is this keyset with
  the second key unused. In the reduced model either key can be retired
  once, which is the key change of OE §2.1; a third key and `not_after`
  expiry are not modelled. The OHTTP key identifier is a public name, not
  the hash of the key (assumption 6).
- **The `ohttp-key` problem** is the public constant `'ohttp-key'`: a plain
  response carries nothing the adversary could not write itself.
- **Relay policy** is not modelled: an honest relay forwards whatever model
  and path its user names. The relay-to-service leg and the event stream
  back are a secure channel (TLS pinned under ACI §9.1 check 6).
- **The service's clock**, per `Date` value: `Entered(d)` when the service's
  clock comes within the window of `d`, `Expired(d)` when it moves past the
  window; the gateway accepts `d` only between the two. These laws are
  restrictions in the reduced model; no full-model lemma uses them.
- **The client's clock at arrival** is the original request's `Date` plus
  the time elapsed since the send, on a clock that never jumps (assumption
  3). The date rule's check ("the response's `Date` is more than 301 s
  ahead of its own clock as the response arrives") then reduces to a
  condition on the original request. The response's `Date` is at most the
  service's time at arrival, which is the service's time at the send plus
  the same elapsed time. So the check passes only if the service's clock was
  more than 301 s past the request's `Date` when the client sent it: that
  `Date` had already left the window. The reduced model states exactly that
  as the hypothesis on `ClockOff`. The extra second covers `Date`'s
  whole-second rounding.

## Assumptions beyond the spec

1. **Verifier policy checks fold into the hardware signature.** ACI §9.1
   checks 1, 4 and 5 (hardware, provenance, custody) are modelled as "the
   quote is signed by the hardware key", which only the genuine workload
   uses.
2. **One service clock** for all replicas.
3. **The client measures its clock at arrival as the request's `Date` plus
   monotonic elapsed time**, and that clock runs at the service clock's rate.
   OE §7 says only "its own clock"; see
   [the open finding](#open-the-clock-at-arrival-must-not-jump).
4. **The relay-to-service channel is authentic and confidential**, as OE
   §5.2 describes for the response direction; the model also uses it for the
   request that carries the relay's key.
5. **The client keeps its exported secret.** Handing it to another process
   (OE §4) is not modelled; the spec says the recipient can also forge
   responses, so it must be trusted as the client.
6. **The current and the next key have different OHTTP key identifiers**
   (`NotEq($kid1, $kid2)`). OE §2.1 derives the identifier from the key, so
   two keys share one with probability 1/256; see
   [the open finding](#open-the-current-and-next-key-can-share-an-identifier).

Integrity and authenticity lemmas are stated for requests sealed to a
workload key (`WorkloadKey(cfg)`). A client only seals credentials and
prompts to such keys (`secrets_only_to_confirmed_workload_keys`); the one
request it sends to an unconfirmed key, the report fetch, may be answered by
whoever holds that key, which is why the report itself carries the proof.

## The reduced model

`response_secrecy` and the date rule's replay property do not finish in the
full model within 12 GB and 600 s.
[`ohttp-e2ee-reduced.spthy`](ohttp-e2ee-reduced.spthy) proves them on a
smaller model. Compared with the full model it:

1. replaces key confirmation (`Hardware_Root`, `Workload_Attest_Plaintext`,
   `Client_Fetch_Report_*`, `Client_Confirm_*`) by
   `Client_Confirm_Workload_Key`: a client may trust any workload key;
2. replaces the client's response handling (`Client_Recv_*`) and the
   date-rule re-seal by `Client_Reseal_*`: each original request may be
   re-sealed once, at any time, with any `Date`, whether or not a date
   problem arrived. The re-seal keeps the event `ClockOff`, on which the
   replay lemma states the date rule's clock condition as a hypothesis;
3. removes `Gateway_Date_Problem`, `Gateway_Serve_Attestation`,
   `Gateway_API_Error` and `Relay_Read_Stream`;
4. makes the service clock's laws restrictions;
5. adds what the full model leaves out: the key change (`Retire_Gateway_Key`,
   with `KeyAcceptedUntilRetired` and `KeyListedUntilRetired`) and the plain
   `ohttp-key` problem (`Gateway_Key_Problem`, `Client_Key_Problem`,
   `Client_Reconfirm_Key`). A client's first answer to a request, whether a
   date problem or an `ohttp-key` problem, uses up the request's
   `CanReseal` fact, as a full-model client's in-flight state is used up.

The other rules are the full model's, less the facts and action labels that
only removed rules or full-model lemmas use.

**Why a proof there holds for the full model.** Both properties are safety
properties, so it is enough that every full-model trace that breaks one (and,
for the replay property, meets its hypotheses and the clock's laws) maps to a
reduced-model trace that breaks it too. Take such a trace, delete the
instances of the removed rules, and replace each confirmation and re-seal by
its reduced counterpart.

- What the kept rules consume is still produced. `!Confirmed` comes from
  `Client_Confirm_Workload_Key`, because in the full model a client confirms
  only workload keys (`key_confirmation`). A full-model re-seal consumed the
  `ClientAccepted` fact of an original request; `Client_Reseal_*` consumes
  the `CanReseal` fact of the same send, at most once, with the same `Date`
  and the same `ClockOff` event. Facts that a removed rule would have
  consumed stay unconsumed, which is allowed.
- A client's report fetch goes with its send. Only removed rules answer it
  (it has no credential and is not an inference request), so the gateway's
  open and accept of it are deleted too. That removes replay records, which
  only makes the record-honesty hypothesis easier to meet.
- The adversary loses nothing it needs. The removed rules output public
  values (public keys, nonces, Dates, statuses, error types), quote
  signatures, and ciphertexts of public content or under keys used for
  nothing else: each response key includes a fresh response nonce, and a
  report fetch's KEM secret belongs to that request alone. None of these
  terms contains a prompt, API output, API key, the KEM secret of a kept
  request, or a gateway private key, and nothing can be extracted from them
  that is not public. The gateway treats request fields it does not check as
  opaque, so any such term the adversary used inside a request can be
  replaced by a public value.
- The violating events stay. `GatewayOutput`, and `GatewayServes` with a
  client's prompt, come only from `Gateway_Serve_Direct` and
  `Gateway_Serve_Relay`, which are kept. `Gateway_Serve_Attestation` serves
  only requests with no credential and the attestation path, which no client
  seals with a prompt; it serves a prompt only if the adversary built the
  request, which `request_prompt_secrecy` rules out without a key reveal.
- The rest of the hypotheses carry over: the kept rules' clock and record
  events are unchanged.

The key change and the `ohttp-key` problem (item 5) are additions, so for
the `ohttp-key` rule the reduced model is the reference. They do not weaken
the full model's results either: retiring a key only takes away gateway
behaviour; the plain problem is a constant the adversary can already send;
and a client that gives up on an exchange behaves as one whose answer never
came, which the network adversary can already arrange.

## Proof strategy

The model is large for Tamarin, so the proofs need help. None of it changes
what is proved:

- **Tactics** (`tactic: ...` in each file) only reorder the goals Tamarin
  solves. Each says in a comment what it puts first. A tactic cannot make a
  false lemma true.
- **Role labels.** Gateway private keys, client KEM secrets, API keys,
  prompts and API output are wrapped in private constructors (`gsk`, `css`,
  `akey`, `prm`, `res`). The adversary can never build these terms, only
  receive them in a message, which is also true of the fresh values inside.
  The labels stop the prover from guessing that, say, a prompt might be a
  gateway key.
- **`retry_typing`** is a sources lemma proved by induction: a re-sealed
  request carries the body and credential of an original request.
- **Reused helper lemmas**, each proved on its own first: in the full model
  `kem_secret_secrecy`, `quote_origin`, `relay_api_key_secrecy`,
  `request_integrity`, and `first_chunk_origin_*` and `final_chunk_origin_*`,
  split by kind of request (report fetch, own key, via a relay) so that
  each fits the time limit; in the reduced model `request_integrity_timed`
  and `prompt_origin`. `response_authenticity` hides two it does not need
  (`hide_lemma`), which keeps it under the memory cap.
- **Record honesty** is a hypothesis of the replay lemmas rather than a
  restriction, so every other lemma holds with a dishonest control plane.
- **Injective agreement** is split in two lemmas: `response_authenticity`
  (the accepted response is what the workload sent for that request) and
  `response_accepted_once` (a client accepts at most one response per sealed
  request).
- **Sanity lemmas** name the events of the flow they show, so that the
  search follows that flow.

## Spec findings

### Addressed in the spec

| Finding | Spec | In the model |
| --- | --- | --- |
| A date-problem re-seal let an on-path adversary run one request twice | OE §7: re-seal only when the response's `Date` is more than 301 s ahead of the client's clock | `prompt_runs_at_most_once`; the attacks below |
| A resend after an `ohttp-key` problem let an on-path adversary run one request twice during a key change | OE §7: on an `ohttp-key` problem the client never resends; OE §2.1, §2.2: it re-confirms the key for later requests | `prompt_runs_at_most_once`, `forged_key_problem_no_double_run`; [the attack below](#why-the-client-never-resends-after-ohttp-key) |
| Behaviour without the shared record was unspecified | OE §6: the replica refuses (sealed `503`) | every accept writes the shared record; `no_replay_across_replicas_honest_cp` |
| The exported secret also lets its holder forge responses | OE §4, §9 Authenticity | assumption 5 |
| No replay rests on the KEM binding its ciphertext | OE §6 (X-Wing does) | built into the symbolic KEM |
| Order of decryption, `Date` check and recording was unspecified | OE §6: decrypt, check `Date`, record | `Gateway_Open_*` then `Gateway_Accept` |
| Where the date problem's `Date` sits was unclear | OE §4.3: inside the sealed response | `Gateway_Date_Problem`; `date_problem_authenticity` |
| Report fetch behind a key-holding relay; IP privacy wording | OE §5.1, §9 | [What the model covers](#what-the-model-covers) |
| ACI said replicas share no keys, while OE §2.1 has them share the gateway key | ACI §3.3: replicas share a key when the custody rules release it to each | `Workload_Keyset`, any replica `$r` |

### Why the re-seal condition is one-sided

Without it, re-sealing on every date problem, or whenever the response's
`Date` and the client's clock differ by more than 300 s, lets a request run
twice. Both attacks are found:

- **Client clock ahead, within the window**
  (`two_sided_rule_attack_clock_within`). The original request is in the
  window and runs. The adversary drops the response, replays the request
  after its `Date` leaves the window to get a sealed date problem, and
  holds that problem until the client's clock (ahead by some delta) is more
  than 300 s past its `Date` while the service, less than 300 s past it,
  still accepts that `Date`. The client re-seals and the request runs again.
- **Client clock ahead by more than the window**
  (`two_sided_rule_attack_clock_ahead`). The original request carries a
  future `Date` and gets a date problem without being recorded. The client
  re-seals and the re-sealed request runs. The adversary kept a copy of the
  original and delivers it once its `Date` enters the window: it was never
  recorded, so it runs too.

In the reduced model the re-seal needs no date problem. In the full model
the adversary obtains one in each case by delivering the original request
when its `Date` is outside the window (after it expired in the first
attack, before it entered in the second), and the client's check passes for
the reasons given. The one-sided rule rules out both: a client ahead of the
service, or within the window, never re-seals.

### Why the client never resends after `ohttp-key`

OE §4.3's `ohttp-key` problem is a plain response, so anyone on the path can
send it. The superseded rule resent a request when the re-confirmed keyset
no longer listed the key it was sealed to. `superseded_key_rule_attack`
finds the attack OE §7 describes: the request runs just before the key
change; the adversary holds back the answer, and after the old key is
retired sends a forged `ohttp-key` problem; the client re-confirms, sees the
old key gone, resends under the new key, and the prompt runs a second time.
The gateway never sent an `ohttp-key` problem for that request, and the
shared record cannot help, because the resent request is a new sealed
request. Under OE §7 as it stands the client never resends:
`prompt_runs_at_most_once` holds with key changes and with real and forged
`ohttp-key` problems, and `exec_key_change` shows the honest change (a
request under the retired key gets the problem and never runs; a later
request under the new key does).

### Open: the current and next key can share an identifier

**Spec (OE §2.1).** "The first byte of the SHA-256 hash of the public key,
so a new key almost always gets a new identifier."

**What can go wrong (by hand; the model assumes distinct identifiers).** One
key change in 256 gives the next key the identifier of the current one.
While both are listed and accepted, a gateway that picks the key by
identifier, as RFC 9458 gateways do, opens requests under one of them and
fails the others. After the change, a request under the retired key carries
the new key's identifier, so it fails to decrypt and gets the plain `400`
with no detail rather than `ohttp-key`: the client is not told to fetch the
key again.

**Suggested fix.** Either the service draws a new key until its identifier
differs from the current one (§2.1: "The next key's identifier differs from
the current key's"), or the gateway tries every accepted key with a
request's identifier and answers `ohttp-key` when none opens it.

### Open: the clock at arrival must not jump

**Spec (OE §7).** "re-seals the request once ... only when that `Date` is
more than 301 seconds ahead of its own clock as the response arrives".

**Counterexample (by hand), if "its own clock" is the wall clock.** The
client's clock is right when it sends request R1, and R1 runs. The adversary
drops the response, replays R1 after its `Date` leaves the window, and holds
the sealed date problem. Before the problem arrives, the client's clock is
set back by more than 301 s, for instance by a time-sync correction or by
the user. The response's `Date` is now more than 301 s ahead of the client's
clock, so the client re-seals, and the request runs a second time.

**Fix.** Measure "its own clock as the response arrives" as the `Date` the
client put on the request plus the time elapsed since it sent it, on a clock
that never jumps (a monotonic clock). If the response's `Date` is then more
than 301 s ahead, the service's clock was more than 301 s past the request's
`Date` when the request was sent, so the request was outside the window from
the start and can never run, whatever happens to the wall clock. The model
assumes this measurement (assumption 3).

## Out of scope

- Side channels: message sizes and timing (OE §9 Scope), and the prompt
  cache that `cache_salt` isolates (OE §7).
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
- Keyset expiry (`not_after`), and more than one key change. The full
  model has no key change; the reduced model has one.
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
