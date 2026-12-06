import base64
import contextlib
import hashlib
import io
import json
import unittest
from unittest.mock import patch

from tinfoil import SecureClient, VerificationDocument
from tinfoil.attestation import Measurement, PredicateType

from scripts.provider_verifier.tinfoil import router_config_facts, verify_tinfoil

REGISTERS = ["aa" * 48, "bb" * 48, "cc" * 48]

ROUTER_CONFIG = """\
cvm-version: 0.14.19
memory: 16384
cpus: 8
containers:
  - name: "proxy"
    image: "ghcr.io/tinfoilsh/confidential-model-router@sha256:{digest}"
    env:
      - REFRESH_INTERVAL: "1m"
    secrets:
      - USAGE_REPORTER_SECRET
""".format(digest="dd" * 32)


def predicate(config: str = ROUTER_CONFIG, registers: list[str] = REGISTERS) -> dict:
    raw = config.encode()
    return {
        "snp_measurement": registers[0],
        "tdx_measurement": {"rtmr1": registers[1], "rtmr2": registers[2]},
        "cmdline": f"readonly=on tinfoil-config-hash={hashlib.sha256(raw).hexdigest()}",
        "config": base64.b64encode(raw).decode(),
    }


def router_doc(**changes) -> VerificationDocument:
    doc = VerificationDocument(
        config_repo="tinfoilsh/confidential-model-router",
        security_verified=True,
        tls_public_key="de" * 32,
        release_digest="ab" * 32,
        release_tag="v1.2.3",
        code_measurement=Measurement(
            type=PredicateType.SNP_TDX_MULTIPLATFORM_v1, registers=REGISTERS
        ),
    )
    for key, value in changes.items():
        setattr(doc, key, value)
    return doc


async def run_verifier(doc: VerificationDocument, request: dict, release_predicate) -> dict:
    output = io.StringIO()
    with (
        patch.object(SecureClient, "verify"),
        patch.object(SecureClient, "get_verification_document", return_value=doc),
        patch(
            "scripts.provider_verifier.tinfoil.verified_release_predicate",
            side_effect=release_predicate,
        ),
        contextlib.redirect_stdout(output),
    ):
        await verify_tinfoil(request)
    return json.loads(output.getvalue())


class TinfoilVerifierTests(unittest.IsolatedAsyncioTestCase):
    async def test_release_digest_pin_and_tag(self) -> None:
        digest = "ab" * 32
        for observed_digest, pins, accepted in (
            (digest, [], True),
            (digest, ["cd" * 32, digest], True),
            (digest, ["cd" * 32], False),
            ("", [digest], False),
        ):
            with self.subTest(observed_digest=observed_digest, pins=pins):
                doc = router_doc(release_digest=observed_digest)
                request = {
                    "url_origin": "https://router.example",
                    "provider_options": {
                        f"tinfoil_accepted_subject:tinfoil-release:sha256:{pin}": "true"
                        for pin in pins
                    },
                }
                result = await run_verifier(doc, request, lambda _doc: predicate())

                data_uri = result["evidence"]["data"]
                evidence = json.loads(base64.b64decode(data_uri.split(",", 1)[1]))
                self.assertEqual(evidence["release_tag"], "v1.2.3")
                if accepted:
                    self.assertEqual(result["result"], "verified")
                    self.assertEqual(result["provider_claims"]["release_tag"], "v1.2.3")
                    self.assertEqual(result["channel_bindings"][0]["spki_sha256"], doc.tls_public_key)
                else:
                    self.assertEqual(result["result"], "failed")
                    self.assertEqual(result["failure"], "provenance_not_accepted")
                    self.assertNotIn("channel_bindings", result)
                    self.assertNotIn("provider_claims", result)

    async def test_emits_router_config_facts(self) -> None:
        request = {"url_origin": "https://router.example"}
        result = await run_verifier(router_doc(), request, lambda _doc: predicate())
        claims = result["provider_claims"]
        self.assertEqual(claims["router_gpus"], 0)
        self.assertIs(claims["router_debug"], False)

    async def test_unreadable_release_predicate_omits_router_facts(self) -> None:
        def unavailable(_doc):
            raise ValueError("bundle unavailable")

        request = {"url_origin": "https://router.example"}
        result = await run_verifier(router_doc(), request, unavailable)
        self.assertEqual(result["result"], "verified")
        self.assertNotIn("router_gpus", result["provider_claims"])
        self.assertNotIn("router_debug", result["provider_claims"])


class RouterConfigFactsTests(unittest.TestCase):
    def test_compliant_router(self) -> None:
        self.assertEqual(
            router_config_facts(predicate(), REGISTERS),
            {"router_gpus": 0, "router_debug": False},
        )

    def test_gpu_count(self) -> None:
        facts = router_config_facts(predicate("gpus: 8\n" + ROUTER_CONFIG), REGISTERS)
        self.assertEqual(facts["router_gpus"], 8)

    def test_debug_settings(self) -> None:
        proxy = '  - name: "proxy"\n    image: "router"\n'
        for case, container, debug in (
            ("debug env false", '    env:\n      - DEBUG: "false"\n', False),
            ("debug env 0", "    env:\n      - DEBUG: 0\n", False),
            ("debug env true", '    env:\n      - DEBUG: "true"\n', True),
            ("debug env 1", "    env:\n      - DEBUG: 1\n", True),
            ("debug from host env", "    env:\n      - DEBUG\n", True),
            ("debug from secret", "    secrets:\n      - DEBUG\n", True),
            ("debug flag", '    command: ["--debug"]\n', True),
            ("debug flag value", '    command: ["-debug=false"]\n', True),
            ("debug in entrypoint", '    entrypoint: ["./proxy", "--debug"]\n', True),
            ("other flag", '    command: ["--verbose"]\n', False),
        ):
            with self.subTest(case):
                config = "containers:\n" + proxy + container
                facts = router_config_facts(predicate(config), REGISTERS)
                self.assertIs(facts["router_debug"], debug)

    def test_rejects_config_not_bound_to_the_verified_release(self) -> None:
        other_measurement = predicate(registers=["ee" * 48, *REGISTERS[1:]])
        with self.assertRaisesRegex(ValueError, "verified measurement"):
            router_config_facts(other_measurement, REGISTERS)

        swapped_config = predicate()
        swapped_config["config"] = base64.b64encode(b"gpus: 0\n").decode()
        with self.assertRaisesRegex(ValueError, "tinfoil-config-hash"):
            router_config_facts(swapped_config, REGISTERS)

        unhashed = predicate()
        unhashed["cmdline"] = "readonly=on"
        with self.assertRaisesRegex(ValueError, "tinfoil-config-hash"):
            router_config_facts(unhashed, REGISTERS)

    def test_rejects_non_integer_gpu_count(self) -> None:
        with self.assertRaisesRegex(ValueError, "gpus"):
            router_config_facts(predicate("gpus: true\n" + ROUTER_CONFIG), REGISTERS)


if __name__ == "__main__":
    unittest.main()
