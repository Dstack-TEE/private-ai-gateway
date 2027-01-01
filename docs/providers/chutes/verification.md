# Chutes verification

The Chutes adapter verifies each discovered TDX instance and encrypts provider traffic to that instance's attested ML-KEM public key.

| Property | Value |
| --- | --- |
| Attestation scope | Per instance |
| Verifier | `scripts/provider_verifier/chutes.py` through the provider-verifier bridge |
| Verifier ID | `private-ai-verifier/chutes/v1` |
| Enforced binding | `e2ee_public_key_sha256` |
| Transport | ML-KEM-768, HKDF-SHA256, and ChaCha20-Poly1305 over `/e2e/invoke` |

See [Private Chutes configuration](configuration.md) for dedicated origins and chute-ID pins.

## Verification algorithm

The adapter resolves the model's chute ID and fetches three documents from the Chutes API:

- the accepted measurement profiles from `/servers/tdx/measurements`, with
  `/servers/tee/measurements` as a fallback for deployments that lack the TDX route;
- nonce-bound instance evidence from `/chutes/{chute_id}/evidence?nonce=<random>`; and
- the E2EE instances and their public keys from `/e2e/instances/{chute_id}`.

The bridge caps the decoded body of each response before parsing JSON. The
limits are 1 MiB for measurements and 40 MiB each for instance evidence and
each round of public-key discovery. Oversized responses fail with
`evidence_invalid`. In public sampling the largest measurements response
was 73,197 bytes and the largest instance evidence response was 1,469,516
bytes. Public-key discovery requires Chutes credentials.

The adapter compares `tee_type` case-insensitively and skips evidence tagged
with another type. Evidence with a missing or null tag must pass the same TDX
checks. For each eligible instance with evidence and an E2EE public key, the
adapter runs these checks.

