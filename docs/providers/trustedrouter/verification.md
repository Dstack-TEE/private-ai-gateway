# TrustedRouter verification

The `trustedrouter` adapter verifies a TrustedRouter gateway origin running
inside Google Cloud Confidential Space (Intel TDX or AMD SEV-SNP) and pins the
gateway's attested TLS public key.

| Property | Value |
| --- | --- |
| Provider configuration | `"provider": "trustedrouter"` |
| Attestation scope | Router |
| Verifier | `scripts/provider_verifier/trustedrouter.py` through the provider-verifier bridge |
| Verifier ID | `private-ai-verifier/trustedrouter/v1` |
| Attestation evidence | Google Cloud Confidential Space RS256 OIDC JWT (`iss: https://confidentialcomputing.googleapis.com`) verified against Google's OIDC JWKS |
| Workload identity | Operator pin over `submods.container.image_digest` (`gcp-cs-image:sha256:<64 lowercase hex>`) |
| Enforced binding | `tls_spki_sha256`, derived from the peer TLS leaf certificate whose SHA-256 is committed in `eat_nonce` on the same HTTPS connection |
| Evidence endpoint | `<base_url>/attestation?nonce=<64 lowercase hex>` |

## Required configuration

```json
{
  "name": "trustedrouter-confidential",
  "provider": "trustedrouter",
  "base_url": "https://api.confidential.trustedrouter.com",
  "models": {
    "gpt-oss-120b": "openai/gpt-oss-120b"
  },
  "accepted_subjects": [
    "gcp-cs-image:sha256:<64 lowercase hex>"
  ],
  "bearer_token": "<provider API key>"
}
```

The gateway refuses to load a `trustedrouter` entry unless:

- `base_url` is `https://api.confidential.trustedrouter.com` or
  `https://api.trusted.trustedrouter.com` (a root HTTPS origin without user
  info, path, query, fragment, or non-default port);
- `accepted_subjects` is non-empty and every entry has the form
  `gcp-cs-image:sha256:<64 lowercase hex>`.

TrustedRouter serves the same GCP Confidential Space gateway image on two
TEE-only origins with different gateway-enforced downstream privacy floors:

| Origin | Gateway-enforced downstream policy |
| --- | --- |
| `https://api.confidential.trustedrouter.com` | Rejects requests below `provider.min_privacy="confidential"` (`confidential_privacy_required`, HTTP 400); no non-TEE cloud fallback permitted. |
| `https://api.trusted.trustedrouter.com` | Rejects requests below `provider.min_privacy="trusted"` (`trusted_privacy_required`, HTTP 400); restricts endpoints to `/v1/chat/completions`, `/v1/messages`, and `/v1/responses`. |

The same image also serves `https://api.trustedrouter.com`, which can route to
non-TEE providers, so it cannot back a `trustedrouter` upstream and the gateway
refuses it in configuration. Use a plain model ID that has a route at the
chosen privacy level, not a `trustedrouter/*` routing pool.

During a rolling TrustedRouter release (`release_state: "rolling"` in
`https://trust.trustedrouter.com/gcp-release.json`), the fleet can serve two
measured container digests at once. List every reviewed digest in
`accepted_subjects` so verification succeeds across all replicas without
disabling pinning.

