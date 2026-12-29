# Phala direct verification

The `phala-direct` adapter verifies a version 2 attestation report from a per-model Phala Inference Guard (PIG) or dstack-vllm-proxy origin. It is a compatibility path for services that do not expose canonical ACI reports.

| Property | Value |
| --- | --- |
| Attestation scope | Per model |
| Verifier | `scripts/provider_verifier/phala_direct.py` through the provider-verifier bridge |
| External dependency | dstack verifier at `DSTACK_VERIFIER_URL` (default `http://localhost:8080`) |
| Enforced binding | `tls_spki_sha256` |
| Evidence endpoint | `<base_url>/v1/attestation/report?version=2&signing_algo=ecdsa&nonce=<random>`. Production origins require the node bearer token. |

## Producer requirement

The adapter requires attestation version 2 with a custom-domain TLS SPKI bound into TDX report data. This layout was checked in PIG `v0.12.41` and dstack-vllm-proxy `v0.2.20`.

```text
report_data[0:32] = SHA256(signing_address || tls_cert_fingerprint)
report_data[32:64] = request nonce
```

`tls_cert_fingerprint` is the SHA-256 of the leaf certificate's SubjectPublicKeyInfo DER, and the report must return it. PIG reads the certificate from `TLS_CERT_PATH`, which can point to the dstack-ingress certificate. The adapter rejects a report without `tls_cert_fingerprint`.

This property is meaningful only when TLS private-key custody belongs to the attested workload, such as a dstack-ingress sidecar inside the CVM. An off-TEE TLS terminator breaks the intended custody claim even if the digest appears in the report.

## Verification algorithm

For each verification, the adapter:

