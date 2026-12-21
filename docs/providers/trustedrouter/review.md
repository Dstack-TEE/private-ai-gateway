# TrustedRouter gateway review

Date: 2026-11-30 PST (provider self-assessment).

> [!NOTE]
> This is the provider's **self-assessment** against the
> [audit criteria](../audit-criteria.md), submitted with the adapter. It is not
> an independent maintainer audit. Use [verification.md](verification.md) for
> the current adapter algorithm, typed claims, and limitations.

Operator: TrustedRouter (Lore-Hex).
Endpoints probed: `https://api.confidential.trustedrouter.com`,
`https://api.trusted.trustedrouter.com`, and `https://api.trustedrouter.com`.
Trust metadata: `https://trust.trustedrouter.com/gcp-release.json`.

Source repository inspected:

- [`Lore-Hex/quill-cloud-proxy`](https://github.com/Lore-Hex/quill-cloud-proxy)
  (source-available under Business Source License 1.1) at live rolling commits
  `96002b317480cb7108b748ea1c9b05affb938fab` and
  `e6c260de8c1cebfc841a294e442b23366f581f94`.

## Verdict

**Decision pending.** The adapter verifies the live TrustedRouter Google Cloud
Confidential Space gateway origins with pinned container image digests and
enforced `tls_spki_sha256` channel binding. Independent maintainer review is
still required for:

1. downstream confidential-provider verification and routing inside
   `quill-cloud-proxy` (criterion 3);
2. GCP IAM and Workload Identity Federation (WIF) policy on the Cloud KMS key
   used to wrap the shared ACME TLS certificate cache (criterion 1);
3. pre-rollout measurement publication and cosign bundle signing for
   `gcp-release.json` (criterion 7); and
4. reproducible OCI image builds and Google Confidential Space OS/platform
   provenance (criterion 13).

## Trust boundary

TrustedRouter's GCP Confidential Space gateway is a **router**
(`AttestationScope::PerRouter`). The attested boundary is the measured
container workload running inside Google Cloud Confidential Space (observed on
Intel TDX).

- On `https://api.trustedrouter.com`, the gateway routes across 600+ models
  including non-TEE cloud providers unless the caller specifies a restricted
  route or `provider.min_privacy`. Gateway attestation alone on this origin
  does **not** establish that downstream model inference runs in a TEE.
- On `https://api.confidential.trustedrouter.com` and
  `https://api.trusted.trustedrouter.com`, the measured enclave binary
  (`enclave-go/cmd/enclave/confidential_host.go`) enforces a mandatory
  downstream privacy floor (`confidential` or `trusted`) and rejects requests
  asking for lower tiers or disallowed endpoints with HTTP 400.

Independent audit of `quill-cloud-proxy`'s downstream confidential-provider
adapters and routing policy is required before admitting even the restricted
hostnames for strict end-to-end confidential inference.

## Criteria

### 1. Workload identity

- **Met by the adapter:** Fresh 32-byte challenge nonce per verification,
  RS256 signature verification against Google Confidential Space JWKS
  discovered from `https://confidentialcomputing.googleapis.com/.well-known/openid-configuration`,
  `swname == "CONFIDENTIAL_SPACE"`, `secboot == true`,
  `dbgstat == "disabled-since-boot"`, supported confidential `hwmodel`, and
  mandatory operator pinning of `submods.container.image_digest` via
  `accepted_subjects` (`gcp-cs-image:sha256:<64 lowercase hex>`).
- **Trust root note:** Hardware TDX/SEV quote verification is performed by
  Google's Confidential Space Attestation Service, which signs the OIDC JWT.
  Because Private AI Gateway verifies Google's JWT signature rather than raw
  Intel/AMD DCAP collateral directly, `tee_attested` is mapped as
  `verifier_derived`, never `hardware_proven`.
- **TLS key custody (open for review):** In
  `enclave-go/cmd/enclave/acme_cache_gcp.go`, the measured image obtains ACME
  certificates inside Confidential Space and shares them across regional
  replicas through a KMS-wrapped GCS cache
  (`quill-cloud-proxy-acme-sealed-v1`, wrapped by Cloud KMS key
  `projects/quill-cloud-proxy/locations/us-central1/keyRings/trusted-router-tls/cryptoKeys/acme-workload-wrap-v2`,
  accessed through Confidential Space WIF provider
  `//iam.googleapis.com/projects/44325983244/locations/global/workloadIdentityPools/trustedrouter-batch/providers/confidential-space`).
  **TODO:** Maintainer review of the GCP Cloud KMS IAM bindings and WIF
  attribute conditions is required to confirm that only production
  non-debugged, measured images can unwrap TLS keys and to document operator
  IAM blast radius.

### 2. Channel binding

- **Met by the adapter:** The bridge opens one WebPKI-verified HTTPS connection
  to the gateway origin, reads the peer TLS leaf certificate DER on that same
  socket, verifies that `SHA-256(leaf_cert_der)` appears in the verified JWT's
  `eat_nonce`, and derives `tls_spki_sha256` from those exact certificate
  bytes. Private AI Gateway enforces `tls_spki_sha256` on every forwarded
  inference request through `SpkiPinVerifier`.
- **Live multi-IP observation (2026-11-30 PST):** All six DNS A records for
  each origin (`136.114.130.79`, `136.86.243.25`, `34.147.64.245`,
  `34.6.80.98`, `34.61.237.149`, `35.230.107.173`) served one consistent leaf
  certificate per hostname, matching the leaf bound in `/attestation`.

### 3. Gateway soundness

- **Host-level floor:** `enclave-go/cmd/enclave/confidential_host.go` restricts
  `api.confidential.trustedrouter.com` and `api.trusted.trustedrouter.com` to
  an explicit endpoint allowlist and enforces `min_privacy="confidential"` or
  `min_privacy="trusted"` with no ordinary-provider fallback.
- **Open for review (TODO):** Downstream provider discovery, attestation
  checking, TLS/E2EE pinning, retry/failover handling, and control-plane
  route authorization inside `quill-cloud-proxy` have not been independently
  audited by Private AI Gateway maintainers. Non-TEE providers exist in the
  same multi-provider binary (`enclave-go/Dockerfile.enclave.gcp.multi`) for
  the unrestricted `api.trustedrouter.com` origin.

### 4. Model selection

- The adapter is router-scoped (`AttestationScope::PerRouter`) and does not
  trust `/v1/models` catalog metadata as attestation proof.
- **Limitation:** TrustedRouter's `/attestation` endpoint is gateway-scoped and
  does not commit to a specific requested model ID or downstream serving
  instance. Routing pools such as `trustedrouter/auto`, `trustedrouter/zdr`,
  `trustedrouter/e2e`, and `trustedrouter/trusted` dynamically select models;
  operators who want fixed model routing should configure explicit canonical
  model IDs and verify downstream routing policy during review.

### 5. Privacy boundary

- **Launch policy in image:** `enclave-go/Dockerfile.enclave.gcp.multi` sets
  `LABEL "tee.launch_policy.log_redirect"="never"` (disabling Confidential
  Space launcher stdout/stderr forwarding) and restricts environment overrides
  to `QUILL_GCP_REGION,QUILL_API_HOST,QUILL_GCP_ACME_TASK,QUILL_USAGE_HEARTBEAT`.
  `gcp-release.json` declares `prompt_output_storage: false`,
  `control_plane_prompt_access: false`, and
  `client_telemetry_content_free: true`.
- **Open for review (TODO):** Independent source audit of logging, billing
  settlement (`QUILL_SETTLE_OUTBOX_BUCKET`), error handling, and control-plane
  calls (`TR_CONTROL_PLANE_BASE_URL=https://trustedrouter.com`) is required to
  verify no plaintext prompts, completions, files, or tool payloads leave the
  trust boundary.

### 6. Runtime policy

- **Met by the adapter:** Requires `secboot == true`,
  `dbgstat == "disabled-since-boot"`, `swname == "CONFIDENTIAL_SPACE"`,
  supported confidential `hwmodel`, non-`Revoked` TCB status, and an exact
  operator-pinned `submods.container.image_digest`.
- **Measured launch policy:** The Dockerfile fixes `TR_CONTROL_PLANE_BASE_URL`,
  `QUILL_ENCLAVE_TLS=true`, `QUILL_TLS_MODE=acme`, and
  `tee.launch_policy.log_redirect=never` inside the measured OCI image, while
  permitting four launch overrides (`QUILL_GCP_REGION`, `QUILL_API_HOST`,
  `QUILL_GCP_ACME_TASK`, `QUILL_USAGE_HEARTBEAT`).

### 7. Release and measurement updates

- **TODO (blocks strict inclusion).** `https://trust.trustedrouter.com/gcp-release.json`
  publishes `accepted_image_digests`, `accepted_image_references`,
  `source_commit`, and `release_state` (`"rolling"` during deploys), and the
  adapter supports listing multiple pins in `accepted_subjects` across rolling
  releases.
- **Observed gap on 2026-11-30 PST:** While
  `https://trust.trustedrouter.com/aws-release.json.bundle` returned HTTP 200,
  `https://trust.trustedrouter.com/gcp-release.json.bundle` and
  `image-digest-gcp.txt.bundle` returned HTTP 404. Cosign bundle publication
  for GCP releases and an advance pre-rollout publication window remain open.

### 8. Lease lifecycle

- Met by Private AI Gateway's standard router-scoped verifier cache and
  non-destructive background refresh. No provider-specific session material is
  held. TrustedRouter has no reviewed `session_material_version` profile, so
  re-verifications remain evidence-sensitive.

### 9. Request fidelity

- **TODO:** Authenticated end-to-end chat, streaming, tool-calling, structured
  outputs, and error-path tests through a running Private AI Gateway (using
  `scripts/live_e2e/run.py`) have not yet been recorded in this review.

### 10. Load balancing and cache

- Trust boundary is a multi-region GCP Managed Instance Group fleet behind
  regional IPs sharing one pinned TLS certificate per hostname. Per-instance
  endpoints are not exposed, and `cache_salt` is not injected or claimed.

### 11. Receipts

- Met by the adapter: `evidence.data` preserves the exact consumed JWT, peer
  TLS leaf certificate DER, and Google JWKS JSON in one `multipart/mixed` data
  URI with its `sha256:` digest. TrustedRouter's own `inference-receipt/1`
  response receipts are not consumed by this adapter.

### 12. Negative checks

- Covered hermetically by `tests/provider_verifier/trustedrouter_soundness.py`
  (`cargo test --test trustedrouter_bridge`): tampered RS256 signature, wrong
  signing key, unknown `kid`, `alg: none`/`HS256`, `crit` header, RSA key under
  2048 bits, expired/not-yet-valid JWT, wrong `iss`/`aud`/`swname`,
  `secboot: false`, debug enabled, unsupported `hwmodel`, `Revoked` TCB,
  unpinned `image_digest`, untrusted `jwks_uri` host, replayed challenge nonce,
  and swapped peer TLS leaf certificate.
- Live negative checks (2026-11-30 PST):
  - Placeholder pin on `https://api.confidential.trustedrouter.com` failed
    closed with `provenance_not_accepted` and reported the observed digest.
  - Unauthenticated `POST /v1/chat/completions` with
    `{"provider":{"min_privacy":"any"}}` on
    `https://api.confidential.trustedrouter.com` returned HTTP 400
    `confidential_privacy_required`.
  - Unauthenticated `POST /v1/chat/completions` with
    `{"provider":{"min_privacy":"confidential","allow_fallbacks":true}}` on
    `https://api.trusted.trustedrouter.com` returned HTTP 400
    `trusted_privacy_required`.

### 13. Source and platform provenance

- **TODO (blocks strict inclusion).**
  - **Software provenance:** `Lore-Hex/quill-cloud-proxy` is source-available
    under BSL 1.1 and pins Dockerfile base images by SHA-256 digest, but
    reproducible builds mapping `source_commit` to `submods.container.image_digest`
    and Sigstore/cosign provenance bundles for `gcp-release.json` are not yet
    verified.
  - **Platform/OS provenance:** Confidential Space OS (`swversion: ["261100"]`)
    and underlying TDX/SEV firmware are attested through Google's Attestation
    Service rather than pinned to a reproducible OS build.

### 14. Platform TCB freshness

- **Met by the adapter (within Google's JWT surface):** `Revoked`
  `tdx.gcp_attester_tcb_status` is rejected (`policy_rejected`). Other reported
  statuses are preserved and mapped to a `verifier_derived` tri-state
  `tcb_up_to_date` claim (`UpToDate` asserted, any other status refuted, absent
  unknown). Live Intel TDX nodes reported `UpToDate`
  (`gcp_attester_tcb_date: 2025-05-14T00:00:00Z`,
  `tcb_evaluation_data_number: 19`).

## Live probe (2026-11-30 PST)

The bridge (`scripts/private_ai_provider_verifier.py`) was run directly against
all three live origins with the two published rolling digests from
`https://trust.trustedrouter.com/gcp-release.json`:

- `gcp-cs-image:sha256:4d3779abfc121270efbc96b94a43c9273850f4b6ee61e0f8b2b5b53663796ea4` (`gcp-release-96002b31`)
- `gcp-cs-image:sha256:2b0ce7ee1b2745e4494a82693d676da20f2f905054b494e853345df2dad0c24d` (`gcp-release-e6c260de`)

| Origin | Result | Observed digest | Observed SPKI SHA-256 | Hardware / TCB |
| --- | --- | --- | --- | --- |
| `https://api.confidential.trustedrouter.com` (placeholder pin) | Failed (`provenance_not_accepted`) | `sha256:4d3779ab…96ea4` | — | — |
| `https://api.confidential.trustedrouter.com` | Verified (`router`) | `sha256:4d3779ab…96ea4` (`us-central1-b`) | `2f6aebfa…af217` | `GCP_INTEL_TDX`, `UpToDate` (`eval=19`) |
| `https://api.trusted.trustedrouter.com` | Verified (`router`) | `sha256:4d3779ab…96ea4` (`us-east4-a`) | `d4cffbfb…f300e` | `GCP_INTEL_TDX`, `UpToDate` (`eval=19`) |
| `https://api.trustedrouter.com` | Verified (`router`) | `sha256:2b0ce7ee…c24d` (`us-west1-a`) | `e7e118b6…eb2c4` (matched `openssl s_client`) | `GCP_INTEL_TDX`, `UpToDate` (`eval=19`) |

Authenticated inference through a local gateway with a dstack socket was not
run in this probe.

## Hard reject conditions

| Condition | Status |
| --- | --- |
| No enforceable channel binding | Clear: `tls_spki_sha256` derived from attested leaf cert and enforced by `SpkiPinVerifier`. |
| Plaintext leaves the boundary | Open: `api.trustedrouter.com` can route to non-TEE providers; `api.confidential.trustedrouter.com` and `api.trusted.trustedrouter.com` enforce a confidential/trusted floor, pending independent audit of downstream routing, logging, and KMS/WIF custody. |
| Unverified model path | Open: gateway attestation does not independently attest downstream models; depends on audited gateway downstream verification (criterion 3). |
| Catalog metadata as proof | Clear: `/v1/models` is not used by the verifier. |
| Aliases select an unrelated model | Open: router-scoped attestation does not commit to a model ID; pool aliases route dynamically unless operators pin canonical model IDs. |
| Debug bypass without pin change | Clear: `dbgstat == "disabled-since-boot"` and `secboot == true` are mandatory; container digest is pinned. |
| Unpublished measurement swaps | Adapter fails closed on unpinned digests; pre-rollout publication and GCP `.bundle` signing are TODO (criterion 7). |
| Verifier fails open | Clear: every verification step gates and fails closed. |
| No model-scoped evidence | Router-scoped provider; requires gateway soundness audit under criterion 3. |
| Semantic post-processing | Open: live inference fidelity through the gateway not yet tested (criterion 9). |

## Open questions for maintainers

1. Should strict admission restrict `base_url` to
   `api.confidential.trustedrouter.com` / `api.trusted.trustedrouter.com`, or
   leave origin choice to operator policy while documenting the difference?
2. Is `gcp-cs-image:sha256:<hex>` in `accepted_subjects` the preferred pin
   format for Google Cloud Confidential Space providers, or would maintainers
   prefer `accepted_image_digests`?
3. What level of GCP WIF / Cloud KMS IAM evidence is needed to evaluate the
   sealed ACME certificate cache under criterion 1?
