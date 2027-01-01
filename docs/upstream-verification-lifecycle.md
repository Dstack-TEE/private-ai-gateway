# Upstream verification lifecycle

This page explains when the gateway verifies an upstream, how long a verified result is reused, and how channel-binding failures affect forwarding. It applies to the direct-upstream configuration managed by `UpstreamConfigManager`.

For field definitions and defaults, see [Configuration reference](configuration-reference.md). For the resulting audit record, see [Attested sessions](attested-session-system.md).

## Keeping verifiers current

Review each weekly Dependabot verifier PR for changes to trust roots, accepted
measurements, provenance checks and channel binding. Follow the review in
[#622](https://github.com/Dstack-TEE/private-ai-gateway/pull/622).

The **Verifier canary** checks public Tinfoil router and NEAR AI attestations
daily, on manual dispatch, and on relevant PRs and pushes to main. Only
scheduled runs open a tracking issue per failing provider and add one comment
per day while the failure persists. Check the linked run for a verification
rejection or exhausted retries. A `degraded` Tinfoil verdict means the bridge
verified the router but could not confirm both zero GPUs and disabled debug
mode. The next successful scheduled check comments and closes the issue.

To silence one provider, record the reason in its tracking issue and open a PR
removing its entry from `PROVIDERS` in `scripts/verifier_canary.py`. Close the
issue manually after the PR merges, since recovery checks will also stop.

Merge the reviewed SDK bump, confirm a green canary on main, then cut over
one gateway replica. Verify fresh sessions before rolling out to the rest.
To roll back, restore the previous gateway revision with its lockfile.

## Verification freshness and session validity

The verifier cache TTL, `attested_session_ttl_seconds` (default 3600), and
`receipt_ttl_seconds` govern different lifetimes. A failed proactive refresh may
keep a still-valid cached result, but cannot extend its cache deadline (#399).
Without usable verification, forwarding fails closed even if historical sessions
are retained. A session expiring does not force network verification: a still-usable
cached result can establish a replacement with older evidence.

The external bridge can return an optional top-level `freshness_expires_at`
in Unix seconds. Tinfoil rounds its SDK deadline down to whole seconds. The
gateway rejects an expired result even with caching disabled. On completion
it converts the remaining wall-clock validity to a monotonic deadline and
uses the earlier of that deadline and verification start plus the configured
cache TTL. Older results without this field retain the configured TTL. The
same evidence deadline caps the attested session, so an admission that waits
until expiry cannot forward using that result.

Before each forwarding attempt the gateway owns the admitted immutable session and
retention lease. Binding retries acquire a new admission. The committed receipt cites
that attempt's admitted session, with `served_at` equal to its admission time; later
verification cannot substitute a newer snapshot. Streams, pending middleware and
retained responses keep the snapshot available, and receipt publication extends
retention through its receipt deadline without extending session validity.

Complete reviewed profiles can revalidate equal material under an unexpired snapshot,
retaining its original ID and evidence. Failure alone does not revoke history;
equal recovery and A → B → A may reuse the original unexpired A. ArmetAI, SecretAI,
custom verifiers and incomplete profiles retain evidence-sensitive dedup. See
[the profile and migration contract](attested-session-system.md#reviewed-material-and-snapshot-evidence).
Session creation, cache freshness and evidence collection time must not be conflated.

## Security property

A request fails closed only when it requires ACI verification, as defined in
[Require ACI verification](api-reference.md#require-aci-verification) and
[TEE-only hostnames](configuration-reference.md#tee-only-hostnames).

For a required request, the gateway does not forward the prompt unless a verifier returns `verified` and the current request can be sent through an enforced channel binding. An unconstrained request can still run the configured verifier and record its result, but a failed or missing result does not by itself block forwarding.

The native ACI-service and 0G verifiers use Intel DCAP quote and collateral
validation. DCAP rejects revoked TCBs, including a revoked current TCB in a
TDX 1.5 quote. Other verified TCB statuses are reported as evidence, including
the TDX 1.5 relaunch statuses. ACI-service also records the advisory IDs from
the verified report. The gateway accepts SGX and the supported TDX 1.0 and
1.5 quote formats on the ACI-service path. The 0G path requires TDX.

The configured `pccs_url` overrides the default `https://pccs.phala.network`.
The DCAP collateral client uses Hickory DNS and the platform TLS verifier.
The gateway's reqwest 0.12 clients use the operating system's resolver.

## Verification keys and scope

The verifier input contains the upstream config name, origin, upstream model identifier, hash of the body that will be forwarded, and whether verification is required.

Most router-scoped providers use one verification key for the origin.
NEAR AI includes the upstream model ID because it checks model selection as
part of verifying the router channel. Per-model and per-instance providers
also include the model in the verification key.

The verifier caches successful events for reuse. NEAR AI caches a model name
mismatch for 60 seconds per verification key. NEAR AI and Chutes cache
unavailable evidence for up to 10 and 60 seconds respectively, capped by the
refresh lead when background refresh is enabled. Chutes requests and background
refreshes reuse the same unavailable-evidence event, including callers queued
behind an in-flight verification. A required request never forwards its prompt
to a route with that failure. With the middleware, it continues to the next
eligible fallback route. It receives HTTP 503 `upstream_verification_failed`
when no route serves it.

## Cache and background refresh

The manager runs one sequential task per upstream with a verifier route and
refresh enabled. Startup verification uses this task. A hot reload cancels the
old tasks and rebuilds the routing layer, while an unchanged upstream keeps its
verifier instance, cache, single-flight locks, and Chutes session store. Reuse
requires a verifier route under the same name and equality across the entire
upstream configuration, including credentials, models, and routing fields.
Added or edited upstreams with verifier routes start with new verifiers and
empty caches.
Startup and admin responses do not wait for background verification.
Most router-scoped upstreams and ACI-service upstreams refresh one
representative model. NEAR AI and other providers refresh each distinct
upstream model.

Never-attempted cold targets run first in stable order. A target that was
already warm before the refresh task started is scheduled at expiry minus the
refresh lead, preserving the previous schedule across reloads. Due warm targets
whose last attempt succeeded run next, ordered by earliest expiry. Due cold or
failing targets run last, ordered by oldest attempt. Targets are re-selected
after waiting for a background permit, since caches and deadlines can change.
The period p is a positive `verification_refresh_seconds`, or
`max(verifier_cache_seconds - verifier_request_timeout_seconds,
verifier_cache_seconds / 2, 1)` by default (240 seconds with defaults). The
half-TTL floor normally limits background verification to two starts per cache
TTL, so a long verifier timeout cannot make refresh continuous while leaving
half the TTL for a replacement verification to finish before expiry. Zero
disables refresh. The lead is `max(TTL - p, 0)`,
and warm entries become due at the capped expiry minus that lead. Successful
external and ACI-service cache TTLs begin at verification start. NEAR AI and Chutes failure
TTLs begin when verification reports the failure. ACI-service caps expiry at keyset `not_after`,
rechecked when verification completes; appraisal uses the wall clock after the
response. Cold requests and background refresh share its single-flight lock.

All tasks share `upstream_verification_concurrency` permits (default 4);
request-time verification is independent. After success the normal next start
is the previous start plus p. For a cached result with a freshness deadline,
the earlier of that start and the capped expiry minus the lead wins. With a
300-second TTL and a 60-second lead, evidence expiring 120 seconds after the
start triggers refresh at 60 seconds instead of 240. This uses the remaining
cache lifetime at completion, so verification time counts toward the interval.
If the previous refresh already started inside the lead window, the next
attempt waits until the earlier of normal start and expiry to avoid repeatedly
refreshing the same deadline. Cacheless verifiers keep the normal interval.

A failed refresh with a valid cache entry can retry once before expiry. It samples
a delay uniformly from one-quarter to one-half of the remaining validity, subject
to the normal refresh lead. A delay under one second or another failure defers
the retry to expiry while the entry is valid. Success resets the allowance.
If there is no valid entry, it retries at start plus p. For Chutes, a retry
within the unavailable-evidence TTL reuses the cached failure. NEAR AI and
Chutes preserve a current verification when evidence is unavailable. NEAR AI
replaces its cached verification immediately on an explicit model name mismatch
because the upstream returned a different model identity.
On Unix, cancellation or timeout kills an external verifier's process group,
including bridge subprocesses, and reaps the child.

Warmth is best-effort within capacity: replacements must complete before expiry;
under sustained upstream overload cold targets may get no background retry,
while requests still verify on demand. A previously successful target found cold
at refresh start logs a warning with upstream and model. Every forward enforces
the current channel binding against its connection.

## Request-time flow

For a constrained request, the gateway follows this sequence:

1. Resolve the candidate upstream and the body that would be forwarded.
2. Obtain a cached successful verifier event or perform verification.
3. Require a verified result.
4. Admit at one timestamp: persist/acquire current attested sessions, require
   `established_at <= admitted_at < expires_at`, and apply any `aci_session_ids`
   allowlist. This admission also runs for verified requests without pins.
5. Connect through a client that enforces the verified channel binding.
6. Forward the prompt only after the binding is satisfied.
7. Record the admitted verification event and selected session in the signed
   receipt, with `served_at = admitted_at` for the committed attempt. Keep its
   lease while the response or draft is pending, then extend session retention
   through the receipt's actual publication deadline before storing the receipt.

If evidence expires between verification and admission, including while the
session store acquires a lease, the gateway drops the leases and retries
verification once through the normal single-flight path. A concurrent refresh
can supply the replacement. Admission checks the replacement against the same
session pins before sending any request. If the verifier reports failure on retry,
the original route policy applies. Required verification returns HTTP 503.
Optional verification permits forwarding with a failed verification receipt.
A replacement that also expires during admission returns HTTP 503. A fresh
session outside the supplied pins yields HTTP 412. Expired caller-supplied
events fail verification directly. Session listings omit expired evidence.

TLS SPKI bindings are enforced by the pinned TLS client. Chutes and 0G E2EE public-key bindings are enforced by the provider backend when it selects and encrypts to a verified instance.

## Binding mismatch and reverification

A channel-binding mismatch can indicate normal rotation or an attack. The gateway treats it as a state change that must be verified again. Invalidation covers the whole cached event for every provider verifier, including `aci-service`, except Chutes.

1. Invalidate the cached verifier event owned by the gateway.
2. Run a fresh verification that bypasses the cache.
3. Release the failed attempt's leases and obtain a new admission, reapplying
   pins. Retry only if the new result verifies and its binding can be enforced;
   the receipt uses the successful retry's admission.
4. Repeat for a later mismatch, up to two fresh verifications per candidate.
5. Treat a mismatch after the second fresh verification as terminal for that candidate, and leave the cache entry invalidated.

Chutes invalidates only the instances the failed attempt was admitted to, and
only in the verification that admitted them. Verified sibling instances keep
serving if the fresh verification cannot obtain evidence. Evidence that is
obtained and rejected invalidates them too. A mismatch that arrives after a
newer verification, or after a cached unavailable-evidence failure, reuses that
result instead of verifying again. An invalidated instance returns with the next
successful verification; until then a request pinned to it gets HTTP 412 while
siblings remain verified.

Caller-supplied verification events are not placed in the gateway cache, so the gateway does not invalidate or silently replace them.

For a request with an explicit session allowlist, the allowlist is applied again to the freshly derived sessions. A rotated binding therefore cannot pass by citing its historical session identifier.

## Chutes provider sessions

Chutes has a second lifecycle because its router discovers a changing set of attested instances. `session_refresh_seconds` sets the proactive provider-session refresh cadence; see [Upstream fields](configuration-reference.md#upstream-fields) for its default.

The session refresh job uses the current cached verified event to refresh model
session nonces through the Chutes backend. It logs one `upstream provider
session refresh finished` line per model. Without a current verification it
reports `failed` with reason `no current verification` and leaves attestation
to requests and background verification. If the backend finds a channel-binding
mismatch, the manager forces a verifier refresh before it counts the session as
refreshed. That result is `refreshed_via_verifier`, and it always reports
`refreshed_nonces: 0`, even when the verifier recorded fresh nonces.

This provider-session refresh is separate from the general verifier cache refresh. One maintains instance discovery and nonces; the other renews the attestation result used to authorize those instances.

The Chutes chute-id cache and nonce pool survive a reload when the upstream's
entire configuration is unchanged. Changing any field creates a new store.

Provider-session material is subordinate to the verification result. A pooled
nonce cannot extend trust after verification expires, and every selected
instance must still match a current verified E2EE-key binding.

Chutes' `/e2e/instances` returns a sample of instances, and only nonces for
instances in the verified key set are usable. More
`chutes_e2ee_discovery_rounds` widen that overlap but cannot make it
deterministic, so the pool can run short while verification is healthy.

For each request, the Chutes backend:

1. Resolves the provider model to a chute ID, with a five-minute local cache.
2. Removes one unexpired, single-use nonce whose instance ID and E2EE public-key
   digest match the current verified binding set.
3. Refills the pool through verified instance discovery when no matching nonce
   remains.
4. Encrypts the request to the selected instance, as described in
   [Encrypted transport](providers/chutes/verification.md#encrypted-transport).

The pool uses the provider's `nonce_expires_in` value when present and a
55-second fallback otherwise. Expired entries are discarded, and selecting a
nonce removes it from the pool. The model cache and nonce pools are in memory;
a process restart rebuilds them through background refresh or the next request.

A dated live probe on 2026-05-18 observed roughly 138 to 145 seconds for cold
Chutes evidence verification and roughly one second for warmed small prompts.
A short 120 requests-per-minute stage and a 25-request burst completed without
provider `429` responses. These measurements are a lower bound from one model
and account, not a current latency or throughput guarantee. They explain why
background verification and session refresh keep evidence discovery off the normal
request path.

To measure warmed Chutes throughput across several nonce lifetimes, run the
rate probe against a provider matrix that contains one Chutes entry:

```bash
python3 scripts/live_e2e/chutes_rate_probe.py \
  --providers-file /tmp/chutes-provider.json \
  --provider chutes \
  --stage 120@0.5 \
  --stage 180@0.333 \
  --burst-concurrency 20 \
  --warmup 1 \
  --keep-going-after-429 \
  --port 0
```

Each `--stage` is `COUNT@INTERVAL_SECONDS`, and `--port 0` picks a free port.
Besides provider `429` responses, watch whether session refresh keeps the nonce
pool filled after the first minute and whether any request falls back to slow
evidence discovery. For the `--providers-file` layout, see
[Provider matrix format](live-e2e-test-suite.md#provider-matrix-format).

## Failover interaction

Middleware mode can evaluate several candidate routes. Verification failure on a route required to be attested makes that candidate ineligible. The router can try another eligible candidate without forwarding the prompt to the failed one.

After a request reaches an upstream, the gateway fails over on the provider statuses and capacity signals listed in [Middleware failover behavior](api-reference.md#middleware-failover-behavior), and can retry capacity-failed candidates once after a short delay.

Each candidate goes through its own verification and binding checks. A verified event for one upstream never authorizes another.

## Operational signals

Use these surfaces when diagnosing lifecycle behavior:

- gateway logs for refresh, invalidation, and binding-mismatch messages;
- `GET /v1/aci/sessions` for current materialized sessions;
- `GET /v1/admin/upstreams` for redacted active configuration and its digest;
- `GET /v1/metrics` for gateway-owned request metrics;
- the receipt's `upstream.verified` events for the decision made on a specific request.

Do not infer a successful current verification from the mere presence of an unexpired session. Sessions are audit artifacts. The request path obtains and enforces current verifier state independently.
