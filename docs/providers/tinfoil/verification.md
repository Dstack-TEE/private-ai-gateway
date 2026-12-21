# Tinfoil verification

The Tinfoil adapter uses Tinfoil's official Python SDK to verify its confidential model router and pins the router's attested TLS public key.

| Property | Value |
| --- | --- |
| Attestation scope | Router |
| Verifier | `scripts/provider_verifier/tinfoil.py` using `tinfoil.EnclaveHTTPClient` |
| Verifier ID | `private-ai-verifier/tinfoil/v1` |
| Enforced binding | `tls_spki_sha256` |
| Source repository | `tinfoilsh/confidential-model-router`, overridable with `provider_options.tinfoil_repo` (another repository leaves `no_unattested_accelerators` unknown) |

## Verification algorithm

The bridge calls `EnclaveHTTPClient(host, EitherPin(repo, repo)).ensure_verified()`.
The default repository and registry project both name the confidential model
router, matching the [SDK router pin](https://github.com/tinfoilsh/tinfoil-python/blob/v0.16.1/src/tinfoil/_router.py).
The client sends a fresh nonce to `/.well-known/tinfoil-attestation?nonce=<hex>`.
It sends no inference and needs no API key or persistent cache secret.

The [verifier](https://github.com/tinfoilsh/tinfoil-python/blob/v0.16.1/src/tinfoil/verifier/README.md)
checks the envelope, provenance, CPU quote (SEV-SNP or TDX) and policy.
The bridge requires verified facts, router scope, an endorsed TLS key and any
configured pin match. The v3 document can carry either type of collateral.

| Verified facts | Evidence and session claims |
| --- | --- |
| `config is None` (v2 code release) | `config_repo`, `release_tag` and `release_digest` identify the Sigstore-verified router build. |
| Registry config (v3) | `attestation_format: "v3"`, `config_project` (the SDK name `/org/project/revision`), `config_digest` (`sha256:<hex>`) and `config_registry_id` identify the approved config. `runtime_repo`, `runtime_tag` and `runtime_digest` identify its endorsed runtime. |

Both paths emit `verification_steps` and record the SDK freshness deadline in
evidence. The SDK exposes platform-specific registers. `code_fingerprint`
uses the SNP launch value or SHA-256 of the compact, key-sorted TDX measurement
JSON including the platform, when code registers are present. This can differ
from the previous multi-platform fingerprint. Use the verified subject for pins.

## Router configuration facts

The public [fetch_attestation hook](https://github.com/tinfoilsh/tinfoil-python/blob/v0.16.1/README.md)
uses the bridge's bounded HTTPS fetcher to retain the exact document verified
by the SDK. It accepts up to 32 MiB with a 30-second request timeout.

For v2 releases the bridge independently verifies the `code` collateral's
Sigstore DSSE bundle. It first asks Sigstore to refresh the production trust
root, then falls back to the cached or packaged root if refresh fails. Sigstore
needs writable user cache and data directories for its local TUF files.
Verification requires Rekor inclusion, the router's GitHub Actions workflow URI on a
GitHub-hosted runner, the exact verified tag ref and the verified release
SHA-256 subject. The signed multiplatform predicate must match the verified
SNP launch register or both TDX RTMR1 and RTMR2. The decoded YAML must hash
to the kernel command line's `tinfoil-config-hash`. [Release policy](https://github.com/tinfoilsh/tinfoil-python/blob/v0.16.1/src/tinfoil/verifier/_endorsement/_common.py).

For v3 configs the bridge checks the captured `crypto_material` TLS fingerprint
against the verified key and hashes the exact decoded bytes of
`tinfoil-config` collateral field `data.config_base64` against the verified
config digest. It reads these [JSON fields](https://github.com/tinfoilsh/tinfoil-config/blob/fa5f77cf6e985390bd63e0fba395516d981ca228/testdata/full.json).

| Fact | Meaning |
| --- | --- |
| `router_gpus` | Top-level integer `gpus`, default 0. |
| `router_debug` | True if any `containers[]` entry has a `DEBUG` secret, bare environment name, `DEBUG` value other than false or 0 in `env`, or a `-debug` or `--debug` flag in `command` or `entrypoint`. |

A reference-only entry, failed binding check or unreadable config leaves both
facts absent. A missing or unverifiable release bundle has the same effect.
`no_unattested_accelerators` stays unknown. The bridge allows up to 10 seconds for
optional release checks, including Sigstore trust root refresh, and reserves
the final two seconds of the request budget for returning the result. On
timeout or trust root failure, the gateway logs a warning and keeps the
verified router binding while both facts stay absent. The bundle and config
come from the attestation document itself.

## Release pins

Set `accepted_subjects` to one or more reviewed subjects. A v2 result matches
`tinfoil-release:sha256:<64 lowercase hex>` using `release_digest`. A v3 result
matches `tinfoil-config:sha256:<64 lowercase hex>` using `config_digest`, like
[ProjectPin with a config digest](https://github.com/tinfoilsh/tinfoil-python/blob/v0.16.1/README.md).
With any Tinfoil pins configured, a missing or unlisted subject fails with
`provenance_not_accepted`. Release-only lists reject registry configs. Add a
reviewed config pin alongside release pins before the router switches. With
neither prefix configured, SDK verification and the router and channel checks suffice.

## Channel binding and forwarding

The signed report binds the nonce and hashes of the crypto material and device evidence. The SDK reads the TLS SPKI fingerprint from the endorsed crypto material. The bridge emits that verified fingerprint as `tls_spki_sha256`.

The gateway compares the binding with the live HTTPS certificate before forwarding.
All models behind the same Tinfoil router share the verifier cache and session.
The served model remains a receipt field. When the admitted router's final
response includes a `Tinfoil-Enclave` value of 1 to 256 bytes, the gateway
records it in the signed `upstream.tinfoil_enclave` receipt event. This is the
router's report about the selected replica, with no independent gateway
attestation of that replica.

## Session reuse

TDX and SNP verification returns an SDK summary that omits the authenticated
quote and security-relevant platform attributes. The adapter declares that this
evidence does not bind platform state. The gateway gives each fresh verifier run
a local round token and retains it on cache hits, separating session fingerprints
across independent rounds even when summaries match. The token is not added to
provider evidence, sessions or receipts and does not expose hidden platform changes.
The SDK freshness deadline caps both verifier cache reuse and session
admission. See [verification freshness](../../upstream-verification-lifecycle.md#verification-freshness-and-session-validity).

See [session migration](../../attested-session-system.md#migration-pre-456-to-this-version)
for existing pins and rollback.

## Session claims

| Claim | Mapping |
| --- | --- |
| `tee_attested` | Asserted as hardware-proven from the official hardware verifier and bound TLS channel. |
| `tcb_up_to_date` | Asserted as verifier-derived. The TCB gate is the SDK's static minimum. The SDK exposes no separate vendor TCB status. |
| `serving_software_known_good` | Asserted as verifier-derived from the signed release or registry-approved config and endorsed runtime. |
| `no_unattested_accelerators` | Asserted as verifier-derived for a verified `tinfoilsh/confidential-model-router` release or registry config when `router_gpus` is 0, and `router_debug` is `false`. Otherwise unknown. See [Accelerators](#accelerators). |
| `os_known_good` | Unknown. The verifier does not classify the OS image. |
| `model_weights_provenance` | Unknown. |

### Accelerators

The session reaches Tinfoil's router, which forwards plaintext to model
enclaves, so the claim has to cover both.

The gateway requires the router repository or registry project, zero GPUs
and debug off. Debug mode can enable `LOCAL_MCP_ENDPOINT_*` overrides that reach
unattested endpoints. The model enclave portion of the claim relies on the
router code enforcing model trust anchors and on the model CVM verifying every
GPU at boot. The gateway receives no individual replica GPU reports.

## Tamper results

In the 2026-06 soundness pass, each of these tampered reports from
`inference.tinfoil.sh` (decompress the SEV report, flip a byte, recompress,
verify) failed with `Attestation signature verification failed`, because the
AMD signature covers the whole report:

- changed `report_data`;
- changed measurement; and
- changed signature.

## Limitations

- Middleware sends a per-user, provider-separated `user_cache_secret` on text-generation requests. Router `v0.0.193` sets `CACHE_SALT_ENABLED: "true"` in its measured `tinfoil-config.yml`. The gateway accepts later signed releases, which could change that policy. The router uses the secret and the authenticated caller identity to derive its own salt. Caller `cache_salt` strings only subdivide the user's partition, and the gateway strips raw caller cache fields. See the [live isolation observation](../../prefix-cache-isolation.md#observed-enforcement) and [disposable-CVM runbook](../../cache-salt-cvm-test.md). Hermetic coverage: `cargo test --test middleware_completion cache_salt`.
- The gateway delegates the hardware, TCB, and source-provenance checks to
  [Tinfoil SDK 0.16.1](https://github.com/tinfoilsh/tinfoil-python/tree/v0.16.1), pinned in `pyproject.toml` and `uv.lock`.
- The default path proves the confidential router channel. Per-model TEE coverage, including the model enclaves' GPU attestation, depends on the verified router's own model-enclave policy and is not independently recorded by this gateway.
- Verification needs egress to the router attestation endpoint. Refreshing the trust root for v2 router facts also uses Sigstore TUF endpoints.
- The adapter does not establish model-weight provenance in the ACI session claims.

## Reproduce

From the repository root:

```sh
request_hash="sha256:$(printf '0%.0s' {1..64})"
jq -n --arg hash "$request_hash" '{
  api_version: "aci.provider-verifier.request.v1",
  provider: "tinfoil",
  upstream_name: "tinfoil-live",
  url_origin: "https://inference.tinfoil.sh",
  model_id: "gpt-oss-120b",
  forwarded_body_hash: $hash,
  required: true,
  timeout_seconds: 300
}' | uv run python scripts/private_ai_provider_verifier.py
```

See the dated [router admissions review](review.md) for the inspected provider revision and its admission conditions.
