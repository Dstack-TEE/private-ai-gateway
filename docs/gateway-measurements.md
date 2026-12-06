# Gateway release measurements

Gateway deployment releases are listed in
[Dstack-TEE/private-ai-gateway](https://github.com/Dstack-TEE/private-ai-gateway/releases).
Stable releases use `gateway-stable-YYYY-MM-DD` tags and are announced as
prereleases three days before rollout. Earlier Stable releases use
`gateway-prod-YYYY-MM-DD` tags. Rapid releases use
`gateway-rapid-YYYY-MM-DD` tags and are published as full releases at rollout,
without advance notice. Both channels use a `-N` suffix for additional releases
on the same date.

Each release carries `measurements.json`, `app_compose.json`, and
`docker-compose.yml` assets. The JSON asset is the source of release measurement
values for release notes, documentation, and the live drift monitor. Older
releases may lack it; the monitor fails clearly when a required asset is missing.

To check receipt-key custody with `pap verify`, pass `kms.k256_public_key` from
this asset (the "kms.k256_public_key" row of the release notes) to
`--accept-dstack-kms-root-public-key`. Do not pass `kms.ca_public_key`: it is a
P-256 key, and `pap` rejects it as an invalid secp256k1 key. See
[Verify the receipt-key custody](#verify-the-receipt-key-custody).

## Extract and render

Use the repository's locked Python environment. For a Stable release, run the
following commands.

```sh
uv sync --locked
uv run --locked python scripts/gateway_measurements.py extract \
  --url https://tee.redpill.ai --release gateway-stable-YYYY-MM-DD \
  --domains api.redpill.ai,tee.redpill.ai,inference.phala.com \
  --out /tmp/gateway-release
uv run --locked python scripts/gateway_measurements.py render \
  /tmp/gateway-release/measurements.json
```

For a Rapid release, use `--url https://rapid.api.redpill.ai`,
`--release gateway-rapid-YYYY-MM-DD`, and
`--domains rapid.api.redpill.ai,rapid.inference.phala.com`.

Pass your channel's public hostname list for every release extraction. Each
listed hostname must appear in the attested TLS keyset. `measurements.json` and
the rendered notes include TLS pins for exactly those hostnames. Omitting
`--domains` includes every hostname in the attested keyset.

`extract` writes the three assets to `--out` (default: the current directory)
and prints the measurements JSON. By default, `render` prints a Markdown values
table. A maintainer reviews the assets and attaches them to the matching release.

For captured public evidence, replace `--url` with `--attestation report.json`.
For a specific replica, add `--resolve tee.redpill.ai:IP_ADDRESS` to `--url`.
This connects directly, bypassing environment proxies, while retaining the
hostname for HTTP, TLS SNI, and certificate validation.

`extract` replays every event digest into RTMR0–3 and checks the result against
the TDX v4 quote. It checks the selected boot-event payload digests, requires
`sha256(app_compose)` to equal the pre-`system-ready` compose-hash event, and
matches the OS image hash to its boot event. It reads the source pin from the
launcher's measured Compose environment and checks the report's
`source_provenance` against it. The launcher image must be pinned by digest.

This tool checks measurement consistency over HTTPS. It does not verify the
quote signature, collateral, TCB status, ACI nonce binding, or TLS key custody.
Approving a release still requires the
[deployment verification policy](../deploy/README.md#verify-the-deployment).
VM image labels and CPU and memory sizes are taken from the report; this tool
does not independently authenticate their hardware binding. The live check
compares the peer certificate's SPKI on the attestation HTTPS connection with
the matching release snapshot's TLS fingerprint. This establishes the served
key's identity; key custody remains part of deployment review.

## Render release notes

Put the public Markdown for **What changes** in `changes.md`, including any
release-specific paragraphs that follow the bullets. Use the preceding
release's `measurements.json` for `--previous`. Pass the raw Compose asset
with `--docker-compose` or its known SHA-256 with `--docker-compose-sha256`.
Timestamps accept ISO 8601 with an explicit UTC offset or `Z`.

For a scheduled Stable rollout, pass the start and end of the notice window.
The notes show the window in Pacific time and UTC and compare the current
values with the new ones.

```sh
uv run --locked python scripts/gateway_measurements.py render measurements.json \
  --format stable-notice --previous previous.json --changes-file changes.md \
  --docker-compose docker-compose.yml \
  --window-start 2026-12-01T07:00:00-08:00 --window-end 2026-12-01T11:00:00-08:00
```

For a shortened notice, pass the full public explanation as
`--shortened-notice-reason "This rollout has a shortened notice period to apply security fixes sooner."`

After a Stable rollout, use `--format stable-release` with the actual rollout
time and the previous compose hash's on-chain state. Keep both window
timestamps to show the announced window in the status line.

For Rapid, use measurements extracted from live attestation and verified
against every listed hostname. Supply the actual rollout time and the previous
compose hash's on-chain state.

```sh
uv run --locked python scripts/gateway_measurements.py render measurements.json \
  --format rapid-release --previous previous.json --changes-file changes.md \
  --docker-compose docker-compose.yml \
  --rolled-out-at 2026-12-01T05:59:00-08:00 --previous-hash-state rollback
```

Use `rollback` while the previous hash stays allowed for rollback and
`removed` once it is no longer allowed on-chain.

Generate a replacement status line after rollout. Pass `--window-start` and
`--window-end` together to include the originally announced window.

```sh
uv run --locked python scripts/gateway_measurements.py status \
  --previous previous.json --rolled-out-at 2026-12-01T09:47:00-08:00 \
  --window-start 2026-12-01T07:00:00-08:00 --window-end 2026-12-01T11:00:00-08:00 \
  --previous-hash-state rollback
```

Generate a banner for the preceding release with the new release's tag.

```sh
uv run --locked python scripts/gateway_measurements.py superseded \
  --release gateway-stable-2026-12-01 --rolled-out-at 2026-12-01T09:47:00-08:00 \
  --previous-hash-state removed
```

These commands print Markdown to stdout. Full notes include a read-only
allowlist check using `curl` against the public Base RPC endpoint.

## Asset schema

`schema` is `gateway-measurements/v2`; `release` identifies the release tag;
`domains` lists the public serving hostnames monitored by the workflow. Hashes
and public keys use hex.

| Object | Fields |
| --- | --- |
| `app` | `compose_hash` (SHA-256), `app_id`, `repo_url`, `repo_commit`, `launcher_image` |
| `kms` | `ca_public_key` (the KMS CA public key: the P-256 SPKI in the `id` of the measured `key-provider` event), `k256_public_key` (the KMS secp256k1 root public key, compressed, recovered from the report's receipt-key custody chain) |
| `os` | `image`, `image_hash` (SHA-256), `mrtd`, `rtmr0`, `rtmr1`, `rtmr2` (SHA-384 measurements), `vcpus`, `memory_bytes` |
| `tls` | Map of domain to leaf certificate SPKI SHA-256 |

RTMR3 is replayed during extraction but is omitted from the stable schema:
the asset records its relevant application, OS image, and KMS root identities.
For stripped dstack GetQuote logs, extraction recomputes RTMR3 digests from
each runtime event and uses the supplied digests for RTMR0 through RTMR2.

Releases published before the v2 schema carry `gateway-measurements/v1`, whose
`kms` object has only `root_key`. That value is the same P-256 key that v2 names
`ca_public_key`; it is not a secp256k1 key and cannot be passed to
`--accept-dstack-kms-root-public-key`. The tools read both versions, and the
drift check compares a v1 snapshot on the fields it records.

## Verify the receipt-key custody

`k256_public_key` is the root that `pap verify --accept-dstack-kms-root-public-key`
expects. `extract` recovers it from every `key_custody.keys[].signature_chain` in
the report. Each chain holds two 65-byte recoverable secp256k1 signatures over
Keccak-256 digests: the first signs `{purpose}:{kms_public_key}` and yields the
app key; the second signs `dstack-kms-issued:` followed by the measured `app-id`
bytes and the app key, and yields the root. All entries must recover the same
root. The tool does not check the receipt key against the attested keyset or
decide whether the root is trustworthy; `pap verify` does the first, and you do
the second.

Compare the value with an independent source before you trust it: the
"k256 public key" row for your KMS on the Phala Cloud reference-values page, or
the first field (`k256Pubkey`) of `kmsInfo()` on the KMS contract. The CA public
key is the other value on that page.

```sh
pap verify https://tee.redpill.ai \
  --accept-subject app-id:0x<app.app_id> \
  --accept-dstack-kms-root-public-key <kms.k256_public_key>
```

To prepare a Stable compose change before rollout:

```sh
uv run --locked python scripts/gateway_measurements.py extract \
  --attestation report.json --compose new-docker-compose.yml \
  --domains api.redpill.ai,tee.redpill.ai,inference.phala.com \
  --release gateway-stable-YYYY-MM-DD --out /tmp/gateway-scheduled
```

The tool first validates the captured report, replaces `docker_compose_file`,
then serializes the app compose as compact, key-sorted JSON with Unicode
preserved. It recomputes the compose hash and reads the new launcher image and
source pin. All other measurements are carried forward. Review that assumption
before using a prediction; OS, app identity, KMS, or TLS changes require their
own reviewed values and post-deploy verification. Re-extract after rollout.

## New gateway app-ids

The desktop app and `pap` build in the Rapid and Stable app-ids and their KMS
root, and protection refuses a gateway at the RedPill or Phala preset URL that
reports any other identity (see
[Gateway Identity](../apps/desktop/docs/cli.md#gateway-identity)). Compose and
image upgrades of the same app keep its app-id and need no client change. A
cutover to a new dstack app, or to another KMS, must first ship its app-id and
KMS root in `apps/desktop/core/src/gateway_identity.rs` in a released version
of the app, and users must have updated, before the new app serves the preset
URLs; otherwise protection fails closed for every client. The preset hosts must also keep
certificates that chain to the Mozilla roots.

## Live drift monitor

```sh
uv run --locked python scripts/gateway_measurements.py check
# Optional: --repo owner/repo (defaults to Dstack-TEE/private-ai-gateway)
```

For each channel, the check selects the full release with the highest rollout
tag and accepts that channel's prereleases with higher tags. It sorts tags by
date, then by the numeric suffix, which defaults to 1. It ranks `gateway-stable-*`
above `gateway-prod-*` when the date and suffix match. GitHub's publication
timestamp can reflect the prerelease announcement before promotion. The check
skips a channel until its first full release and requires at least one full
release overall. It loads each `measurements.json`, then fetches public
`/v1/aci/attestation` evidence from every domain in those assets. Each domain
must appear in only one channel's accepted snapshots and match one complete
snapshot from that channel. The check compares every schema field except
`release` and compares TLS pins for the domains listed in that snapshot.
It ignores domain ordering. The SPKI observed in the TLS handshake on
that same connection must also match that snapshot's value for
the domain. Missing peer-certificate evidence fails closed. A rollout can serve the old
snapshot on one domain and a prerelease snapshot on another. Individual fields
from different releases cannot be combined to pass. Promoting the new release
automatically ends the acceptance window for older tags.

A mismatch prints a unified JSON diff and exits 1. Missing assets and malformed
evidence also fail the check. For each domain, the check retries connection
failures, timeouts, interrupted responses, and HTTP 408, 429, or 5xx responses
after 5 seconds and then 15 seconds. Each attempt uses a fresh nonce. A domain
is unavailable only after all three attempts fail. TLS errors and measurement
mismatches fail immediately. `GITHUB_TOKEN` is optional locally and supplies
authenticated GitHub API quota in CI.

The [Gateway measurements workflow](../.github/workflows/gateway-measurements.yml)
runs hourly and on manual dispatch. A serving domain that recovers within the
three attempts does not trigger an issue. A failed check opens or updates one
`measurement-drift` issue, and a passing check closes it. The workflow runs
with `--summary` to publish domain-level outcomes, and the issue links to the
workflow run. The check job has `contents: read`. A separate job uses
`issues: write` to reconcile the issue from the check job's result.
Scheduled checks start once the workflow is on the default branch; neither
the workflow nor the script deploys the gateway or changes release assets.