1. Generates a 32-byte nonce and fetches the version 2 report, using the configured provider credential when present.
2. Requires a TDX quote, signing address, TLS fingerprint, and a matching echoed nonce when the report includes one.
3. Rejects a debug TD: the TUD byte of `TD_ATTRIBUTES` (quote offset 168) must be zero.
4. Sends the quote, event log, and VM configuration to the dstack verifier and requires `is_valid: true`. The dstack verifier replays the event log against the quote's RTMRs.
5. Requires `app_compose` and checks that `SHA256(UTF8(app_compose))` equals the `compose-hash` event in the verified event log. If configured, also requires the hash to match a [compose pin](#compose-pins).
6. Requires the dstack verifier's TCB status to be `UpToDate`. When the gateway's static config sets [`allow_stale_tcb`](../../configuration-reference.md#static-fields), any reported status except `Revoked` passes.
7. Resolves the attested dstack OS-image hash as described in [How the OS image is checked](#how-the-os-image-is-checked) and rejects a development image or a hash that does not resolve.
8. Requires the CVM to have booted its keys from an accepted [KMS](#kms) and, when configured, to run as an accepted [app ID](#app-id) under that KMS.
9. Checks the CVM's [GPUs](#gpus) against its attested GPU count.
10. Parses `report_data` from the verified quote and checks the signing-address, TLS-fingerprint, and nonce layout above.
11. Emits the report's TLS fingerprint as the channel binding.

## KMS

At boot, dstack OS records where the CVM got its keys as the RTMR3 runtime event `key-provider`. For a KMS, the payload names the KMS by its root CA public key, hex of the DER SubjectPublicKeyInfo:

```json
{"name":"kms","id":"3059301306072a8648ce3d0201..."}
```

The dstack verifier replays this event against the quote and returns the payload, hex-encoded, as `app_info.key_provider_info`. The adapter reads it only from there. It requires `name` `kms` and an `id` listed in the gateway's static [`accepted_dstack_kms_root_ca_public_keys`](../../configuration-reference.md#static-fields). A missing or unreadable key provider, a non-KMS provider, an unlisted key, and an empty list all fail verification.

By default the gateway accepts the Phala, Base, Ethereum and Fast Ethereum KMSes whose root CA public keys Phala Cloud publishes at [cloud.phala.com/reference-values](https://cloud.phala.com/reference-values). Setting the field replaces that list. For example, a gateway that accepts only the Phala KMS sets:

```json
{
  "accepted_dstack_kms_root_ca_public_keys": [
    "3059301306072a8648ce3d020106082a8648ce3d03010703420004e8e325a477b0bf22800dc927a46c68638938d283fe73d1f9028eeac7028193f3470122193875f598b7addc503e534712ab437b4120776bbac32ddf8897f844ee"
  ]
}
```

## App ID

A dstack client trusts the pair of key provider and app ID. The KMS and the app's on-chain policy behind that pair decide which composes, OS images, and devices may obtain the app's keys. The KMS check alone admits every app that KMS serves.

The dstack verifier replays the RTMR3 `app-id` event and returns it as `app_info.app_id`, lowercase hex without `0x`. The adapter requires it to be present and records it as the `app_id` claim.

When the gateway's static [`accepted_dstack_app_ids`](../../configuration-reference.md#static-fields) is set, the adapter also requires the app ID to be listed under the attested KMS root CA public key. An unlisted app ID, an app ID listed only under another KMS, and an empty object fail as `policy_rejected`. The runtime upstream table cannot set or widen this list; its `app-id:` subjects are ignored by this adapter.

The field is unset by default, which leaves the app ID unchecked so that existing deployments keep routing. Set it on any gateway that serves TEE-only routes. For example, a gateway that accepts one app under the Phala KMS sets:

```json
{
  "accepted_dstack_app_ids": {
    "3059301306072a8648ce3d020106082a8648ce3d03010703420004e8e325a477b0bf22800dc927a46c68638938d283fe73d1f9028eeac7028193f3470122193875f598b7addc503e534712ab437b4120776bbac32ddf8897f844ee": [
      "<40 lowercase hex app ID>"
    ]
  }
}
```

The adapter does not add OS-image, compose, or TCB pins for the app beyond the checks above. Those are governed by the KMS and app policy behind the pinned pair.

## GPUs

The dstack verifier rebuilds the boot measurements from `vm_config`, including `num_gpus`, so the quote binds the CVM's GPU count. dstack reads a missing `num_gpus` as 0.

A CVM with GPUs must carry dstack OS's boot-time GPU attestation. dstack OS attests every attached NVIDIA GPU with `nvattest`, stops the boot before key provisioning if that fails, and records the outcome as the RTMR3 runtime event `gpu-attestation`:

```json
{"version":3,"provider":"nvidia","devices":8,"cc_mode":"on","devtools":false,"dbgstat":"disabled","secboot":true,"evidence_sha256":"<sha256 of the nvattest output>"}
```

The adapter takes the first such event before `system-ready`, which apps cannot emit; the dstack verifier has replayed its payload into RTMR3. It requires `provider` `nvidia`, `devices` equal to `num_gpus`, `cc_mode` `on` or `ppcie`, `devtools` `false`, `dbgstat` `disabled`, and `secboot` `true`. A missing event fails verification, which covers `requirements.gpu_policy.attest_gpu: false` and a dstack OS too old to record it.

dstack OS writes the event only when every GPU's measurements match NVIDIA's reference values, and no app `gpu_policy` setting can relax that. This is what excludes DevTools mode: it changes the GPU's signed measurements. The event's `devtools` field is the driver's reading, which the adapter also requires to be `false`.

`cc_mode` `ppcie` is an HGX Hopper fabric in Protected PCIe mode: per-GPU CC is off, and dstack records the event (version 4) only after every GPU signs mode `ppcie`, every NVSwitch signs a locked status, and the devices form one full 8-GPU, 4-NVSwitch fabric. In this mode NVIDIA trusts NVLink, so GPU-to-GPU traffic is not encrypted; `gpu_boot_attestation.cc_mode` tells the two modes apart.

The quote also binds `num_nvswitches` and `hotplug_off` from `vm_config`. dstack OS attests NVSwitches only in Protected PCIe mode, from [0.6.9](https://github.com/Dstack-TEE/dstack/pull/1643); earlier releases stop the boot in that mode and never record `cc_mode` `ppcie`. A CVM with hotplug on, or with an NVSwitch the boot-time attestation does not cover, verifies but leaves `no_unattested_accelerators` unknown.

A CVM without GPUs (`num_gpus` 0) needs no GPU attestation. Its report must carry no `nvidia_payload`, because any GPU evidence would come from another machine. dstack-vllm-proxy's `CPU_ONLY=1` produces such a report.

## Channel binding and forwarding

The verified TDX quote binds the signing address, fresh nonce, and custom-domain TLS SPKI. The backend's `SpkiPinVerifier` compares that digest with the live HTTPS certificate's SPKI before forwarding. A missing fingerprint, wrong nonce, changed fingerprint, invalid quote, missing `app_compose`, or a compose that does not match the measured `compose-hash` event fails before prompt forwarding on a constrained request.

Use one upstream entry per distinct origin. Several public aliases can share an entry only when they use the same `base_url`.

## Compose pins

Add reviewed hashes to the upstream's `accepted_subjects` in the form
`dstack-compose:sha256:<64 lowercase hex>`. Entries beginning with
`dstack-compose:` must use this syntax or config validation fails at load.
Phala Direct ignores other entries, such as `app-id:0x<hex>`. A list with no
compose pins uses the default compose integrity check. When compose pins are
present, the RTMR3-verified compose hash must match one of them. The adapter
emits the verified hash as `compose_hash`.

## Accepted releases

Compose pins are runtime config. When the gateway's static config sets
[`accepted_releases`](../../configuration-reference.md#accepted-releases), a
signed list decides as well: for a model the list enforces, a request that
requires verification is served only by a Phala Direct upstream whose verified
`compose_hash` the list accepts for that model.

## Provider claims recorded

The attested-session layer reads these `provider_claims` keys, so their names and meanings are a stable contract.

| Key | Value |
| --- | --- |
| `trust_boundary` | `phala-dstack-cvm` |
| `evidence_scope` | `model_instance` |
| `canonical_model_id` | The configured model ID. |
| `attestation_version` | `2` |
| `tls_spki_from_report_data` | `true` |
| `signing_address` | The response-signing address bound into `report_data`. |
| `report_data_nonce_matched` | `true` |
| `compose_hash` | The RTMR3-verified dstack compose hash. |
| `compose_hash_verified` | `true` |
| `tdx_debug_mode` | `false`, because debug TDs are rejected. |
| `tcb_status` | The dstack verifier's TCB status: `UpToDate`, or a stale status admitted by `allow_stale_tcb`. |
| `os_image_hash` | The attested dstack OS-image hash. |
| `os_image_version` | The resolved image version. |
| `os_image_is_dev` | `false`, because development images are rejected. |
| `production_os_image` | `true`, because only production images pass. |
| `kms_root_ca_public_key` | The accepted root CA public key of the KMS the CVM booted its keys from. |
| `app_id` | The RTMR3-measured dstack app ID. Listed under `kms_root_ca_public_key` when `accepted_dstack_app_ids` is set. |
| `num_gpus` | The attested GPU count. |
| `num_nvswitches` | The attested count of NVSwitches passed into the CVM. dstack reads a missing value as 0. |
| `hotplug_off` | Whether the attested configuration turns PCI hotplug off. dstack reads a missing value as `false`. |
| `gpu_boot_attestation` | The accepted boot-time result (`devices`, `cc_mode`, `devtools`, `dbgstat`, `secboot`, `evidence_sha256`), or `null` for a CPU-only CVM. |

## Session claims

| Claim | Mapping |
| --- | --- |
| `tee_attested` | Asserted as hardware-proven from the verified TDX quote and bound TLS channel. |
| `tcb_up_to_date` | Hardware-proven from the dstack verifier's TCB status: asserted for `UpToDate`, refuted for a stale status admitted by `allow_stale_tcb`. |
| `os_known_good` | Asserted as verifier-derived: the attested image resolved to a production dstack release. |
| `no_unattested_accelerators` | Hardware-proven when the attested `vm_config` has `hotplug_off` true and the boot-time attestation covers every accelerator in it: every GPU in per-GPU CC mode (`cc_mode` `on`) with `num_nvswitches` 0, or 8 GPUs and 4 NVSwitches in Protected PCIe mode (`cc_mode` `ppcie`). Also asserted for a CPU-only CVM with `num_gpus` 0 and `num_nvswitches` 0. Unknown otherwise: outside Protected PCIe mode the boot-time attestation covers GPUs only, and with hotplug on the device set can change after boot. It does not show which GPU served a request. |
| `serving_software_known_good` | Unknown. Compose pins identify the measured compose bytes. A pinned compose can still refer to mutable image tags. |
| `model_weights_provenance` | Unknown. |

## How the OS image is checked

The check is bound to the attestation, so the image download server cannot change it:

1. The dstack verifier returns `app_info.os_image_hash` and reports `is_valid` only after it reproduces MRTD and the RTMRs from that exact image.
2. dstack defines `os_image_hash` as `SHA256(sha256sum.txt)`, and that manifest pins `SHA256(metadata.json)`. Flipping the `is_dev` flag in `metadata.json` would change the manifest and therefore the attested hash.
3. `resolve_os_image` in `scripts/dstack_os_image.py` looks the hash up in the reviewed `KNOWN_OS_IMAGES` map, then in an on-disk cache, and otherwise downloads `https://download.dstack.org/os-images/mr_<os_image_hash>.tar.gz`. It checks both digest equalities before it reads `is_dev`.
4. A development image (`is_dev: true`, with SSH and a serial console) is rejected. A hash that cannot be resolved, for example because the download fails, is rejected too.

Production dstack versions 0.6.7, 0.6.6, 0.6.5, 0.6.3, and 0.5.15 resolve locally by their verified hashes.

Check an image, or produce a new `KNOWN_OS_IMAGES` entry, with:

```sh
uv run python scripts/dstack_os_image.py <os_image_hash>
```

## Limitations

- Middleware injects a per-user `cache_salt`: PIG/vllm-router pass it through to SGLang/vLLM for engine-enforced isolation; SGLang storage tiers (HiCache/Mooncake) require ≥ 0.5.20 so storage keys include the salt. See [Prefix-cache isolation](../../prefix-cache-isolation.md).
- A dstack release missing from `KNOWN_OS_IMAGES` and the on-disk cache is resolved by downloading its image archive during verification. If the download fails, verification fails.
- Compose pins cover the measured compose bytes. Individual container images are outside the pin check.
- The measured production Compose exports container and kernel logs outside the CVM with credential-only redaction. Whether the exported logs carry request content is outside the scope of adapter verification.
- The boot-time GPU attestation describes the GPUs at boot. It does not prove which GPU served a request.
- Model weights are not measured into the accepted identity.
- The producer (PIG or dstack-vllm-proxy) and the external dstack verifier are additional trust and availability dependencies.

## Tests and reproduction

Run the hermetic bridge test:

```sh
cargo test --test phala_direct_bridge
```

It runs `scripts/soundness_phala_direct.py`, which stubs the HTTP fetch and dstack verifier but uses the real `report_data` logic. The script checks these outcomes:

| Input | Outcome |
| --- | --- |
| Genuine version 2 report | Verified with the `tls_spki_sha256` binding and the claims above. |
| Missing `tls_cert_fingerprint` | Rejected. |
| Fingerprint that differs from the one bound in `report_data` | Rejected as a `report_data` binding failure. |
| Debug TD | Rejected. |
| dstack verifier returns `is_valid: false` | Rejected. |
| `app_compose` that differs from the measured `compose-hash` event, even with a matching `info.compose_hash` | Rejected. |
| dstack verifier result without a measured compose hash | Rejected. |
| `accepted_subjects` contains only an `app-id:` entry | Verified without Compose pinning. |
| Mixed list and the measured compose hash matches a compose pin | Verified. |
| Mixed list and the measured compose hash misses every compose pin | Rejected. |
| GPU CVM without a `gpu-attestation` event, or with one emitted after `system-ready` | Rejected. |
| `gpu-attestation` in Protected PCIe mode (`cc_mode` `ppcie`) | Verified. |
| `gpu-attestation` with CC mode off, DevTools on, debug enabled, secure boot off, or a device count other than `num_gpus` | Rejected. |
| CPU-only CVM without `nvidia_payload` | Verified with `gpu_boot_attestation: null`. |
| CPU-only CVM with `nvidia_payload` | Rejected. |
| `vm_config` without `num_nvswitches` or `hotplug_off` | Verified with dstack's defaults, `0` and `false`. |
| Malformed `num_nvswitches` or `hotplug_off` | Rejected. |
| TCB status `OutOfDate` | Rejected; verified with `tcb_status: OutOfDate` when `allow_stale_tcb` is set. |
| TCB status `Revoked` or missing | Rejected, even when `allow_stale_tcb` is set. |
| Development OS image | Rejected. |
| Unresolvable or missing OS image hash | Rejected. |
| Key provider is the Phala, Base, or Ethereum KMS, and that key is listed | Verified with its `kms_root_ca_public_key`. |
| KMS key not in `accepted_dstack_kms_root_ca_public_keys` | Rejected. |
| Non-KMS key provider, or a missing or unreadable `key_provider_info` | Rejected. |
| Empty `accepted_dstack_kms_root_ca_public_keys` | Rejected. |
| `accepted_dstack_app_ids` lists the measured app ID under the attested KMS | Verified with its `app_id`. |
| App ID not listed, listed only under another KMS, or listed in a different case | Rejected. |
| Empty `accepted_dstack_app_ids` | Rejected. |
| Missing or empty `app_info.app_id`, with or without `accepted_dstack_app_ids` | Rejected. |
| Seeded production OS image | Verified with `production_os_image: true` and its version from the seed. |
| OS-image archive with a flipped `is_dev` or a wrong hash | Rejected by `resolve_os_image`. |

`tests/soundness_report_data.rs` covers the shared `report_data` binding logic.

For a live endpoint, start a trusted dstack verifier. Set `ORIGIN` and `MODEL_ID` for the endpoint under test, and `KMS_ROOT_CA` to the root CA public key of the [KMS](#kms) you accept. Export `PROVIDER_BEARER_TOKEN` if the endpoint requires authentication.

```sh
export DSTACK_VERIFIER_URL='http://localhost:8080'
request_hash="sha256:$(printf '0%.0s' {1..64})"
jq -n \
  --arg origin "${ORIGIN:?Set the HTTPS origin}" \
  --arg model "${MODEL_ID:?Set the canonical model ID}" \
  --arg hash "$request_hash" \
  --arg kms "${KMS_ROOT_CA:?Set an accepted KMS root CA public key}" \
  '{
    api_version: "aci.provider-verifier.request.v1",
    provider: "phala-direct",
    upstream_name: "phala-direct-live",
    url_origin: $origin,
    model_id: $model,
    forwarded_body_hash: $hash,
    required: true,
    timeout_seconds: 300,
    provider_options: {
      phala_direct_bearer_token: env.PROVIDER_BEARER_TOKEN,
      ("accepted_dstack_kms_root_ca_public_key:" + $kms): "true"
    }
  }' | uv run python scripts/private_ai_provider_verifier.py
```

The dated [admissions review](review.md) lists the conditions for strict-release inclusion.
