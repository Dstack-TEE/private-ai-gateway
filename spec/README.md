# ACI — Attested Confidential Inference

An interoperable interface for AI inference services that prove what
workload is serving the API and bind every response back to it: TEE
attestation, per-request signed receipts, optional encryption extensions to
attested keys, and verified aggregation.

| Document | Contents |
| --- | --- |
| [aci.md](aci.md) | The specification (`aci/1`, draft) |
| [ohttp-e2ee.md](ohttp-e2ee.md) | OHTTP E2EE (E2EE v3): Oblivious HTTP for attested inference, the whole HTTP exchange sealed to a post-quantum attested key, with relay support (draft) |
| [proofs/ohttp-e2ee/](proofs/ohttp-e2ee/README.md) | Tamarin model and proofs of OHTTP E2EE: each spec claim, its lemma, and the result |
| [ohttp-e2ee-test-vectors.md](ohttp-e2ee-test-vectors.md) | OHTTP E2EE wire vectors from the reference gateway's OHTTP stack: key configuration, sealed request, chunked responses, relay event stream |
| [e2ee-v2.md](e2ee-v2.md) | Supported E2EE v2 compatibility protocol and its retirement policy |
| [proxy-image-binding.md](proxy-image-binding.md) | `proxy_image_sha256` channel binding for a provider proxy co-deployed in an aggregator's attested workload |
| [test-vectors.md](test-vectors.md) | Byte-exact ACI vectors for digests and signatures |
| [e2ee-v2-test-vectors.md](e2ee-v2-test-vectors.md) | Byte-exact E2EE v2 AAD vectors |
| [related-work.md](related-work.md) | Positioning against other confidential-inference systems and standards |
| [../docs/quickstart.md](../docs/quickstart.md) | Hands-on guide: verify a live deployment yourself |

New to ACI? Run the [quickstart](../docs/quickstart.md) first. Then read
[aci.md](aci.md) §1 with the §3 trust-chain diagram next to it.
Implementers: validate against the test vectors early. The byte templates
and served-bytes bindings are where independent implementations diverge.

By task:

| To do this | Read |
| --- | --- |
| Verify a live deployment right now | [quickstart](../docs/quickstart.md) |
| Get the trust model and conformance rules | [aci.md](aci.md) §1 |
| Implement identity and the workload keyset | [aci.md](aci.md) §3 |
| Parse the attestation report and evidence | [aci.md](aci.md) §4 |
| Use Oblivious HTTP (OHTTP): encrypt requests end to end, hide client IPs behind a relay, or forward as a relay | [ohttp-e2ee.md](ohttp-e2ee.md), then [OHTTP E2EE test vectors](ohttp-e2ee-test-vectors.md) |
| Maintain an E2EE v2 client or service | [e2ee-v2.md](e2ee-v2.md), then [E2EE v2 test vectors](e2ee-v2-test-vectors.md) |
| Produce or verify receipts | [aci.md](aci.md) §7 |
| Build or audit an aggregator | [aci.md](aci.md) §1.2, §5.3, §7.5, §8 |
| Implement an ACI verifier | [aci.md](aci.md) §9, then [test-vectors.md](test-vectors.md) |
| Audit the upstreams behind an aggregator deployment | [provider verification notes](../docs/providers/README.md) |
| Compare ACI to other systems | [related-work.md](related-work.md) |
| Run or audit the reference implementation | [../README.md](../README.md), [known gaps](../docs/reviews/aci-spec-conformance-gaps.md) |

This repository is the reference implementation. Known gaps between it and
the spec are tracked in
[docs/reviews/aci-spec-conformance-gaps.md](../docs/reviews/aci-spec-conformance-gaps.md).
Licensed under Apache-2.0 (see [LICENSE](../LICENSE)).
