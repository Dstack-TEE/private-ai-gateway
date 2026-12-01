# dstack guest-agent fixtures

`tdx-lite-v1-attest.json` is the unmodified
[recorded POST /v1/Attest response](https://github.com/Dstack-TEE/dstack/blob/v0.6.5/dstack/verifier/fixtures/tdx-lite-v1-attest.json)
from dstack v0.6.5. The [upstream capture notes](https://github.com/Dstack-TEE/dstack/blob/v0.6.5/dstack/verifier/fixtures/tdx-lite-v1.README.md)
document the Intel TDX CVM and the 64 bytes of `0x42` used as report data.

`tdx-lite-v1-attest-collateral.json` contains the collateral for that quote from
[Phala PCCS](https://pccs.phala.network), captured on December 1, 2026 at
12:14:16 p.m. PST. The offline verification test uses that timestamp.