1. Rejects the TDX debug attribute.
2. Fetches DCAP collateral and verifies the quote with `dcap_qvl`.
3. Requires the verified MRTD and RTMR0-3 to match one of the fetched measurement profiles.
4. Computes `n = SHA256(nonce || e2e_pubkey)` over the provider's exact string concatenation, and takes the VM image version from the matched profile, never from the unsigned evidence JSON. A profile without a valid version is rejected.
   - Before 1.6.0, the evidence must carry no `workload`, and `expected` is `n`.
   - From 1.6.0, the evidence must carry a `workload` whose `chute_id` is the requested chute and whose `config_id` is the one `/e2e/instances` lists for the instance. `expected` is `SHA256(n || image_digest || SHA256(chute_id) || SHA256(config_id) || SHA256(gpu_evidence_raw) || SHA256(nvswitch_evidence_raw))` over raw bytes. [Chutes report_data layout](https://github.com/chutesai/sek8s/blob/9cc25b07742307204c7a0e2c44bc231c32299272/docs/tee-verification.md#key-concepts)
5. Reads `report_data` from the TDX quote at byte offset `48 + 520` and requires its first 32 bytes to equal `expected`. The upper 32 bytes hold a hash of the attestation proxy certificate's public key, which step 7 checks. [Chutes quote verification source](https://github.com/chutesai/chutes-api/blob/3b5609f4/api/server/util.py#L1235-L1265)
6. Records the TCB status returned by the quote verifier.
7. Reads the GPU evidence from the signed body. The chute pod assembles the instance's evidence response, and Chutes' attestation proxy in the VM relays it as `attested_body`, signed with an RSA key created in the VM at boot. The adapter verifies the RSA-PKCS1v15-SHA256 `signature` with the `certificate`, and requires SHA-256 of the certificate's public key (DER SPKI) to equal bytes 32-63 of `report_data`. The body's quote (`quote`, or `tdx_quote` from older sek8s releases) must equal the verified quote, and its `nonce` must equal the request nonce. The GPU evidence is the body's `gpu_evidence`, named `nvtrust_evidence` before VM image 1.6.0. The unsigned top-level `gpu_evidence` is never sent to NVIDIA. [Proxy signing source](https://github.com/chutesai/sek8s/blob/3a74f23/src/attestation-proxy/attestation_proxy/signing.py#L69-L76)
8. Posts the signed GPU evidence to NVIDIA NRAS with `n` as the nonce, in both `report_data` layouts. It verifies the platform JWT's ES384 signature against NVIDIA's published JWKS and checks the issuer, platform subject, and expiry. It records a positive supplemental result only when the signed `x-nvidia-overall-att-result` is true and `eat_nonce` equals `n`. [NVIDIA NRAS JWKS](https://docs.api.nvidia.com/attestation/reference/nras-jwks-api)
9. When NRAS passes, reads each GPU's mode from its SPDM measurement report, the bytes NRAS just verified. Following NVIDIA's verifier, opaque-data field 36 holds it: `0` single-GPU (`spt`), `1` multi-GPU (`mpt`), `2` Protected PCIe (`ppcie`). [NVIDIA opaque-data parser](https://github.com/NVIDIA/nvtrust/blob/78e7aa5/guest_tools/gpu_verifiers/local_gpu_verifier/src/verifier/attestation/spdm_msrt_resp_msg.py#L258-L377)

An instance produces a binding only if steps 1 through 5 succeed. At least one instance binding is required for the provider result to be `verified`. A wrong nonce, a substituted E2EE key, or a changed workload or raw evidence string fails step 5 with `Chutes E2EE key binding does not match report_data`, and a tampered quote fails DCAP signature verification.

Steps 7 to 9 are supplemental: a failure leaves the GPU facts unverified and keeps the binding. Each instance records them in `provider_claims.instance_gpu`, next to `gpu_evidence_present`, `gpu_evidence_nonce_matched` and `gpu_arch`:

| Key | Value |
| --- | --- |
| `gpu_evidence_signed` | Step 7 passed. |
| `gpu_verified` | NRAS accepted the signed evidence (step 8). Unsigned evidence is never checked, so it stays `false`. |
| `gpu_evidence_machine_bound` | Always `false`. The chute pod assembles the evidence, so a pass does not show the GPUs are attached to this VM. |
| `gpu_multi_gpu_mode` | `spt`, `mpt` or `ppcie` when every GPU reports the same mode, `mixed` when they differ, `null` when step 8 failed or a mode is unread. |

The fleet-level `gpu_verified` is true only when every verified instance's is. The fleet-level `gpu_evidence_machine_bound` is always `false`.

## Channel binding and forwarding

The binding contains the instance ID, the `chutes-ml-kem-768` algorithm label, and `SHA256(decoded public key bytes)`. The TDX report-data check proves that the evidence nonce and public key belong to the verified instance.

The backend selects only an instance present in the current verified binding set, using a single-use nonce issued for that instance. [Chutes provider sessions](../../upstream-verification-lifecycle.md#chutes-provider-sessions) describes the nonce pool and its refresh.

Each verified instance becomes its own attested session. Fleet membership changes do not change an unchanged instance's session ID.

## Encrypted transport

The gateway encrypts the whole provider request to the selected instance and sends it to `<chutes_e2ee_api_base>/e2e/invoke`, which defaults to `https://api.chutes.ai`. The TLS connection to that origin is ordinary CA-validated TLS. Confidentiality comes from the encryption, not from a TLS pin. The implementation is in `src/aci/upstream/chutes/crypto.rs`.

For the request, the gateway:

1. Generates a fresh ML-KEM-768 response key pair and adds its public key to the JSON body as `e2e_response_pk`.
2. Encapsulates to the instance's attested ML-KEM-768 public key.
3. Derives a 32-byte key with HKDF-SHA256, using the shared secret as input key material, the first 16 bytes of the ML-KEM ciphertext as salt, and `e2e-req-v1` as info.
4. Gzips the JSON body and encrypts it with ChaCha20-Poly1305 under a random 12-byte nonce.
5. Posts `ML-KEM ciphertext || nonce || ciphertext` as `application/octet-stream`, with `X-Chute-Id`, `X-Instance-Id`, `X-E2E-Nonce`, `X-E2E-Stream`, and `X-E2E-Path` headers.

Only the gateway holds the response private key, and it keeps a separate one for each request. The instance encrypts its answer to the response public key:

- **Buffered response.** The body has the same `ML-KEM ciphertext || nonce || ciphertext` layout. The gateway decapsulates with the response private key, derives the key with info `e2e-resp-v1`, decrypts, and gunzips.
- **Streaming response.** An `e2e_init` SSE event carries an ML-KEM ciphertext. The gateway decapsulates it and derives one stream key with info `e2e-stream-v1`. Each later `e2e` event carries `nonce || ciphertext`, which decrypts to one plaintext SSE event. A chunk before `e2e_init` is rejected. `usage` data text passes through, and an `e2e_error` event becomes an `error` event. The outer SSE envelope uses the shared `sse-stream` decoder with a 16 MiB block cap. Generated application events use the library encoder; incomplete outer blocks are discarded, and invalid UTF-8 fails the stream. These framing rules do not bypass ML-KEM initialization or chunk authentication.

The gateway decrypts before receipt finalization, so the receipt's response hash covers the plaintext returned to the client. A key digest mismatch, a malformed blob, or an authentication failure rejects that attempt.

## Session claims

| Claim | Mapping |
| --- | --- |
| `tee_attested` | Asserted as hardware-proven from the verified TDX quote and bound E2EE channel. |
| `tcb_up_to_date` | Hardware-proven from the instance's TCB status: asserted for `UpToDate`, refuted for any other reported status, unknown when absent. |
| `no_unattested_accelerators` | Never asserted. Refuted as verifier-derived for 8×H200; unknown otherwise. See [Accelerators](#accelerators). |
| `os_known_good` | Unknown. The verifier does not classify the OS image. |
| `serving_software_known_good` | Unknown. |
| `model_weights_provenance` | Unknown. |

The bridge records a stale TCB status instead of rejecting it. Relying parties that require a current TCB must reject the refuted session claim.

### Accelerators

Chutes never asserts `no_unattested_accelerators`, on any hardware:

- **The chute pod assembles the GPU evidence.** The attestation proxy signs whatever the chute's evidence endpoint returns, so the signature shows the attested VM relayed the body, not which machine's GPUs produced it. The pod image is not in the quote; the VM only requires a cosign signature from Chutes' own key, so only Chutes can vouch for the pod. [Proxy relay source](https://github.com/chutesai/sek8s/blob/3a74f23/src/attestation-proxy/attestation_proxy/service.py#L370-L395)
- **No boot-time GPU gate.** The VM marks its GPUs ready for confidential work at boot without attesting them. [nvidia-tee unit](https://github.com/chutesai/sek8s/blob/3a74f23/ansible/guest/roles/gpu/tasks/device-setup.yml#L510-L525)
- **PCI hotplug is on.** NVIDIA's driver lets a GPU added after boot inherit the ready state without attestation.

The claim could be asserted if measured code in the VM bound the GPU evidence to the quote, for example a digest of it in `report_data`, or attested every GPU in a measured boot gate as Tinfoil and dstack do, and the measured VM configuration turned PCI hotplug off.

These points describe VM images before 1.6.0. From 1.6.0 the quote binds the pod's image digest and the GPU evidence, but the adapter's accelerator claim does not rely on that yet: no review has covered the new image's evidence collection, GPU gate, or hotplug setting.

8×H200 is refuted. When the signed, NRAS-verified GPUs report Protected PCIe mode, NVLink traffic between them is not encrypted and passes through NVSwitches, whose evidence the adapter does not check. 8×B200 and 8×B300 (multi-GPU mode) and 8×RTX PRO 6000 (single-GPU mode) stay unknown. [NVIDIA confidential computing release notes](https://docs.nvidia.com/confidential-computing/release-notes/r595-trd1.md), [sek8s GPU profiles](https://github.com/chutesai/sek8s/blob/3a74f23/src/chutes-cvm/chutes_cvm/guest/gpu/profiles.py#L274-L316)

## Limitations

- Middleware injects a per-user, provider-separated `cache_salt` into text-generation bodies before receipt hashing and Chutes encryption. Caller salt strings only subdivide the user's partition. Passthrough to vLLM is an observed provider behavior, not an attestation-backed cache-isolation guarantee. See the [live isolation observation](../../prefix-cache-isolation.md#observed-enforcement) and [disposable-CVM runbook](../../cache-salt-cvm-test.md). Hermetic coverage: `cargo test --test middleware_completion cache_salt`.
- The adapter uses Chutes' public measurement feed as its allowlist. It falls back to the deprecated feed on HTTP 404, 405, 410, or 501. Both feeds returned the same measurement tuples in [round 2](review.md#round-2-2026-11-23-pst). The public Chutes API source omits release-candidate profiles from the legacy feed, including those for debug builds. [Chutes measurement source](https://github.com/chutesai/chutes-api/blob/3b5609f4/api/server/router.py#L485-L522), [sek8s measurement guide](https://github.com/chutesai/sek8s/blob/v1.5.0/docs/reproducing-measurements.md)
- The workload's image digest is bound to the quote but not compared with the digests Chutes publishes at `/chutes/image_digests`, so a session does not show that an instance runs the published image. The digest stays in the recorded evidence.
- From VM image 1.6.0, the quote also binds the NVSwitch evidence. The adapter checks that binding but does not verify the evidence with NVIDIA, and it leaves `gpu_evidence_machine_bound` false on every version.
- GPU evidence is supplemental. When signed GPU evidence is available after the CPU
  and E2EE-key checks, the adapter fetches the JWKS once with a five-second
  limit and shares it across the instance checks. The whole GPU step gets up
  to ten seconds and stops sooner if needed to leave two seconds for the
  verifier to exit. Failed, missing, unsigned, and timed-out GPU results leave
  `gpu_verified` false. A verified CPU and E2EE-key binding remains eligible.
- A passing NRAS result shows the attested VM relayed genuine confidential-computing GPU evidence for the nonce, not which machine's GPUs produced it or that they served the request.
- Measurement matching does not prove which model weights are loaded.
- Instance discovery and evidence endpoints are provider-controlled and rate-limited. `/e2e/instances` limits aggressively: the default three discovery rounds can trigger a `429` on a cold chute, and `chutes_e2ee_discovery_rounds: "1"` is gentler.
- HTTP and connection errors when the verifier bridge fetches `/chutes/{chute_id}/evidence` or `/e2e/instances/{chute_id}` produce `evidence_unavailable`. The gateway's own `/e2e/instances` calls, which refill nonces, report the same errors as upstream status or transport errors and do not start this backoff. With no current verified entry, the gateway caches the failure for up to 60 seconds per verification key, capped by the background verification refresh lead when enabled. Session refresh skips cold targets and uses the cached binding to refresh nonces for warm targets. See the [verification lifecycle](../../upstream-verification-lifecycle.md#chutes-provider-sessions).

## Reproduce

Run the hermetic checks with `uv run --locked python tests/provider_verifier/session_material_soundness.py` and `uv run --locked python -m unittest scripts.live_e2e.tests.test_chutes_verifier`.
Run the backoff check with `cargo test chutes_caches_unavailable_evidence_across_requests_and_refresh`.

Set `PROVIDER_API_KEY` to your Chutes API key, then run this command in Bash
from the repository root.

```sh
request_hash="sha256:$(printf '0%.0s' {1..64})"
jq -n \
  --arg key "$PROVIDER_API_KEY" \
  --arg hash "$request_hash" \
  '{
    api_version: "aci.provider-verifier.request.v1",
    provider: "chutes",
    upstream_name: "chutes-live",
    url_origin: "https://api.chutes.ai",
    model_id: "moonshotai/Kimi-K3-TEE",
    forwarded_body_hash: $hash,
    required: true,
    timeout_seconds: 300,
    provider_options: {
      chutes_api_key: $key,
      chutes_e2ee_discovery_rounds: "1"
    }
  }' | uv run python scripts/private_ai_provider_verifier.py
```

The command prints evidence and public bindings. Treat its output as sensitive operational evidence even though it should not echo the credential.
