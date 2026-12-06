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

1. Computes `expected = SHA256(nonce || e2e_pubkey)` over the provider's exact string concatenation.
2. Reads `report_data` from the TDX quote at byte offset `48 + 520` and requires its first 32 bytes to equal `expected`. The upper 32 bytes hold a hash of the attestation proxy certificate's public key, which step 7 checks. [Chutes quote verification source](https://github.com/chutesai/chutes-api/blob/3b5609f4/api/server/util.py#L1235-L1265)
3. Rejects the TDX debug attribute.
4. Fetches DCAP collateral and verifies the quote with `dcap_qvl`.
5. Requires the verified MRTD and RTMR0-3 to match one of the fetched measurement profiles, and keeps that profile's `gpu_count` and `expected_gpus`. If several profiles match and disagree on these values, they stay unknown.
6. Records the TCB status returned by the quote verifier.
7. Checks the signed attestation body. The chute pod assembles the instance's evidence response. Chutes' attestation proxy inside the VM relays it, signs it with an RSA key created in the VM at boot, and returns the body as `attested_body` with `signature` and `certificate`. The adapter verifies the RSA-PKCS1v15-SHA256 signature over the decoded body, and requires SHA-256 of the certificate's public key (DER SPKI) to equal bytes 32-63 of `report_data`. The body's quote must equal the verified quote, and its `nonce` must equal the request nonce. sek8s names the quote field `quote`; releases before October 2026 name it `tdx_quote`. The GPU evidence comes from the body's `nvtrust_evidence`. The top-level `gpu_evidence` field is not signed, and the adapter never sends it to NVIDIA. [Proxy signing source](https://github.com/chutesai/sek8s/blob/3a74f23/src/attestation-proxy/attestation_proxy/signing.py#L69-L76), [evidence schema](https://github.com/chutesai/chutes-api/blob/3b5609f4/api/server/schemas.py#L55-L75)
8. Posts the signed GPU evidence to NVIDIA NRAS with `expected` as the nonce. The platform token must carry a valid ES384 signature from NVIDIA's published JWKS, the NRAS issuer, the platform subject, an unexpired time, `eat_nonce` equal to `expected`, and a true `x-nvidia-overall-att-result`. It lists a SHA-256 digest of each per-GPU token. The adapter requires one per-GPU token for each GPU in the evidence, each matching its digest and signed by NVIDIA. Each GPU must pass on its own: `eat_nonce` equals `expected`, `measres` is `success`, the report signature and report nonce checks are true, the architecture check is true, secure boot is on, debug is disabled, and its device ID (`ueid`) differs from every other GPU's. [NVIDIA NRAS JWKS](https://docs.api.nvidia.com/attestation/reference/nras-jwks-api)
9. Reads each GPU's confidential-computing mode from its SPDM measurement response. These are the same bytes whose GPU signature NRAS verified in step 8. Following NVIDIA's verifier, opaque-data field 36 holds the mode: `0` single-GPU passthrough (`spt`), `1` multi-GPU passthrough (`mpt`), `2` Protected PCIe (`ppcie`). A report with opaque-data version 0 has no mode field, so the mode stays unread. [NVIDIA opaque-data parser](https://github.com/NVIDIA/nvtrust/blob/78e7aa5/guest_tools/gpu_verifiers/local_gpu_verifier/src/verifier/attestation/spdm_msrt_resp_msg.py#L258-L377)

An instance produces a binding only if steps 1 through 5 succeed. At least one instance binding is required for the provider result to be `verified`. A wrong nonce or a substituted E2EE key fails step 2 with `Chutes E2EE key binding does not match report_data`, and a tampered quote fails DCAP signature verification.

Steps 7 to 9 are supplemental. A failure leaves the instance's GPU facts unverified and keeps its binding. Each instance records these GPU facts in `provider_claims.instance_gpu`:

| Key | Value |
| --- | --- |
| `gpu_evidence_present` | The instance returned GPU evidence, signed or not. |
| `gpu_evidence_signed` | Step 7 passed. |
| `gpu_evidence_count` | Number of GPUs in the signed evidence, or `null` without it. |
| `gpu_verified` | Step 8 passed for every GPU in the signed evidence. |
| `gpu_evidence_machine_bound` | Always `false`. The chute pod assembles the evidence, so a pass does not show the GPUs are attached to this VM. See [Accelerators](#accelerators). |
| `gpu_evidence_nonce_matched` | The NRAS platform token's nonce equals `expected`, or `null` without a signed NRAS answer. |
| `gpu_arch` | Architecture named in the signed evidence. |
| `gpu_multi_gpu_mode` | The mode from step 9 when every GPU reports the same one: `spt`, `mpt`, or `ppcie`. `mixed` when they differ, `null` when step 8 failed or any mode is unread. |
| `profile_gpu_count` | `gpu_count` of the matched profile, or `null`. |
| `profile_expected_gpus` | `expected_gpus` of the matched profile, or `null`. |

The fleet-level `gpu_verified` is true only when every verified instance's is.
The fleet-level `gpu_evidence_machine_bound` is always `false`.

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
| `no_unattested_accelerators` | Never asserted. Refuted as verifier-derived for 8×H200, whose GPUs report Protected PCIe mode. Unknown otherwise, including 8×B200, 8×B300, and 8×RTX PRO 6000. See [Accelerators](#accelerators). |
| `os_known_good` | Unknown. The verifier does not classify the OS image. |
| `serving_software_known_good` | Unknown. |
| `model_weights_provenance` | Unknown. |

The bridge records a stale TCB status instead of rejecting it. Relying parties that require a current TCB must reject the refuted session claim.

### Accelerators

The claim follows each instance's own GPU facts:

| Result | When | Hardware seen in live checks, 2026-12-06 |
| --- | --- | --- |
| Refuted | The evidence is signed and bound, NRAS passed every GPU, and they report Protected PCIe mode. In that mode NVLink traffic between GPUs is not encrypted and passes through NVSwitches. Chutes' VM launcher passes those NVSwitches into the VM, and Chutes serves no NVSwitch evidence. | 8×H200 |
| Unknown | Everything else. | 8×B200 and 8×B300: all 8 GPUs pass in multi-GPU mode. 8×RTX PRO 6000: each instance's evidence covers only its own GPU, 1 of the VM's 8. |

NVIDIA supports single-GPU mode with one GPU per VM, multi-GPU mode on Blackwell with encrypted NVLink, and Protected PCIe on Hopper with unencrypted NVLink. [NVIDIA confidential computing release notes](https://docs.nvidia.com/confidential-computing/release-notes/r595-trd1.md), [sek8s GPU profiles](https://github.com/chutesai/sek8s/blob/3a74f23/src/chutes-cvm/chutes_cvm/guest/gpu/profiles.py#L172-L316)

8×B200 and 8×B300 stay unknown even when the evidence covers every GPU in multi-GPU mode. Nothing in the attested VM shows that the evidence comes from the VM's own GPUs, or that the GPU set stays fixed:

- **The chute pod assembles the GPU evidence.** The attestation proxy signs whatever the chute's evidence endpoint returns. The signature shows the attested VM relayed the body for this request, not which GPUs produced it. The running pod image is not in the quote. The measured VM only requires a cosign signature from Chutes' own key, and Chutes builds the images, so only Chutes can vouch for the pod. A pod could return another machine's GPU evidence. [Proxy relay source](https://github.com/chutesai/sek8s/blob/3a74f23/src/attestation-proxy/attestation_proxy/service.py#L370-L395)
- **No boot-time GPU gate.** The VM sets the GPUs ready for confidential work at boot without attesting them first. [nvidia-tee unit](https://github.com/chutesai/sek8s/blob/3a74f23/ansible/guest/roles/gpu/tasks/device-setup.yml#L510-L525)
- **PCI hotplug is on.** The guest kernel and the VM's PCIe root ports keep hotplug enabled. NVIDIA's driver lets a GPU added after boot inherit the ready state without attestation.

Two changes on Chutes' side would let the claim be asserted. Measured code in the VM must bind the GPU evidence to the quote, for example a digest of the evidence in `report_data`, or attest every GPU in a measured boot gate as Tinfoil and dstack do. The measured VM configuration must also turn PCI hotplug off.

The GPU count the adapter records comes from Chutes' measurement feed. RTMR0 covers the VM's PCI layout, including GPU and switch root ports, and the feed maps each measurement to a `gpu_count`. The feed is not signed, so the count is Chutes' published statement about the layout behind the measurement. [sek8s measurement guide](https://github.com/chutesai/sek8s/blob/v1.5.0/docs/reproducing-measurements.md)

## Limitations

- Middleware injects a per-user, provider-separated `cache_salt` into text-generation bodies before receipt hashing and Chutes encryption. Caller salt strings only subdivide the user's partition. Passthrough to vLLM is an observed provider behavior, not an attestation-backed cache-isolation guarantee. See the [live isolation observation](../../prefix-cache-isolation.md#observed-enforcement) and [disposable-CVM runbook](../../cache-salt-cvm-test.md). Hermetic coverage: `cargo test --test middleware_completion cache_salt`.
- The adapter uses Chutes' public measurement feed as its allowlist. It falls back to the deprecated feed on HTTP 404, 405, 410, or 501. Both feeds returned the same measurement tuples in [round 2](review.md#round-2-2026-11-23-pst). The public Chutes API source omits release-candidate profiles from the legacy feed, including those for debug builds. [Chutes measurement source](https://github.com/chutesai/chutes-api/blob/3b5609f4/api/server/router.py#L485-L522), [sek8s measurement guide](https://github.com/chutesai/sek8s/blob/v1.5.0/docs/reproducing-measurements.md)
- GPU evidence is supplemental. When signed GPU evidence is available after
  the CPU and E2EE-key checks, the adapter fetches the JWKS once with a
  five-second limit and shares it across the instance checks. The whole GPU
  step gets up to ten seconds and stops sooner if needed to leave two seconds
  for the verifier to exit. Failed, missing, unsigned, and timed-out GPU
  results leave `gpu_verified` false. A verified CPU and E2EE-key binding
  remains eligible.
- A passing GPU result shows the attested VM relayed genuine
  confidential-computing GPU evidence for this nonce. It does not show which
  machine's GPUs produced it, or that those GPUs served the request.
  `gpu_evidence_machine_bound: false` says so explicitly. To know that every
  GPU seeing the plaintext is attested, rely on `no_unattested_accelerators`.
- Measurement matching does not prove which model weights are loaded.
- Instance discovery and evidence endpoints are provider-controlled and rate-limited. `/e2e/instances` limits aggressively: the default three discovery rounds can trigger a `429` on a cold chute, and `chutes_e2ee_discovery_rounds: "1"` is gentler.

## Reproduce

Run the hermetic checks with `uv run --locked python tests/provider_verifier/session_material_soundness.py`.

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