To inspect the digest currently served by an endpoint, run the bridge with a
placeholder pin (see [Tests and reproduction](#tests-and-reproduction)). The
failure reports `observed_subject`, `observed_image_digest`, and
`observed_image_reference`. Review the release before adding a pin: a pin is an
acceptance decision, not a formality. Reviewing a release means checking the
confidential route table compiled into that image, which decides which
downstream providers count as `confidential` or `trusted`.

## Verification algorithm

For an uncached verification, the adapter:

1. Refuses if `accepted_subjects` is empty or malformed, or if `url_origin` is
   not `https://api.confidential.trustedrouter.com` or
   `https://api.trusted.trustedrouter.com`.
2. Generates a fresh 32-byte random lowercase hex challenge nonce.
3. Opens one WebPKI-verified HTTPS connection to `url_origin`, reads the peer
   TLS leaf certificate DER from that socket, and sends
   `GET /attestation?nonce=<nonce>` over the same socket with redirects
   disabled and a 128 KiB response cap.
4. Fetches Google Confidential Space OIDC discovery metadata from
   `https://confidentialcomputing.googleapis.com/.well-known/openid-configuration`
   with redirects disabled and a 64 KiB cap, requires `issuer` to equal
   `https://confidentialcomputing.googleapis.com`, pins `jwks_uri` to an
   allowed Google HTTPS host (`www.googleapis.com` or
   `confidentialcomputing.googleapis.com`, no userinfo, query, fragment, or
   non-443 port), and fetches the JWKS with redirects disabled and a 256 KiB
   cap.
5. Parses the three-segment ASCII JWT and verifies its `RS256` signature
   against the matching RSA JWK (`kid`, key size ≥ 2048 bits, `alg` absent or
   `RS256`, `use` absent or `sig`). Rejects any other `alg` or any `crit`
   header.
6. Validates token lifetime: integer `exp` strictly greater than current UTC
   time, and optional integer `nbf` within 60 seconds of current time.
7. Requires exact Confidential Space posture claims:
   - `iss == "https://confidentialcomputing.googleapis.com"`
   - `aud` (string or list) contains `"quill-cloud"`
   - `swname == "CONFIDENTIAL_SPACE"`
   - `secboot == true`
   - `dbgstat == "disabled-since-boot"`
   - `hwmodel` in `{"GCP_INTEL_TDX", "GCP_AMD_SEV_SNP"}` (plain SEV and SEV-ES
     are rejected because they do not protect memory integrity against the host)
8. When `tdx.gcp_attester_tcb_status` is present, rejects `"Revoked"` (case-insensitive)
   and records the reported status for session claims.
9. Requires `submods.container.image_digest` to be `sha256:<64 lowercase hex>`
   and requires `gcp-cs-image:<image_digest>` to match an entry in
   `accepted_subjects`.
10. Requires `eat_nonce` to contain both:
    - the exact 64-hex challenge nonce sent in step 3; and
    - `SHA-256(peer_cert_der)` of the exact peer TLS leaf certificate read from
      that same HTTPS connection in step 3.
11. Parses `peer_cert_der`, computes `SHA-256(SubjectPublicKeyInfo)`, and emits
    a `tls_spki_sha256` channel binding with `attested_scope: "router"`.

Every step gates. There are no supplemental-only gates inside the bridge.

## Channel binding and forwarding

TrustedRouter's GCP Confidential Space gateway (`enclave-go/internal/attestation/attestation_gcp.go`)
places `SHA-256(leaf_cert_der)` and the caller's challenge nonce in the
Confidential Space launcher's `nonces[]` list, which Google signs into
`eat_nonce`. The adapter verifies that the exact leaf certificate served on the
`/attestation` TLS connection is committed in `eat_nonce`, then derives
`tls_spki_sha256` from those exact certificate bytes.

Private AI Gateway's `OpenAICompatibleBackend` pins that `tls_spki_sha256` on
every forwarded HTTPS request via `SpkiPinVerifier`. A certificate rotation or
off-TEE TLS terminator fails closed until a fresh attestation succeeds.

All models configured on one `trustedrouter` upstream share the router verifier
cache and attested session. The Rust scope seam refuses a bridge result that
declares `model` scope or omits `attested_scope`.

Middleware does not inject `cache_salt` for `trustedrouter`; prompt-cache
isolation across tenants is not claimed.

## Evidence

`evidence.data` is a `multipart/mixed` data URI containing the three exact byte
blobs the verifier consumed, and `evidence.digest` is `sha256:` over the
decoded multipart payload:

| Part (`Content-ID`) | Exact bytes preserved |
| --- | --- |
| `<attestation>` | Raw response body from `GET <origin>/attestation?nonce=<nonce>` (the ASCII RS256 JWT; note the live server sends `Content-Type: application/cbor`) |
| `<tls-leaf-cert>` | Raw DER bytes (`application/pkix-cert`) of the peer TLS leaf certificate observed on the attestation connection |
| `<jwks>` | Raw JSON bytes fetched from Google's `jwks_uri` |

An auditor can re-verify the RS256 signature, every JWT claim, the leaf
certificate hash in `eat_nonce`, and the derived `tls_spki_sha256` offline from
`evidence.data` alone.

## Provider claims recorded

| Key | Value |
| --- | --- |
| `trust_boundary` | `trustedrouter-gcp-confidential-space-gateway` |
| `evidence_scope` | `router` |
| `attestation_issuer` | `https://confidentialcomputing.googleapis.com` |
| `attestation_audience` | `quill-cloud` |
| `hwmodel` | Reported GCP hardware model (for example `GCP_INTEL_TDX`) |
| `swname` | `CONFIDENTIAL_SPACE` |
| `swversion` | Confidential Space image version array when present (for example `["261100"]`) |
| `support_attributes` | Confidential Space support attributes when present (for example `["LATEST", "STABLE", "USABLE"]`) |
| `secboot` | `true` |
| `dbgstat` | `disabled-since-boot` |
| `accepted_subject` | Matched `gcp-cs-image:sha256:<hex>` pin |
| `image_digest` | Verified `submods.container.image_digest` |
| `image_reference` | Reported `submods.container.image_reference` when present |
| `env_override` | Reported `submods.container.env_override` when present. The image digest does not cover launch-time override values. |
| `tls_cert_sha256` | SHA-256 of the verified peer TLS leaf certificate DER |
| `tls_spki_sha256` | SHA-256 of the verified peer TLS leaf SPKI |
| `eat_nonce_matched` | `true` |
| `tls_cert_bound_in_eat_nonce` | `true` |
| `tcb_status` | `tdx.gcp_attester_tcb_status` when reported (for example `UpToDate`) |
| `tcb_date` | `tdx.gcp_attester_tcb_date` when reported |
| `tcb_evaluation_data_number` | `tdx.tcb_evaluation_data_number` when reported |
| `jwt_kid` | Verified Google JWK `kid` |
| `jwt_exp` | Verified JWT `exp` Unix timestamp |
| `gce_instance_sub` | Reported GCE instance URI (`sub`) when present |

## Session claims

| Claim | Mapping |
| --- | --- |
| `tee_attested` | Asserted as `verifier_derived` from the Google-signed Confidential Space OIDC JWT and bound gateway TLS channel. Not `hardware_proven`, because the gateway verifies Google's signed attestation token rather than raw Intel/AMD DCAP collateral directly. |
| `tcb_up_to_date` | Tri-state `verifier_derived` from `tcb_status` (`tdx.gcp_attester_tcb_status`): asserted for `UpToDate`, refuted for any other reported status, unknown when absent (for example on AMD SEV-SNP tokens without a `tdx` block). |
| `serving_software_known_good` | Asserted as `verifier_derived`, naming the matched operator `accepted_subject` container image pin. |
| `no_unattested_accelerators` | Unknown. Gateway attestation covers the CPU TEE router, not the downstream enclaves and accelerators that see the plaintext. |
| `os_known_good` | Unknown. Google Confidential Space OS image provenance is not traced to a reproducible build by this adapter. |
| `model_weights_provenance` | Unknown. |

## Limitations

- **Gateway boundary only; downstream model providers vary.** This adapter
  proves the TrustedRouter GCP Confidential Space gateway image and its TLS
  channel. It does not independently verify downstream model providers, GPUs,
  or weights. On `https://api.confidential.trustedrouter.com` and
  `https://api.trusted.trustedrouter.com`, downstream TEE enforcement depends
  on the pinned `quill-cloud-proxy` binary and its own downstream verifier and
  routing policy.
- **Google Attestation Service trust root.** Unlike DCAP-direct adapters,
  hardware quote verification is delegated to Google Cloud's Confidential Space
  Attestation Service (`confidentialcomputing.googleapis.com`). A relying party
  must trust Google's attestation signing keys and Confidential Space launcher.
- **Provenance is operator-pinned, not reproducible-build verified.** Pinning
  `gcp-cs-image:sha256:<hex>` prevents unapproved container images from
  verifying, but the adapter does not check Sigstore/cosign bundles or rebuild
  the OCI image from source.
- **ACME TLS key custody relies on GCP WIF and Cloud KMS.** Across GCP
  Confidential Space replicas, TrustedRouter shares ACME TLS certificates
  through a KMS-wrapped GCS cache (`acme-workload-wrap-v2`) gated by
  Confidential Space Workload Identity Federation. Key custody therefore
  depends on the GCP IAM and WIF policy on that KMS key, which the gateway
  cannot verify from the JWT alone; see the [dated review](review.md).
- **No TLS exporter binding across separate connections.** The bridge verifies
  same-connection TLS leaf certificate binding on `/attestation` and hands
  `tls_spki_sha256` to Private AI Gateway for subsequent inference connections;
  RFC 9266 `tls-exporter` binding is not checked across separate connections.
- **No evidence-independent session reuse.** TrustedRouter has no reviewed
  `session_material_version` profile, so each re-verification with a fresh
  nonce seals a new attested session.
- **TrustedRouter inference receipts are not verified here.** TrustedRouter
  can return `inference-receipt/1` EdDSA JWS receipts in
  `x-inference-receipt` or final SSE chunks; Private AI Gateway issues its own
  ACI receipts citing the verified router session and does not parse or verify
  TrustedRouter's response receipts.

## Tests and reproduction

Run the hermetic bridge soundness suite:

```sh
cargo test --test trustedrouter_bridge
```

It runs `tests/provider_verifier/trustedrouter_soundness.py`, which generates
ephemeral RSA-2048 keys and X.509 leaf certificates and checks real RS256
verification, lifetime validation, Confidential Space posture gates, revoked
TCB rejection, image digest pinning, fresh nonce and live leaf cert binding,
SPKI derivation, multipart evidence preservation, and router scope.

| Input | Outcome |
| --- | --- |
| Valid TDX JWT, pinned image digest, bound nonce + peer leaf cert | Verified with `tls_spki_sha256`, router scope, and exact multipart evidence (`attestation`, `tls-leaf-cert`, `jwks`). |
| Rolling deploy with two pinned digests and list `aud` | Verified. |
| AMD SEV-SNP JWT without `tdx` block | Verified without `tcb_status` (`tcb_up_to_date` stays `unknown`). |
| `GCP_AMD_SEV` or `GCP_AMD_SEV_ES` `hwmodel` | Rejected (`policy_rejected`). |
| `https://api.trustedrouter.com` or any other origin | Rejected (`verifier_misconfigured`). |
| `OutOfDate` TCB | Verified with `tcb_status: OutOfDate` (`tcb_up_to_date` refuted in Rust). |
| `Revoked` TCB | Rejected (`policy_rejected`). |
| Missing or malformed pin, plain HTTP origin, path or userinfo in origin | Rejected (`verifier_misconfigured`). |
| Unreachable attestation/JWKS, oversized body, malformed JSON/JWT | Rejected (`evidence_unavailable` / `evidence_invalid`). |
| Non-Google or non-HTTPS `jwks_uri` | Rejected. |
| Tampered signature, wrong RSA key, unknown `kid`, `alg: none`/`HS256`, `crit` header, RSA key < 2048 bits | Rejected (`quote_invalid`). |
| Expired JWT (`exp <= now`), non-integer `exp`, future `nbf` beyond skew | Rejected (`evidence_invalid`). |
| Wrong `iss` | Rejected (`quote_invalid`). |
| Wrong `aud`, `swname`, `secboot: false`, `dbgstat != disabled-since-boot`, unsupported `hwmodel` | Rejected (`policy_rejected`). |
| Unpinned `image_digest` | Rejected (`provenance_not_accepted`) with `observed_subject`, `observed_image_digest`, and `observed_image_reference`. |
| Replayed/missing challenge nonce or swapped peer TLS leaf cert | Rejected (`binding_mismatch`). |

Rust coverage: `src/aggregator/upstream_config/tests.rs` (origin and
`gcp-cs-image:sha256:` pin validation, per-router scope, no `cache_salt`),
`src/aci/verifier/tests.rs` (bridge seam, lowercased pin forwarding, router
cache sharing across models, refusal of `model` scope),
`src/aggregator/service/claims.rs` (verifier-derived claim mapping and refusal
of unreviewed session-material reuse), and `tests/aci_service_surface.rs`.

For a live verifier probe (no API key is required for `/attestation`), start
with a placeholder pin to inspect the live digest, then substitute the reviewed
`gcp-cs-image:sha256:<hex>` digest(s) from
`https://trust.trustedrouter.com/gcp-release.json`:

```sh
request_hash="sha256:$(printf '0%.0s' {1..64})"
jq -n \
  --arg origin 'https://api.confidential.trustedrouter.com' \
  --arg model 'trustedrouter/e2e' \
  --arg pin 'gcp-cs-image:sha256:0000000000000000000000000000000000000000000000000000000000000000' \
  --arg hash "$request_hash" \
  '{
    api_version: "aci.provider-verifier.request.v1",
    provider: "trustedrouter",
    upstream_name: "trustedrouter-live",
    url_origin: $origin,
    model_id: $model,
    forwarded_body_hash: $hash,
    required: true,
    timeout_seconds: 60,
    provider_options: {
      ("trustedrouter_accepted_subject:" + $pin): "true"
    }
  }' | uv run python scripts/private_ai_provider_verifier.py
```

See the dated [self-assessment review](review.md) for the inspected revisions,
live probe results, and open audit items.
